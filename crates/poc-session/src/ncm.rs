//! Experimental UNM1 framing. The enclosed video and control datagrams stay v1.
//! See docs/records/2026-12-19-usb-ncm-stream.md.
use super::{PacketSlice, MAX_UDP};
use std::io;

pub const HOST: [u8; 6] = [2, 0x55, 0x55, 0x45, 0x4c, 1];
pub const PACING_MBPS: u64 = 820;
pub const MAC_CONTROL: u8 = 2;
pub const HOST_CONTROL: u8 = 3;
const HEADER: usize = 30;
const CHUNK: usize = 1514 - HEADER;
const MAX_CONTROL: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoMtu {
    Standard = 1500,
    Jumbo = 16000,
}

impl VideoMtu {
    pub fn select(interface: usize, requested: Option<&str>) -> io::Result<Self> {
        let mode = match requested {
            Some("16000") => Self::Jumbo,
            Some("1500") => Self::Standard,
            None if interface >= Self::Jumbo as usize => Self::Jumbo,
            None => Self::Standard,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "UUELITE_NCM_MTU must be 1500 or 16000",
                ))
            }
        };
        if interface < mode as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("NCM interface MTU {interface} is below {}", mode as usize),
            ));
        }
        Ok(mode)
    }
}

fn header(frame: &mut [u8], src: [u8; 6], dst: [u8; 6], kind: u8, total: usize) {
    frame[..6].copy_from_slice(&dst);
    frame[6..12].copy_from_slice(&src);
    frame[12..18].copy_from_slice(b"\x88\xb5UNM1");
    frame[18] = kind;
    frame[19] = 0;
    frame[20..22].copy_from_slice(&(total as u16).to_be_bytes());
}

fn fragment_header(frame: &mut [u8], seq: u32, offset: usize, len: usize) {
    frame[22..26].copy_from_slice(&seq.to_be_bytes());
    frame[26..28].copy_from_slice(&(offset as u16).to_be_bytes());
    frame[28..30].copy_from_slice(&(len as u16).to_be_bytes());
}

