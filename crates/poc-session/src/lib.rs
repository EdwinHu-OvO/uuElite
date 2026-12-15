//! Multi-profile P2/P4 session coordination. OS socket tuning and GPU work stay in platform crates.
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, BufWriter, Write},
    net::UdpSocket,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use stream_codec::{slice_geometries, SliceGeometry, BLOCK_BYTES, BLOCK_PIXELS};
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
pub const MAX_PAYLOAD: usize = MAX_UDP - HEADER_LEN;
pub const DEFAULT_PACING_MBPS: u64 = 1400;
const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamProfile {
    pub name: &'static str,
    pub codec: CodecMode,
    pub pixel_format: PixelFormat,
    pub width: u16,
    pub height: u16,
    pub fps_num: u16,
    pub fps_den: u16,
    pub slices: u8,
    pub slice_height_max: u16,
    pub packets_per_slice: u8,
    pub total_packets: u64,
    pub frame_bytes: usize,
    pub default_pacing_mbps: u64,
    pub slice_deadline_ms: u64,
    pub slice_geoms: Vec<SliceGeometry>,
}

impl StreamProfile {
    pub fn p2_1080p60_raw() -> Self {
        let mut slice_geoms = Vec::with_capacity(30);
        for s in 0..30u32 {
            slice_geoms.push(SliceGeometry {
                slice_id: s,
                row_start: s * 36,
                row_count: 36,
                block_offset: (s * 36 * 1920 / 8) as usize,
                block_count: (36 * 1920 / 8) as usize,
                byte_offset: (s as usize) * SLICE_BYTES,
                byte_len: SLICE_BYTES,
            });
        }
        Self {
            name: "1080p60-raw",
            codec: CodecMode::RawPassthrough,
            pixel_format: PixelFormat::Bgra8,
            width: 1920,
            height: 1080,
            fps_num: 60,
            fps_den: 1,
            slices: 30,
            slice_height_max: 36,
            packets_per_slice: 18,
            total_packets: 30 * 18,
            frame_bytes: FRAME_BYTES,
            default_pacing_mbps: 1400,
            slice_deadline_ms: 20,
            slice_geoms,
        }
    }

