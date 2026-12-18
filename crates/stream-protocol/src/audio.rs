//! Audio v1: one UDP datagram per 5 ms of stereo PCM. See docs/protocol/audio-v1.md.
use crate::{DecodeError, EncodeError, MessageType, PacketHeader, PacketRef, HEADER_LEN};

const PREFIX: usize = HEADER_LEN + 8;
pub const MAX_SAMPLES: usize = 480 * 2;
pub const MAX_DATAGRAM: usize = PREFIX + MAX_SAMPLES * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Rate {
    Khz48 = 48_000,
    Khz96 = 96_000,
}

impl Rate {
    pub fn from_hz(hz: u32) -> Option<Self> {
        match hz {
            48_000 => Some(Self::Khz48),
            96_000 => Some(Self::Khz96),
            _ => None,
        }
    }

    pub fn frames(self) -> usize {
        self as usize / 200
    }

    fn header(self, session: u32, sequence: u32) -> PacketHeader {
        let mut header = PacketHeader::new(MessageType::AudioPcm, 8 + self.frames() * 4).unwrap();
        header.session_id = session;
        header.config_epoch = 1;
        header.frame_id = sequence;
        header
    }

    pub fn encode(
        self,
        session: u32,
        sequence: u32,
        samples: &[i16],
        out: &mut [u8],
    ) -> Result<usize, EncodeError> {
        if session == 0 || samples.len() != self.frames() * 2 {
            return Err(EncodeError::InvalidAudio);
        }
        let len = PREFIX + samples.len() * 2;
        if out.len() < len {
            return Err(EncodeError::BufferTooSmall);
        }
        self.header(session, sequence).encode(out)?;
        let fields = &mut out[HEADER_LEN..PREFIX];
        fields[..4].copy_from_slice(&(self as u32).to_be_bytes());
        fields[4..6].copy_from_slice(&(self.frames() as u16).to_be_bytes());
        fields[6..].copy_from_slice(&[2, 16]);
        for (sample, bytes) in samples.iter().zip(out[PREFIX..len].as_chunks_mut::<2>().0) {
            *bytes = sample.to_le_bytes();
        }
        Ok(len)
    }
}

#[derive(Debug)]
pub struct AudioPacket<'a> {
    pub rate: Rate,
    pub sequence: u32,
    pcm: &'a [u8],
}

impl<'a> AudioPacket<'a> {
    pub fn decode(bytes: &'a [u8], session: u32) -> Result<Self, DecodeError> {
        let PacketRef { header, payload } = PacketRef::decode(bytes)?;
        if session == 0 || payload.len() < 8 {
            return Err(DecodeError::InvalidAudio);
        }
        let sequence = header.frame_id;
        let rate = Rate::from_hz(u32::from_be_bytes(payload[..4].try_into().unwrap()))
            .ok_or(DecodeError::InvalidAudio)?;
        if header != rate.header(session, sequence)
            || u16::from_be_bytes([payload[4], payload[5]]) as usize != rate.frames()
            || payload[6..8] != [2, 16]
        {
            return Err(DecodeError::InvalidAudio);
        }
        Ok(Self {
            rate,
            sequence,
            pcm: &payload[8..],
        })
    }

    pub fn samples(&self) -> impl Iterator<Item = i16> + '_ {
        self.pcm
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_five_ms_and_mixed_endianness() {
        for (rate, frames, len) in [(Rate::Khz48, 240, 1000), (Rate::Khz96, 480, 1960)] {
            let mut data = [0; MAX_DATAGRAM];
            let mut pcm = vec![0; frames * 2];
            pcm[..3].copy_from_slice(&[i16::MIN, i16::MAX, -1]);
            assert_eq!(rate.encode(42, u32::MAX, &pcm, &mut data), Ok(len));
            assert_eq!(&data[32..36], &(rate as u32).to_be_bytes());
            assert_eq!(&data[40..46], &[0, 128, 255, 127, 255, 255]);
            let packet = AudioPacket::decode(&data[..len], 42).unwrap();
            assert_eq!(packet.sequence, u32::MAX);
            assert_eq!(packet.samples().collect::<Vec<_>>(), pcm);
            assert!(AudioPacket::decode(&data[..len], 41).is_err());
            assert!(rate.encode(42, 0, &pcm[1..], &mut data).is_err());
            for n in 0..len {
                assert!(AudioPacket::decode(&data[..n], 42).is_err());
            }
            for i in [5, 6, 13, 15, 20, 32, 37, 38, 39] {
                data[i] ^= 1;
                assert!(AudioPacket::decode(&data[..len], 42).is_err());
                data[i] ^= 1;
            }
        }
    }
}
