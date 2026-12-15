//! P2 fixed-profile session coordination. OS socket tuning stays in platform crates.
use std::{
    collections::VecDeque,
    io,
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};
use stream_core::{
    packetize_slice_into, Pacer, PackedFrameBuffer, PacketizerConfig, ReceiveEvent, Receiver,
    ReceiverConfig, SendRing, SliceMetadata, StoredFrame,
};
use stream_protocol::{
    CodecMode, HelloPayload, MessageType, NackPayload, PacketHeader, PacketRef, PixelFormat,
    HEADER_LEN, HELLO_LEN, NACK_LEN,
};

pub const WIDTH: usize = 1920;
pub const HEIGHT: usize = 1080;
pub const FRAME_BYTES: usize = WIDTH * HEIGHT * 4;
pub const SLICE_BYTES: usize = WIDTH * 36 * 4;
pub const SLICES: u8 = 30;
pub const PACKETS: u8 = 18;
pub const MAX_UDP: usize = 15972;
pub const DEFAULT_PACING_MBPS: u64 = 1400;
const TIMEOUT: Duration = Duration::from_secs(1);

pub fn profile() -> HelloPayload {
    HelloPayload {
        protocol_version: 1,
        codec: CodecMode::RawPassthrough,
        pixel_format: PixelFormat::Bgra8,
        flags: 1,
        width: WIDTH as u16,
        height: HEIGHT as u16,
        fps_num: 60,
        fps_den: 1,
        slice_width: WIDTH as u16,
        slice_height: 36,
        max_udp_payload: MAX_UDP as u16,
        max_catchup_us: 20,
    }
}

pub struct Frame {
    pub bytes: Vec<u8>,
    pub at: Instant,
    pub id: u32,
    pub session: u32,
}

#[derive(Default)]
struct Status {
    state: String,
    last_error: String,
}

#[derive(Default)]
struct Latencies {
    capture_copy: VecDeque<f64>,
    capture_send: VecDeque<f64>,
    receive_upload: VecDeque<f64>,
    present_call: VecDeque<f64>,
}

fn sample(samples: &mut VecDeque<f64>, value: f64) {
    if samples.len() == 4096 {
        samples.pop_front();
    }
    samples.push_back(value);
}

fn copy_deque(samples: &VecDeque<f64>) -> Vec<f64> {
    let mut v = Vec::with_capacity(samples.len());
    let (a, b) = samples.as_slices();
    v.extend_from_slice(a);
    v.extend_from_slice(b);
    v
}

fn distribution(mut v: Vec<f64>) -> serde_json::Value {
    if v.is_empty() {
        return serde_json::Value::Null;
    }
    v.sort_by(f64::total_cmp);
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({"n":v.len(),"p50":p(0.5),"p95":p(0.95),"p99":p(0.99),"max":p(1.0)})
}

pub struct Runtime {
    pub enabled: AtomicBool,
    pub quit: AtomicBool,
    pub reconnect: AtomicU64,
    pub connected: AtomicBool,
    pub session: AtomicU32,
    pub captured: AtomicU64,
    pub presented: AtomicU64,
    pub replaced: AtomicU64,
    pub cleared: AtomicU64,
    pub workers: AtomicU64,
    pub blackout: AtomicBool,
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    pub packets: AtomicU64,
    pub nacks: AtomicU64,
    pub requested: AtomicU64,
    pub recovered: AtomicU64,
    pub retransmitted: AtomicU64,
    pub expired: AtomicU64,
    pub injected: AtomicU64,
    pub sessions: AtomicU64,
    pub errors: AtomicU64,
    status: Mutex<Status>,
    latencies: Mutex<Latencies>,
    latest: Mutex<Option<Frame>>,
    latest_ready: Condvar,
    pool: Mutex<Vec<Vec<u8>>>,
    start: Instant,
}