    fn codec_12bpp(
        name: &'static str,
        width: u16,
        height: u16,
        fps_num: u16,
        slices: u8,
        default_pacing_mbps: u64,
        slice_deadline_ms: u64,
    ) -> Self {
        let slice_geoms = slice_geometries(u32::from(width), u32::from(height), u32::from(slices))
            .expect("valid static 12bpp profile geometry");
        let slice_height_max = slice_geoms
            .iter()
            .map(|s| s.row_count as u16)
            .max()
            .unwrap();
        let max_slice_bytes = slice_geoms.iter().map(|s| s.byte_len).max().unwrap();
        let packets_per_slice = max_slice_bytes.div_ceil(MAX_PAYLOAD) as u8;
        let frame_bytes = (usize::from(width) / BLOCK_PIXELS) * usize::from(height) * BLOCK_BYTES;
        let total_packets: u64 = slice_geoms
            .iter()
            .map(|s| s.byte_len.div_ceil(MAX_PAYLOAD) as u64)
            .sum();
        Self {
            name,
            codec: CodecMode::Block12bppV1,
            pixel_format: PixelFormat::Argb2101010LePacked,
            width,
            height,
            fps_num,
            fps_den: 1,
            slices,
            slice_height_max,
            packets_per_slice,
            total_packets,
            frame_bytes,
            default_pacing_mbps,
            slice_deadline_ms,
            slice_geoms,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn codec_prores(
        name: &'static str,
        codec: CodecMode,
        width: u16,
        height: u16,
        fps_num: u16,
        slices: u8,
        max_packets_per_slice: u8,
        default_pacing_mbps: u64,
        slice_deadline_ms: u64,
    ) -> Self {
        let max_frame_bytes =
            usize::from(slices) * usize::from(max_packets_per_slice) * MAX_PAYLOAD;
        Self {
            name,
            codec,
            pixel_format: PixelFormat::Argb2101010LePacked,
            width,
            height,
            fps_num,
            fps_den: 1,
            slices,
            slice_height_max: height.div_ceil(u16::from(slices)),
            packets_per_slice: max_packets_per_slice,
            total_packets: u64::from(slices) * u64::from(max_packets_per_slice),
            frame_bytes: max_frame_bytes,
            default_pacing_mbps,
            slice_deadline_ms,
            slice_geoms: Vec::new(),
        }
    }

    pub fn p4_1080p60_12bpp() -> Self {
        Self::codec_12bpp("1080p60-12bpp", 1920, 1080, 60, 16, 1400, 20)
    }

    pub fn p4_1440p120_12bpp() -> Self {
        Self::codec_12bpp("1440p120-12bpp", 2560, 1440, 120, 24, 1600, 12)
    }

    pub fn p4_4k60_12bpp() -> Self {
        Self::codec_12bpp("4k60-12bpp", 3840, 2160, 60, 32, 1800, 20)
    }

    pub fn p4_4k120_12bpp() -> Self {
        Self::codec_12bpp("4k120-12bpp", 3840, 2160, 120, 32, 1850, 10)
    }

    pub fn p4_4k144_12bpp() -> Self {
        Self::codec_12bpp("4k144-12bpp", 3840, 2160, 144, 32, 2050, 10)
    }

    pub fn exp_4k144_prores422lt() -> Self {
        Self::codec_prores(
            "4k144-prores422lt",
            CodecMode::ProRes422Lt,
            3840,
            2160,
            144,
            16,
            32,
            1400,
            12,
        )
    }

    pub fn exp_4k144_prores422() -> Self {
        Self::codec_prores(
            "4k144-prores422",
            CodecMode::ProRes422,
            3840,
            2160,
            144,
            16,
            40,
            1600,
            12,
        )
    }

    pub fn exp_4k144_prores422hq() -> Self {
        Self::codec_prores(
            "4k144-prores422hq",
            CodecMode::ProRes422Hq,
            3840,
            2160,
            144,
            16,
            48,
            1800,
            12,
        )
    }

    pub fn exp_4k144_prores4444() -> Self {
        Self::codec_prores(
            "4k144-prores4444",
            CodecMode::ProRes4444,
            3840,
            2160,
            144,
            16,
            64,
            1950,
            12,
        )
    }

    pub fn all_supported() -> [Self; 10] {
        [
            Self::p2_1080p60_raw(),
            Self::p4_1080p60_12bpp(),
            Self::p4_1440p120_12bpp(),
            Self::p4_4k60_12bpp(),
            Self::p4_4k120_12bpp(),
            Self::p4_4k144_12bpp(),
            Self::exp_4k144_prores422lt(),
            Self::exp_4k144_prores422(),
            Self::exp_4k144_prores422hq(),
            Self::exp_4k144_prores4444(),
        ]
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        Self::all_supported().into_iter().find(|p| p.name == lower)
    }

    pub fn from_env() -> Self {
        match std::env::var("UUELITE_PROFILE") {
            Ok(v) if !v.trim().is_empty() => Self::from_name(&v).unwrap_or_else(|| {
                eprintln!(
                    "Unknown UUELITE_PROFILE='{v}', falling back to 4k144-12bpp (supported: 1080p60-raw, 1080p60-12bpp, 1440p120-12bpp, 4k60-12bpp, 4k120-12bpp, 4k144-12bpp)"
                );
                Self::p4_4k144_12bpp()
            }),
            _ => Self::p4_4k144_12bpp(),
        }
    }

    pub fn from_hello(hello: HelloPayload) -> Option<Self> {
        Self::all_supported()
            .into_iter()
            .find(|p| p.to_hello() == hello)
    }

    pub fn to_hello(&self) -> HelloPayload {
        HelloPayload {
            protocol_version: 1,
            codec: self.codec,
            pixel_format: self.pixel_format,
            flags: 1,
            width: self.width,
            height: self.height,
            fps_num: self.fps_num,
            fps_den: self.fps_den,
            slice_width: self.width,
            slice_height: self.slice_height_max,
            max_udp_payload: MAX_UDP as u16,
            max_catchup_us: 20,
        }
    }

    #[inline]
    pub fn slice_bytes(&self, slice_id: u8) -> usize {
        self.slice_geoms[usize::from(slice_id)].byte_len
    }

    #[inline]
    pub fn slice_packets(&self, slice_id: u8) -> u8 {
        self.slice_bytes(slice_id).div_ceil(MAX_PAYLOAD) as u8
    }

    pub fn frame_staleness_limit(&self) -> Duration {
        if self.fps_num >= 120 {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(40)
        }
    }
}

pub fn profile() -> HelloPayload {
    StreamProfile::p2_1080p60_raw().to_hello()
}

pub struct Frame {
    pub bytes: Vec<u8>,
    pub at: Instant,
    pub id: u32,
    pub session: u32,
}

/// Pre-packetized frame handed off from the capture/encode producer to the network pacer thread.
/// Eliminates 12.44 MB packetization copies from the 14.8 Gbps pacing loop.
pub struct ReadyTxFrame {
    pub stored: Arc<StoredFrame>,
    pub at: Instant,
    pub session: u32,
}

#[derive(Default)]
struct Status {
    state: String,
    last_error: String,
    log_path: String,
    active_profile: StreamProfileHolder,
}

#[derive(Clone)]
struct StreamProfileHolder(StreamProfile);

impl Default for StreamProfileHolder {
    fn default() -> Self {
        Self(StreamProfile::p2_1080p60_raw())
    }
}

#[derive(Default)]
struct Latencies {
    capture_copy: VecDeque<f64>,
    capture_send: VecDeque<f64>,
    receive_upload: VecDeque<f64>,
    present_call: VecDeque<f64>,
    gpu_encode: VecDeque<f64>,
    gpu_decode: VecDeque<f64>,
    soft_decode: VecDeque<f64>,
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
    latest_tx: Mutex<Option<ReadyTxFrame>>,
    latest_ready: Condvar,
    pool: Mutex<Vec<Vec<u8>>>,
    packed_pool: Mutex<Vec<Vec<u8>>>,
    next_tx_fid: AtomicU32,
    start: Instant,
}

impl Runtime {
    pub fn new(enabled: bool) -> Arc<Self> {
        Self::new_with_profile(enabled, StreamProfile::p2_1080p60_raw())
    }

    pub fn new_with_profile(enabled: bool, initial_profile: StreamProfile) -> Arc<Self> {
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
            status: Mutex::new(Status {
                active_profile: StreamProfileHolder(initial_profile),
                ..Status::default()
            }),
            latencies: Mutex::new(Latencies::default()),
            latest: Mutex::new(None),
            latest_tx: Mutex::new(None),
            latest_ready: Condvar::new(),
            pool: Mutex::new(Vec::with_capacity(4)),
            packed_pool: Mutex::new(Vec::with_capacity(5)),
            next_tx_fid: AtomicU32::new(0),
            start: Instant::now(),
        })
    }

