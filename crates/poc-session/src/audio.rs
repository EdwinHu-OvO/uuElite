//! Session-scoped audio state, 5 ms framing and bounded playout. No device APIs.
use super::Runtime;
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    Mutex,
};
use stream_protocol::audio::{AudioPacket, Rate, MAX_SAMPLES};

pub const AUDIO_PORT: u16 = 47003;

pub struct AudioState {
    /// Zero disables this side. Windows follows the rate in the wire header.
    pub requested: AtomicU32,
    pub rate: AtomicU32,
    pub source_rate: AtomicU32,
    pub packets: AtomicU64,
    pub dropped: AtomicU64,
    pub revision: AtomicU64,
    error: Mutex<String>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            requested: AtomicU32::new(48_000),
            rate: AtomicU32::new(0),
            source_rate: AtomicU32::new(0),
            packets: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            revision: AtomicU64::new(0),
            error: Mutex::default(),
        }
    }
}

impl AudioState {
    pub fn status(&self, hz: u32, source_hz: u32, error: &str) {
        let mut message = self.error.lock().unwrap();
        let old = self.rate.swap(hz, Ordering::AcqRel);
        let source = self.source_rate.swap(source_hz, Ordering::AcqRel);
        if old != hz || source != source_hz || *message != error {
            error.clone_into(&mut message);
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(super) fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "requested": self.requested.load(Ordering::Acquire),
            "rate": self.rate.load(Ordering::Acquire),
            "source_rate": self.source_rate.load(Ordering::Relaxed),
            "packets": self.packets.load(Ordering::Relaxed),
            "dropped": self.dropped.load(Ordering::Relaxed),
            "error": *self.error.lock().unwrap(),
        })
    }
}

impl Runtime {
    pub fn audio_session(&self) -> Option<(u32, Rate)> {
        if self.is_usb() {
            return None;
        }
        Some((
            self.active_session()?,
            Rate::from_hz(self.audio.requested.load(Ordering::Acquire))?,
        ))
    }
}

/// Accumulate stereo frames across arbitrary HAL buffer boundaries. The HAL normally
/// supplies the requested rate. Keep a rational phase for devices using another rate.
pub struct Packetizer {
    source: u32,
    rate: Rate,
    phase: u32,
    previous: Option<[f32; 2]>,
    samples: [i16; MAX_SAMPLES],
    used: usize,
}

impl Packetizer {
    pub fn new(source: u32, rate: Rate) -> Self {
        assert!((8000..=384000).contains(&source));
        Self {
            source,
            rate,
            phase: 0,
            previous: None,
            samples: [0; MAX_SAMPLES],
            used: 0,
        }
    }

    pub fn push(&mut self, frames: &[[f32; 2]], mut emit: impl FnMut(&[i16])) {
        let target = self.rate as u32;
        for &frame in frames {
            let prev = self.previous.replace(frame).unwrap_or(frame);
            self.phase += target;
            while self.phase >= self.source {
                self.phase -= self.source;
                let weight = self.phase as f32 / target as f32;
                for c in 0..2 {
                    let sample = frame[c] + (prev[c] - frame[c]) * weight;
                    self.samples[self.used] = (sample * 32768.).round() as i16;
                    self.used += 1;
                }
                if self.used == self.rate.frames() * 2 {
                    emit(&self.samples[..self.used]);
                    self.used = 0;
                }
            }
        }
    }
}

const SLOTS: usize = 12;
const PREBUFFER: usize = 3;

/// At most 60 ms, including any gaps. Unfilled slots become silence only when due.
pub struct Playout {
    pub rate: Rate,
    next: Option<u32>,
    pending: std::collections::VecDeque<Option<[i16; MAX_SAMPLES]>>,
    offset: usize,
    playing: bool,
}

impl Playout {
    pub fn new(rate: Rate) -> Self {
        Self {
            rate,
            next: None,
            pending: std::collections::VecDeque::with_capacity(SLOTS),
            offset: 0,
            playing: false,
        }
    }

    pub fn push(&mut self, packet: &AudioPacket<'_>) -> bool {
        if packet.rate != self.rate {
            return false;
        }
        let next = *self.next.get_or_insert(packet.sequence);
        let mut delta = packet.sequence.wrapping_sub(next) as usize;
        if delta >= 0x8000_0000 || (delta == 0 && self.offset > 0) {
            return false;
        }
        if delta >= SLOTS {
            self.pending.clear();
            self.next = Some(packet.sequence);
            self.offset = 0;
            self.playing = false;
            delta = 0;
        }
        while self.pending.len() <= delta {
            self.pending.push_back(None);
        }
        if self.pending[delta].is_some() {
            return false;
        }
        let mut samples = [0; MAX_SAMPLES];
        for (slot, sample) in samples.iter_mut().zip(packet.samples()) {
            *slot = sample;
        }
        self.pending[delta] = Some(samples);
        true
    }

