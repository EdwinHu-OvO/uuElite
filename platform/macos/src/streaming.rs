use crate::codec::{LiveMetalEncoder, MetalEncodeSlot, PendingMetalEncode};
use crate::display_stream::{self, Rect, SurfaceLease};
use apple_cf::cv::{CVPixelBuffer, CVPixelBufferLockFlags};
use poc_session::{Frame, PacketSlice, Runtime, StreamProfile, VideoTransport, MAX_TX_BATCH};
use socket2::{Domain, Protocol, Socket, Type};
use std::os::fd::AsRawFd;
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    ptr,
    sync::{
        atomic::Ordering,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use stream_protocol::CodecMode;

/// Darwin `struct msghdr_x` ABI for `sendmsg_x` batched UDP transmission (`SYS_sendmsg_x`).
#[repr(C)]
#[derive(Clone, Copy)]
struct MsghdrX {
    msg_name: *mut libc::c_void,
    msg_namelen: libc::socklen_t,
    msg_iov: *mut libc::iovec,
    msg_iovlen: libc::c_int,
    msg_control: *mut libc::c_void,
    msg_controllen: libc::socklen_t,
    msg_flags: libc::c_int,
    msg_datalen: usize,
}

impl MsghdrX {
    const fn zeroed() -> Self {
        Self {
            msg_name: ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: ptr::null_mut(),
            msg_iovlen: 0,
            msg_control: ptr::null_mut(),
            msg_controllen: 0,
            msg_flags: 0,
            msg_datalen: 0,
        }
    }
}

extern "C" {
    fn sendmsg_x(
        s: libc::c_int,
        msgp: *const MsghdrX,
        cnt: libc::c_uint,
        flags: libc::c_int,
    ) -> libc::ssize_t;
}

/// Zero-copy macOS scatter-gather batched UDP video transport via Darwin `sendmsg_x`.
/// Eliminates both per-packet user->kernel transitions and intermediate 12.44 MB copies.
struct SendmsgXVideoTransport {
    socket: UdpSocket,
    iovs: [[libc::iovec; 2]; MAX_TX_BATCH],
    msgs: [MsghdrX; MAX_TX_BATCH],
}

// Raw pointers inside `iovs`/`msgs` are overwritten before every `sendmsg_x` call and never
// outlive `send_batch`.
unsafe impl Send for SendmsgXVideoTransport {}

impl SendmsgXVideoTransport {
    fn new(socket: UdpSocket) -> Self {
        Self {
            socket,
            iovs: [[libc::iovec {
                iov_base: ptr::null_mut(),
                iov_len: 0,
            }; 2]; MAX_TX_BATCH],
            msgs: [MsghdrX::zeroed(); MAX_TX_BATCH],
        }
    }
}

impl VideoTransport for SendmsgXVideoTransport {
    fn send_batch(&mut self, packets: &[PacketSlice<'_>]) -> io::Result<usize> {
        debug_assert!(packets.len() <= MAX_TX_BATCH);
        let total = packets.len().min(MAX_TX_BATCH);
        if total == 0 {
            return Ok(0);
        }
        for (i, pkt) in packets[..total].iter().enumerate() {
            self.iovs[i][0] = libc::iovec {
                iov_base: pkt.header.as_ptr() as *mut libc::c_void,
                iov_len: pkt.header.len(),
            };
            self.iovs[i][1] = libc::iovec {
                iov_base: pkt.payload.as_ptr() as *mut libc::c_void,
                iov_len: pkt.payload.len(),
            };
            self.msgs[i] = MsghdrX {
                msg_name: ptr::null_mut(),
                msg_namelen: 0,
                msg_iov: self.iovs[i].as_mut_ptr(),
                msg_iovlen: 2,
                msg_control: ptr::null_mut(),
                msg_controllen: 0,
                msg_flags: 0,
                msg_datalen: 0,
            };
        }

        let fd = self.socket.as_raw_fd();
        let mut sent = 0usize;
        while sent < total {
            let rem = (total - sent) as libc::c_uint;
            // SAFETY: `msgs[sent..total]` and the `iovs` slices they reference stay valid and
            // pinned for the duration of this synchronous `sendmsg_x` syscall.
            let ret = unsafe { sendmsg_x(fd, self.msgs.as_ptr().add(sent), rem, 0) };
            if ret > 0 {
                sent += ret as usize;
                continue;
            }
            if ret == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => break,
                _ => return Err(err),
            }
        }
        Ok(sent)
    }
}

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
    surface: SurfaceLease,
    sid: u32,
    at: Instant,
    slice_mask: u32,
}