    pub fn active_profile(&self) -> StreamProfile {
        self.status.lock().unwrap().active_profile.0.clone()
    }

    pub fn set_active_profile(&self, profile: StreamProfile) {
        self.status.lock().unwrap().active_profile.0 = profile;
        self.pool.lock().unwrap().clear();
        self.packed_pool.lock().unwrap().clear();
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
        let target = self.active_profile().frame_bytes;
        let mut p = self.pool.lock().unwrap();
        while let Some(buf) = p.pop() {
            if buf.len() == target {
                return buf;
            }
        }
        vec![0; target]
    }

    pub fn recycled(&self) -> Option<Vec<u8>> {
        self.pool.lock().unwrap().pop()
    }

    pub fn recycle(&self, bytes: Vec<u8>) {
        let profile = self.active_profile();
        let target = profile.frame_bytes;
        let mut p = self.pool.lock().unwrap();
        if p.len() < 4 && (bytes.len() == target || profile.codec.is_prores()) {
            p.push(bytes);
        }
    }

    /// Take a pre-sized datagram storage buffer for producer-side packetization (4K144 pipeline).
    pub fn take_packed_storage(&self, capacity: usize) -> Vec<u8> {
        let mut p = self.packed_pool.lock().unwrap();
        while let Some(mut buf) = p.pop() {
            if buf.capacity() >= capacity {
                buf.clear();
                return buf;
            }
        }
        Vec::with_capacity(capacity)
    }

    /// Return an evicted `StoredFrame` storage buffer to the producer pool off the pacing thread.
    pub fn recycle_stored_frame(&self, evicted: Arc<StoredFrame>) {
        if let Ok(frame) = Arc::try_unwrap(evicted) {
            if let Some(mut bytes) = frame.into_shared_storage() {
                let mut p = self.packed_pool.lock().unwrap();
                if p.len() < 5 {
                    bytes.clear();
                    p.push(bytes);
                }
            }
        }
    }

    /// Packetize a slice-ordered frame buffer directly on the capture/encode producer thread
    /// and publish into the capacity-1 TX mailbox (keeps the pacer thread 100% copy-free).
    pub fn publish_encoded_slices(
        &self,
        profile: &StreamProfile,
        session: u32,
        at: Instant,
        encoded_bytes: &[u8],
        ranges: &mut Vec<(u8, u8, usize, usize)>,
    ) -> Result<(), String> {
        if encoded_bytes.len() != profile.frame_bytes {
            return Err(format!(
                "encoded byte len {} != profile {}",
                encoded_bytes.len(),
                profile.frame_bytes
            ));
        }
        let fid = self
            .next_tx_fid
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let cap = profile.frame_bytes + profile.total_packets as usize * HEADER_LEN;
        let mut packed = PackedFrameBuffer {
            datagrams: self.take_packed_storage(cap),
            ranges: std::mem::take(ranges),
        };
        packed.clear();
        let now_us = self.start.elapsed().as_micros() as u64;
        for g in &profile.slice_geoms {
            let slice = &encoded_bytes[g.byte_offset..g.byte_offset + g.byte_len];
            packetize_slice_into(
                SliceMetadata {
                    frame_id: fid,
                    session_id: session,
                    config_epoch: 1,
                    slice_id: g.slice_id as u8,
                    now_us,
                },
                slice,
                PacketizerConfig::default(),
                &mut packed,
            )
            .map_err(|e| format!("packetize: {e:?}"))?;
        }
        let stored = Arc::new(StoredFrame::from_packed_buffer(
            fid,
            packed.datagrams,
            &packed.ranges,
        ));
        *ranges = packed.ranges;
        let tx = ReadyTxFrame {
            stored,
            at,
            session,
        };
        let old = {
            let _lock = self.latest.lock().unwrap();
            let old = self.latest_tx.lock().unwrap().replace(tx);
            self.latest_ready.notify_one();
            old
        };
        if let Some(old) = old {
            self.replaced.fetch_add(1, Ordering::Relaxed);
            self.recycle_stored_frame(old.stored);
        }
        Ok(())
    }

