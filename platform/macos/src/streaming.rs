use crate::codec::{LiveMetalEncoder, MetalEncodeSlot, PendingMetalEncode};
use crate::prores::LiveProResEncoder;
use poc_session::{Frame, Runtime, Sockets, StreamProfile};
use screencapturekit::{
    cm::{CMSampleBufferExt, CMSampleBufferSCExt, SCFrameStatus},
    cv::CVPixelBufferLockFlags,
    prelude::*,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::os::fd::AsRawFd;
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    sync::{
        atomic::Ordering,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use stream_protocol::CodecMode;

fn check_bridge_mtu(iface: &str) -> Option<u32> {
    let output = std::process::Command::new("ifconfig")
        .arg(iface)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    while let Some(tok) = parts.next() {
        if tok == "mtu" {
            return parts.next().and_then(|v| v.parse::<u32>().ok());
        }
    }
    None
}

fn check_and_warn_mtu(rt: &Runtime) -> String {
    match check_bridge_mtu("bridge0") {
        Some(mtu) if mtu >= 16000 => format!("bridge0 mtu={mtu}"),
        Some(mtu) => {
            let msg = format!(
                "MTU warning: bridge0 mtu={mtu} (<16000); run `sudo ifconfig bridge0 mtu 16000`"
            );
            rt.warn(&msg);
            eprintln!("{msg}");
            msg
        }
        None => {
            let msg = "MTU warning: bridge0 interface unavailable".to_string();
            rt.warn(&msg);
            msg
        }
    }
}

fn socket(bind: SocketAddr, peer: SocketAddr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_send_buffer_size(4 * 1024 * 1024)?;
    s.set_recv_buffer_size(4 * 1024 * 1024)?;
    let yes = 1i32;
    // Owned fd, IP_DONTFRAG expects native int, no packet may fragment.
    if unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_DONTFRAG,
            (&yes as *const i32).cast(),
            std::mem::size_of_val(&yes) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    s.bind(&bind.into())?;
    s.connect(&peer.into())?;
    s.set_write_timeout(Some(Duration::from_millis(100)))?;
    Ok(s.into())
}

struct PendingMetalJob {
    encode: PendingMetalEncode,
    _sample: CMSampleBuffer,
    sid: u32,
    at: Instant,
}

struct MetalSubmitState {
    encoder: LiveMetalEncoder,
    free_rx: Receiver<MetalEncodeSlot>,
    free_tx: SyncSender<MetalEncodeSlot>,
    pending_tx: SyncSender<PendingMetalJob>,
}

struct Capture {
    rt: Arc<Runtime>,
    profile: StreamProfile,
    metal: Option<Mutex<MetalSubmitState>>,
    prores: Option<Mutex<LiveProResEncoder>>,
}

impl SCStreamOutputTrait for Capture {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.process(sample, kind)));
        if result.is_err() {
            self.rt.fail("capture callback panic");
            self.rt.request_quit();
        }
    }
}

