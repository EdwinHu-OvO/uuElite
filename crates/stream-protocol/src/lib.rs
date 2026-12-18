//! Cross-platform wire protocol types for uuElite.

use core::convert::TryFrom;

pub mod audio;
pub mod display;

pub const MAGIC: [u8; 4] = *b"UUE1";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 32;
pub const DEFAULT_MAX_UDP_PAYLOAD: u16 = 15_972;
pub const MAX_SLICE_PACKETS: u8 = 64;
pub const HELLO_LEN: usize = 22;
pub const NACK_LEN: usize = 16;
pub const FRAME_META_LEN: usize = 8;
pub const MOUSE_INPUT_LEN: usize = 16;
pub const INPUT_FRAME_LEN: usize = HEADER_LEN + MOUSE_INPUT_LEN;
pub const FLAG_RETRANSMISSION: u16 = 1 << 0;
pub const FLAG_PARTIAL_FRAME: u16 = 1 << 1;
pub const HELLO_FLAG_NACK: u8 = 1 << 0;
pub const HELLO_FLAG_PARTIAL_SLICES: u8 = 1 << 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    Hello = 1,
    HelloAck = 2,
    VideoData = 3,
    VideoParity = 4,
    Nack = 5,
    Heartbeat = 6,
    Goodbye = 7,
    FrameMeta = 8,
    MouseInput = 9,
    KeyboardInput = 10,
    InputHeartbeat = 11,
    ReleaseAll = 12,
    AudioPcm = 13,
    DisplayInfo = 14,
    VideoRequest = 15,
}