/// Emit borrowed Ethernet frames synchronously without allocating a packet buffer per fragment.
pub fn fragment(
    p: PacketSlice<'_>,
    src: [u8; 6],
    seq: &mut u32,
    mtu: VideoMtu,
    mut emit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let total = p.header.len() + p.payload.len();
    if total > MAX_UDP {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if mtu == VideoMtu::Jumbo {
        let mut frame = [0u8; HEADER + MAX_UDP];
        header(&mut frame, src, HOST, 1, total);
        fragment_header(&mut frame, *seq, 0, total);
        let split = HEADER + p.header.len();
        frame[HEADER..split].copy_from_slice(p.header);
        frame[split..HEADER + total].copy_from_slice(p.payload);
        emit(&frame[..HEADER + total])?;
        *seq = seq.wrapping_add(1);
        return Ok(());
    }
    let mut frame = [0u8; HEADER + CHUNK];
    header(&mut frame, src, HOST, 1, total);
    for off in (0..total).step_by(CHUNK) {
        let len = (total - off).min(CHUNK);
        fragment_header(&mut frame, *seq, off, len);
        let end = off + len - p.header.len();
        if off == 0 {
            frame[HEADER..HEADER + p.header.len()].copy_from_slice(p.header);
            frame[HEADER + p.header.len()..HEADER + len].copy_from_slice(&p.payload[..end]);
        } else {
            frame[HEADER..HEADER + len].copy_from_slice(&p.payload[off - p.header.len()..end]);
        }
        emit(&frame[..HEADER + len])?;
        *seq = seq.wrapping_add(1);
    }
    Ok(())
}

pub fn control(
    src: [u8; 6],
    dst: [u8; 6],
    kind: u8,
    time: u64,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    if payload.len() > MAX_CONTROL {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let n = 8 + payload.len();
    let mut f = vec![0u8; HEADER + n];
    header(&mut f, src, dst, kind, n);
    fragment_header(&mut f, 0, 0, n);
    f[HEADER..HEADER + 8].copy_from_slice(&time.to_be_bytes());
    f[HEADER + 8..].copy_from_slice(payload);
    Ok(f)
}
fn be16(f: &[u8], i: usize) -> usize {
    u16::from_be_bytes([f[i], f[i + 1]]) as usize
}
pub fn kind(f: &[u8]) -> Option<u8> {
    (f.len() >= HEADER && &f[12..18] == b"\x88\xb5UNM1" && f[19] == 0).then(|| f[18])
}
pub fn parse_control(f: &[u8], dir: u8) -> Option<(u64, &[u8])> {
    if kind(f) != Some(dir) || f[22..28] != [0; 6] {
        return None;
    }
    let n = be16(f, 20);
    if !(8..=MAX_CONTROL + 8).contains(&n) || be16(f, 28) != n || f.len() != HEADER + n {
        return None;
    }
    Some((
        u64::from_be_bytes(f[HEADER..HEADER + 8].try_into().ok()?),
        &f[HEADER + 8..],
    ))
}

#[derive(Default)]
pub struct Assembly {
    expected: Option<u32>,
    total: usize,
    packet: Vec<u8>,
    pub fragments: u64,
    pub max_frame_bytes: usize,
    pub lost: u64,
    pub invalid: u64,
}

impl Assembly {
    pub fn push(&mut self, f: &[u8]) -> Option<&[u8]> {
        if kind(f) != Some(1) {
            return None;
        }
        let total = be16(f, 20);
        let seq = u32::from_be_bytes(f[22..26].try_into().ok()?);
        let off = be16(f, 26);
        let len = be16(f, 28);
        let single = off == 0 && len == total;
        let standard = off < total && off.is_multiple_of(CHUNK) && len == (total - off).min(CHUNK);
        if !(stream_protocol::HEADER_LEN..=MAX_UDP).contains(&total)
            || !(single || standard)
            || f.len() != HEADER + len
        {
            self.invalid += 1;
            self.packet.clear();
            return None;
        }
        self.fragments += 1;
        self.max_frame_bytes = self.max_frame_bytes.max(f.len());
        if let Some(next) = self.expected {
            if seq != next {
                let gap = seq.wrapping_sub(next);
                if gap < 0x8000_0000 {
                    self.lost += u64::from(gap)
                } else {
                    self.invalid += 1
                }
                self.packet.clear();
            }
        }
        self.expected = Some(seq.wrapping_add(1));
        if off == 0 {
            self.packet.clear();
            self.total = total
        }
        if self.packet.len() != off || self.total != total {
            self.packet.clear();
            return None;
        }
        self.packet.extend_from_slice(&f[HEADER..]);
        (self.packet.len() == total).then_some(self.packet.as_slice())
    }
}

/// Single unchained, CRC-free NDP16. Returns the table of datagram entries (excluding terminator).
pub fn ntb_table(b: &[u8]) -> Option<std::ops::Range<usize>> {
    let le = |i| u16::from_le_bytes([b[i], b[i + 1]]) as usize;
    if b.len() < 12 || &b[..4] != b"NCMH" || le(4) != 12 {
        return None;
    }
    let end = if le(8) == 0 { b.len() } else { le(8) };
    let pos = le(10);
    if end > b.len()
        || pos < 12
        || pos + 12 > end
        || &b[pos..pos + 4] != b"NCM0"
        || le(pos + 6) != 0
    {
        return None;
    }
    let size = le(pos + 4);
    if size < 12 || size % 4 != 0 || pos + size > end || b[pos + size - 4..pos + size] != [0; 4] {
        return None;
    }
    for i in (pos + 8..pos + size - 4).step_by(4) {
        let off = le(i);
        let len = le(i + 2);
        if off < 12 || len < 14 || off + len > end || (off < pos + size && off + len > pos) {
            return None;
        }
    }
    Some(pos + 8..pos + size - 4)
}

/// Build one reverse control NTB. Align the Ethernet payload per GET_NTB_PARAMETERS.
pub fn control_ntb(
    f: &[u8],
    seq: u16,
    div: usize,
    rem: usize,
    align: usize,
) -> io::Result<Vec<u8>> {
    if !(1..=64).contains(&div)
        || rem >= div
        || !(4..=64).contains(&align)
        || f.len() > HEADER + 8 + MAX_CONTROL
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let off = 12 + (rem + div - (12 + 14) % div) % div;
    let ndp = (off + f.len()).next_multiple_of(align);
    let n = ndp + 16;
    let mut b = vec![0; n];
    b[..4].copy_from_slice(b"NCMH");
    b[ndp..ndp + 4].copy_from_slice(b"NCM0");
    for (i, v) in [
        (4, 12),
        (6, seq as usize),
        (8, n),
        (10, ndp),
        (ndp + 4, 16),
        (ndp + 8, off),
        (ndp + 10, f.len()),
    ] {
        b[i..i + 2].copy_from_slice(&(v as u16).to_le_bytes());
    }
    b[off..off + f.len()].copy_from_slice(f);
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_loss_and_resync() {
        let mut seq = u32::MAX - 2;
        let mut frames = Vec::new();
        let data = vec![13; MAX_UDP - 32];
        let p = PacketSlice {
            header: &[22; 32],
            payload: &data,
        };
        for _ in 0..2 {
            fragment(p, [4; 6], &mut seq, VideoMtu::Standard, |f| {
                frames.push(f.to_vec());
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(frames.len(), 22);
        let mut a = Assembly::default();
        for (i, f) in frames.iter().enumerate() {
            if i == 2 {
                continue;
            }
            if i == 21 {
                let pkt = a.push(f).unwrap();
                assert_eq!(&pkt[..32], p.header);
                assert_eq!(&pkt[32..], data);
            } else {
                assert!(a.push(f).is_none());
            }
        }
        assert_eq!(a.lost, 1);
        assert!(a.push(&frames[0][..100]).is_none());
        assert_eq!(a.invalid, 1);
    }

    #[test]
    fn choose_mtu_and_receive_complete_jumbo() {
        assert_eq!(VideoMtu::select(1500, None).unwrap(), VideoMtu::Standard);
        assert_eq!(
            VideoMtu::select(16000, Some("1500")).unwrap(),
            VideoMtu::Standard
        );
        assert!(VideoMtu::select(1500, Some("16000")).is_err());
        assert!(VideoMtu::select(16000, Some("9000")).is_err());
        assert!(VideoMtu::select(1499, None).is_err());
        let mtu = VideoMtu::select(16000, None).unwrap();
        assert_eq!(mtu, VideoMtu::Jumbo);
        let data = vec![42; MAX_UDP - stream_protocol::HEADER_LEN];
        let p = PacketSlice {
            header: &[7; stream_protocol::HEADER_LEN],
            payload: &data,
        };
        let mut a = Assembly::default();
        let mut seq = u32::MAX;
        fragment(p, [4; 6], &mut seq, mtu, |f| {
            assert_eq!(f.len(), 16002);
            let pkt = a.push(f).unwrap();
            assert_eq!(&pkt[..p.header.len()], p.header);
            assert_eq!(&pkt[p.header.len()..], data);
            assert!(a.push(&f[..f.len() - 1]).is_none());
            let mut bad = f.to_vec();
            fragment_header(&mut bad, 0, 1, MAX_UDP);
            assert!(a.push(&bad).is_none());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            (seq, a.fragments, a.max_frame_bytes, a.invalid),
            (0, 1, 16002, 2)
        );
    }

    #[test]
    fn control_roundtrip_and_truncated_ntb() {
        let f = control(HOST, [9; 6], HOST_CONTROL, 43, &[1; 32]).unwrap();
        let mut b = control_ntb(&f, 8, 4, 0, 4).unwrap();
        let table = ntb_table(&b).unwrap();
        let off = u16::from_le_bytes(b[table.start..table.start + 2].try_into().unwrap()) as usize;
        assert_eq!((off + 14) % 4, 0);
        assert_eq!(
            parse_control(&b[off..off + f.len()], HOST_CONTROL),
            Some((43, &[1; 32][..]))
        );
        assert!(parse_control(&f, MAC_CONTROL).is_none());
        for i in 0..b.len() {
            assert!(ntb_table(&b[..i]).is_none())
        }
        b[table.start] = 0;
        assert!(ntb_table(&b).is_none());
    }
}