    /// Packetize a variable-length compressed frame (e.g., ProRes) across `profile.slices`
    /// transport slices on the encoder callback thread and publish into the capacity-1 TX mailbox.
    pub fn publish_variable_frame(
        &self,
        profile: &StreamProfile,
        session: u32,
        at: Instant,
        encoded_bytes: &[u8],
        ranges: &mut Vec<(u8, u8, usize, usize)>,
    ) -> Result<(), String> {
        let slices = usize::from(profile.slices);
        if encoded_bytes.len() < slices || encoded_bytes.len() > profile.frame_bytes {
            return Err(format!(
                "variable frame len {} out of bounds [{}..={}]",
                encoded_bytes.len(),
                slices,
                profile.frame_bytes
            ));
        }
        let max_slice_bytes = usize::from(profile.packets_per_slice) * MAX_PAYLOAD;
        let base_chunk = encoded_bytes.len() / slices;
        let extra = encoded_bytes.len() % slices;
        if base_chunk + usize::from(extra > 0) > max_slice_bytes {
            return Err(format!(
                "variable frame slice len {} exceeds profile max slice {}",
                base_chunk + usize::from(extra > 0),
                max_slice_bytes
            ));
        }
        let fid = self
            .next_tx_fid
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let est_packets = encoded_bytes.len().div_ceil(MAX_PAYLOAD) + slices;
        let cap = encoded_bytes.len() + est_packets * HEADER_LEN;
        let mut packed = PackedFrameBuffer {
            datagrams: self.take_packed_storage(cap),
            ranges: std::mem::take(ranges),
        };
        packed.clear();
        let now_us = self.start.elapsed().as_micros() as u64;
        let mut offset = 0usize;
        for s in 0..slices {
            let len = base_chunk + usize::from(s < extra);
            let slice = &encoded_bytes[offset..offset + len];
            offset += len;
            packetize_slice_into(
                SliceMetadata {
                    frame_id: fid,
                    session_id: session,
                    config_epoch: 1,
                    slice_id: s as u8,
                    now_us,
                },
                slice,
                PacketizerConfig::default(),
                &mut packed,
            )
            .map_err(|e| format!("packetize variable slice {s}: {e:?}"))?;
        }
        let stored = Arc::new(StoredFrame::from_packed_buffer(
            fid,
            packed.datagrams,
            &packed.ranges,
        ));
        *ranges = packed.ranges;
        let tx = ReadyTxFrame {
            stored,
            at,
            session,
        };
        let old = {
            let _lock = self.latest.lock().unwrap();
            let old = self.latest_tx.lock().unwrap().replace(tx);
            self.latest_ready.notify_one();
            old
        };
        if let Some(old) = old {
            self.replaced.fetch_add(1, Ordering::Relaxed);
            self.recycle_stored_frame(old.stored);
        }
        Ok(())
    }

    pub fn take_tx(&self) -> Option<ReadyTxFrame> {
        self.latest_tx.lock().unwrap().take()
    }

    pub fn take_tx_wait(&self, timeout: Duration) -> Option<ReadyTxFrame> {
        if let Some(tx) = self.latest_tx.lock().unwrap().take() {
            return Some(tx);
        }
        let guard = self.latest.lock().unwrap();
        if let Some(tx) = self.latest_tx.lock().unwrap().take() {
            return Some(tx);
        }
        if self.quit.load(Ordering::Acquire) {
            return None;
        }
        let _ = self.latest_ready.wait_timeout(guard, timeout).unwrap();
        self.latest_tx.lock().unwrap().take()
    }

    pub fn record_capture(&self, at: Instant) {
        sample(
            &mut self.latencies.lock().unwrap().capture_copy,
            at.elapsed().as_secs_f64() * 1000.0,
        );
    }