struct MetalSubmitState {
    encoder: LiveMetalEncoder,
    free_rx: Receiver<MetalEncodeSlot>,
    free_tx: SyncSender<MetalEncodeSlot>,
    pending_tx: SyncSender<PendingMetalJob>,
    force_full_env: bool,
    full_frame_hold: u8,
    rolling_slice: u8,
    last_sid: u32,
    sample_interval: Option<Duration>,
    next_sample: Option<Instant>,
}

/// Coalesce set bits in `slice_mask` into contiguous `(row_start, row_count, block_base)` runs.
fn coalesce_slice_runs(profile: &StreamProfile, slice_mask: u32) -> ([(u32, u32, u32); 32], usize) {
    let mut runs = [(0u32, 0u32, 0u32); 32];
    let mut count = 0usize;
    let mut cur: Option<(u32, u32, u32)> = None;
    for g in &profile.slice_geoms {
        if (slice_mask & (1u32 << g.slice_id)) != 0 {
            match cur {
                Some((rs, rc, bb)) if rs + rc == g.row_start => {
                    cur = Some((rs, rc + g.row_count, bb));
                }
                Some(prev) => {
                    runs[count] = prev;
                    count += 1;
                    cur = Some((g.row_start, g.row_count, g.block_offset as u32));
                }
                None => {
                    cur = Some((g.row_start, g.row_count, g.block_offset as u32));
                }
            }
        } else if let Some(prev) = cur.take() {
            runs[count] = prev;
            count += 1;
        }
    }
    if let Some(prev) = cur {
        runs[count] = prev;
        count += 1;
    }
    (runs, count)
}

/// CGDisplayStream dirty rectangles are borrowed for this callback only.
fn dirty_rects_to_slice_mask(profile: &StreamProfile, rects: &[Rect]) -> Option<u32> {
    let full_mask = profile.full_slice_mask();
    if rects.is_empty() {
        return None;
    }
    let h_limit = f64::from(profile.height);
    let mut mask = 0u32;
    for r in rects {
        if !r.x.is_finite()
            || !r.y.is_finite()
            || !r.width.is_finite()
            || !r.height.is_finite()
            || r.width <= 0.0
            || r.height <= 0.0
        {
            return None;
        }
        let y0 = (r.y - 2.0).max(0.0).floor() as u32;
        let y1 = (r.y + r.height + 2.0).min(h_limit).ceil() as u32;
        if y1 <= y0 {
            continue;
        }
        for g in &profile.slice_geoms {
            let s0 = g.row_start;
            let s1 = g.row_start + g.row_count;
            if y0 < s1 && y1 > s0 {
                mask |= 1u32 << g.slice_id;
            }
        }
    }
    (mask != 0).then_some(mask & full_mask)
}

struct Capture {
    rt: Arc<Runtime>,
    profile: StreamProfile,
    metal: Option<Mutex<MetalSubmitState>>,
}

