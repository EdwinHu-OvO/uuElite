//! P2 fixed-profile session coordination. OS socket tuning stays in platform crates.
use std::{
    collections::VecDeque,
    io,
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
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
pub struct Metrics {
    pub state: String,
    pub frames: u64,
    pub bytes: u64,
    pub packets: u64,
    pub nacks: u64,
    pub requested: u64,
    pub recovered: u64,
    pub retransmitted: u64,
    pub expired: u64,
    pub injected: u64,
    pub sessions: u64,
    pub errors: u64,
    pub last_error: String,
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
fn distribution(samples: &VecDeque<f64>) -> serde_json::Value {
    let mut v: Vec<_> = samples.iter().copied().collect();
    v.sort_by(f64::total_cmp);
    if v.is_empty() {
        return serde_json::Value::Null;
    }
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
    pub metrics: Mutex<Metrics>,
    latest: Mutex<Option<Frame>>,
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
            metrics: Mutex::new(Metrics::default()),
            latest: Mutex::new(None),
            pool: Mutex::new(Vec::with_capacity(3)),
            start: Instant::now(),
        })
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
            &mut self.metrics.lock().unwrap().capture_copy,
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
        let old = self.latest.lock().unwrap().replace(frame);
        if let Some(old) = old {
            self.replaced.fetch_add(1, Ordering::Relaxed);
            self.recycle(old.bytes);
        }
    }
    pub fn take(&self) -> Option<Frame> {
        self.latest.lock().unwrap().take()
    }
    pub fn clear(&self) {
        if let Some(f) = self.take() {
            self.recycle(f.bytes);
        }
        self.connected.store(false, Ordering::Release);
        self.session.store(0, Ordering::Release);
    }
    pub fn fail(&self, error: impl ToString) {
        let mut m = self.metrics.lock().unwrap();
        m.errors += 1;
        m.last_error = error.to_string();
        m.state = "Error".into();
    }
    pub fn state(&self, value: &str) {
        self.metrics.lock().unwrap().state = value.into();
    }
    pub fn record_present(&self, received: Instant, uploaded: Instant, presented: Instant) {
        self.presented.fetch_add(1, Ordering::Relaxed);
        let mut m = self.metrics.lock().unwrap();
        sample(
            &mut m.receive_upload,
            uploaded.saturating_duration_since(received).as_secs_f64() * 1000.0,
        );
        sample(
            &mut m.present_call,
            presented.duration_since(uploaded).as_secs_f64() * 1000.0,
        );
    }
    pub fn snapshot(&self) -> serde_json::Value {
        let m = self.metrics.lock().unwrap();
        serde_json::json!({"schema":1,"elapsed_s":self.start.elapsed().as_secs_f64(),"state":m.state,"enabled":self.enabled.load(Ordering::Relaxed),"connected":self.connected.load(Ordering::Relaxed),"session":self.session.load(Ordering::Relaxed),"captured":self.captured.load(Ordering::Relaxed),"frames":m.frames,"presented":self.presented.load(Ordering::Relaxed),"bytes":m.bytes,"packets":m.packets,"nacks":m.nacks,"requested":m.requested,"recovered":m.recovered,"retransmitted":m.retransmitted,"expired":m.expired,"injected":m.injected,"sessions":m.sessions,"replaced":self.replaced.load(Ordering::Relaxed),"cleared":self.cleared.load(Ordering::Relaxed),"errors":m.errors,"last_error":m.last_error,"latency_window":"last 4096 frames","capture_copy_ms":distribution(&m.capture_copy),"callback_to_send_ms":distribution(&m.capture_send),"receive_to_upload_ms":distribution(&m.receive_upload),"present_call_ms":distribution(&m.present_call)})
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
fn message(kind: MessageType, session: u32, payload: &[u8]) -> Vec<u8> {
    let mut b = vec![0; HEADER_LEN + payload.len()];
    let mut h = PacketHeader::new(kind, payload.len()).unwrap();
    h.session_id = session;
    h.config_epoch = 1;
    h.encode(&mut b).unwrap();
    b[HEADER_LEN..].copy_from_slice(payload);
    b
}
fn hello(kind: MessageType, session: u32) -> Vec<u8> {
    let mut p = [0; HELLO_LEN];
    profile().encode(&mut p).unwrap();
    message(kind, session, &p)
}
fn valid_hello(p: PacketRef<'_>) -> bool {
    p.header.session_id != 0
        && p.header.config_epoch == 1
        && HelloPayload::decode(p.payload).is_ok_and(|v| v == profile())
}
fn valid_video(bytes: &[u8], session: u32) -> bool {
    PacketRef::decode(bytes).is_ok_and(|p| {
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
    })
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
            .unwrap_or(800)
            .clamp(500, 1800)
            * 1_000_000,
        20,
    );
    let mut packed_pool = Vec::<Vec<u8>>::with_capacity(4);
    let mut ranges = Vec::with_capacity(usize::from(SLICES) * usize::from(PACKETS));
    while !runtime.quit.load(Ordering::Relaxed) {
        let now = Instant::now();
        let enabled = runtime.enabled.load(Ordering::Relaxed);
        let next_generation = runtime.reconnect.load(Ordering::Relaxed);
        if sid != 0
            && (!enabled
                || generation != next_generation
                || now.duration_since(last_peer) > TIMEOUT)
        {
            let _ = sockets
                .control
                .send(&message(MessageType::Goodbye, sid, &[]));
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
            send(&sockets.control, &hello(MessageType::Hello, sid))?;
            last_hello = now;
        }
        if now.duration_since(last_beat) > Duration::from_millis(250) {
            let _ = sockets
                .control
                .send(&message(MessageType::Heartbeat, sid, &[]));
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
        )?;
        if !runtime.connected.load(Ordering::Acquire) {
            if let Some(f) = runtime.take() {
                runtime.recycle(f.bytes);
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let Some(frame) = runtime.take() else {
            std::thread::sleep(Duration::from_micros(100));
            continue;
        };
        if frame.session != sid
            || frame.bytes.len() != FRAME_BYTES
            || frame.at.elapsed() > Duration::from_millis(40)
        {
            runtime.recycle(frame.bytes);
            continue;
        }
        fid = fid.wrapping_add(1);
        let mut packed = PackedFrameBuffer {
            datagrams: packed_pool
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(FRAME_BYTES + 30 * 18 * HEADER_LEN)),
            ranges,
        };
        packed.clear();
        for (i, slice) in frame.bytes.chunks(SLICE_BYTES).enumerate() {
            packetize_slice_into(
                SliceMetadata {
                    frame_id: fid,
                    session_id: sid,
                    config_epoch: 1,
                    slice_id: i as u8,
                    now_us: start.elapsed().as_micros() as u64,
                },
                slice,
                PacketizerConfig::default(),
                &mut packed,
            )
            .map_err(|e| io::Error::other(format!("packetize: {e:?}")))?;
        }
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
                )?;
            }
        }
        {
            let mut m = runtime.metrics.lock().unwrap();
            // A stop/route error can interrupt a frame. Count only fully sent
            // frames; byte/packet counters still include the partial attempt.
            m.frames += u64::from(packets == u64::from(SLICES) * u64::from(PACKETS));
            m.bytes += bytes;
            m.packets += packets;
            if packets == u64::from(SLICES) * u64::from(PACKETS) {
                sample(
                    &mut m.capture_send,
                    frame.at.elapsed().as_secs_f64() * 1000.0,
                );
            }
        }
        runtime.recycle(frame.bytes);
    }
    if sid != 0 {
        let _ = sockets
            .control
            .send(&message(MessageType::Goodbye, sid, &[]));
    }
    runtime.clear();
    Ok(())
}

