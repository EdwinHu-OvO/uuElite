//! Platform-independent session, pacing, packetization, and bounded recovery.

use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;
use std::time::{Duration, Instant};

use stream_protocol::{
    DecodeError, FrameMetaPayload, MessageType, NackPayload, PacketHeader, PacketRef,
    FLAG_PARTIAL_FRAME, HEADER_LEN, MAX_SLICE_PACKETS,
};

pub const MAX_RETAINED_FRAMES: usize = 3;

/// Full active-slice bitmask for `expected_slices` (`1..=32`).
#[inline]
pub const fn full_slice_mask(expected_slices: u8) -> u32 {
    if expected_slices >= 32 {
        u32::MAX
    } else if expected_slices == 0 {
        0
    } else {
        (1u32 << expected_slices) - 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Idle,
    Connecting,
    Negotiating,
    Streaming,
    Degraded,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    InvalidTransition,
    WrongSession,
    OldConfigEpoch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMachine {
    state: SessionState,
    session_id: u32,
    config_epoch: u16,
}

impl SessionMachine {
    pub const fn new() -> Self {
        Self {
            state: SessionState::Idle,
            session_id: 0,
            config_epoch: 0,
        }
    }
    pub const fn state(self) -> SessionState {
        self.state
    }
    pub const fn session_id(self) -> u32 {
        self.session_id
    }
    pub const fn config_epoch(self) -> u16 {
        self.config_epoch
    }
    pub fn connect(&mut self, session_id: u32) -> Result<(), SessionError> {
        if self.state != SessionState::Idle && self.state != SessionState::Stopped {
            return Err(SessionError::InvalidTransition);
        }
        self.session_id = session_id;
        self.config_epoch = 0;
        self.state = SessionState::Connecting;
        Ok(())
    }
    pub fn begin_negotiation(&mut self) -> Result<(), SessionError> {
        if self.state != SessionState::Connecting {
            return Err(SessionError::InvalidTransition);
        }
        self.state = SessionState::Negotiating;
        Ok(())
    }
    pub fn accept_config(&mut self, epoch: u16) -> Result<(), SessionError> {
        if self.state != SessionState::Negotiating && self.state != SessionState::Streaming {
            return Err(SessionError::InvalidTransition);
        }
        if epoch < self.config_epoch {
            return Err(SessionError::OldConfigEpoch);
        }
        self.config_epoch = epoch;
        self.state = SessionState::Streaming;
        Ok(())
    }
    pub fn degrade(&mut self) -> Result<(), SessionError> {
        if self.state != SessionState::Streaming {
            return Err(SessionError::InvalidTransition);
        }
        self.state = SessionState::Degraded;
        Ok(())
    }
    pub fn stop(&mut self) {
        self.state = SessionState::Stopped;
    }
    pub fn validate_packet(&self, session_id: u32, config_epoch: u16) -> Result<(), SessionError> {
        if session_id != self.session_id {
            return Err(SessionError::WrongSession);
        }
        if config_epoch < self.config_epoch {
            return Err(SessionError::OldConfigEpoch);
        }
        Ok(())
    }
}
impl Default for SessionMachine {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketizerConfig {
    pub max_udp_payload: u16,
}
impl Default for PacketizerConfig {
    fn default() -> Self {
        Self {
            max_udp_payload: stream_protocol::DEFAULT_MAX_UDP_PAYLOAD,
        }
    }
}
impl PacketizerConfig {
    pub fn payload_capacity(self) -> Result<usize, PacketizeError> {
        let capacity = usize::from(self.max_udp_payload)
            .checked_sub(HEADER_LEN)
            .ok_or(PacketizeError::DatagramTooSmall)?;
        if capacity == 0 {
            Err(PacketizeError::DatagramTooSmall)
        } else {
            Ok(capacity)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketizeError {
    DatagramTooSmall,
    TooManyPackets,
    Header(stream_protocol::EncodeError),
}

#[derive(Debug, Clone)]
pub struct OutgoingPacket {
    pub frame_id: u32,
    pub slice_id: u8,
    pub pkt_idx: u8,
    pub bytes: PacketBytes,
}

#[derive(Debug, Clone)]
pub struct PacketBytes {
    storage: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}

impl PacketBytes {
    fn new(storage: Arc<Vec<u8>>, start: usize, end: usize) -> Self {
        Self {
            storage,
            start,
            end,
        }
    }
    pub fn len(&self) -> usize {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

impl AsRef<[u8]> for PacketBytes {
    fn as_ref(&self) -> &[u8] {
        &self.storage[self.start..self.end]
    }
}

impl Deref for PacketBytes {
    type Target = [u8];
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceMetadata {
    pub frame_id: u32,
    pub session_id: u32,
    pub config_epoch: u16,
    pub slice_id: u8,
    pub now_us: u64,
}

#[derive(Debug, Default)]
pub struct PackedFrameBuffer {
    pub datagrams: Vec<u8>,
    pub ranges: Vec<(u8, u8, usize, usize)>,
}

impl PackedFrameBuffer {
    pub fn with_capacity(datagram_bytes: usize, packet_count: usize) -> Self {
        Self {
            datagrams: Vec::with_capacity(datagram_bytes),
            ranges: Vec::with_capacity(packet_count),
        }
    }

    pub fn clear(&mut self) {
        self.datagrams.clear();
        self.ranges.clear();
    }
}

pub fn packetize_slice_into(
    meta: SliceMetadata,
    data: &[u8],
    config: PacketizerConfig,
    out: &mut PackedFrameBuffer,
) -> Result<(), PacketizeError> {
    let capacity = config.payload_capacity()?;
    let packet_count = data.len().div_ceil(capacity);
    if packet_count == 0 {
        return Ok(());
    }
    if packet_count > usize::from(MAX_SLICE_PACKETS) {
        return Err(PacketizeError::TooManyPackets);
    }
    let count = packet_count as u8;
    for (index, chunk) in data.chunks(capacity).enumerate() {
        let header = PacketHeader {
            msg_type: MessageType::VideoData,
            flags: 0,
            session_id: meta.session_id,
            config_epoch: meta.config_epoch,
            payload_len: u16::try_from(chunk.len()).map_err(|_| {
                PacketizeError::Header(stream_protocol::EncodeError::PayloadTooLarge)
            })?,
            frame_id: meta.frame_id,
            slice_id: meta.slice_id,
            pkt_idx: index as u8,
            slice_pkt_count: count,
            tx_timestamp_us: meta.now_us,
        };
        let start = out.datagrams.len();
        out.datagrams.resize(start + HEADER_LEN, 0);
        header
            .encode(&mut out.datagrams[start..start + HEADER_LEN])
            .map_err(PacketizeError::Header)?;
        out.datagrams.extend_from_slice(chunk);
        out.ranges
            .push((meta.slice_id, index as u8, start, out.datagrams.len()));
    }
    Ok(())
}

pub fn packetize_slice(
    frame_id: u32,
    session_id: u32,
    config_epoch: u16,
    slice_id: u8,
    data: &[u8],
    now_us: u64,
    config: PacketizerConfig,
) -> Result<Vec<OutgoingPacket>, PacketizeError> {
    let capacity = config.payload_capacity()?;
    let packet_count = data.len().div_ceil(capacity);
    if packet_count == 0 {
        return Ok(Vec::new());
    }
    let mut packed =
        PackedFrameBuffer::with_capacity(data.len() + packet_count * HEADER_LEN, packet_count);
    packetize_slice_into(
        SliceMetadata {
            frame_id,
            session_id,
            config_epoch,
            slice_id,
            now_us,
        },
        data,
        config,
        &mut packed,
    )?;
    let shared = Arc::new(packed.datagrams);
    let packets = packed
        .ranges
        .into_iter()
        .map(|(_, pkt_idx, start, end)| OutgoingPacket {
            frame_id,
            slice_id,
            pkt_idx,
            bytes: PacketBytes::new(Arc::clone(&shared), start, end),
        })
        .collect();
    Ok(packets)
}

#[derive(Debug, Clone)]
pub struct StoredFrame {
    pub frame_id: u32,
    pub packets: Vec<OutgoingPacket>,
    slice_lookup: Vec<[u32; MAX_SLICE_PACKETS as usize]>,
}

impl StoredFrame {
    pub fn new(frame_id: u32, packets: Vec<OutgoingPacket>) -> Self {
        let slice_slots = packets
            .iter()
            .map(|packet| usize::from(packet.slice_id) + 1)
            .max()
            .unwrap_or(0);
        let mut slice_lookup = vec![[u32::MAX; MAX_SLICE_PACKETS as usize]; slice_slots];
        for (index, packet) in packets.iter().enumerate() {
            if let Ok(packed_index) = u32::try_from(index) {
                if packed_index != u32::MAX && packet.pkt_idx < MAX_SLICE_PACKETS {
                    slice_lookup[usize::from(packet.slice_id)][usize::from(packet.pkt_idx)] =
                        packed_index;
                }
            }
        }
        Self {
            frame_id,
            packets,
            slice_lookup,
        }
    }

    pub fn from_packed_buffer(
        frame_id: u32,
        storage: Vec<u8>,
        ranges: &[(u8, u8, usize, usize)],
    ) -> Self {
        let shared = Arc::new(storage);
        let packets = ranges
            .iter()
            .map(|&(slice_id, pkt_idx, start, end)| OutgoingPacket {
                frame_id,
                slice_id,
                pkt_idx,
                bytes: PacketBytes::new(Arc::clone(&shared), start, end),
            })
            .collect();
        Self::new(frame_id, packets)
    }

    pub fn into_shared_storage(mut self) -> Option<Vec<u8>> {
        let storage = self.packets.pop()?.bytes.storage;
        self.packets.clear();
        Arc::try_unwrap(storage).ok()
    }
}

#[derive(Debug, Default)]
pub struct SendRing {
    frames: VecDeque<Arc<StoredFrame>>,
}
impl SendRing {
    pub fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(MAX_RETAINED_FRAMES),
        }
    }
    pub fn insert(&mut self, frame: StoredFrame) {
        let _ = self.insert_arc(Arc::new(frame));
    }
    pub fn insert_arc(&mut self, frame: Arc<StoredFrame>) -> Option<Arc<StoredFrame>> {
        if let Some(existing) = self
            .frames
            .iter()
            .position(|item| item.frame_id == frame.frame_id)
        {
            self.frames.remove(existing);
        }
        let evicted = if self.frames.len() == MAX_RETAINED_FRAMES {
            self.frames.pop_front()
        } else {
            None
        };
        self.frames.push_back(frame);
        evicted
    }
    pub fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
    pub fn find(&self, frame_id: u32, slice_id: u8, pkt_idx: u8) -> Option<&[u8]> {
        if pkt_idx >= MAX_SLICE_PACKETS {
            return None;
        }
        self.frames
            .iter()
            .find(|frame| frame.frame_id == frame_id)
            .and_then(|frame| {
                let row = frame.slice_lookup.get(usize::from(slice_id))?;
                let index = row[usize::from(pkt_idx)];
                if index == u32::MAX {
                    None
                } else {
                    frame.packets.get(index as usize)
                }
            })
            .map(|packet| packet.bytes.as_ref())
    }
    pub fn retransmit(&self, nack: NackPayload) -> Vec<Vec<u8>> {
        if !self
            .frames
            .iter()
            .any(|frame| frame.frame_id == nack.frame_id)
        {
            return Vec::new();
        }
        (0..MAX_SLICE_PACKETS)
            .filter(|pkt_idx| (nack.missing_mask & (1u64 << pkt_idx)) != 0)
            .filter(|pkt_idx| *pkt_idx < nack.slice_pkt_count)
            .filter_map(|pkt_idx| self.find(nack.frame_id, nack.slice_id, pkt_idx))
            .map(|packet| {
                let mut retransmission = packet.to_vec();
                retransmission[6..8]
                    .copy_from_slice(&stream_protocol::FLAG_RETRANSMISSION.to_be_bytes());
                retransmission
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacerDecision {
    pub send_at: Instant,
    pub reset: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct Pacer {
    bytes_per_second: u64,
    max_catchup: Duration,
    next_send_at: Option<Instant>,
}
impl Pacer {
    pub fn new(bytes_per_second: u64, max_catchup_us: u64) -> Self {
        Self {
            bytes_per_second,
            max_catchup: Duration::from_micros(max_catchup_us),
            next_send_at: None,
        }
    }
    pub fn schedule(&mut self, now: Instant, packet_bytes: usize) -> PacerDecision {
        let interval = if self.bytes_per_second == 0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(packet_bytes as f64 / self.bytes_per_second as f64)
        };
        let Some(previous) = self.next_send_at else {
            self.next_send_at = Some(now + interval);
            return PacerDecision {
                send_at: now,
                reset: false,
            };
        };
        if now > previous + self.max_catchup {
            self.next_send_at = Some(now + interval);
            return PacerDecision {
                send_at: now,
                reset: true,
            };
        }
        let send_at = previous.max(now);
        self.next_send_at = Some(previous + interval);
        PacerDecision {
            send_at,
            reset: false,
        }
    }
    pub fn reset(&mut self) {
        self.next_send_at = None;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ReceiverConfig {
    pub session_id: u32,
    pub config_epoch: u16,
    pub expected_slices: u8,
    pub expected_packets_per_slice: u8,
    pub max_datagram_bytes: usize,
    pub max_frames: usize,
    pub slice_deadline: Duration,
    pub round_trip: Duration,
}
impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            session_id: 0,
            config_epoch: 0,
            expected_slices: 1,
            expected_packets_per_slice: 25,
            max_datagram_bytes: usize::from(stream_protocol::DEFAULT_MAX_UDP_PAYLOAD),
            max_frames: MAX_RETAINED_FRAMES,
            slice_deadline: Duration::from_millis(8),
            round_trip: Duration::from_micros(200),
        }
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub struct ReceiverStats {
    pub accepted_packets: u64,
    pub duplicate_packets: u64,
    pub parse_errors: u64,
    pub stale_packets: u64,
    pub nacks_sent: u64,
    pub nack_requested_packets: u64,
    pub nack_recovered_packets: u64,
    pub recovered_slices: u64,
    pub nack_recovered_slices: u64,
    pub completed_frames: u64,
    pub expired_frames: u64,
}

#[derive(Debug)]
struct SliceSlot {
    packet_count: u8,
    received_mask: u64,
    packet_lens: [u16; MAX_SLICE_PACKETS as usize],
    first_seen: Option<Instant>,
    last_seen: Option<Instant>,
    passed_at: Option<Instant>,
    nack_sent: bool,
    nack_missing_mask: u64,
    retransmitted_mask: u64,
    completed: bool,
}
impl SliceSlot {
    fn empty() -> Self {
        Self {
            packet_count: 0,
            received_mask: 0,
            packet_lens: [0; MAX_SLICE_PACKETS as usize],
            first_seen: None,
            last_seen: None,
            passed_at: None,
            nack_sent: false,
            nack_missing_mask: 0,
            retransmitted_mask: 0,
            completed: false,
        }
    }
    fn reset(&mut self) {
        self.packet_count = 0;
        self.received_mask = 0;
        self.first_seen = None;
        self.last_seen = None;
        self.passed_at = None;
        self.nack_sent = false;
        self.nack_missing_mask = 0;
        self.retransmitted_mask = 0;
        self.completed = false;
    }
    fn full_mask(packet_count: u8) -> u64 {
        if packet_count == 64 {
            u64::MAX
        } else {
            (1u64 << packet_count) - 1
        }
    }
    fn complete(&self) -> bool {
        self.packet_count != 0 && self.received_mask == Self::full_mask(self.packet_count)
    }
    fn missing_mask(&self, fallback_packet_count: u8) -> u64 {
        let count = if self.packet_count == 0 {
            fallback_packet_count
        } else {
            self.packet_count
        };
        !self.received_mask & Self::full_mask(count)
    }
}
#[derive(Debug)]
struct FrameSlot {
    frame_id: u32,
    deadline: Instant,
    highest_slice_seen: Option<u8>,
    highest_slice_pkt_count: u8,
    expected_slice_mask: u32,
    completed_slice_mask: u32,
    has_meta: bool,
    is_partial: bool,
    slices: Vec<SliceSlot>,
    staging: Vec<u8>,
}
impl FrameSlot {
    fn new(
        frame_id: u32,
        deadline: Instant,
        expected_slices: u8,
        expected_packets_per_slice: u8,
        slot_stride: usize,
    ) -> Self {
        let total_bytes =
            usize::from(expected_slices) * usize::from(expected_packets_per_slice) * slot_stride;
        Self {
            frame_id,
            deadline,
            highest_slice_seen: None,
            highest_slice_pkt_count: 0,
            expected_slice_mask: full_slice_mask(expected_slices),
            completed_slice_mask: 0,
            has_meta: false,
            is_partial: false,
            slices: (0..usize::from(expected_slices))
                .map(|_| SliceSlot::empty())
                .collect(),
            staging: vec![0u8; total_bytes],
        }
    }
    fn reset(&mut self, frame_id: u32, deadline: Instant, expected_slices: u8) {
        self.frame_id = frame_id;
        self.deadline = deadline;
        self.highest_slice_seen = None;
        self.highest_slice_pkt_count = 0;
        self.expected_slice_mask = full_slice_mask(expected_slices);
        self.completed_slice_mask = 0;
        self.has_meta = false;
        self.is_partial = false;
        for slice in &mut self.slices {
            slice.reset();
        }
    }
    fn ready_to_complete(&self) -> bool {
        if self.is_partial && !self.has_meta {
            return false;
        }
        self.expected_slice_mask != 0
            && (self.completed_slice_mask & self.expected_slice_mask) == self.expected_slice_mask
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum ReceiveEvent {
    Accepted,
    Duplicate,
    Ignored,
    Nack(NackPayload),
    FrameComplete {
        frame_id: u32,
        slice_mask: u32,
        payload: Vec<u8>,
    },
}
#[derive(Debug)]
pub struct Receiver {
    config: ReceiverConfig,
    slot_stride: usize,
    slots: Vec<FrameSlot>,
    free_slots: Vec<FrameSlot>,
    free_payloads: Vec<Vec<u8>>,
    stats: ReceiverStats,
    newest_frame_id: Option<u32>,
    newest_frame_packets: u16,
}
impl Receiver {
    pub fn new(mut config: ReceiverConfig) -> Self {
        config.max_frames = config.max_frames.clamp(1, MAX_RETAINED_FRAMES);
        config.expected_slices = config.expected_slices.clamp(1, 64);
        config.expected_packets_per_slice = config
            .expected_packets_per_slice
            .clamp(1, MAX_SLICE_PACKETS);
        config.max_datagram_bytes = config.max_datagram_bytes.clamp(HEADER_LEN + 1, 65_535);
        let slot_stride = config.max_datagram_bytes - HEADER_LEN;
        Self {
            slots: Vec::with_capacity(config.max_frames),
            free_slots: Vec::with_capacity(config.max_frames),
            free_payloads: Vec::with_capacity(config.max_frames + 1),
            slot_stride,
            config,
            stats: ReceiverStats::default(),
            newest_frame_id: None,
            newest_frame_packets: 0,
        }
    }
    pub const fn stats(&self) -> ReceiverStats {
        self.stats
    }
    /// Reserve the bounded staging and output pools before live traffic starts.
    /// This avoids late allocation when a rare delayed frame overlaps another.
    pub fn preallocate_buffers(&mut self) {
        while self.slots.len() + self.free_slots.len() < self.config.max_frames {
            self.free_slots.push(FrameSlot::new(
                0,
                Instant::now(),
                self.config.expected_slices,
                self.config.expected_packets_per_slice,
                self.slot_stride,
            ));
        }
        let bytes = usize::from(self.config.expected_slices)
            * usize::from(self.config.expected_packets_per_slice)
            * self.slot_stride;
        while self.free_payloads.len() < self.config.max_frames + 1 {
            self.free_payloads.push(Vec::with_capacity(bytes));
        }
    }
    pub fn recycle_frame_buffer(&mut self, mut payload: Vec<u8>) {
        if self.free_payloads.len() <= self.config.max_frames {
            payload.clear();
            self.free_payloads.push(payload);
        }
    }
    pub fn on_datagram(&mut self, datagram: &[u8], now: Instant) -> ReceiveEvent {
        if datagram.len() > self.config.max_datagram_bytes {
            self.stats.parse_errors += 1;
            return ReceiveEvent::Ignored;
        }
        let packet = match PacketRef::decode(datagram) {
            Ok(packet) => packet,
            Err(_) => {
                self.stats.parse_errors += 1;
                return ReceiveEvent::Ignored;
            }
        };
        self.on_packet(packet, now)
    }
    fn allocate_or_find_slot(&mut self, frame_id: u32, now: Instant) -> Option<usize> {
        let frame_is_active = self.slots.iter().any(|slot| slot.frame_id == frame_id);
        if let Some(newest) = self.newest_frame_id {
            if !frame_is_active && !is_newer(frame_id, newest) {
                self.stats.stale_packets += 1;
                return None;
            }
            if is_newer(frame_id, newest) {
                self.newest_frame_id = Some(frame_id);
                self.newest_frame_packets = 1;
            } else if frame_id == newest {
                self.newest_frame_packets = self.newest_frame_packets.saturating_add(1);
            }
        } else {
            self.newest_frame_id = Some(frame_id);
            self.newest_frame_packets = 1;
        }
        match self.slots.iter().position(|slot| slot.frame_id == frame_id) {
            Some(index) => Some(index),
            None => {
                let deadline = now + self.config.slice_deadline;
                if self.slots.len() < self.config.max_frames {
                    let slot = match self.free_slots.pop() {
                        Some(mut reused) => {
                            reused.reset(frame_id, deadline, self.config.expected_slices);
                            reused
                        }
                        None => FrameSlot::new(
                            frame_id,
                            deadline,
                            self.config.expected_slices,
                            self.config.expected_packets_per_slice,
                            self.slot_stride,
                        ),
                    };
                    self.slots.push(slot);
                    Some(self.slots.len() - 1)
                } else if let Some(index) = self.oldest_slot(frame_id) {
                    self.stats.expired_frames += 1;
                    self.slots[index].reset(frame_id, deadline, self.config.expected_slices);
                    Some(index)
                } else {
                    self.stats.stale_packets += 1;
                    None
                }
            }
        }
    }

    fn complete_slot(&mut self, frame_index: usize) -> ReceiveEvent {
        let slot = &self.slots[frame_index];
        let slice_mask = slot.expected_slice_mask;
        let total_bytes: usize = slot
            .slices
            .iter()
            .enumerate()
            .filter(|&(s_idx, _)| (slice_mask & (1u32 << s_idx)) != 0)
            .map(|(_, s)| {
                s.packet_lens[..usize::from(s.packet_count)]
                    .iter()
                    .map(|&len| usize::from(len))
                    .sum::<usize>()
            })
            .sum();
        let mut frame_payload = self
            .free_payloads
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(total_bytes));
        frame_payload.clear();
        if frame_payload.capacity() < total_bytes {
            frame_payload.reserve(total_bytes - frame_payload.capacity());
        }
        let pkts_per_slice = usize::from(self.config.expected_packets_per_slice);
        for (s_idx, s) in slot.slices.iter().enumerate() {
            if (slice_mask & (1u32 << s_idx)) == 0 {
                continue;
            }
            let slice_base = s_idx * pkts_per_slice;
            for (p_idx, &packet_len) in s
                .packet_lens
                .iter()
                .take(usize::from(s.packet_count))
                .enumerate()
            {
                let len = usize::from(packet_len);
                let start = (slice_base + p_idx) * self.slot_stride;
                frame_payload.extend_from_slice(&slot.staging[start..start + len]);
            }
        }
        let frame_id = slot.frame_id;
        let completed_slot = self.slots.swap_remove(frame_index);
        if self.free_slots.len() < self.config.max_frames {
            self.free_slots.push(completed_slot);
        }
        self.stats.completed_frames += 1;
        ReceiveEvent::FrameComplete {
            frame_id,
            slice_mask,
            payload: frame_payload,
        }
    }

    /// Process an already-decoded packet without decoding its header a second time.
    pub fn on_packet(&mut self, packet: PacketRef<'_>, now: Instant) -> ReceiveEvent {
        let header = packet.header;
        if header.session_id != self.config.session_id
            || header.config_epoch < self.config.config_epoch
        {
            self.stats.stale_packets += 1;
            return ReceiveEvent::Ignored;
        }
        if header.msg_type == MessageType::FrameMeta {
            let Ok(meta) = FrameMetaPayload::decode(packet.payload) else {
                self.stats.parse_errors += 1;
                return ReceiveEvent::Ignored;
            };
            let full_mask = full_slice_mask(self.config.expected_slices);
            if meta.slice_mask == 0 || (meta.slice_mask & !full_mask) != 0 {
                self.stats.parse_errors += 1;
                return ReceiveEvent::Ignored;
            }
            let Some(frame_index) = self.allocate_or_find_slot(meta.frame_id, now) else {
                return ReceiveEvent::Ignored;
            };
            let slot = &mut self.slots[frame_index];
            slot.expected_slice_mask = meta.slice_mask;
            slot.has_meta = true;
            slot.is_partial = meta.slice_mask != full_mask;
            let new_deadline = now + self.config.slice_deadline;
            if new_deadline > slot.deadline {
                slot.deadline = new_deadline;
            }
            if slot.ready_to_complete() {
                return self.complete_slot(frame_index);
            }
            return ReceiveEvent::Accepted;
        }
        if header.msg_type != MessageType::VideoData
            || header.pkt_idx >= header.slice_pkt_count
            || header.slice_pkt_count > self.config.expected_packets_per_slice
            || header.slice_id >= self.config.expected_slices
            || packet.payload.len() > self.slot_stride
        {
            self.stats.parse_errors += 1;
            return ReceiveEvent::Ignored;
        }
        let Some(frame_index) = self.allocate_or_find_slot(header.frame_id, now) else {
            return ReceiveEvent::Ignored;
        };
        let slot = &mut self.slots[frame_index];
        if header.flags & FLAG_PARTIAL_FRAME != 0 {
            slot.is_partial = true;
        }
        let slice_idx = usize::from(header.slice_id);
        let pkt_idx = usize::from(header.pkt_idx);
        let slice = &mut slot.slices[slice_idx];
        if slice.packet_count == 0 {
            slice.packet_count = header.slice_pkt_count;
        } else if slice.packet_count != header.slice_pkt_count {
            self.stats.parse_errors += 1;
            return ReceiveEvent::Ignored;
        }
        let bit = 1u64 << header.pkt_idx;
        if slice.received_mask & bit != 0 {
            self.stats.duplicate_packets += 1;
            return ReceiveEvent::Duplicate;
        }
        let retransmission = header.flags & stream_protocol::FLAG_RETRANSMISSION != 0;
        let recovered_nack_packet =
            retransmission && slice.nack_sent && slice.nack_missing_mask & bit != 0;
        slice.received_mask |= bit;
        slice.packet_lens[pkt_idx] = packet.payload.len() as u16;
        slice.first_seen.get_or_insert(now);
        slice.last_seen = Some(now);
        if retransmission {
            slice.retransmitted_mask |= bit;
        }
        let offset = (slice_idx * usize::from(self.config.expected_packets_per_slice) + pkt_idx)
            * self.slot_stride;
        slot.staging[offset..offset + packet.payload.len()].copy_from_slice(packet.payload);

        let new_deadline = now + self.config.slice_deadline;
        if new_deadline > slot.deadline {
            slot.deadline = new_deadline;
        }
        match slot.highest_slice_seen {
            None => {
                slot.highest_slice_seen = Some(header.slice_id);
                slot.highest_slice_pkt_count = 1;
            }
            Some(highest) if header.slice_id > highest => {
                slot.highest_slice_seen = Some(header.slice_id);
                slot.highest_slice_pkt_count = 1;
            }
            Some(highest) if header.slice_id == highest => {
                slot.highest_slice_pkt_count = slot.highest_slice_pkt_count.saturating_add(1);
            }
            Some(_) => {}
        }

        self.stats.accepted_packets += 1;
        if recovered_nack_packet {
            self.stats.nack_recovered_packets += 1;
        }
        if !slice.complete() {
            return ReceiveEvent::Accepted;
        }
        slice.completed = true;
        if slice_idx < 32 {
            slot.completed_slice_mask |= 1u32 << slice_idx;
        }
        self.stats.recovered_slices += 1;
        if slice.nack_sent && slice.retransmitted_mask & slice.nack_missing_mask != 0 {
            self.stats.nack_recovered_slices += 1;
        }
        if slot.ready_to_complete() {
            return self.complete_slot(frame_index);
        }
        ReceiveEvent::Accepted
    }
    pub fn poll_nacks(&mut self, now: Instant) -> Vec<NackPayload> {
        let reorder_grace = self.config.round_trip / 4;
        let idle_timeout = self.config.round_trip;
        let newest_frame_id = self.newest_frame_id;
        let newest_frame_packets = self.newest_frame_packets;
        let mut nacks = Vec::new();
        for frame in &mut self.slots {
            if now >= frame.deadline
                || frame.deadline.saturating_duration_since(now) <= self.config.round_trip * 2
            {
                continue;
            }
            let newer_frame_arrived =
                newest_frame_id.is_some_and(|newest| is_newer(newest, frame.frame_id));
            let highest_slice_seen = frame.highest_slice_seen;
            let highest_slice_pkt_count = frame.highest_slice_pkt_count;
            let expected_mask = frame.expected_slice_mask;
            let partial_without_meta = frame.is_partial && !frame.has_meta;
            for (slice_idx, slice) in frame.slices.iter_mut().enumerate() {
                if slice.completed || slice.nack_sent {
                    continue;
                }
                if slice_idx < 32 && (expected_mask & (1u32 << slice_idx)) == 0 {
                    continue;
                }
                if partial_without_meta && slice.first_seen.is_none() {
                    continue;
                }
                if let Some(first_seen) = slice.first_seen {
                    let slice_deadline = first_seen + self.config.slice_deadline;
                    if now >= slice_deadline
                        || slice_deadline.saturating_duration_since(now)
                            <= self.config.round_trip * 2
                    {
                        continue;
                    }
                }
                let slice_id = slice_idx as u8;
                let later_slice_seen = highest_slice_seen.is_some_and(|hi| hi > slice_id);
                let passed = newer_frame_arrived || later_slice_seen;
                let ready = if passed {
                    let passed_at = *slice.passed_at.get_or_insert(now);
                    let passed_by_packets = highest_slice_seen.is_some_and(|hi| {
                        hi > slice_id.saturating_add(1)
                            || (hi == slice_id.saturating_add(1) && highest_slice_pkt_count >= 2)
                    }) || (newer_frame_arrived
                        && newest_frame_packets >= 2);
                    passed_by_packets || now.saturating_duration_since(passed_at) >= reorder_grace
                } else {
                    slice.received_mask != 0
                        && slice
                            .last_seen
                            .is_some_and(|last| now.saturating_duration_since(last) >= idle_timeout)
                };
                if !ready {
                    continue;
                }
                if slice.packet_count == 0 {
                    slice.packet_count = self.config.expected_packets_per_slice;
                }
                let missing_mask = slice.missing_mask(self.config.expected_packets_per_slice);
                if missing_mask == 0 {
                    continue;
                }
                slice.nack_sent = true;
                slice.nack_missing_mask = missing_mask;
                self.stats.nack_requested_packets += u64::from(missing_mask.count_ones());
                nacks.push(NackPayload {
                    frame_id: frame.frame_id,
                    slice_id,
                    slice_pkt_count: slice.packet_count,
                    missing_mask,
                });
            }
        }
        self.stats.nacks_sent += nacks.len() as u64;
        nacks
    }
    pub fn expire(&mut self, now: Instant) {
        let mut index = 0;
        while index < self.slots.len() {
            if self.slots[index].deadline <= now {
                let expired = self.slots.swap_remove(index);
                if self.free_slots.len() < self.config.max_frames {
                    self.free_slots.push(expired);
                }
                self.stats.expired_frames += 1;
            } else {
                index += 1;
            }
        }
    }
    fn oldest_slot(&self, incoming: u32) -> Option<usize> {
        let mut candidate: Option<usize> = None;
        for (index, slot) in self.slots.iter().enumerate() {
            if !is_newer(incoming, slot.frame_id) {
                return None;
            }
            if candidate.is_none_or(|current| is_newer(self.slots[current].frame_id, slot.frame_id))
            {
                candidate = Some(index);
            }
        }
        candidate
    }
}
pub fn is_newer(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000_0000
}
pub fn decode_packet(datagram: &[u8]) -> Result<PacketRef<'_>, DecodeError> {
    PacketRef::decode(datagram)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preallocated_buffers_remain_bounded_and_reuse_after_frames() {
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            config_epoch: 1,
            expected_slices: 1,
            expected_packets_per_slice: 2,
            max_datagram_bytes: 64,
            ..ReceiverConfig::default()
        });
        receiver.preallocate_buffers();
        receiver.preallocate_buffers();
        for id in 1..=100 {
            let data = vec![id as u8; 64];
            let packets = packetize_slice(
                id,
                7,
                1,
                0,
                &data,
                0,
                PacketizerConfig {
                    max_udp_payload: 64,
                },
            )
            .unwrap();
            for p in packets {
                if let ReceiveEvent::FrameComplete { payload, .. } =
                    receiver.on_datagram(p.bytes.as_ref(), Instant::now())
                {
                    assert_eq!(payload, data);
                    receiver.recycle_frame_buffer(payload);
                }
            }
            assert_eq!(receiver.free_slots.len(), 3);
            assert_eq!(receiver.free_payloads.len(), 4);
        }
        assert_eq!(receiver.stats.completed_frames, 100);
    }
    fn packets(frame_id: u32, data: &[u8]) -> Vec<OutgoingPacket> {
        packetize_slice(
            frame_id,
            7,
            1,
            0,
            data,
            0,
            PacketizerConfig {
                max_udp_payload: 40,
            },
        )
        .unwrap()
    }
    #[test]
    fn packetization_and_ring_are_bounded() {
        let mut ring = SendRing::new();
        for frame in 0..4 {
            ring.insert(StoredFrame::new(
                frame,
                packets(frame, b"abcdefghijklmnopqrstuvwxyz"),
            ));
        }
        assert_eq!(ring.len(), 3);
        assert!(ring.find(0, 0, 0).is_none());
        assert_eq!(
            ring.retransmit(NackPayload {
                frame_id: 3,
                slice_id: 0,
                slice_pkt_count: 2,
                missing_mask: 1
            })
            .len(),
            1
        );
    }
    #[test]
    fn receiver_reassembles_out_of_order_and_requests_once() {
        let payload = vec![42; 25];
        let packets = packetize_slice(
            9,
            7,
            1,
            0,
            &payload,
            0,
            PacketizerConfig {
                max_udp_payload: 48,
            },
        )
        .unwrap();
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: 1,
            expected_packets_per_slice: 2,
            slice_deadline: Duration::from_millis(10),
            round_trip: Duration::from_micros(10),
            ..ReceiverConfig::default()
        });
        let start = Instant::now();
        assert_eq!(
            receiver.on_datagram(&packets[1].bytes, start),
            ReceiveEvent::Accepted
        );
        assert_eq!(
            receiver.poll_nacks(start + Duration::from_micros(20)).len(),
            1
        );
        assert_eq!(
            receiver.poll_nacks(start + Duration::from_micros(30)).len(),
            0
        );
        let mut retransmission = packets[0].bytes.to_vec();
        retransmission[6..8].copy_from_slice(&stream_protocol::FLAG_RETRANSMISSION.to_be_bytes());
        assert!(matches!(
            receiver.on_datagram(&retransmission, start + Duration::from_micros(40)),
            ReceiveEvent::FrameComplete { .. }
        ));
        assert_eq!(receiver.stats().nack_recovered_slices, 1);
        assert_eq!(receiver.stats().nack_requested_packets, 1);
        assert_eq!(receiver.stats().nack_recovered_packets, 1);
    }
    #[test]
    fn stale_session_and_wrap_order_are_rejected() {
        let packet = packetize_slice(
            1,
            9,
            1,
            0,
            b"x",
            0,
            PacketizerConfig {
                max_udp_payload: 64,
            },
        )
        .unwrap()
        .remove(0);
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_packets_per_slice: 1,
            ..ReceiverConfig::default()
        });
        assert_eq!(
            receiver.on_datagram(&packet.bytes, Instant::now()),
            ReceiveEvent::Ignored
        );
        assert!(is_newer(0, u32::MAX));
        assert!(!is_newer(u32::MAX, 0));
    }

    #[test]
    fn expired_incomplete_frame_does_not_block_new_frame() {
        let old_packets = packets(10, b"old-data-1234");
        let new_packets = packets(11, b"new-data-1234");
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: 1,
            expected_packets_per_slice: 2,
            max_frames: 1,
            slice_deadline: Duration::from_millis(5),
            ..ReceiverConfig::default()
        });
        let start = Instant::now();
        assert_eq!(
            receiver.on_datagram(&old_packets[0].bytes, start),
            ReceiveEvent::Accepted
        );
        receiver.expire(start + Duration::from_millis(6));
        assert_eq!(
            receiver.on_datagram(&new_packets[0].bytes, start + Duration::from_millis(7)),
            ReceiveEvent::Accepted
        );
        assert_eq!(receiver.stats().expired_frames, 1);
    }

    #[test]
    fn pacer_resets_after_long_scheduler_delay() {
        let base = Instant::now();
        let mut pacer = Pacer::new(1_000_000, 20);
        assert!(!pacer.schedule(base, 100).reset);
        assert!(pacer.schedule(base + Duration::from_millis(1), 100).reset);
    }

    #[test]
    fn pacer_preserves_average_rate_under_small_jitter() {
        let bytes_per_second = 1_845_000_000u64; // 14.76 Gbps
        let packet_bytes = 15_972usize;
        let base = Instant::now();
        let mut pacer = Pacer::new(bytes_per_second, 20);
        let mut now = base;
        let mut resets = 0u32;
        for _ in 0..1_000 {
            let decision = pacer.schedule(now, packet_bytes);
            if decision.reset {
                resets += 1;
            }
            // Simulate 1.5 us spin-loop / syscall overshoot after send_at.
            now = decision.send_at + Duration::from_nanos(1_500);
        }
        assert_eq!(resets, 0);
        let elapsed = now.duration_since(base).as_secs_f64();
        let expected = (1_000 * packet_bytes) as f64 / bytes_per_second as f64;
        assert!(
            (elapsed - expected).abs() / expected < 0.002,
            "elapsed={elapsed:.6}s expected={expected:.6}s"
        );
    }

    #[test]
    fn multi_slice_ordered_arrival_emits_zero_false_nacks_and_completes() {
        let slice_count = 32u8;
        let slice_bytes = 25 * 32;
        let config = PacketizerConfig {
            max_udp_payload: (HEADER_LEN + 32) as u16,
        };
        let mut expected_payload = Vec::with_capacity(usize::from(slice_count) * slice_bytes);
        let mut all_packets = Vec::new();
        for slice_id in 0..slice_count {
            let slice_data = vec![slice_id.wrapping_add(1); slice_bytes];
            expected_payload.extend_from_slice(&slice_data);
            all_packets.extend(packetize_slice(1, 7, 1, slice_id, &slice_data, 0, config).unwrap());
        }
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: slice_count,
            expected_packets_per_slice: 25,
            max_datagram_bytes: usize::from(config.max_udp_payload),
            max_frames: 3,
            slice_deadline: Duration::from_millis(8),
            round_trip: Duration::from_micros(200),
            ..ReceiverConfig::default()
        });
        let start = Instant::now();
        let mut completed_payload = None;
        // 800 packets * 15 us = 12 ms total (> 8 ms single slice_deadline).
        for (i, packet) in all_packets.iter().enumerate() {
            let now = start + Duration::from_micros(i as u64 * 15);
            if let ReceiveEvent::FrameComplete {
                frame_id, payload, ..
            } = receiver.on_datagram(&packet.bytes, now)
            {
                assert_eq!(frame_id, 1);
                completed_payload = Some(payload);
            }
            assert!(
                receiver.poll_nacks(now).is_empty(),
                "unexpected premature NACK at pkt {i}"
            );
            receiver.expire(now);
        }
        let payload = completed_payload.expect("frame must complete");
        assert_eq!(payload, expected_payload);
        assert_eq!(receiver.stats().nacks_sent, 0);
        assert_eq!(receiver.stats().expired_frames, 0);
        assert_eq!(receiver.stats().completed_frames, 1);
        receiver.recycle_frame_buffer(payload);
    }

    #[test]
    fn multi_slice_drops_including_full_slice_and_tail_recover_via_send_ring() {
        let slice_count = 4u8;
        let slice_bytes = 4 * 16;
        let config = PacketizerConfig {
            max_udp_payload: (HEADER_LEN + 16) as u16,
        };
        let mut ring = SendRing::new();
        let mut expected_f1 = Vec::new();
        let mut f1_packets = Vec::new();
        for slice_id in 0..slice_count {
            let data: Vec<u8> = (0..slice_bytes)
                .map(|i| slice_id.wrapping_mul(31).wrapping_add(i as u8))
                .collect();
            expected_f1.extend_from_slice(&data);
            f1_packets.extend(packetize_slice(1, 7, 1, slice_id, &data, 0, config).unwrap());
        }
        let mut f2_packets = Vec::new();
        for slice_id in 0..slice_count {
            let data = vec![0xAA; slice_bytes];
            f2_packets.extend(packetize_slice(2, 7, 1, slice_id, &data, 0, config).unwrap());
        }
        ring.insert(StoredFrame::new(1, f1_packets.clone()));
        ring.insert(StoredFrame::new(2, f2_packets.clone()));

        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: slice_count,
            expected_packets_per_slice: 4,
            max_datagram_bytes: usize::from(config.max_udp_payload),
            max_frames: 3,
            slice_deadline: Duration::from_millis(8),
            round_trip: Duration::from_micros(200),
            ..ReceiverConfig::default()
        });

        let start = Instant::now();
        let mut t = start;
        let mut collected_nacks = Vec::new();
        // Deliver frame 1 with drops:
        // - slice 1: drop pkt 1 & 3
        // - slice 2: drop ALL packets (0..4)
        // - slice 3: drop tail pkt 3
        for pkt in &f1_packets {
            t += Duration::from_micros(10);
            let drop = (pkt.slice_id == 1 && (pkt.pkt_idx == 1 || pkt.pkt_idx == 3))
                || pkt.slice_id == 2
                || (pkt.slice_id == 3 && pkt.pkt_idx == 3);
            if !drop {
                assert_eq!(receiver.on_datagram(&pkt.bytes, t), ReceiveEvent::Accepted);
            }
            collected_nacks.extend(receiver.poll_nacks(t));
        }
        // Deliver first 2 packets of frame 2 to trigger frame 1 tail slice NACK.
        for pkt in &f2_packets[..2] {
            t += Duration::from_micros(10);
            assert_eq!(receiver.on_datagram(&pkt.bytes, t), ReceiveEvent::Accepted);
            collected_nacks.extend(receiver.poll_nacks(t));
        }
        assert_eq!(collected_nacks.len(), 3);
        assert_eq!(collected_nacks[0].slice_id, 1);
        assert_eq!(collected_nacks[0].missing_mask, 0b1010);
        assert_eq!(collected_nacks[1].slice_id, 2);
        assert_eq!(collected_nacks[1].missing_mask, 0b1111);
        assert_eq!(collected_nacks[2].slice_id, 3);
        assert_eq!(collected_nacks[2].missing_mask, 0b1000);

        // Retransmit all requested packets from SendRing.
        let mut completed = None;
        for nack in collected_nacks {
            for retransmit in ring.retransmit(nack) {
                t += Duration::from_micros(10);
                if let ReceiveEvent::FrameComplete {
                    frame_id, payload, ..
                } = receiver.on_datagram(&retransmit, t)
                {
                    assert_eq!(frame_id, 1);
                    completed = Some(payload);
                }
            }
        }
        let payload = completed.expect("frame 1 must complete after NACK recovery");
        assert_eq!(payload, expected_f1);
        assert_eq!(receiver.stats().nacks_sent, 3);
        assert_eq!(receiver.stats().nack_requested_packets, 7);
        assert_eq!(receiver.stats().nack_recovered_packets, 7);
        assert_eq!(receiver.stats().nack_recovered_slices, 3);
    }

    #[test]
    fn frame_eviction_counts_expired_frame() {
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: 1,
            expected_packets_per_slice: 2,
            max_frames: 3,
            slice_deadline: Duration::from_millis(50),
            ..ReceiverConfig::default()
        });
        let start = Instant::now();
        for frame_id in 1..=4 {
            let pkts = packets(frame_id, b"incomplete-frame");
            assert_eq!(
                receiver.on_datagram(
                    &pkts[0].bytes,
                    start + Duration::from_millis(frame_id as u64)
                ),
                ReceiveEvent::Accepted
            );
        }
        assert_eq!(receiver.stats().expired_frames, 1);
        assert_eq!(receiver.stats().completed_frames, 0);
    }

    #[test]
    fn partial_slice_frame_completes_without_nacking_clean_slices() {
        let config = PacketizerConfig {
            max_udp_payload: (HEADER_LEN + 16) as u16,
        };
        let mut receiver = Receiver::new(ReceiverConfig {
            session_id: 7,
            expected_slices: 8,
            expected_packets_per_slice: 2,
            max_datagram_bytes: usize::from(config.max_udp_payload),
            max_frames: 3,
            slice_deadline: Duration::from_millis(8),
            round_trip: Duration::from_micros(200),
            ..ReceiverConfig::default()
        });
        let now = Instant::now();
        let mask = (1u32 << 2) | (1u32 << 5);
        let mut meta_pkt = [0u8; HEADER_LEN + stream_protocol::FRAME_META_LEN];
        let mut mh =
            PacketHeader::new(MessageType::FrameMeta, stream_protocol::FRAME_META_LEN).unwrap();
        mh.session_id = 7;
        mh.config_epoch = 1;
        mh.frame_id = 10;
        mh.encode(&mut meta_pkt).unwrap();
        FrameMetaPayload {
            frame_id: 10,
            slice_mask: mask,
        }
        .encode(&mut meta_pkt[HEADER_LEN..])
        .unwrap();

        let s2_data = [0x22u8; 32];
        let s5_data = [0x55u8; 32];
        let mut s2_pkts = packetize_slice(10, 7, 1, 2, &s2_data, 0, config).unwrap();
        let mut s5_pkts = packetize_slice(10, 7, 1, 5, &s5_data, 0, config).unwrap();
        let mark_partial = |p: &OutgoingPacket| {
            let mut b = p.bytes.to_vec();
            b[6..8].copy_from_slice(&FLAG_PARTIAL_FRAME.to_be_bytes());
            b
        };
        let p2_0 = mark_partial(&s2_pkts.remove(0));
        let p2_1 = mark_partial(&s2_pkts.remove(0));
        let p5_0 = mark_partial(&s5_pkts.remove(0));
        let p5_1 = mark_partial(&s5_pkts.remove(0));

        assert_eq!(receiver.on_datagram(&meta_pkt, now), ReceiveEvent::Accepted);
        assert_eq!(receiver.on_datagram(&p2_0, now), ReceiveEvent::Accepted);
        let t1 = now + Duration::from_micros(60);
        assert_eq!(receiver.on_datagram(&p5_0, t1), ReceiveEvent::Accepted);
        assert_eq!(receiver.on_datagram(&p5_1, t1), ReceiveEvent::Accepted);
        let nacks = receiver.poll_nacks(t1 + Duration::from_micros(60));
        assert_eq!(nacks.len(), 1);
        assert_eq!(nacks[0].slice_id, 2);
        assert_eq!(nacks[0].missing_mask, 0b10);

        let ev = receiver.on_datagram(&p2_1, t1 + Duration::from_micros(120));
        match ev {
            ReceiveEvent::FrameComplete {
                frame_id,
                slice_mask,
                payload,
            } => {
                assert_eq!(frame_id, 10);
                assert_eq!(slice_mask, mask);
                assert_eq!(payload.len(), 64);
                assert_eq!(&payload[..32], &s2_data);
                assert_eq!(&payload[32..], &s5_data);
            }
            other => panic!("expected FrameComplete, got {other:?}"),
        }
    }
}