impl Capture {
    fn process(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        if !matches!(kind, SCStreamOutputType::Screen)
            || sample.frame_status() != Some(SCFrameStatus::Complete)
            || !self.rt.enabled.load(Ordering::Relaxed)
            || !self.rt.connected.load(Ordering::Acquire)
        {
            return;
        }
        let at = Instant::now();
        let Some(pixel) = sample.pixel_buffer() else {
            return;
        };
        let width = usize::from(self.profile.width);
        let height = usize::from(self.profile.height);
        let sid = self.rt.session.load(Ordering::Acquire);
        if sid == 0 {
            return;
        }

        if let Some(ref prores_mutex) = self.prores {
            if pixel.width() != width
                || pixel.height() != height
                || pixel.pixel_format() != u32::from_be_bytes(*b"l10r")
            {
                self.rt
                    .fail("unexpected l10r capture dimensions/format for ProRes");
                return;
            }
            let Ok(enc) = prores_mutex.lock() else {
                return;
            };
            match enc.submit_frame(&pixel, sample, sid, at) {
                Ok(true) => {}
                Ok(false) => {
                    self.rt.replaced.fetch_add(1, Ordering::Relaxed);
                }
                Err(err) => {
                    self.rt.fail(format!("ProRes HW submit failed: {err}"));
                }
            }
            return;
        }

        if let Some(ref metal_mutex) = self.metal {
            if pixel.width() != width
                || pixel.height() != height
                || pixel.pixel_format() != u32::from_be_bytes(*b"l10r")
            {
                self.rt
                    .fail("unexpected l10r capture dimensions/format for Block12bppV1");
                return;
            }
            let Ok(st) = metal_mutex.lock() else {
                return;
            };
            let slot = match st.free_rx.try_recv() {
                Ok(slot) => slot,
                Err(TryRecvError::Empty) => {
                    // All 3 Metal encode slots are in flight; skip to keep latency bounded.
                    self.rt.replaced.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Err(TryRecvError::Disconnected) => return,
            };
            match st.encoder.submit_l10r(&pixel, slot) {
                Ok(encode) => {
                    let job = PendingMetalJob {
                        encode,
                        _sample: sample,
                        sid,
                        at,
                    };
                    if let Err(err) = st.pending_tx.send(job) {
                        let _ = st.free_tx.send(err.0.encode.into_slot());
                    }
                }
                Err((err, slot)) => {
                    let _ = st.free_tx.send(slot);
                    self.rt.fail(format!("Metal 12bpp submit failed: {err}"));
                }
            }
            return;
        }

        // P2 RawPassthrough BGRA8 path.
        if pixel.width() != width
            || pixel.height() != height
            || pixel.pixel_format() != u32::from_be_bytes(*b"BGRA")
        {
            self.rt.fail("unexpected capture dimensions/format");
            return;
        }
        let Ok(guard) = pixel.lock(CVPixelBufferLockFlags::READ_ONLY) else {
            self.rt.fail("pixel lock failed");
            return;
        };
        let Some(data) = (unsafe { guard.as_slice() }) else {
            self.rt.fail("pixel mapping missing");
            return;
        };
        let stride = pixel.bytes_per_row();
        let row_bytes = width * 4;
        if stride < row_bytes || data.len() < stride * height {
            self.rt.fail("invalid pixel stride");
            return;
        }
        let mut bytes = self.rt.buffer();
        if bytes.len() != self.profile.frame_bytes {
            bytes.resize(self.profile.frame_bytes, 0);
        }
        if stride == row_bytes {
            bytes[..self.profile.frame_bytes].copy_from_slice(&data[..self.profile.frame_bytes]);
        } else {
            for y in 0..height {
                bytes[y * row_bytes..(y + 1) * row_bytes]
                    .copy_from_slice(&data[y * stride..y * stride + row_bytes]);
            }
        }
        self.rt.captured.fetch_add(1, Ordering::Relaxed);
        self.rt.record_capture(at);
        self.rt.publish(Frame {
            bytes,
            at,
            id: 0,
            session: sid,
        });
    }
}

fn capture_loop(
    rt: Arc<Runtime>,
    profile: StreamProfile,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut retire_thread = None;
    let metal = if profile.codec == CodecMode::Block12bppV1 {
        let slot_count = 3usize;
        let (encoder, slots) = LiveMetalEncoder::new(
            u32::from(profile.width),
            u32::from(profile.height),
            profile.frame_bytes,
            slot_count,
        )?;
        println!(
            "metal_live_encoder_ready device={} profile={} frame_bytes={} slots={slot_count}",
            encoder.device_name(),
            profile.name,
            profile.frame_bytes
        );
        let (free_tx, free_rx) = mpsc::sync_channel::<MetalEncodeSlot>(slot_count);
        for slot in slots {
            let _ = free_tx.send(slot);
        }
        let (pending_tx, pending_rx) = mpsc::sync_channel::<PendingMetalJob>(slot_count);
        let retire_rt = rt.clone();
        let retire_profile = profile.clone();
        let retire_free_tx = free_tx.clone();
        retire_thread = Some(
            std::thread::Builder::new()
                .name("metal-retire".into())
                .spawn(move || {
                    let mut ranges = Vec::with_capacity(retire_profile.total_packets as usize);
                    while let Ok(job) = pending_rx.recv() {
                        if retire_rt.quit.load(Ordering::Acquire) {
                            let _ = retire_free_tx.send(job.encode.into_slot());
                            continue;
                        }
                        match job.encode.wait_completed() {
                            Ok((encoded_bytes, gpu_ms)) => {
                                retire_rt.record_gpu_encode_ms(gpu_ms);
                                if let Err(err) = retire_rt.publish_encoded_slices(
                                    &retire_profile,
                                    job.sid,
                                    job.at,
                                    encoded_bytes,
                                    &mut ranges,
                                ) {
                                    retire_rt.fail(err);
                                } else {
                                    retire_rt.captured.fetch_add(1, Ordering::Relaxed);
                                    retire_rt.record_capture(job.at);
                                }
                            }
                            Err(err) => {
                                retire_rt.fail(format!("Metal 12bpp retire failed: {err}"));
                            }
                        }
                        let slot = job.encode.into_slot();
                        drop(job._sample);
                        let _ = retire_free_tx.send(slot);
                    }
                })?,
        );
        Some(Mutex::new(MetalSubmitState {
            encoder,
            free_rx,
            free_tx,
            pending_tx,
        }))
    } else {
        None
    };

    let prores = if profile.codec.is_prores() {
        Some(Mutex::new(LiveProResEncoder::new(
            rt.clone(),
            profile.clone(),
        )?))
    } else {
        None
    };

    let content = SCShareableContent::get()?;
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == super::capture::main_display())
        .ok_or("main display unavailable")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[])
        .build()?;
    let default_depth = if profile.codec == CodecMode::Block12bppV1 || profile.codec.is_prores() {
        6u32
    } else {
        3u32
    };
    let queue_depth: u32 = std::env::var("UUELITE_QUEUE_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_depth)
        .clamp(3, 8);
    let sc_format = if profile.codec == CodecMode::Block12bppV1 || profile.codec.is_prores() {
        PixelFormat::l10r
    } else {
        PixelFormat::BGRA
    };
    // Setting minimumFrameInterval exactly equal to display refresh (1/144) causes
    // ScreenCaptureKit to drop frames whenever two consecutive vsyncs arrive slightly
    // earlier than nominal 6.944 ms due to compositor jitter.
    let default_min_fps = if profile.fps_num >= 144 {
        240u32
    } else {
        u32::from(profile.fps_num)
    };
    let min_fps: i32 = std::env::var("UUELITE_MIN_FRAME_FPS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(default_min_fps)
        .clamp(30, 1000) as i32;
    let config = SCStreamConfiguration::new()
        .with_width(u32::from(profile.width))
        .with_height(u32::from(profile.height))
        .with_pixel_format(sc_format)
        .with_queue_depth(queue_depth)
        .with_shows_cursor(true)
        .with_minimum_frame_interval(&CMTime::new(i64::from(profile.fps_den), min_fps));
    let mut stream = SCStream::new(&filter, &config)?;
    stream.add_output_handler(
        Capture {
            rt: rt.clone(),
            profile,
            metal,
            prores,
        },
        SCStreamOutputType::Screen,
    )?;
    let mut active = false;
    while !rt.quit.load(Ordering::Relaxed) {
        let enabled = rt.enabled.load(Ordering::Relaxed);
        if enabled && !active {
            stream.start_capture()?;
            active = true;
        } else if !enabled && active {
            stream.stop_capture()?;
            active = false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if active {
        stream.stop_capture()?;
    }
    drop(stream);
    if let Some(handle) = retire_thread {
        let _ = handle.join();
    }
    Ok(())
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    if !super::capture::screen_access() {
        return Err("Screen recording permission required for this app".into());
    }
    let profile = StreamProfile::from_env();
    let peer = std::env::var("UUELITE_PEER").unwrap_or("169.254.40.73".into());
    let bind = std::env::var("UUELITE_BIND").unwrap_or("169.254.161.184".into());
    let rt = Runtime::new_with_profile(
        std::env::var_os("UUELITE_AUTOSTART").is_some(),
        profile.clone(),
    );
    let mtu_note = check_and_warn_mtu(&rt);
    let make_sockets = move || -> io::Result<Sockets> {
        Ok(Sockets {
            video: socket(
                format!("{bind}:47000").parse().map_err(io::Error::other)?,
                format!("{peer}:47000").parse().map_err(io::Error::other)?,
            )?,
            control: socket(
                format!("{bind}:47001").parse().map_err(io::Error::other)?,
                format!("{peer}:47001").parse().map_err(io::Error::other)?,
            )?,
        })
    };
    let sockets = make_sockets()?;
    let net_rt = rt.clone();
    let network = std::thread::spawn(move || {
        let mut sockets = Some(sockets);
        while !net_rt.quit.load(Ordering::Relaxed) {
            let result = sockets
                .take()
                .map_or_else(&make_sockets, Ok)
                .and_then(|s| poc_session::sender(net_rt.clone(), s));
            match result {
                Ok(()) => break,
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(
                            libc::ENOBUFS
                                | libc::ENETRESET
                                | libc::EADDRNOTAVAIL
                                | libc::ENETDOWN
                                | libc::ENETUNREACH
                                | libc::EHOSTUNREACH
                        )
                    ) =>
                {
                    net_rt.clear();
                    net_rt.state("Reconnecting");
                    println!("network_retry={e}");
                    let _ = check_and_warn_mtu(&net_rt);
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => {
                    net_rt.clear();
                    net_rt.fail(e);
                    net_rt.request_quit();
                    break;
                }
            }
        }
        net_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let cap_rt = rt.clone();
    let cap_profile = profile.clone();
    let capture = std::thread::spawn(move || {
        if let Err(e) = capture_loop(cap_rt.clone(), cap_profile) {
            cap_rt.fail(e);
            cap_rt.request_quit();
        }
        cap_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let seconds = std::env::var("UUELITE_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let report = poc_session::reporter(rt.clone(), seconds);
    let status_banner = format!(
        "macOS sender · {} ({}x{}@{} · {})",
        profile.name, profile.width, profile.height, profile.fps_num, mtu_note
    );
    poc_control::run_stream(rt.clone(), status_banner);
    rt.request_quit();
    network.join().map_err(|_| "sender thread panicked")?;
    capture.join().map_err(|_| "capture thread panicked")?;
    report.join().map_err(|_| "reporter panicked")?;
    println!("{}", rt.snapshot());
    Ok(())
}