fn sender_control(
    rt: &Runtime,
    s: &Sockets,
    b: &mut [u8],
    sid: u32,
    ring: &SendRing,
    masks: &mut VecDeque<(u32, [u64; 30], Instant)>,
    last: &mut Instant,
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
                    let mut m = rt.metrics.lock().unwrap();
                    m.sessions += 1;
                    m.state = "Streaming".into();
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
                let mut bytes = 0;
                for packet in &packets {
                    bytes += send(&s.video, packet)? as u64;
                }
                let mut m = rt.metrics.lock().unwrap();
                m.nacks += 1;
                m.retransmitted += packets.len() as u64;
                m.requested += nack.missing_mask.count_ones() as u64;
                m.bytes += bytes;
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
    let mut generation = rt.reconnect.load(Ordering::Relaxed);
    let mut buffer = vec![0; MAX_UDP + 1];
    let mut control = [0; MAX_UDP];
    let mut random = 0x9e3779b9u64;
    let mut count = 0u64;
    let mut last_complete = None;
    let mut previous_stats = stream_core::ReceiverStats::default();
    rt.state("Waiting for sender");
    while !rt.quit.load(Ordering::Relaxed) {
        let now = Instant::now();
        let enabled = rt.enabled.load(Ordering::Relaxed);
        let next = rt.reconnect.load(Ordering::Relaxed);
        if sid != 0 && (!enabled || generation != next || now.duration_since(last) > TIMEOUT) {
            let _ = s.control.send(&message(MessageType::Goodbye, sid, &[]));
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
            continue;
        }
        if rt.blackout.load(Ordering::Relaxed) {
            let _ = s.video.recv(&mut buffer);
            for _ in 0..16 {
                if s.control.recv(&mut control).is_err() {
                    break;
                }
            }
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
                        let mut m = rt.metrics.lock().unwrap();
                        m.sessions += 1;
                        m.state = "Streaming".into();
                    }
                    last = now;
                    send(&s.control, &hello(MessageType::HelloAck, sid))?;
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
            let _ = s.control.send(&message(MessageType::Heartbeat, sid, &[]));
            beat = now;
        }
        let n = match s.video.recv(&mut buffer) {
            Ok(n) => n,
            Err(e) if transient(&e) => 0,
            Err(e) => return Err(e),
        };
        let arrival = Instant::now();
        count += 1;
        if let Some(ref mut r) = assembly {
            if let Some(bytes) = rt.recycled() {
                r.recycle_frame_buffer(bytes);
            }
            if n > 0 && valid_video(&buffer[..n], sid) {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let mut m = rt.metrics.lock().unwrap();
                m.bytes += n as u64;
                m.packets += 1;
                let drop_packet = random % 1000 < drop_permille;
                if drop_packet {
                    m.injected += 1;
                }
                drop(m);
                if !drop_packet {
                    if let ReceiveEvent::FrameComplete { frame_id, payload } =
                        r.on_datagram(&buffer[..n], arrival)
                    {
                        if payload.len() == FRAME_BYTES
                            && last_complete.is_none_or(|old| stream_core::is_newer(frame_id, old))
                        {
                            last_complete = Some(frame_id);
                            rt.publish(Frame {
                                bytes: payload,
                                at: Instant::now(),
                                id: frame_id,
                                session: sid,
                            });
                            rt.metrics.lock().unwrap().frames += 1;
                        } else {
                            r.recycle_frame_buffer(payload);
                        }
                    }
                }
            }
            if count.is_multiple_of(16) || n == 0 {
                for nack in r.poll_nacks(arrival) {
                    let mut body = [0; NACK_LEN];
                    nack.encode(&mut body).unwrap();
                    send(&s.control, &message(MessageType::Nack, sid, &body))?;
                }
                r.expire(arrival);
                let stats = r.stats();
                let mut m = rt.metrics.lock().unwrap();
                m.nacks += stats.nacks_sent - previous_stats.nacks_sent;
                m.requested += stats.nack_requested_packets - previous_stats.nack_requested_packets;
                m.recovered += stats.nack_recovered_packets - previous_stats.nack_recovered_packets;
                m.expired += stats.expired_frames - previous_stats.expired_frames;
                previous_stats = stats;
            }
        }
    }
    if sid != 0 {
        let _ = s.control.send(&message(MessageType::Goodbye, sid, &[]));
    }
    rt.clear();
    Ok(())
}