impl Runtime {
    pub fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            quit: AtomicBool::new(false),
            reconnect: AtomicU64::new(0),
            connected: AtomicBool::new(false),
            session: AtomicU32::new(0),
            captured: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            replaced: AtomicU64::new(0),
            cleared: AtomicU64::new(0),
            workers: AtomicU64::new(3),
            blackout: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            packets: AtomicU64::new(0),
            nacks: AtomicU64::new(0),
            requested: AtomicU64::new(0),
            recovered: AtomicU64::new(0),
            retransmitted: AtomicU64::new(0),
            expired: AtomicU64::new(0),
            injected: AtomicU64::new(0),
            sessions: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            status: Mutex::new(Status::default()),
            latencies: Mutex::new(Latencies::default()),
            latest: Mutex::new(None),
            latest_ready: Condvar::new(),
            pool: Mutex::new(Vec::with_capacity(3)),
            start: Instant::now(),
        })
    }
    pub fn request_quit(&self) {
        self.quit.store(true, Ordering::Release);
        self.notify_waiters();
    }
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        self.notify_waiters();
    }
    pub fn notify_waiters(&self) {
        let _guard = self.latest.lock().unwrap();
        self.latest_ready.notify_all();
    }
    pub fn buffer(&self) -> Vec<u8> {
        self.pool
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| vec![0; FRAME_BYTES])
    }
    pub fn recycled(&self) -> Option<Vec<u8>> {
        self.pool.lock().unwrap().pop()
    }
    pub fn record_capture(&self, at: Instant) {
        sample(
            &mut self.latencies.lock().unwrap().capture_copy,
            at.elapsed().as_secs_f64() * 1000.0,
        );
    }
    pub fn recycle(&self, bytes: Vec<u8>) {
        let mut p = self.pool.lock().unwrap();
        if p.len() < 3 && bytes.len() == FRAME_BYTES {
            p.push(bytes);
        }
    }
    pub fn publish(&self, frame: Frame) {
        let old = {
            let mut slot = self.latest.lock().unwrap();
            let old = slot.replace(frame);
            self.latest_ready.notify_one();
            old
        };
        if let Some(old) = old {
            self.replaced.fetch_add(1, Ordering::Relaxed);
            self.recycle(old.bytes);
        }
    }
    pub fn take(&self) -> Option<Frame> {
        self.latest.lock().unwrap().take()
    }
    /// Pop the latest frame immediately, or block on the mailbox condvar until a frame
    /// arrives, a state change wakes waiters, or `timeout` elapses.
    pub fn take_wait(&self, timeout: Duration) -> Option<Frame> {
        let mut slot = self.latest.lock().unwrap();
        if let Some(frame) = slot.take() {
            return Some(frame);
        }
        if self.quit.load(Ordering::Acquire) {
            return None;
        }
        let (mut slot, _) = self.latest_ready.wait_timeout(slot, timeout).unwrap();
        slot.take()
    }
    /// Wait for a mailbox or state-change notification without consuming a queued frame.
    pub fn wait_wakeup(&self, timeout: Duration) {
        let slot = self.latest.lock().unwrap();
        if self.quit.load(Ordering::Acquire) {
            return;
        }
        let _ = self.latest_ready.wait_timeout(slot, timeout).unwrap();
    }
    pub fn clear(&self) {
        let old = {
            let mut slot = self.latest.lock().unwrap();
            let old = slot.take();
            self.connected.store(false, Ordering::Release);
            self.session.store(0, Ordering::Release);
            self.latest_ready.notify_all();
            old
        };
        if let Some(f) = old {
            self.recycle(f.bytes);
        }
    }
    pub fn fail(&self, error: impl ToString) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        let mut s = self.status.lock().unwrap();
        s.last_error = error.to_string();
        s.state = "Error".into();
    }
    pub fn state(&self, value: &str) {
        self.status.lock().unwrap().state = value.into();
    }
    pub fn record_present(&self, received: Instant, uploaded: Instant, presented: Instant) {
        self.presented.fetch_add(1, Ordering::Relaxed);
        let mut l = self.latencies.lock().unwrap();
        sample(
            &mut l.receive_upload,
            uploaded.saturating_duration_since(received).as_secs_f64() * 1000.0,
        );
        sample(
            &mut l.present_call,
            presented.duration_since(uploaded).as_secs_f64() * 1000.0,
        );
    }
    pub fn snapshot(&self) -> serde_json::Value {
        // Hold each mutex only long enough to copy slices/strings; sort and format lock-free.
        let (capture_copy, capture_send, receive_upload, present_call) = {
            let l = self.latencies.lock().unwrap();
            (
                copy_deque(&l.capture_copy),
                copy_deque(&l.capture_send),
                copy_deque(&l.receive_upload),
                copy_deque(&l.present_call),
            )
        };
        let (state, last_error) = {
            let s = self.status.lock().unwrap();
            (s.state.clone(), s.last_error.clone())
        };
        serde_json::json!({
            "schema": 1,
            "elapsed_s": self.start.elapsed().as_secs_f64(),
            "state": state,
            "enabled": self.enabled.load(Ordering::Relaxed),
            "connected": self.connected.load(Ordering::Relaxed),
            "session": self.session.load(Ordering::Relaxed),
            "captured": self.captured.load(Ordering::Relaxed),
            "frames": self.frames.load(Ordering::Relaxed),
            "presented": self.presented.load(Ordering::Relaxed),
            "bytes": self.bytes.load(Ordering::Relaxed),
            "packets": self.packets.load(Ordering::Relaxed),
            "nacks": self.nacks.load(Ordering::Relaxed),
            "requested": self.requested.load(Ordering::Relaxed),
            "recovered": self.recovered.load(Ordering::Relaxed),
            "retransmitted": self.retransmitted.load(Ordering::Relaxed),
            "expired": self.expired.load(Ordering::Relaxed),
            "injected": self.injected.load(Ordering::Relaxed),
            "sessions": self.sessions.load(Ordering::Relaxed),
            "replaced": self.replaced.load(Ordering::Relaxed),
            "cleared": self.cleared.load(Ordering::Relaxed),
            "errors": self.errors.load(Ordering::Relaxed),
            "last_error": last_error,
            "latency_window": "last 4096 frames",
            "capture_copy_ms": distribution(capture_copy),
            "callback_to_send_ms": distribution(capture_send),
            "receive_to_upload_ms": distribution(receive_upload),
            "present_call_ms": distribution(present_call),
        })
    }
}