    pub fn record_gpu_encode_ms(&self, ms: f64) {
        sample(&mut self.latencies.lock().unwrap().gpu_encode, ms);
    }

    pub fn record_gpu_decode_ms(&self, ms: f64) {
        sample(&mut self.latencies.lock().unwrap().gpu_decode, ms);
    }

    pub fn record_soft_decode_ms(&self, ms: f64) {
        sample(&mut self.latencies.lock().unwrap().soft_decode, ms);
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
        let (old, old_tx) = {
            let mut slot = self.latest.lock().unwrap();
            let old = slot.take();
            let old_tx = self.latest_tx.lock().unwrap().take();
            self.connected.store(false, Ordering::Release);
            self.session.store(0, Ordering::Release);
            self.latest_ready.notify_all();
            (old, old_tx)
        };
        if let Some(f) = old {
            self.recycle(f.bytes);
        }
        if let Some(tx) = old_tx {
            self.recycle_stored_frame(tx.stored);
        }
    }

    pub fn fail(&self, error: impl ToString) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        let mut s = self.status.lock().unwrap();
        s.last_error = error.to_string();
        s.state = "Error".into();
    }

    pub fn warn(&self, warning: impl ToString) {
        self.status.lock().unwrap().last_error = warning.to_string();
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

    pub fn set_log_path(&self, path: impl ToString) {
        self.status.lock().unwrap().log_path = path.to_string();
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let (
            capture_copy,
            capture_send,
            receive_upload,
            present_call,
            gpu_encode,
            gpu_decode,
            soft_decode,
        ) = {
            let l = self.latencies.lock().unwrap();
            (
                copy_deque(&l.capture_copy),
                copy_deque(&l.capture_send),
                copy_deque(&l.receive_upload),
                copy_deque(&l.present_call),
                copy_deque(&l.gpu_encode),
                copy_deque(&l.gpu_decode),
                copy_deque(&l.soft_decode),
            )
        };
        let (state, last_error, log_path, profile_name) = {
            let s = self.status.lock().unwrap();
            (
                s.state.clone(),
                s.last_error.clone(),
                s.log_path.clone(),
                s.active_profile.0.name,
            )
        };
        let unix_s = unix_timestamp_secs();
        serde_json::json!({
            "schema": 1,
            "unix_s": unix_s,
            "profile": profile_name,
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
            "log_path": log_path,
            "latency_window": "last 4096 frames",
            "capture_copy_ms": distribution(capture_copy),
            "callback_to_send_ms": distribution(capture_send),
            "receive_to_upload_ms": distribution(receive_upload),
            "present_call_ms": distribution(present_call),
            "gpu_encode_ms": distribution(gpu_encode),
            "gpu_decode_ms": distribution(gpu_decode),
            "soft_decode_ms": distribution(soft_decode),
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

fn encode_hello_for(
    kind: MessageType,
    session: u32,
    payload: HelloPayload,
) -> [u8; HEADER_LEN + HELLO_LEN] {
    let mut b = [0u8; HEADER_LEN + HELLO_LEN];
    let mut h = PacketHeader::new(kind, HELLO_LEN).unwrap();
    h.session_id = session;
    h.config_epoch = 1;
    h.encode(&mut b).unwrap();
    payload.encode(&mut b[HEADER_LEN..]).unwrap();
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

fn decode_valid_hello(p: PacketRef<'_>) -> Option<StreamProfile> {
    if p.header.session_id == 0 || p.header.config_epoch != 1 {
        return None;
    }
    let payload = HelloPayload::decode(p.payload).ok()?;
    StreamProfile::from_hello(payload)
}

fn valid_video_packet_for(p: PacketRef<'_>, session: u32, profile: &StreamProfile) -> bool {
    let h = p.header;
    if h.msg_type != MessageType::VideoData
        || h.session_id != session
        || h.config_epoch != 1
        || h.slice_id >= profile.slices
    {
        return false;
    }
    if profile.codec.is_prores() {
        if h.slice_pkt_count == 0
            || h.slice_pkt_count > profile.packets_per_slice
            || h.pkt_idx >= h.slice_pkt_count
        {
            return false;
        }
        return if h.pkt_idx + 1 < h.slice_pkt_count {
            p.payload.len() == MAX_PAYLOAD
        } else {
            !p.payload.is_empty() && p.payload.len() <= MAX_PAYLOAD
        };
    }
    let slice_bytes = profile.slice_bytes(h.slice_id);
    let expected_pkts = profile.slice_packets(h.slice_id);
    if h.slice_pkt_count != expected_pkts || h.pkt_idx >= expected_pkts {
        return false;
    }
    let expected_len = (slice_bytes - usize::from(h.pkt_idx) * MAX_PAYLOAD).min(MAX_PAYLOAD);
    p.payload.len() == expected_len
}

fn new_session() -> io::Result<u32> {
    let mut b = [0; 4];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(u32::from_ne_bytes(b).max(1))
}

pub fn sender(runtime: Arc<Runtime>, sockets: Sockets) -> io::Result<()> {
    sockets.control.set_nonblocking(true)?;
    let profile = runtime.active_profile();
    let expected_hello = profile.to_hello();
    let staleness_limit = profile.frame_staleness_limit();
    let use_prepacked_tx = profile.codec == CodecMode::Block12bppV1 || profile.codec.is_prores();

    let start = Instant::now();
    let mut sid = 0;
    let mut ring = SendRing::new();
    let mut sent_masks = VecDeque::<(u32, [u64; 32], Instant)>::new();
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
            .unwrap_or(profile.default_pacing_mbps)
            .clamp(500, 2200)
            * 1_000_000,
        20,
    );
    let mut ranges = Vec::with_capacity(profile.total_packets as usize);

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
            send(
                &sockets.control,
                &encode_hello_for(MessageType::Hello, sid, expected_hello),
            )?;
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
            &profile,
            &ring,
            &mut sent_masks,
            &mut last_peer,
            &mut pacer,
        )?;
        if !runtime.connected.load(Ordering::Acquire) {
            if let Some(f) = runtime.take() {
                runtime.recycle(f.bytes);
            }
            if let Some(tx) = runtime.take_tx() {
                runtime.recycle_stored_frame(tx.stored);
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        let (stored, frame_at, frame_id) = if use_prepacked_tx {
            let Some(tx) = runtime.take_tx_wait(Duration::from_millis(1)) else {
                continue;
            };
            if tx.session != sid || tx.at.elapsed() > staleness_limit {
                runtime.recycle_stored_frame(tx.stored);
                continue;
            }
            let fid_cur = tx.stored.frame_id;
            (tx.stored, tx.at, fid_cur)
        } else {
            let Some(frame) = runtime.take_wait(Duration::from_millis(1)) else {
                continue;
            };
            if frame.session != sid
                || frame.bytes.len() != profile.frame_bytes
                || frame.at.elapsed() > staleness_limit
            {
                runtime.recycle(frame.bytes);
                continue;
            }
            let frame_at = frame.at;
            fid = fid.wrapping_add(1);
            let cap = profile.frame_bytes + profile.total_packets as usize * HEADER_LEN;
            let mut packed = PackedFrameBuffer {
                datagrams: runtime.take_packed_storage(cap),
                ranges: std::mem::take(&mut ranges),
            };
            packed.clear();
            let now_us = start.elapsed().as_micros() as u64;
            for g in &profile.slice_geoms {
                let slice = &frame.bytes[g.byte_offset..g.byte_offset + g.byte_len];
                packetize_slice_into(
                    SliceMetadata {
                        frame_id: fid,
                        session_id: sid,
                        config_epoch: 1,
                        slice_id: g.slice_id as u8,
                        now_us,
                    },
                    slice,
                    PacketizerConfig::default(),
                    &mut packed,
                )
                .map_err(|e| io::Error::other(format!("packetize: {e:?}")))?;
            }
            runtime.recycle(frame.bytes);
            let stored = Arc::new(StoredFrame::from_packed_buffer(
                fid,
                packed.datagrams,
                &packed.ranges,
            ));
            ranges = packed.ranges;
            (stored, frame_at, fid)
        };

        if let Some(evicted) = ring.insert_arc(stored.clone()) {
            runtime.recycle_stored_frame(evicted);
        }
        if sent_masks.len() == 3 {
            sent_masks.pop_front();
        }
        sent_masks.push_back((frame_id, [0; 32], Instant::now()));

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
                    &profile,
                    &ring,
                    &mut sent_masks,
                    &mut last_peer,
                    &mut pacer,
                )?;
            }
        }
        let expected_tx_packets = if profile.codec.is_prores() {
            stored.packets.len() as u64
        } else {
            profile.total_packets
        };
        if packets == expected_tx_packets {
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
    profile: &StreamProfile,
    ring: &SendRing,
    masks: &mut VecDeque<(u32, [u64; 32], Instant)>,
    last: &mut Instant,
    pacer: &mut Pacer,
) -> io::Result<()> {
    let expected_hello = profile.to_hello();
    let max_nack_age = Duration::from_millis(profile.slice_deadline_ms.saturating_mul(2));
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
            MessageType::HelloAck
                if HelloPayload::decode(p.payload).is_ok_and(|h| h == expected_hello) =>
            {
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
                let nack_res = if profile.codec.is_prores() {
                    NackPayload::decode_up_to(p.payload, profile.packets_per_slice)
                } else {
                    NackPayload::decode(p.payload, profile.packets_per_slice)
                };
                let Ok(mut nack) = nack_res else {
                    continue;
                };
                if nack.slice_id >= profile.slices {
                    continue;
                }
                *last = Instant::now();
                let Some((_, mask, at)) = masks.iter_mut().find(|f| f.0 == nack.frame_id) else {
                    continue;
                };
                if at.elapsed() > max_nack_age {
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
    let mut active_profile = rt.active_profile();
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
                if p.header.msg_type == MessageType::Hello {
                    if let Some(negotiated) = decode_valid_hello(p) {
                        if sid != p.header.session_id {
                            rt.clear();
                            sid = p.header.session_id;
                            active_profile = negotiated.clone();
                            rt.set_active_profile(negotiated.clone());
                            last_complete = None;
                            let mut receiver = Receiver::new(ReceiverConfig {
                                session_id: sid,
                                config_epoch: 1,
                                expected_slices: negotiated.slices,
                                expected_packets_per_slice: negotiated.packets_per_slice,
                                max_datagram_bytes: MAX_UDP,
                                max_frames: 3,
                                slice_deadline: Duration::from_millis(negotiated.slice_deadline_ms),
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
                        send(
                            &s.control,
                            &encode_hello_for(
                                MessageType::HelloAck,
                                sid,
                                active_profile.to_hello(),
                            ),
                        )?;
                    }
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
                    if valid_video_packet_for(packet, sid, &active_profile) {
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
                            let valid_len = if active_profile.codec.is_prores() {
                                !payload.is_empty() && payload.len() <= active_profile.frame_bytes
                            } else {
                                payload.len() == active_profile.frame_bytes
                            };
                            if valid_len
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

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolve the persistent daily-use JSONL log directory.
/// Controlled by `UUELITE_LOG_DIR` (set to `off`/`0`/`none` to disable).
pub fn resolve_log_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("UUELITE_LOG_DIR") {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "off" | "0" | "none" | "false"
            )
        {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA")
            .map(|v| PathBuf::from(v).join("uuElite").join("logs"))
            .or_else(|| Some(std::env::temp_dir().join("uuElite-logs")))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(|v| {
                PathBuf::from(v)
                    .join("Library")
                    .join("Logs")
                    .join("uuElite")
            })
            .or_else(|| Some(std::env::temp_dir().join("uuElite-logs")))
    } else {
        Some(std::env::temp_dir().join("uuElite-logs"))
    }
}

struct SessionLogger {
    path: PathBuf,
    writer: BufWriter<File>,
    lines_since_flush: usize,
}

impl SessionLogger {
    fn open_in(dir: PathBuf, profile: &str) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let unix_s = unix_timestamp_secs();
        let pid = std::process::id();
        let filename = format!("uuelite-{}-{unix_s}-pid{pid}.jsonl", std::env::consts::OS);
        let path = dir.join(filename);
        let file = File::create(&path)?;
        let mut writer = BufWriter::new(file);
        let header = serde_json::json!({
            "schema": 1,
            "event": "session_start",
            "unix_s": unix_s,
            "os": std::env::consts::OS,
            "pid": pid,
            "profile": profile,
            "log_path": path.to_string_lossy(),
        });
        writeln!(writer, "{header}")?;
        writer.flush()?;
        Ok(Self {
            path,
            writer,
            lines_since_flush: 0,
        })
    }

    fn write_line(&mut self, line: &str, force_flush: bool) {
        if writeln!(self.writer, "{line}").is_ok() {
            self.lines_since_flush += 1;
            if force_flush || self.lines_since_flush >= 5 {
                let _ = self.writer.flush();
                self.lines_since_flush = 0;
            }
        }
    }
}

pub fn reporter(rt: Arc<Runtime>, seconds: u64) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let faults = std::env::var("UUELITE_TEST_FAULTS").is_ok_and(|v| v == "1");
        let mut logger = resolve_log_dir().and_then(|dir| {
            let prof = rt.active_profile();
            match SessionLogger::open_in(dir, prof.name) {
                Ok(l) => {
                    let path_str = l.path.to_string_lossy().into_owned();
                    rt.set_log_path(&path_str);
                    println!("session_log_path={path_str}");
                    Some(l)
                }
                Err(e) => {
                    eprintln!("session_log_open_failed: {e}");
                    None
                }
            }
        });
        let mut last_state = String::new();
        let mut last_errors = 0u64;
        let mut step = 0;
        while !rt.quit.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_secs(1));
            let snap = rt.snapshot();
            let line = snap.to_string();
            println!("{line}");
            let cur_state = snap["state"].as_str().unwrap_or("");
            let cur_errors = snap["errors"].as_u64().unwrap_or(0);
            let flush = cur_state != last_state || cur_errors != last_errors;
            if let Some(ref mut l) = logger {
                l.write_line(&line, flush);
            }
            if cur_state != last_state {
                last_state = cur_state.to_string();
            }
            last_errors = cur_errors;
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
        let final_snap = rt.snapshot();
        let final_line = final_snap.to_string();
        println!("{final_line}");
        if let Some(ref mut l) = logger {
            l.write_line(&final_line, true);
            let end_ev = serde_json::json!({
                "schema": 1,
                "event": "session_end",
                "unix_s": unix_timestamp_secs(),
                "elapsed_s": final_snap["elapsed_s"],
                "frames": final_snap["frames"],
                "presented": final_snap["presented"],
                "bytes": final_snap["bytes"],
                "errors": final_snap["errors"],
            });
            l.write_line(&end_ev.to_string(), true);
        }
        rt.workers.fetch_sub(1, Ordering::Release);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_roundtrip_and_reject_mismatch() {
        for prof in StreamProfile::all_supported() {
            let b = encode_hello_for(MessageType::Hello, 42, prof.to_hello());
            let decoded = decode_valid_hello(PacketRef::decode(&b).unwrap()).unwrap();
            assert_eq!(decoded, prof);
            let mut bad = b;
            bad[HEADER_LEN + 5] ^= 1;
            assert!(decode_valid_hello(PacketRef::decode(&bad).unwrap()).is_none());
        }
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
        let prof = StreamProfile::p4_4k144_12bpp();
        assert_eq!(prof.frame_bytes, 12_441_600);
        assert_eq!(prof.total_packets, 800);
        for slice_id in [0u8, 16u8, 31u8] {
            let mut packed = PackedFrameBuffer::default();
            let slice_len = prof.slice_bytes(slice_id);
            packetize_slice_into(
                SliceMetadata {
                    frame_id: 1,
                    session_id: 42,
                    config_epoch: 1,
                    slice_id,
                    now_us: 0,
                },
                &vec![0; slice_len],
                PacketizerConfig::default(),
                &mut packed,
            )
            .unwrap();
            for range in &packed.ranges {
                let bytes = &packed.datagrams[range.2..range.3];
                assert!(valid_video_packet_for(
                    PacketRef::decode(bytes).unwrap(),
                    42,
                    &prof
                ));
                assert!(!valid_video_packet_for(
                    PacketRef::decode(bytes).unwrap(),
                    41,
                    &prof
                ));
                let mut changed = bytes.to_vec();
                changed[13] = 2;
                assert!(!valid_video_packet_for(
                    PacketRef::decode(&changed).unwrap(),
                    42,
                    &prof
                ));
            }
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
        assert!(rt.pool.lock().unwrap().len() <= 4);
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

    #[test]
    fn prepacked_12bpp_tx_pipeline_roundtrips_and_recycles() {
        let prof = StreamProfile::p4_1080p60_12bpp();
        let rt = Runtime::new_with_profile(true, prof.clone());
        let mut ranges = Vec::new();
        let encoded = vec![0x5Au8; prof.frame_bytes];
        rt.publish_encoded_slices(&prof, 9, Instant::now(), &encoded, &mut ranges)
            .unwrap();
        let tx = rt.take_tx_wait(Duration::from_millis(50)).unwrap();
        assert_eq!(tx.session, 9);
        assert_eq!(tx.stored.packets.len() as u64, prof.total_packets);
        rt.recycle_stored_frame(tx.stored);
        assert_eq!(rt.packed_pool.lock().unwrap().len(), 1);
    }

    #[test]
    fn session_logger_writes_start_and_snapshot_lines() {
        let dir = std::env::temp_dir().join(format!(
            "uuelite-logger-test-{}-{}",
            std::process::id(),
            unix_timestamp_secs()
        ));
        let mut logger = SessionLogger::open_in(dir.clone(), "4k144-12bpp").unwrap();
        let rt = Runtime::new_with_profile(true, StreamProfile::p4_4k144_12bpp());
        rt.set_log_path(logger.path.to_string_lossy());
        let snap = rt.snapshot();
        logger.write_line(&snap.to_string(), true);
        let content = fs::read_to_string(&logger.path).unwrap();
        let lines: Vec<serde_json::Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["event"], "session_start");
        assert_eq!(lines[0]["profile"], "4k144-12bpp");
        assert_eq!(lines[1]["profile"], "4k144-12bpp");
        assert_eq!(lines[1]["log_path"], logger.path.to_string_lossy().as_ref());
        let _ = fs::remove_dir_all(&dir);
    }
}