pub fn reporter(rt: Arc<Runtime>, seconds: u64) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let faults = std::env::var("UUELITE_TEST_FAULTS").is_ok_and(|v| v == "1");
        let mut step = 0;
        while !rt.quit.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            println!("{}", rt.snapshot());
            if faults {
                let elapsed = start.elapsed().as_secs();
                match step {
                    0 if elapsed >= 8 => {
                        rt.enabled.store(false, Ordering::Relaxed);
                        step += 1;
                        println!("test_event=stop");
                    }
                    1 if elapsed >= 11 => {
                        rt.enabled.store(true, Ordering::Relaxed);
                        step += 1;
                        println!("test_event=start");
                    }
                    2 if elapsed >= 18 => {
                        rt.reconnect.fetch_add(1, Ordering::Relaxed);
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
                rt.quit.store(true, Ordering::Relaxed);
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
        let b = hello(MessageType::Hello, 42);
        assert!(valid_hello(PacketRef::decode(&b).unwrap()));
        let mut b = b;
        b[HEADER_LEN + 5] ^= 1;
        assert!(!valid_hello(PacketRef::decode(&b).unwrap()));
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
            assert!(valid_video(bytes, 42));
            assert!(!valid_video(bytes, 41));
            let mut changed = bytes.to_vec();
            changed[13] = 2;
            assert!(!valid_video(&changed, 42));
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
}