pub struct Sockets {
    pub video: UdpSocket,
    pub control: UdpSocket,
}

fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    )
}

fn send(socket: &UdpSocket, bytes: &[u8]) -> io::Result<usize> {
    match socket.send(bytes) {
        Err(e) if transient(&e) => Ok(0),
        result => result,
    }
}

fn encode_empty(kind: MessageType, session: u32) -> [u8; HEADER_LEN] {
    let mut b = [0u8; HEADER_LEN];
    let mut h = PacketHeader::new(kind, 0).unwrap();
    h.session_id = session;
    h.config_epoch = 1;
    h.encode(&mut b).unwrap();
    b
}

fn encode_hello(kind: MessageType, session: u32) -> [u8; HEADER_LEN + HELLO_LEN] {
    let mut b = [0u8; HEADER_LEN + HELLO_LEN];
    let mut h = PacketHeader::new(kind, HELLO_LEN).unwrap();
    h.session_id = session;
    h.config_epoch = 1;
    h.encode(&mut b).unwrap();
    profile().encode(&mut b[HEADER_LEN..]).unwrap();
    b
}

fn encode_nack(session: u32, nack: NackPayload) -> [u8; HEADER_LEN + NACK_LEN] {
    let mut b = [0u8; HEADER_LEN + NACK_LEN];
    let mut h = PacketHeader::new(MessageType::Nack, NACK_LEN).unwrap();
    h.session_id = session;
    h.config_epoch = 1;
    h.encode(&mut b).unwrap();
    nack.encode(&mut b[HEADER_LEN..]).unwrap();
    b
}

fn valid_hello(p: PacketRef<'_>) -> bool {
    p.header.session_id != 0
        && p.header.config_epoch == 1
        && HelloPayload::decode(p.payload).is_ok_and(|v| v == profile())
}

