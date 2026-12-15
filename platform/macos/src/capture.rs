use apple_cf::{
    cf::{AsCFType, CFString},
    cv::{CVAttachmentMode, CVBuffer},
};
use screencapturekit::{
    cm::{CMSampleBufferExt, CMSampleBufferSCExt, IOSurfaceLockOptions, SCFrameStatus},
    metal::{IOSurfaceMetalExt, MetalDevice},
    prelude::*,
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGMainDisplayID() -> u32;
}

pub fn screen_access() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() }
}
pub fn main_display() -> u32 {
    unsafe { CGMainDisplayID() }
}
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}
extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

struct Measurements {
    rows: Vec<[f64; 5]>,
    statuses: BTreeMap<String, u64>,
    format: Option<u32>,
    dimensions: Option<(usize, usize)>,
    attachments: Option<serde_json::Value>,
    failures: u64,
    sample_overflow: u64,
}

struct Handler {
    state: Arc<Mutex<Measurements>>,
    device: MetalDevice,
    start: Instant,
    tick_us: f64,
    callback_panics: Arc<AtomicU64>,
}

impl SCStreamOutputTrait for Handler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        // Contain unexpected dependency panics at the callback boundary.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.measure(sample, kind)))
            .is_err()
        {
            self.callback_panics.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Handler {
    fn measure(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        if !matches!(kind, SCStreamOutputType::Screen) {
            return;
        }
        let now = Instant::now();
        let ticks = unsafe { mach_absolute_time() };
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let status = sample.frame_status();
        *state.statuses.entry(format!("{status:?}")).or_default() += 1;
        if status != Some(SCFrameStatus::Complete) {
            return;
        }
        let Some(pixel) = sample.pixel_buffer() else {
            state.failures += 1;
            return;
        };
        let Some(surface) = pixel.io_surface() else {
            state.failures += 1;
            return;
        };
        if state.attachments.is_none() {
            state.format = Some(pixel.pixel_format());
            state.dimensions = Some((surface.width(), surface.height()));
            if let Some(buffer) = CVBuffer::from_pixel_buffer(&pixel) {
                let mut fields = serde_json::Map::new();
                for key in [
                    "CGColorSpace",
                    "ColorPrimaries",
                    "TransferFunction",
                    "YCbCrMatrix",
                ] {
                    fields.insert(
                        key.into(),
                        buffer
                            .attachment(&CFString::new(key))
                            .map(|v| serde_json::Value::String(v.description()))
                            .unwrap_or(serde_json::Value::Null),
                    );
                }
                fields.insert(
                    "all_propagating".into(),
                    buffer
                        .attachments(CVAttachmentMode::ShouldPropagate)
                        .map(|d| serde_json::Value::String(d.to_cf_type().description()))
                        .unwrap_or(serde_json::Value::Null),
                );
                state.attachments = Some(serde_json::Value::Object(fields));
            }
        }
        let lock_start = Instant::now();
        match surface.lock(IOSurfaceLockOptions::READ_ONLY) {
            Ok(guard) => drop(guard),
            Err(_) => {
                state.failures += 1;
                return;
            }
        }
        let lock_us = lock_start.elapsed().as_secs_f64() * 1e6;
        let map_start = Instant::now();
        let texture = surface.create_metal_textures(&self.device);
        let map_us = map_start.elapsed().as_secs_f64() * 1e6;
        if texture.is_none() {
            state.failures += 1;
            return;
        }
        let age = sample
            .display_time()
            .map(|t| (i128::from(ticks) - i128::from(t)) as f64 * self.tick_us)
            .unwrap_or(f64::NAN);
        let pts = sample.presentation_timestamp().as_seconds().unwrap_or(-1.0);
        if state.rows.len() < state.rows.capacity() {
            state.rows.push([
                now.duration_since(self.start).as_secs_f64(),
                age,
                lock_us,
                map_us,
                pts,
            ]);
        } else {
            state.sample_overflow += 1;
        }
    }
}

fn stats(mut values: Vec<f64>) -> serde_json::Value {
    values.retain(|v| v.is_finite());
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let p = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({"count":values.len(),"min":p(0.0),"p50":p(0.5),"p95":p(0.95),"p99":p(0.99),"max":p(1.0)})
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let permission = unsafe { CGPreflightScreenCaptureAccess() };
    if args.first().is_some_and(|s| s == "--request-permission") {
        println!(
            "{}",
            serde_json::json!({"screen_capture_permission":unsafe { CGRequestScreenCaptureAccess() }})
        );
        return Ok(());
    }
    if !permission {
        eprintln!("Screen recording permission required. Run macos-capture-probe --request-permission locally, then enable it in System Settings > Privacy & Security > Screen & System Audio Recording.");
        return Err("screen_capture_permission_denied".into());
    }
    let format = match args.first().map(String::as_str).unwrap_or("BGRA") {
        "BGRA" => PixelFormat::BGRA,
        "l10r" => PixelFormat::l10r,
        _ => return Err("Format must be BGRA or l10r".into()),
    };
    let depth: u32 = args.get(1).map(String::as_str).unwrap_or("3").parse()?;
    let seconds: u64 = args.get(2).map(String::as_str).unwrap_or("10").parse()?;
    if !(3..=5).contains(&depth) || !(1..=60).contains(&seconds) {
        return Err("queueDepth=3..5, duration=1..60s".into());
    }
    let content = SCShareableContent::get()?;
    let main_id = unsafe { CGMainDisplayID() };
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == main_id)
        .ok_or("Main display not available")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[])
        .build()?;
    let config = SCStreamConfiguration::new()
        .with_width(3840)
        .with_height(2160)
        .with_pixel_format(format)
        .with_queue_depth(depth)
        .with_shows_cursor(true)
        .with_minimum_frame_interval(&CMTime::new(1, 144));
    let mut timebase = Timebase { numer: 0, denom: 0 };
    if unsafe { mach_timebase_info(&mut timebase) } != 0 || timebase.denom == 0 {
        return Err("mach timebase unavailable".into());
    }
    let device = MetalDevice::system_default().ok_or("No Metal device")?;
    let name = device.name();
    let state = Arc::new(Mutex::new(Measurements {
        rows: Vec::with_capacity(18000),
        statuses: BTreeMap::new(),
        format: None,
        dimensions: None,
        attachments: None,
        failures: 0,
        sample_overflow: 0,
    }));
    let start = Instant::now();
    let callback_panics = Arc::new(AtomicU64::new(0));
    let mut stream = SCStream::new(&filter, &config)?;
    stream.add_output_handler(
        Handler {
            state: state.clone(),
            device,
            start,
            tick_us: f64::from(timebase.numer) / f64::from(timebase.denom) / 1000.0,
            callback_panics: callback_panics.clone(),
        },
        SCStreamOutputType::Screen,
    )?;
    stream.start_capture()?;
    let active = Instant::now();
    std::thread::sleep(Duration::from_secs(seconds));
    stream.stop_capture()?;
    let duration = active.elapsed().as_secs_f64();
    let state = state.lock().map_err(|_| "measurement lock poisoned")?;
    let rows = &state.rows;
    let interval: Vec<_> = rows.windows(2).map(|r| (r[1][0] - r[0][0]) * 1e6).collect();
    let gap_count = interval.iter().filter(|v| **v > 1e6 / 144.0 * 1.5).count();
    println!(
        "{}",
        serde_json::json!({"schema":2,"metal_device":name,"display_id":main_id,"display_reported_size":[display.width(),display.height()],"requested_size":[3840,2160],"requested_fps":144,"requested_format":format!("{format:?}"),"actual_fourcc":state.format.map(|f|String::from_utf8_lossy(&f.to_be_bytes()).to_string()),"actual_dimensions":state.dimensions,"queue_depth":depth,"seconds":duration,"complete_frames":rows.len(),"complete_fps":rows.len() as f64/duration,"statuses":state.statuses,"attachments":state.attachments,"callback_panics":callback_panics.load(Ordering::Relaxed),"mapping_failures":state.failures,"sample_overflow":state.sample_overflow,"callback_interval_us":stats(interval),"display_to_callback_offset_us":stats(rows.iter().map(|r|r[1]).collect()),"iosurface_lock_unlock_us":stats(rows.iter().map(|r|r[2]).collect()),"metal_texture_map_us":stats(rows.iter().map(|r|r[3]).collect()),"gaps_over_1_5_periods":gap_count,"samples_columns":["callback_elapsed_s","display_to_callback_offset_us","lock_unlock_us","texture_map_us","pts_s"],"samples":rows})
    );
    if rows.is_empty() || state.failures != 0 || callback_panics.load(Ordering::Relaxed) != 0 {
        return Err("capture produced no complete frames or mapping failed".into());
    }
    Ok(())
}