    /// Return the number of lost packets replaced by silence.
    pub fn read(&mut self, mut out: &mut [i16]) -> u64 {
        out.fill(0);
        self.playing |= self.pending.len() >= PREBUFFER;
        let block = self.rate.frames() * 2;
        let mut lost = 0;
        while self.playing && !out.is_empty() {
            let Some(front) = self.pending.front() else {
                self.playing = false;
                break;
            };
            let n = out.len().min(block - self.offset);
            if let Some(pcm) = front {
                out[..n].copy_from_slice(&pcm[self.offset..self.offset + n]);
            } else if self.offset == 0 {
                lost += 1;
            }
            self.offset += n;
            out = &mut out[n..];
            if self.offset == block {
                self.pending.pop_front();
                self.next = self.next.map(|n| n.wrapping_add(1));
                self.offset = 0;
            }
        }
        lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stream_protocol::audio::MAX_DATAGRAM;

    #[test]
    fn arbitrary_callbacks_keep_stereo_and_packet_duration() {
        for rate in [Rate::Khz48, Rate::Khz96] {
            for src in [44100, 48000, 96000] {
                let mut packets = 0;
                let mut encoder = Packetizer::new(src, rate);
                for chunk in vec![[1.3, -1.0]; src as usize].chunks(127) {
                    encoder.push(chunk, |pcm| {
                        assert_eq!(pcm.len(), rate.frames() * 2);
                        assert_eq!(&pcm[..2], &[32767, -32768]);
                        packets += 1;
                    });
                }
                assert_eq!(packets, 200);
            }
        }
    }

    #[test]
    fn hal_clock_feeds_ten_ms_playback_without_a_packet_timer() {
        for rate in [Rate::Khz48, Rate::Khz96] {
            let mut encoder = Packetizer::new(rate as u32, rate);
            let mut queue = Playout::new(rate);
            let mut datagram = [0; MAX_DATAGRAM];
            let mut seq = 0;
            let mut render = vec![0; rate.frames() * 4];
            let callback = rate.frames().next_power_of_two() / 2;
            let second = rate as usize;
            let mut next_read = second / 50; // 20 ms startup, then 10 ms per read
            let mut written = 0;
            for frames in vec![[0.25, -0.5]; second].chunks(callback) {
                encoder.push(frames, |pcm| {
                    let n = rate.encode(9, seq, pcm, &mut datagram).unwrap();
                    let packet = AudioPacket::decode(&datagram[..n], 9).unwrap();
                    assert!(queue.push(&packet));
                    seq += 1;
                });
                written += frames.len();
                if written >= next_read {
                    assert_eq!(queue.read(&mut render), 0);
                    assert!(render
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .all(|&s| s == [8192, -16384]));
                    next_read += second / 100;
                }
            }
            assert_eq!(seq, 200);
            assert_eq!(next_read, second + second / 100);
        }
    }

    #[test]
    fn reorder_wrap_gap_and_rebuffer() {
        let mut q = Playout::new(Rate::Khz48);
        let push = |q: &mut Playout, seq, value| {
            let mut buf = [0; MAX_DATAGRAM];
            let n = Rate::Khz48.encode(7, seq, &[value; 480], &mut buf).unwrap();
            q.push(&AudioPacket::decode(&buf[..n], 7).unwrap())
        };
        assert!(push(&mut q, u32::MAX, 1));
        assert!(push(&mut q, 1, 3));
        assert!(push(&mut q, 0, 2));
        assert!(!push(&mut q, 0, 5));
        assert!(push(&mut q, 3, 5));
        let mut out = [0; 2400];
        assert_eq!(q.read(&mut out[..142]), 0);
        assert_eq!(q.read(&mut out[142..]), 1);
        assert_eq!(
            out.chunks(480).map(|c| c[0]).collect::<Vec<_>>(),
            [1, 2, 3, 0, 5]
        );
        assert!(!push(&mut q, 0, 2));
        assert!(push(&mut q, 1000, 6));
        q.read(&mut out);
        assert_eq!(out, [0; 2400]);
    }
}