impl Capture {
    fn process(&self, sid: u32, pixel: CVPixelBuffer, surface: SurfaceLease, dirty: &[Rect]) {
        if self.rt.active_session() != Some(sid) {
            return;
        }
        let at = Instant::now();
        let width = usize::from(self.profile.width);
        let height = usize::from(self.profile.height);

        if let Some(ref metal_mutex) = self.metal {
            if pixel.width() != width
                || pixel.height() != height
                || pixel.pixel_format() != u32::from_be_bytes(*b"l10r")
            {
                self.rt
                    .fail("unexpected l10r capture dimensions/format for Block12bppV1");
                return;
            }
            let Ok(mut st) = metal_mutex.lock() else {
                return;
            };
            // The full-frame NCM benchmark can receive display updates faster
            // than the wire target. Sample before Metal, never fabricate frames.
            if let Some(period) = st.sample_interval {
                let due = st.next_sample.filter(|_| st.last_sid == sid).unwrap_or(at);
                if at < due {
                    return;
                }
                st.next_sample = Some(if at >= due + period {
                    at + period
                } else {
                    due + period
                });
            }
            let full_mask = self.profile.full_slice_mask();
            let pending = self.rt.take_pending_dirty_mask() & full_mask;
            let initial_sync = st.last_sid != sid || pending == full_mask;
            let raw_mask = if st.force_full_env || initial_sync {
                full_mask
            } else {
                dirty_rects_to_slice_mask(&self.profile, dirty).unwrap_or(full_mask) | pending
            };
            st.last_sid = sid;
            if raw_mask == 0 {
                return;
            }
            let (mut runs, mut run_count) = coalesce_slice_runs(&self.profile, raw_mask);
            let slice_mask = if st.force_full_env || initial_sync {
                runs[0] = (0, u32::from(self.profile.height), 0);
                run_count = 1;
                full_mask
            } else if raw_mask.count_ones() >= 22 || run_count > 4 {
                // Smooth hysteresis: hold full-frame for ~20 frames (~140 ms) to avoid
                // partial <-> full ping-pong stutter during scrolling/video.
                st.full_frame_hold = 20;
                runs[0] = (0, u32::from(self.profile.height), 0);
                run_count = 1;
                full_mask
            } else if st.full_frame_hold > 0 {
                st.full_frame_hold -= 1;
                runs[0] = (0, u32::from(self.profile.height), 0);
                run_count = 1;
                full_mask
            } else {
                // Rolling 1-slice refresh guarantees zero permanent ghosting even if an
                // overlay/cursor ever escaped dirtyRects (~3% overhead).
                let with_roll = raw_mask | (1u32 << st.rolling_slice);
                st.rolling_slice = (st.rolling_slice + 1) % self.profile.slices;
                let (r2, c2) = coalesce_slice_runs(&self.profile, with_roll);
                runs = r2;
                run_count = c2;
                with_roll
            };

            let slot = match st.free_rx.try_recv() {
                Ok(slot) => slot,
                Err(TryRecvError::Empty) => {
                    // All 7 Metal encode slots are in flight; accumulate dirty slices and skip.
                    self.rt.accumulate_dirty_mask(slice_mask);
                    self.rt.replaced.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Err(TryRecvError::Disconnected) => return,
            };
            match st
                .encoder
                .submit_l10r_runs(&pixel, slot, &runs[..run_count])
            {
                Ok(encode) => {
                    let job = PendingMetalJob {
                        encode,
                        surface,
                        sid,
                        at,
                        slice_mask,
                    };
                    if let Err(err) = st.pending_tx.try_send(job) {
                        let dropped = match err {
                            mpsc::TrySendError::Full(j) | mpsc::TrySendError::Disconnected(j) => j,
                        };
                        self.rt.accumulate_dirty_mask(dropped.slice_mask);
                        self.rt.replaced.fetch_add(1, Ordering::Relaxed);
                        let _ = st.free_tx.send(dropped.encode.into_slot());
                    }
                }
                Err((err, slot)) => {
                    self.rt.accumulate_dirty_mask(slice_mask);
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
            slice_mask: self.profile.full_slice_mask(),
        });
    }
}

fn capture_loop(
    rt: Arc<Runtime>,
    profile: StreamProfile,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut retire_thread = None;
    let metal = if profile.codec == CodecMode::Block12bppV1 {
        // 7 bounded shared Metal slots: up to 3 in-flight encode/mailbox + 1 actively
        // transmitting + 3 retained in ZeroCopyRing for NACK retransmit. Eliminates all
        // 12.44 MB/frame CPU memmove copies and heap StoredFrame allocations.
        let slot_count = 7usize;
        let (encoder, slots) = LiveMetalEncoder::new(
            u32::from(profile.width),
            u32::from(profile.height),
            profile.frame_bytes,
            slot_count,
        )?;
        println!(
            "metal_live_encoder_ready device={} profile={} frame_bytes={} slots={slot_count} zero_copy=1",
            encoder.device_name(),
            profile.name,
            profile.frame_bytes
        );
        let (free_tx, free_rx) = mpsc::sync_channel::<MetalEncodeSlot>(slot_count);
        for slot in slots {
            let _ = free_tx.send(slot);
        }
        // Every pending job owns one of the slots. Even under load the callback
        // can hand off a committed command without waiting for GPU completion.
        let (pending_tx, pending_rx) = mpsc::sync_channel::<PendingMetalJob>(slot_count);
        let retire_rt = rt.clone();
        let retire_profile = profile.clone();
        let retire_free_tx = free_tx.clone();
        retire_thread = Some(
            std::thread::Builder::new()
                .name("metal-retire".into())
                .spawn(move || {
                    while let Ok(job) = pending_rx.recv() {
                        if retire_rt.active_session() != Some(job.sid) {
                            let _ = retire_free_tx.send(job.encode.into_slot());
                            continue;
                        }
                        let (shared_slot, gpu_ms) =
                            job.encode.wait_completed_zero_copy(retire_free_tx.clone());
                        drop(job.surface);
                        if retire_rt.active_session() != Some(job.sid) {
                            continue;
                        }
                        retire_rt.record_gpu_encode_ms(gpu_ms);
                        if let Err(err) = retire_rt.publish_zero_copy_frame(
                            &retire_profile,
                            job.sid,
                            job.at,
                            Arc::new(shared_slot),
                            job.slice_mask,
                        ) {
                            retire_rt.fail(err);
                        } else {
                            retire_rt.captured.fetch_add(1, Ordering::Relaxed);
                            retire_rt.record_capture(job.at);
                        }
                    }
                })?,
        );
        let force_full_env = std::env::var("UUELITE_FULL_FRAME").is_ok_and(|v| v == "1");
        Some(Mutex::new(MetalSubmitState {
            encoder,
            free_rx,
            free_tx,
            pending_tx,
            force_full_env,
            full_frame_hold: 0,
            rolling_slice: 0,
            last_sid: 0,
            sample_interval: (force_full_env && rt.is_usb()).then(|| {
                Duration::from_secs_f64(f64::from(profile.fps_den) / f64::from(profile.fps_num))
            }),
            next_sample: None,
        }))
    } else {
        None
    };

    let capture = Arc::new(Capture {
        rt: rt.clone(),
        profile,
        metal,
    });
    while !rt.quit.load(Ordering::Acquire) && rt.enabled.load(Ordering::Acquire) {
        let Some(sid) = rt.active_session() else {
            rt.wait_wakeup(Duration::from_millis(100));
            continue;
        };
        if rt.active_profile() != capture.profile {
            // Finish old GPU jobs before constructing a new encoder and slot pool.
            break;
        }
        let owner = Arc::downgrade(&capture);
        rt.accumulate_dirty_mask(capture.profile.full_slice_mask());
        if let Err(e) =
            display_stream::run(&rt, &capture.profile, sid, move |pixel, lease, dirty| {
                if let Some(capture) = owner.upgrade() {
                    capture.process(sid, pixel, lease, dirty);
                }
            })
        {
            rt.fail(e);
            rt.set_enabled(false);
        }
    }
    drop(capture);
    if let Some(handle) = retire_thread {
        let _ = handle.join();
    }
    Ok(())
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let ncm = std::env::var("UUELITE_NCM").ok();
    let main_display = super::capture::main_display();
    let display = display_stream::display_info(main_display);
    let preset = std::env::var("UUELITE_PROFILE")
        .ok()
        .and_then(|s| StreamProfile::from_name(&s));
    let profile = preset
        .clone()
        .or_else(|| display.and_then(StreamProfile::default_for_display))
        .unwrap_or_else(StreamProfile::p4_4k144_12bpp);
    let peer = std::env::var("UUELITE_PEER").unwrap_or("169.254.40.73".into());
    let bind = std::env::var("UUELITE_BIND").unwrap_or("169.254.161.184".into());
    let rt = Runtime::new_with_profile(false, profile);
    if let Some(info) = display {
        rt.set_local_display(info);
    }
    if ncm.is_some() {
        rt.select_transport(poc_session::Transport::UsbNcm);
        if let Some(profile) = preset {
            rt.set_active_profile(profile);
        }
    }
    rt.set_enabled(std::env::var_os("UUELITE_AUTOSTART").is_some());
    let input_bind = bind.parse()?;
    let input_peer = peer.parse()?;
    let make_sockets = move || -> io::Result<(UdpSocket, SendmsgXVideoTransport)> {
        let video = socket(
            format!("{bind}:47000").parse().map_err(io::Error::other)?,
            format!("{peer}:47000").parse().map_err(io::Error::other)?,
        )?;
        let control = socket(
            format!("{bind}:47001").parse().map_err(io::Error::other)?,
            format!("{peer}:47001").parse().map_err(io::Error::other)?,
        )?;
        Ok((control, SendmsgXVideoTransport::new(video)))
    };
    let input_rt = rt.clone();
    let input_thread = std::thread::spawn(move || {
        while !input_rt.quit.load(Ordering::Acquire) {
            if input_rt.is_usb() || !input_rt.enabled.load(Ordering::Acquire) {
                input_rt.wait_wakeup(Duration::from_millis(200));
                continue;
            }
            match super::input::spawn_input_receiver(
                input_rt.clone(),
                input_bind,
                input_peer,
                main_display,
            ) {
                Ok(h) => {
                    let _ = h.join();
                    continue;
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    });
    let audio_rt = rt.clone();
    let audio = std::thread::Builder::new()
        .name("coreaudio-tx".into())
        .spawn(move || super::audio::run(audio_rt, input_bind, input_peer));
    if let Err(e) = &audio {
        rt.audio.status(0, 0, &e.to_string());
    }
    let net_rt = rt.clone();
    let network = std::thread::spawn(move || {
        while !net_rt.quit.load(Ordering::Relaxed) {
            let Some(_link) = net_rt.begin_transport() else {
                net_rt.wait_wakeup(Duration::from_millis(200));
                continue;
            };
            let usb = net_rt.is_usb();
            if !super::capture::screen_access() {
                net_rt.fail("请在系统设置中允许 uuElite 录制屏幕，再重新启动应用");
                net_rt.set_enabled(false);
                continue;
            }
            let result = if usb {
                super::ncm::run(net_rt.clone(), ncm.as_deref())
            } else {
                net_rt.set_link_detail(check_and_warn_mtu(&net_rt));
                let (control, video) = match make_sockets() {
                    Ok(s) => s,
                    Err(e) => {
                        net_rt.fail(format!("无法打开网桥，请检查本机地址和端口 · {e}"));
                        net_rt.set_enabled(false);
                        continue;
                    }
                };
                poc_session::sender_with_transport(net_rt.clone(), control, video)
            };
            match result {
                Ok(()) => continue,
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
                    net_rt.set_enabled(false);
                }
            }
        }
        net_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let cap_rt = rt.clone();
    let capture = std::thread::spawn(move || {
        while !cap_rt.quit.load(Ordering::Acquire) {
            if cap_rt.active_session().is_none() {
                cap_rt.wait_wakeup(Duration::from_millis(200));
                continue;
            }
            if let Err(e) = capture_loop(cap_rt.clone(), cap_rt.active_profile()) {
                cap_rt.fail(e);
                cap_rt.set_enabled(false);
            }
        }
        cap_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let seconds = std::env::var("UUELITE_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let report = poc_session::reporter(rt.clone(), seconds);
    let status_banner = "macOS · CGDisplayStream / Metal".to_string();
    poc_control::run_stream(rt.clone(), status_banner);
    rt.request_quit();
    network.join().map_err(|_| "sender thread panicked")?;
    capture.join().map_err(|_| "capture thread panicked")?;
    let _ = input_thread.join();
    if let Ok(h) = audio {
        let _ = h.join();
    }
    report.join().map_err(|_| "reporter panicked")?;
    println!("{}", rt.snapshot());
    Ok(())
}