impl TryFrom<u8> for MessageType {
    type Error = DecodeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::HelloAck),
            3 => Ok(Self::VideoData),
            4 => Ok(Self::VideoParity),
            5 => Ok(Self::Nack),
            6 => Ok(Self::Heartbeat),
            7 => Ok(Self::Goodbye),
            8 => Ok(Self::FrameMeta),
            9 => Ok(Self::MouseInput),
            10 => Ok(Self::KeyboardInput),
            11 => Ok(Self::InputHeartbeat),
            12 => Ok(Self::ReleaseAll),
            13 => Ok(Self::AudioPcm),
            14 => Ok(Self::DisplayInfo),
            15 => Ok(Self::VideoRequest),
            _ => Err(DecodeError::UnknownMessageType(value)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CodecMode {
    RawPassthrough = 1,
    Block12bppV1 = 2,
}

impl TryFrom<u8> for CodecMode {
    type Error = DecodeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::RawPassthrough),
            2 => Ok(Self::Block12bppV1),
            _ => Err(DecodeError::UnknownCodec(value)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelFormat {
    Bgra8 = 1,
    Argb2101010LePacked = 2,
}

impl TryFrom<u8> for PixelFormat {
    type Error = DecodeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Bgra8),
            2 => Ok(Self::Argb2101010LePacked),
            _ => Err(DecodeError::UnknownPixelFormat(value)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub msg_type: MessageType,
    pub flags: u16,
    pub session_id: u32,
    pub config_epoch: u16,
    pub payload_len: u16,
    pub frame_id: u32,
    pub slice_id: u8,
    pub pkt_idx: u8,
    pub slice_pkt_count: u8,
    pub tx_timestamp_us: u64,
}

impl PacketHeader {
    pub fn new(msg_type: MessageType, payload_len: usize) -> Result<Self, EncodeError> {
        let payload_len = u16::try_from(payload_len).map_err(|_| EncodeError::PayloadTooLarge)?;
        Ok(Self {
            msg_type,
            flags: 0,
            session_id: 0,
            config_epoch: 0,
            payload_len,
            frame_id: 0,
            slice_id: 0,
            pkt_idx: 0,
            slice_pkt_count: 1,
            tx_timestamp_us: 0,
        })
    }

    pub fn encode(self, out: &mut [u8]) -> Result<(), EncodeError> {
        if out.len() < HEADER_LEN {
            return Err(EncodeError::BufferTooSmall);
        }
        if self.slice_pkt_count == 0 || self.slice_pkt_count > MAX_SLICE_PACKETS {
            return Err(EncodeError::InvalidSlicePacketCount);
        }
        out[..HEADER_LEN].fill(0);
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = VERSION;
        out[5] = self.msg_type as u8;
        out[6..8].copy_from_slice(&self.flags.to_be_bytes());
        out[8..12].copy_from_slice(&self.session_id.to_be_bytes());
        out[12..14].copy_from_slice(&self.config_epoch.to_be_bytes());
        out[14..16].copy_from_slice(&self.payload_len.to_be_bytes());
        out[16..20].copy_from_slice(&self.frame_id.to_be_bytes());
        out[20] = self.slice_id;
        out[21] = self.pkt_idx;
        out[22] = self.slice_pkt_count;
        out[24..32].copy_from_slice(&self.tx_timestamp_us.to_be_bytes());
        Ok(())
    }

    pub fn decode(input: &[u8]) -> Result<Self, DecodeError> {
        if input.len() < HEADER_LEN {
            return Err(DecodeError::TruncatedHeader);
        }
        if input[0..4] != MAGIC {
            return Err(DecodeError::InvalidMagic);
        }
        if input[4] != VERSION {
            return Err(DecodeError::UnsupportedVersion(input[4]));
        }
        if input[23] != 0 {
            return Err(DecodeError::ReservedNonZero);
        }
        let slice_pkt_count = input[22];
        if slice_pkt_count == 0 || slice_pkt_count > MAX_SLICE_PACKETS {
            return Err(DecodeError::InvalidSlicePacketCount);
        }
        let payload_len = u16::from_be_bytes([input[14], input[15]]);
        if usize::from(payload_len) != input.len() - HEADER_LEN {
            return Err(DecodeError::LengthMismatch {
                declared: payload_len,
                actual: input.len() - HEADER_LEN,
            });
        }
        Ok(Self {
            msg_type: MessageType::try_from(input[5])?,
            flags: u16::from_be_bytes([input[6], input[7]]),
            session_id: u32::from_be_bytes(input[8..12].try_into().unwrap()),
            config_epoch: u16::from_be_bytes([input[12], input[13]]),
            payload_len,
            frame_id: u32::from_be_bytes(input[16..20].try_into().unwrap()),
            slice_id: input[20],
            pkt_idx: input[21],
            slice_pkt_count,
            tx_timestamp_us: u64::from_be_bytes(input[24..32].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketRef<'a> {
    pub header: PacketHeader,
    pub payload: &'a [u8],
}

impl<'a> PacketRef<'a> {
    pub fn decode(datagram: &'a [u8]) -> Result<Self, DecodeError> {
        let header = PacketHeader::decode(datagram)?;
        Ok(Self {
            header,
            payload: &datagram[HEADER_LEN..],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloPayload {
    pub protocol_version: u8,
    pub codec: CodecMode,
    pub pixel_format: PixelFormat,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub fps_num: u16,
    pub fps_den: u16,
    pub slice_width: u16,
    pub slice_height: u16,
    pub max_udp_payload: u16,
    pub max_catchup_us: u16,
}

impl HelloPayload {
    pub fn encode(self, out: &mut [u8]) -> Result<(), EncodeError> {
        if out.len() < HELLO_LEN {
            return Err(EncodeError::BufferTooSmall);
        }
        out[..HELLO_LEN].fill(0);
        out[0] = self.protocol_version;
        out[1] = self.codec as u8;
        out[2] = self.pixel_format as u8;
        out[3] = self.flags;
        out[4..6].copy_from_slice(&self.width.to_be_bytes());
        out[6..8].copy_from_slice(&self.height.to_be_bytes());
        out[8..10].copy_from_slice(&self.fps_num.to_be_bytes());
        out[10..12].copy_from_slice(&self.fps_den.to_be_bytes());
        out[12..14].copy_from_slice(&self.slice_width.to_be_bytes());
        out[14..16].copy_from_slice(&self.slice_height.to_be_bytes());
        out[16..18].copy_from_slice(&self.max_udp_payload.to_be_bytes());
        out[18..20].copy_from_slice(&self.max_catchup_us.to_be_bytes());
        Ok(())
    }

    pub fn decode(input: &[u8]) -> Result<Self, DecodeError> {
        if input.len() != HELLO_LEN {
            return Err(DecodeError::InvalidPayloadLength {
                expected: HELLO_LEN,
                actual: input.len(),
            });
        }
        if input[20..22] != [0; 2] {
            return Err(DecodeError::ReservedNonZero);
        }
        Ok(Self {
            protocol_version: input[0],
            codec: CodecMode::try_from(input[1])?,
            pixel_format: PixelFormat::try_from(input[2])?,
            flags: input[3],
            width: u16::from_be_bytes([input[4], input[5]]),
            height: u16::from_be_bytes([input[6], input[7]]),
            fps_num: u16::from_be_bytes([input[8], input[9]]),
            fps_den: u16::from_be_bytes([input[10], input[11]]),
            slice_width: u16::from_be_bytes([input[12], input[13]]),
            slice_height: u16::from_be_bytes([input[14], input[15]]),
            max_udp_payload: u16::from_be_bytes([input[16], input[17]]),
            max_catchup_us: u16::from_be_bytes([input[18], input[19]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NackPayload {
    pub frame_id: u32,
    pub slice_id: u8,
    pub slice_pkt_count: u8,
    pub missing_mask: u64,
}

impl NackPayload {
    pub fn encode(self, out: &mut [u8]) -> Result<(), EncodeError> {
        if out.len() < NACK_LEN {
            return Err(EncodeError::BufferTooSmall);
        }
        if self.slice_pkt_count == 0 || self.slice_pkt_count > MAX_SLICE_PACKETS {
            return Err(EncodeError::InvalidSlicePacketCount);
        }
        let valid_mask = if self.slice_pkt_count == 64 {
            u64::MAX
        } else {
            (1u64 << self.slice_pkt_count) - 1
        };
        if self.missing_mask & !valid_mask != 0 {
            return Err(EncodeError::InvalidNackMask);
        }
        out[..NACK_LEN].fill(0);
        out[0..4].copy_from_slice(&self.frame_id.to_be_bytes());
        out[4] = self.slice_id;
        out[5] = self.slice_pkt_count;
        out[8..16].copy_from_slice(&self.missing_mask.to_be_bytes());
        Ok(())
    }

    pub fn decode(input: &[u8], slice_pkt_count: u8) -> Result<Self, DecodeError> {
        if input.len() != NACK_LEN {
            return Err(DecodeError::InvalidPayloadLength {
                expected: NACK_LEN,
                actual: input.len(),
            });
        }
        if input[5] != slice_pkt_count {
            return Err(DecodeError::InvalidSlicePacketCount);
        }
        if input[6..8] != [0; 2] {
            return Err(DecodeError::ReservedNonZero);
        }
        if slice_pkt_count == 0 || slice_pkt_count > MAX_SLICE_PACKETS {
            return Err(DecodeError::InvalidSlicePacketCount);
        }
        let missing_mask = u64::from_be_bytes(input[8..16].try_into().unwrap());
        let valid_mask = if slice_pkt_count == 64 {
            u64::MAX
        } else {
            (1u64 << slice_pkt_count) - 1
        };
        if missing_mask & !valid_mask != 0 {
            return Err(DecodeError::InvalidNackMask);
        }
        Ok(Self {
            frame_id: u32::from_be_bytes(input[0..4].try_into().unwrap()),
            slice_id: input[4],
            slice_pkt_count: input[5],
            missing_mask,
        })
    }
}

/// Metadata announcing the active dirty-slice bitmask for a partial-update frame.
/// Bit `s` (`0..31`) set in `slice_mask` indicates slice `s` is present in `frame_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMetaPayload {
    pub frame_id: u32,
    pub slice_mask: u32,
}

impl FrameMetaPayload {
    pub fn encode(self, out: &mut [u8]) -> Result<(), EncodeError> {
        if out.len() < FRAME_META_LEN {
            return Err(EncodeError::BufferTooSmall);
        }
        out[0..4].copy_from_slice(&self.frame_id.to_be_bytes());
        out[4..8].copy_from_slice(&self.slice_mask.to_be_bytes());
        Ok(())
    }

    pub fn decode(input: &[u8]) -> Result<Self, DecodeError> {
        if input.len() != FRAME_META_LEN {
            return Err(DecodeError::InvalidPayloadLength {
                expected: FRAME_META_LEN,
                actual: input.len(),
            });
        }
        Ok(Self {
            frame_id: u32::from_be_bytes(input[0..4].try_into().unwrap()),
            slice_mask: u32::from_be_bytes(input[4..8].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseEventKind {
    Move = 1,
    ButtonDown = 2,
    ButtonUp = 3,
    Wheel = 4,
}

impl TryFrom<u8> for MouseEventKind {
    type Error = DecodeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Move),
            2 => Ok(Self::ButtonDown),
            3 => Ok(Self::ButtonUp),
            4 => Ok(Self::Wheel),
            _ => Err(DecodeError::UnknownMessageType(value)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    None = 0,
    Left = 1,
    Right = 2,
    Middle = 3,
    Back = 4,
    Forward = 5,
}

impl TryFrom<u8> for MouseButton {
    type Error = DecodeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Left),
            2 => Ok(Self::Right),
            3 => Ok(Self::Middle),
            4 => Ok(Self::Back),
            5 => Ok(Self::Forward),
            _ => Err(DecodeError::UnknownMessageType(value)),
        }
    }
}

pub const MOUSE_MASK_LEFT: u8 = 1 << 0;
pub const MOUSE_MASK_RIGHT: u8 = 1 << 1;
pub const MOUSE_MASK_MIDDLE: u8 = 1 << 2;
pub const MOUSE_MASK_BACK: u8 = 1 << 3;
pub const MOUSE_MASK_FORWARD: u8 = 1 << 4;

/// Fixed 16-byte big-endian reverse mouse control message (Windows -> macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseInputPayload {
    pub seq: u32,
    pub kind: MouseEventKind,
    pub button: MouseButton,
    pub buttons_mask: u8,
    pub x_norm: u16,
    pub y_norm: u16,
    pub wheel_x: i16,
    pub wheel_y: i16,
}

impl MouseInputPayload {
    pub fn encode(self, out: &mut [u8]) -> Result<(), EncodeError> {
        if out.len() < MOUSE_INPUT_LEN {
            return Err(EncodeError::BufferTooSmall);
        }
        out[0..4].copy_from_slice(&self.seq.to_be_bytes());
        out[4] = self.kind as u8;
        out[5] = self.button as u8;
        out[6] = self.buttons_mask;
        out[7] = 0;
        out[8..10].copy_from_slice(&self.x_norm.to_be_bytes());
        out[10..12].copy_from_slice(&self.y_norm.to_be_bytes());
        out[12..14].copy_from_slice(&self.wheel_x.to_be_bytes());
        out[14..16].copy_from_slice(&self.wheel_y.to_be_bytes());
        Ok(())
    }

    pub fn decode(input: &[u8]) -> Result<Self, DecodeError> {
        if input.len() != MOUSE_INPUT_LEN {
            return Err(DecodeError::InvalidPayloadLength {
                expected: MOUSE_INPUT_LEN,
                actual: input.len(),
            });
        }
        if input[7] != 0 {
            return Err(DecodeError::ReservedNonZero);
        }
        Ok(Self {
            seq: u32::from_be_bytes(input[0..4].try_into().unwrap()),
            kind: MouseEventKind::try_from(input[4])?,
            button: MouseButton::try_from(input[5])?,
            buttons_mask: input[6],
            x_norm: u16::from_be_bytes([input[8], input[9]]),
            y_norm: u16::from_be_bytes([input[10], input[11]]),
            wheel_x: i16::from_be_bytes([input[12], input[13]]),
            wheel_y: i16::from_be_bytes([input[14], input[15]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyAction {
    Down = 1,
    Up = 2,
    Repeat = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardInputPayload {
    pub scan_code: u16,
    pub action: KeyAction,
    pub caps_lock: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Mouse(MouseInputPayload),
    Keyboard(KeyboardInputPayload),
    Heartbeat,
    ReleaseAll,
}

impl InputEvent {
    fn header(kind: MessageType, session: u32) -> PacketHeader {
        let mut header = PacketHeader::new(kind, INPUT_FRAME_LEN - HEADER_LEN).unwrap();
        header.session_id = session;
        header.config_epoch = 1;
        header
    }

    pub fn encode(self, session: u32) -> [u8; INPUT_FRAME_LEN] {
        let mut frame = [0; INPUT_FRAME_LEN];
        let payload = &mut frame[HEADER_LEN..];
        let kind = match self {
            Self::Mouse(mouse) => {
                mouse.encode(payload).unwrap();
                MessageType::MouseInput
            }
            Self::Keyboard(key) => {
                payload[..2].copy_from_slice(&key.scan_code.to_be_bytes());
                payload[2] = key.action as u8;
                payload[3] = u8::from(key.caps_lock);
                MessageType::KeyboardInput
            }
            Self::Heartbeat => MessageType::InputHeartbeat,
            Self::ReleaseAll => MessageType::ReleaseAll,
        };
        Self::header(kind, session).encode(&mut frame).unwrap();
        frame
    }

    pub fn decode(frame: &[u8], session: u32) -> Result<Self, DecodeError> {
        let PacketRef { header, payload } = PacketRef::decode(frame)?;
        if session == 0 || header != Self::header(header.msg_type, session) {
            return Err(DecodeError::InvalidInput);
        }
        match header.msg_type {
            MessageType::MouseInput => {
                let mouse = MouseInputPayload::decode(payload)?;
                let is_button = matches!(
                    mouse.kind,
                    MouseEventKind::ButtonDown | MouseEventKind::ButtonUp
                );
                if mouse.buttons_mask & !0x1f != 0
                    || is_button == (mouse.button == MouseButton::None)
                {
                    return Err(DecodeError::InvalidInput);
                }
                Ok(Self::Mouse(mouse))
            }
            MessageType::KeyboardInput => {
                let scan_code = u16::from_be_bytes([payload[0], payload[1]]);
                if !matches!(scan_code, 1..=0x7f | 0xe001..=0xe07f | 0xe11d)
                    || payload[3] > 1
                    || payload[4..].iter().any(|&v| v != 0)
                {
                    return Err(DecodeError::InvalidInput);
                }
                let action = match payload[2] {
                    1 => KeyAction::Down,
                    2 => KeyAction::Up,
                    3 => KeyAction::Repeat,
                    _ => return Err(DecodeError::InvalidInput),
                };
                Ok(Self::Keyboard(KeyboardInputPayload {
                    scan_code,
                    action,
                    caps_lock: payload[3] == 1,
                }))
            }
            MessageType::InputHeartbeat if payload.iter().all(|&v| v == 0) => Ok(Self::Heartbeat),
            MessageType::ReleaseAll if payload.iter().all(|&v| v == 0) => Ok(Self::ReleaseAll),
            _ => Err(DecodeError::InvalidInput),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    InvalidAudio,
    BufferTooSmall,
    PayloadTooLarge,
    InvalidSlicePacketCount,
    InvalidNackMask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    InvalidAudio,
    InvalidInput,
    TruncatedHeader,
    InvalidMagic,
    UnsupportedVersion(u8),
    UnknownMessageType(u8),
    UnknownCodec(u8),
    UnknownPixelFormat(u8),
    ReservedNonZero,
    InvalidSlicePacketCount,
    LengthMismatch { declared: u16, actual: usize },
    InvalidPayloadLength { expected: usize, actual: usize },
    InvalidNackMask,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_input_wire_and_validation() {
        let key = InputEvent::Keyboard(KeyboardInputPayload {
            scan_code: 0xe01d,
            action: KeyAction::Repeat,
            caps_lock: true,
        });
        let frame = key.encode(0x12345678);
        assert_eq!(
            &frame[..16],
            b"UUE1\x01\x0a\0\0\x12\x34\x56\x78\0\x01\0\x10"
        );
        assert_eq!(&frame[32..36], &[0xe0, 0x1d, 3, 1]);
        for event in [key, InputEvent::Heartbeat, InputEvent::ReleaseAll] {
            let bytes = event.encode(42);
            assert_eq!(InputEvent::decode(&bytes, 42), Ok(event));
            assert!(InputEvent::decode(&bytes, 41).is_err());
            assert!(InputEvent::decode(&event.encode(0), 0).is_err());
            for len in 0..bytes.len() {
                assert!(InputEvent::decode(&bytes[..len], 42).is_err());
            }
            for index in [4, 5, 7, 13, 15, 21, 23, 32, 34, 35, 47] {
                let mut bad = bytes;
                bad[index] = 0xff;
                assert!(InputEvent::decode(&bad, 42).is_err());
            }
        }
    }

    #[test]
    fn header_round_trip() {
        let header = PacketHeader {
            msg_type: MessageType::VideoData,
            flags: 0x12,
            session_id: 0x0102_0304,
            config_epoch: 7,
            payload_len: 99,
            frame_id: 42,
            slice_id: 3,
            pkt_idx: 8,
            slice_pkt_count: 25,
            tx_timestamp_us: 123_456,
        };
        let mut datagram = vec![0; HEADER_LEN + usize::from(header.payload_len)];
        header.encode(&mut datagram).unwrap();
        PacketHeader::decode(&datagram).unwrap();
        assert_eq!(PacketHeader::decode(&datagram).unwrap(), header);
    }

    #[test]
    fn rejects_truncated_bad_magic_version_and_length() {
        assert_eq!(
            PacketHeader::decode(&[0; 4]),
            Err(DecodeError::TruncatedHeader)
        );
        let mut bytes = vec![0; HEADER_LEN];
        bytes[..4].copy_from_slice(b"NOPE");
        assert_eq!(PacketHeader::decode(&bytes), Err(DecodeError::InvalidMagic));
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4] = 9;
        assert_eq!(
            PacketHeader::decode(&bytes),
            Err(DecodeError::UnsupportedVersion(9))
        );
        bytes[4] = VERSION;
        bytes[22] = 1;
        bytes[14..16].copy_from_slice(&1u16.to_be_bytes());
        assert!(matches!(
            PacketHeader::decode(&bytes),
            Err(DecodeError::LengthMismatch { .. })
        ));
    }

    #[test]
    fn hello_and_nack_round_trip_and_reserved_checks() {
        let hello = HelloPayload {
            protocol_version: VERSION,
            codec: CodecMode::RawPassthrough,
            pixel_format: PixelFormat::Bgra8,
            flags: 1,
            width: 3840,
            height: 2160,
            fps_num: 144,
            fps_den: 1,
            slice_width: 3840,
            slice_height: 68,
            max_udp_payload: DEFAULT_MAX_UDP_PAYLOAD,
            max_catchup_us: 20,
        };
        let mut bytes = [0; HELLO_LEN];
        hello.encode(&mut bytes).unwrap();
        assert_eq!(HelloPayload::decode(&bytes).unwrap(), hello);
        bytes[20] = 1;
        assert_eq!(
            HelloPayload::decode(&bytes),
            Err(DecodeError::ReservedNonZero)
        );

        let nack = NackPayload {
            frame_id: 9,
            slice_id: 2,
            slice_pkt_count: 64,
            missing_mask: 0x8000_0000_0000_0001,
        };
        let mut nack_bytes = [0; NACK_LEN];
        nack.encode(&mut nack_bytes).unwrap();
        assert_eq!(NackPayload::decode(&nack_bytes, 64).unwrap(), nack);
        nack_bytes[6] = 1;
        assert_eq!(
            NackPayload::decode(&nack_bytes, 64),
            Err(DecodeError::ReservedNonZero)
        );
    }

    #[test]
    fn rejects_nack_bits_outside_slice_packet_count() {
        let mut bytes = [0; NACK_LEN];
        bytes[5] = 2;
        bytes[15] = 0b0000_0100;
        assert_eq!(
            NackPayload::decode(&bytes, 2),
            Err(DecodeError::InvalidNackMask)
        );
    }

    #[test]
    fn frame_meta_and_mouse_input_round_trip() {
        let meta = FrameMetaPayload {
            frame_id: 777,
            slice_mask: 0x0000_000C,
        };
        let mut mb = [0u8; FRAME_META_LEN];
        meta.encode(&mut mb).unwrap();
        assert_eq!(FrameMetaPayload::decode(&mb).unwrap(), meta);

        let mouse = MouseInputPayload {
            seq: 12345,
            kind: MouseEventKind::Wheel,
            button: MouseButton::Left,
            buttons_mask: MOUSE_MASK_LEFT | MOUSE_MASK_RIGHT,
            x_norm: 32768,
            y_norm: 65535,
            wheel_x: -120,
            wheel_y: 240,
        };
        let mut ib = [0u8; MOUSE_INPUT_LEN];
        mouse.encode(&mut ib).unwrap();
        assert_eq!(MouseInputPayload::decode(&ib).unwrap(), mouse);
        ib[7] = 1;
        assert_eq!(
            MouseInputPayload::decode(&ib),
            Err(DecodeError::ReservedNonZero)
        );
    }
}
