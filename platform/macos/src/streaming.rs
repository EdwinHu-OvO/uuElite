use poc_session::{Frame, Runtime, Sockets, FRAME_BYTES, HEIGHT, WIDTH};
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
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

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
struct Capture {
    rt: Arc<Runtime>,
}
impl SCStreamOutputTrait for Capture {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.copy(sample, kind)));
        if result.is_err() {
            self.rt.fail("capture callback panic");
            self.rt.request_quit();
        }
    }
}
impl Capture {
    fn copy(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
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
        if pixel.width() != WIDTH
            || pixel.height() != HEIGHT
            || pixel.pixel_format() != u32::from_be_bytes(*b"BGRA")
        {
            self.rt.fail("unexpected capture dimensions/format");
            return;
        }
        let Ok(guard) = pixel.lock(CVPixelBufferLockFlags::READ_ONLY) else {
            self.rt.fail("pixel lock failed");
            return;
        };
        // Read-only retained sample, exclusive callback processing; lock lives through copy.
        let Some(data) = (unsafe { guard.as_slice() }) else {
            self.rt.fail("pixel mapping missing");
            return;
        };
        let stride = pixel.bytes_per_row();
        if stride < WIDTH * 4 || data.len() < stride * HEIGHT {
            self.rt.fail("invalid pixel stride");
            return;
        }
        let mut bytes = self.rt.buffer();
        if bytes.len() != FRAME_BYTES {
            bytes.resize(FRAME_BYTES, 0);
        }
        let row_bytes = WIDTH * 4;
        if stride == row_bytes {
            bytes[..FRAME_BYTES].copy_from_slice(&data[..FRAME_BYTES]);
        } else {
            for y in 0..HEIGHT {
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
            session: self.rt.session.load(Ordering::Acquire),
        });
    }
}
fn capture_loop(rt: Arc<Runtime>) -> Result<(), Box<dyn std::error::Error>> {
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
    let config = SCStreamConfiguration::new()
        .with_width(WIDTH as u32)
        .with_height(HEIGHT as u32)
        .with_pixel_format(PixelFormat::BGRA)
        .with_queue_depth(3)
        .with_shows_cursor(true)
        .with_minimum_frame_interval(&CMTime::new(1, 60));
    let mut stream = SCStream::new(&filter, &config)?;
    stream.add_output_handler(Capture { rt: rt.clone() }, SCStreamOutputType::Screen)?;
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
    Ok(())
}
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    if !super::capture::screen_access() {
        return Err("Screen recording permission required for this app".into());
    }
    let peer = std::env::var("UUELITE_PEER").unwrap_or("169.254.40.73".into());
    let bind = std::env::var("UUELITE_BIND").unwrap_or("169.254.161.184".into());
    let rt = Runtime::new(std::env::var_os("UUELITE_AUTOSTART").is_some());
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
    let capture = std::thread::spawn(move || {
        if let Err(e) = capture_loop(cap_rt.clone()) {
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
    poc_control::run_stream(
        rt.clone(),
        "macOS sender · ScreenCaptureKit BGRA 1080p60".into(),
    );
    rt.request_quit();
    network.join().map_err(|_| "sender thread panicked")?;
    capture.join().map_err(|_| "capture thread panicked")?;
    report.join().map_err(|_| "reporter panicked")?;
    println!("{}", rt.snapshot());
    Ok(())
}