fn valid_video_packet(p: PacketRef<'_>, session: u32) -> bool {
    let h = p.header;
    h.msg_type == MessageType::VideoData
        && h.session_id == session
        && h.config_epoch == 1
        && h.slice_id < SLICES
        && h.slice_pkt_count == PACKETS
        && h.pkt_idx < PACKETS
        && p.payload.len()
            == (SLICE_BYTES - usize::from(h.pkt_idx) * (MAX_UDP - HEADER_LEN))
                .min(MAX_UDP - HEADER_LEN)
}

fn new_session() -> io::Result<u32> {
    let mut b = [0; 4];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(u32::from_ne_bytes(b).max(1))
}

pub fn sender(runtime: Arc<Runtime>, sockets: Sockets) -> io::Result<()> {
    sockets.control.set_nonblocking(true)?;
    let start = Instant::now();
    let mut sid = 0;
    let mut ring = SendRing::new();
    let mut sent_masks = VecDeque::<(u32, [u64; 30], Instant)>::new();
    let mut last_peer = Instant::now();
    let mut last_hello = start - TIMEOUT;
    let mut last_beat = last_hello;
    let mut generation = runtime.reconnect.load(Ordering::Relaxed);
    let mut buffer = [0; MAX_UDP];
    let mut fid = 0u32;
    let mut pacer = Pacer::new(
        std::env::var("UUELITE_PACING_MBPS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_PACING_MBPS)
            .clamp(500, 1800)
            * 1_000_000,
        20,
    );
    let mut packed_pool = Vec::<Vec<u8>>::with_capacity(4);
    let mut ranges = Vec::with_capacity(usize::from(SLICES) * usize::from(PACKETS));
    while !runtime.quit.load(Ordering::Acquire) {
        let now = Instant::now();
        let enabled = runtime.enabled.load(Ordering::Acquire);
        let next_generation = runtime.reconnect.load(Ordering::Relaxed);
        if sid != 0
            && (!enabled
                || generation != next_generation
                || now.duration_since(last_peer) > TIMEOUT)
        {
            let _ = sockets
                .control
                .send(&encode_empty(MessageType::Goodbye, sid));
            sid = 0;
            runtime.clear();
            ring = SendRing::new();
            sent_masks.clear();
            runtime.state(if enabled { "Reconnecting" } else { "Stopped" });
        }
        generation = next_generation;
        if !enabled {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if sid == 0 {
            sid = new_session()?;
            last_peer = now;
            last_hello = now - TIMEOUT;
            runtime.state("Connecting");
        }
        if !runtime.connected.load(Ordering::Acquire)
            && now.duration_since(last_hello) > Duration::from_millis(200)
        {
            send(&sockets.control, &encode_hello(MessageType::Hello, sid))?;
            last_hello = now;
        }
        if now.duration_since(last_beat) > Duration::from_millis(250) {
            let _ = sockets
                .control
                .send(&encode_empty(MessageType::Heartbeat, sid));
            last_beat = now;
        }
        sender_control(
            &runtime,
            &sockets,
            &mut buffer,
            sid,
            &ring,
            &mut sent_masks,
            &mut last_peer,
            &mut pacer,
        )?;
        if !runtime.connected.load(Ordering::Acquire) {
            if let Some(f) = runtime.take() {
                runtime.recycle(f.bytes);
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let Some(frame) = runtime.take_wait(Duration::from_millis(1)) else {
            continue;
        };
        if frame.session != sid
            || frame.bytes.len() != FRAME_BYTES
            || frame.at.elapsed() > Duration::from_millis(40)
        {
            runtime.recycle(frame.bytes);
            continue;
        }
        let frame_at = frame.at;
        fid = fid.wrapping_add(1);
        let mut packed = PackedFrameBuffer {
            datagrams: packed_pool
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(FRAME_BYTES + 30 * 18 * HEADER_LEN)),
            ranges,
        };
        packed.clear();
        let now_us = start.elapsed().as_micros() as u64;
        for (i, slice) in frame.bytes.chunks(SLICE_BYTES).enumerate() {
            packetize_slice_into(
                SliceMetadata {
                    frame_id: fid,
                    session_id: sid,
                    config_epoch: 1,
                    slice_id: i as u8,
                    now_us,
                },
                slice,
                PacketizerConfig::default(),
                &mut packed,
            )
            .map_err(|e| io::Error::other(format!("packetize: {e:?}")))?;
        }
        // Return the raw BGRA buffer to the capture pool immediately before paced transmission.
        runtime.recycle(frame.bytes);
        let stored = Arc::new(StoredFrame::from_packed_buffer(
            fid,
            packed.datagrams,
            &packed.ranges,
        ));
        ranges = packed.ranges;
        if let Some(evicted) = ring.insert_arc(stored.clone()) {
            if let Ok(frame) = Arc::try_unwrap(evicted) {
                if let Some(bytes) = frame.into_shared_storage() {
                    packed_pool.push(bytes);
                }
            }
        }
        if sent_masks.len() == 3 {
            sent_masks.pop_front();
        }
        sent_masks.push_back((fid, [0; 30], Instant::now()));
        let mut bytes = 0u64;
        let mut packets = 0u64;
        for (i, packet) in stored.packets.iter().enumerate() {
            if runtime.quit.load(Ordering::Relaxed) || !runtime.enabled.load(Ordering::Relaxed) {
                break;
            }
            let decision = pacer.schedule(Instant::now(), packet.bytes.len());
            while Instant::now() < decision.send_at {
                std::hint::spin_loop();
            }
            if send(&sockets.video, packet.bytes.as_ref())? == 0 {
                last_peer = Instant::now() - TIMEOUT;
                break;
            }
            bytes += packet.bytes.len() as u64;
            packets += 1;
            if i % 16 == 0 {
                sender_control(
                    &runtime,
                    &sockets,
                    &mut buffer,
                    sid,
                    &ring,
                    &mut sent_masks,
                    &mut last_peer,
                    &mut pacer,
                )?;
            }
        }
        let full_frame = packets == u64::from(SLICES) * u64::from(PACKETS);
        if full_frame {
            runtime.frames.fetch_add(1, Ordering::Relaxed);
            sample(
                &mut runtime.latencies.lock().unwrap().capture_send,
                frame_at.elapsed().as_secs_f64() * 1000.0,
            );
        }
        runtime.bytes.fetch_add(bytes, Ordering::Relaxed);
        runtime.packets.fetch_add(packets, Ordering::Relaxed);
    }
    if sid != 0 {
        let _ = sockets
            .control
            .send(&encode_empty(MessageType::Goodbye, sid));
    }
    runtime.clear();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn sender_control(
    rt: &Runtime,
    s: &Sockets,
    b: &mut [u8],
    sid: u32,
    ring: &SendRing,
    masks: &mut VecDeque<(u32, [u64; 30], Instant)>,
    last: &mut Instant,
    pacer: &mut Pacer,
) -> io::Result<()> {
    for _ in 0..64 {
        let n = match s.control.recv(b) {
            Ok(n) => n,
            Err(e) if transient(&e) => break,
            Err(e) => return Err(e),
        };
        let Ok(p) = PacketRef::decode(&b[..n]) else {
            continue;
        };
        if p.header.session_id != sid || p.header.config_epoch != 1 {
            continue;
        }
        match p.header.msg_type {
            MessageType::HelloAck if valid_hello(p) => {
                *last = Instant::now();
                if !rt.connected.swap(true, Ordering::AcqRel) {
                    rt.session.store(sid, Ordering::Release);
                    rt.sessions.fetch_add(1, Ordering::Relaxed);
                    rt.state("Streaming");
                }
            }
            MessageType::Heartbeat if p.payload.is_empty() => {
                *last = Instant::now();
            }
            MessageType::Goodbye if p.payload.is_empty() => {
                *last = Instant::now() - TIMEOUT;
                rt.connected.store(false, Ordering::Release);
            }
            MessageType::Nack => {
                let Ok(mut nack) = NackPayload::decode(p.payload, PACKETS) else {
                    continue;
                };
                if nack.slice_id >= SLICES {
                    continue;
                }
                *last = Instant::now();
                let Some((_, mask, at)) = masks.iter_mut().find(|f| f.0 == nack.frame_id) else {
                    continue;
                };
                if at.elapsed() > Duration::from_millis(40) {
                    continue;
                }
                nack.missing_mask &= !mask[usize::from(nack.slice_id)];
                mask[usize::from(nack.slice_id)] |= nack.missing_mask;
                let packets = ring.retransmit(nack);
                let mut bytes = 0u64;
                for packet in &packets {
                    let decision = pacer.schedule(Instant::now(), packet.len());
                    while Instant::now() < decision.send_at {
                        std::hint::spin_loop();
                    }
                    bytes += send(&s.video, packet)? as u64;
                }
                rt.nacks.fetch_add(1, Ordering::Relaxed);
                rt.retransmitted
                    .fetch_add(packets.len() as u64, Ordering::Relaxed);
                rt.requested
                    .fetch_add(u64::from(nack.missing_mask.count_ones()), Ordering::Relaxed);
                rt.bytes.fetch_add(bytes, Ordering::Relaxed);
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn receiver(rt: Arc<Runtime>, s: Sockets, drop_permille: u64) -> io::Result<()> {
    s.control.set_nonblocking(true)?;
    s.video.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut sid = 0;
    let mut assembly: Option<Receiver> = None;
    let mut last = Instant::now();
    let mut beat = last - TIMEOUT;
    let mut now = last;
    let mut generation = rt.reconnect.load(Ordering::Relaxed);
    let mut buffer = vec![0; MAX_UDP + 1];
    let mut control = [0; MAX_UDP];
    let mut random = 0x9e3779b9u64;
    let mut count = 0u64;
    let mut last_complete = None;
    let mut previous_stats = stream_core::ReceiverStats::default();
    rt.state("Waiting for sender");
    while !rt.quit.load(Ordering::Acquire) {
        let enabled = rt.enabled.load(Ordering::Acquire);
        let next = rt.reconnect.load(Ordering::Relaxed);
        if sid != 0 && (!enabled || generation != next || now.duration_since(last) > TIMEOUT) {
            let _ = s.control.send(&encode_empty(MessageType::Goodbye, sid));
            sid = 0;
            assembly = None;
            last_complete = None;
            rt.clear();
            rt.state(if enabled { "Disconnected" } else { "Stopped" });
        }
        generation = next;
        if !enabled {
            // Drain while stopped: queued Hello/video packets must not resurrect
            // a previously stopped session on the next Start.
            let _ = s.video.recv(&mut buffer);
            for _ in 0..16 {
                if s.control.recv(&mut control).is_err() {
                    break;
                }
            }
            now = Instant::now();
            continue;
        }
        if rt.blackout.load(Ordering::Relaxed) {
            let _ = s.video.recv(&mut buffer);
            for _ in 0..16 {
                if s.control.recv(&mut control).is_err() {
                    break;
                }
            }
            now = Instant::now();
            continue;
        }
        if count.is_multiple_of(32) || sid == 0 {
            for _ in 0..16 {
                let n = match s.control.recv(&mut control) {
                    Ok(n) => n,
                    Err(e) if transient(&e) => break,
                    Err(e) => return Err(e),
                };
                let Ok(p) = PacketRef::decode(&control[..n]) else {
                    continue;
                };
                if p.header.msg_type == MessageType::Hello && valid_hello(p) {
                    if sid != p.header.session_id {
                        rt.clear();
                        sid = p.header.session_id;
                        last_complete = None;
                        let mut receiver = Receiver::new(ReceiverConfig {
                            session_id: sid,
                            config_epoch: 1,
                            expected_slices: SLICES,
                            expected_packets_per_slice: PACKETS,
                            max_datagram_bytes: MAX_UDP,
                            max_frames: 3,
                            slice_deadline: Duration::from_millis(20),
                            round_trip: Duration::from_micros(200),
                        });
                        receiver.preallocate_buffers();
                        assembly = Some(receiver);
                        previous_stats = stream_core::ReceiverStats::default();
                        rt.session.store(sid, Ordering::Release);
                        rt.connected.store(true, Ordering::Release);
                        rt.sessions.fetch_add(1, Ordering::Relaxed);
                        rt.state("Streaming");
                        rt.notify_waiters();
                    }
                    last = now;
                    send(&s.control, &encode_hello(MessageType::HelloAck, sid))?;
                } else if sid != 0
                    && p.header.session_id == sid
                    && p.header.config_epoch == 1
                    && p.payload.is_empty()
                {
                    match p.header.msg_type {
                        MessageType::Heartbeat => last = now,
                        MessageType::Goodbye => last = now - TIMEOUT,
                        _ => {}
                    }
                }
            }
        }
        if sid != 0 && now.duration_since(beat) > Duration::from_millis(250) {
            let _ = s.control.send(&encode_empty(MessageType::Heartbeat, sid));
            beat = now;
        }
        let n = match s.video.recv(&mut buffer) {
            Ok(n) => n,
            Err(e) if transient(&e) => 0,
            Err(e) => return Err(e),
        };
        let arrival = Instant::now();
        now = arrival;
        count += 1;
        if let Some(ref mut r) = assembly {
            if let Some(bytes) = rt.recycled() {
                r.recycle_frame_buffer(bytes);
            }
            if n > 0 && n <= MAX_UDP {
                if let Ok(packet) = PacketRef::decode(&buffer[..n]) {
                    if valid_video_packet(packet, sid) {
                        random ^= random << 13;
                        random ^= random >> 7;
                        random ^= random << 17;
                        rt.bytes.fetch_add(n as u64, Ordering::Relaxed);
                        rt.packets.fetch_add(1, Ordering::Relaxed);
                        let drop_packet = random % 1000 < drop_permille;
                        if drop_packet {
                            rt.injected.fetch_add(1, Ordering::Relaxed);
                        } else if let ReceiveEvent::FrameComplete { frame_id, payload } =
                            r.on_packet(packet, arrival)
                        {
                            if payload.len() == FRAME_BYTES
                                && last_complete
                                    .is_none_or(|old| stream_core::is_newer(frame_id, old))
                            {
                                last_complete = Some(frame_id);
                                rt.frames.fetch_add(1, Ordering::Relaxed);
                                rt.publish(Frame {
                                    bytes: payload,
                                    at: Instant::now(),
                                    id: frame_id,
                                    session: sid,
                                });
                            } else {
                                r.recycle_frame_buffer(payload);
                            }
                        }
                    }
                }
            }
            if count.is_multiple_of(16) || n == 0 {
                for nack in r.poll_nacks(arrival) {
                    send(&s.control, &encode_nack(sid, nack))?;
                }
                r.expire(arrival);
                let stats = r.stats();
                rt.nacks.fetch_add(
                    stats.nacks_sent - previous_stats.nacks_sent,
                    Ordering::Relaxed,
                );
                rt.requested.fetch_add(
                    stats.nack_requested_packets - previous_stats.nack_requested_packets,
                    Ordering::Relaxed,
                );
                rt.recovered.fetch_add(
                    stats.nack_recovered_packets - previous_stats.nack_recovered_packets,
                    Ordering::Relaxed,
                );
                rt.expired.fetch_add(
                    stats.expired_frames - previous_stats.expired_frames,
                    Ordering::Relaxed,
                );
                previous_stats = stats;
            }
        }
    }
    if sid != 0 {
        let _ = s.control.send(&encode_empty(MessageType::Goodbye, sid));
    }
    rt.clear();
    Ok(())
}

pub fn reporter(rt: Arc<Runtime>, seconds: u64) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let faults = std::env::var("UUELITE_TEST_FAULTS").is_ok_and(|v| v == "1");
        let mut step = 0;
        while !rt.quit.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_secs(1));
            println!("{}", rt.snapshot());
            if faults {
                let elapsed = start.elapsed().as_secs();
                match step {
                    0 if elapsed >= 8 => {
                        rt.set_enabled(false);
                        step += 1;
                        println!("test_event=stop");
                    }
                    1 if elapsed >= 11 => {
                        rt.set_enabled(true);
                        step += 1;
                        println!("test_event=start");
                    }
                    2 if elapsed >= 18 => {
                        rt.reconnect.fetch_add(1, Ordering::Relaxed);
                        rt.notify_waiters();
                        step += 1;
                        println!("test_event=reconnect");
                    }
                    3 if elapsed >= 25 => {
                        rt.blackout.store(true, Ordering::Relaxed);
                        step += 1;
                        println!("test_event=network_blackout");
                    }
                    4 if elapsed >= 29 => {
                        rt.blackout.store(false, Ordering::Relaxed);
                        step += 1;
                        println!("test_event=network_restored");
                    }
                    _ => {}
                }
            }
            if seconds > 0 && start.elapsed().as_secs() >= seconds {
                rt.request_quit();
            }
        }
        while rt.workers.load(Ordering::Relaxed) > 1 {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{}", rt.snapshot());
        rt.workers.fetch_sub(1, Ordering::Release);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_roundtrip_and_reject_mismatch() {
        let b = encode_hello(MessageType::Hello, 42);
        assert!(valid_hello(PacketRef::decode(&b).unwrap()));
        let mut b = b;
        b[HEADER_LEN + 5] ^= 1;
        assert!(!valid_hello(PacketRef::decode(&b).unwrap()));
    }

    #[test]
    fn stack_control_messages_round_trip() {
        let empty = encode_empty(MessageType::Heartbeat, 99);
        let p = PacketRef::decode(&empty).unwrap();
        assert_eq!(p.header.msg_type, MessageType::Heartbeat);
        assert_eq!(p.header.session_id, 99);
        assert!(p.payload.is_empty());

        let nack = NackPayload {
            frame_id: 123,
            slice_id: 4,
            slice_pkt_count: PACKETS,
            missing_mask: 0b10101,
        };
        let encoded = encode_nack(99, nack);
        let p = PacketRef::decode(&encoded).unwrap();
        assert_eq!(p.header.msg_type, MessageType::Nack);
        assert_eq!(NackPayload::decode(p.payload, PACKETS).unwrap(), nack);
    }

    #[test]
    fn fixed_profile_rejects_stale_epoch_and_invalid_geometry() {
        let mut packed = PackedFrameBuffer::default();
        packetize_slice_into(
            SliceMetadata {
                frame_id: 1,
                session_id: 42,
                config_epoch: 1,
                slice_id: 0,
                now_us: 0,
            },
            &vec![0; SLICE_BYTES],
            PacketizerConfig::default(),
            &mut packed,
        )
        .unwrap();
        for range in &packed.ranges {
            let bytes = &packed.datagrams[range.2..range.3];
            assert!(valid_video_packet(PacketRef::decode(bytes).unwrap(), 42));
            assert!(!valid_video_packet(PacketRef::decode(bytes).unwrap(), 41));
            let mut changed = bytes.to_vec();
            changed[13] = 2;
            assert!(!valid_video_packet(
                PacketRef::decode(&changed).unwrap(),
                42
            ));
        }
    }

    #[test]
    fn latest_frame_replaces_and_disconnect_clears() {
        let rt = Runtime::new(true);
        for id in 0..4 {
            rt.publish(Frame {
                bytes: rt.buffer(),
                at: Instant::now(),
                id,
                session: 1,
            });
        }
        assert_eq!(rt.replaced.load(Ordering::Relaxed), 3);
        assert_eq!(rt.take().unwrap().id, 3);
        rt.publish(Frame {
            bytes: rt.buffer(),
            at: Instant::now(),
            id: 5,
            session: 1,
        });
        rt.clear();
        assert!(rt.take().is_none());
        assert_eq!(rt.session.load(Ordering::Relaxed), 0);
        assert!(rt.pool.lock().unwrap().len() <= 3);
    }

    #[test]
    fn take_wait_wakes_immediately_on_publish_and_quit() {
        let rt = Runtime::new(true);
        let producer = rt.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            producer.publish(Frame {
                bytes: vec![0; 16],
                at: Instant::now(),
                id: 77,
                session: 1,
            });
        });
        let frame = rt.take_wait(Duration::from_secs(2)).expect("frame woken");
        assert_eq!(frame.id, 77);
        handle.join().unwrap();

        let stopper = rt.clone();
        let stop_handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            stopper.request_quit();
        });
        let start = Instant::now();
        assert!(rt.take_wait(Duration::from_secs(2)).is_none());
        assert!(start.elapsed() < Duration::from_millis(500));
        stop_handle.join().unwrap();
    }
}
