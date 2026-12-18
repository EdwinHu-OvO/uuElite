//! Session-scoped control datagrams. See docs/records/2026-12-18-stream-resolution.md.
use crate::{MessageType, PacketHeader, PacketRef, HEADER_LEN};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

impl Size {
    pub fn valid(self) -> bool {
        (180..=8192).contains(&self.width) && (180..=8192).contains(&self.height)
    }

    pub fn pixels(self) -> u32 {
        u32::from(self.width) * u32::from(self.height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub desktop: Size,
    pub native: Option<Size>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoTarget {
    pub size: Size,
    pub fps: u16,
}

fn header(kind: MessageType, sid: u32, len: usize) -> PacketHeader {
    let mut h = PacketHeader::new(kind, len).unwrap();
    h.session_id = sid;
    h.config_epoch = 1;
    h
}

fn encode<const N: usize>(kind: MessageType, sid: u32, fields: &[u16]) -> [u8; N] {
    let mut bytes = [0; N];
    header(kind, sid, N - HEADER_LEN)
        .encode(&mut bytes)
        .unwrap();
    for (chunk, value) in bytes[HEADER_LEN..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(fields)
    {
        *chunk = value.to_be_bytes();
    }
    bytes
}

fn decode<const N: usize>(p: PacketRef<'_>, kind: MessageType, sid: u32) -> Option<[u16; N]> {
    if sid == 0 || p.header != header(kind, sid, 2 * N) || p.payload.len() != 2 * N {
        return None;
    }
    Some(std::array::from_fn(|i| {
        u16::from_be_bytes([p.payload[2 * i], p.payload[2 * i + 1]])
    }))
}

impl DisplayInfo {
    pub fn encode(self, sid: u32) -> [u8; HEADER_LEN + 8] {
        let native = self.native.unwrap_or(Size {
            width: 0,
            height: 0,
        });
        encode(
            MessageType::DisplayInfo,
            sid,
            &[
                self.desktop.width,
                self.desktop.height,
                native.width,
                native.height,
            ],
        )
    }

    pub fn decode(p: PacketRef<'_>, sid: u32) -> Option<Self> {
        let [width, height, w, h] = decode(p, MessageType::DisplayInfo, sid)?;
        let desktop = Size { width, height };
        let native = (w != 0 || h != 0).then_some(Size {
            width: w,
            height: h,
        });
        (desktop.valid() && native.is_none_or(Size::valid)).then_some(Self { desktop, native })
    }
}

impl VideoTarget {
    pub const RATES: [u16; 4] = [60, 90, 120, 144];

    pub fn encode(self, sid: u32) -> [u8; HEADER_LEN + 6] {
        encode(
            MessageType::VideoRequest,
            sid,
            &[self.size.width, self.size.height, self.fps],
        )
    }

    pub fn decode(p: PacketRef<'_>, sid: u32) -> Option<Self> {
        let [width, height, fps] = decode(p, MessageType::VideoRequest, sid)?;
        let size = Size { width, height };
        (size.valid() && Self::RATES.contains(&fps)).then_some(Self { size, fps })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_and_native_pixels_are_distinct_and_session_bound() {
        let desktop = Size {
            width: 4608,
            height: 2592,
        };
        let size = Size {
            width: 5120,
            height: 2880,
        };
        let display = DisplayInfo {
            desktop,
            native: Some(size),
        };
        let mut bytes = display.encode(42);
        assert_eq!(&bytes[32..], &[18, 0, 10, 32, 20, 0, 11, 64]);
        assert_eq!(
            DisplayInfo::decode(PacketRef::decode(&bytes).unwrap(), 42),
            Some(display)
        );
        bytes[36..38].fill(0);
        assert!(DisplayInfo::decode(PacketRef::decode(&bytes).unwrap(), 42).is_none());
        bytes[38..].fill(0);
        assert_eq!(
            DisplayInfo::decode(PacketRef::decode(&bytes).unwrap(), 42)
                .unwrap()
                .native,
            None
        );
        let target = VideoTarget { size, fps: 90 };
        let mut cmd = target.encode(42);
        assert_eq!(&cmd[32..], &[20, 0, 11, 64, 0, 90]);
        let p = PacketRef::decode(&cmd).unwrap();
        assert_eq!(VideoTarget::decode(p, 42), Some(target));
        assert!(VideoTarget::decode(p, 43).is_none());
        for i in [5, 7, 13, 16, 20, 36] {
            cmd[i] ^= 1;
            assert!(PacketRef::decode(&cmd)
                .ok()
                .and_then(|p| VideoTarget::decode(p, 42))
                .is_none());
            cmd[i] ^= 1;
        }
    }
}
