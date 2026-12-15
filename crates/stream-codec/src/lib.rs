//! Platform-independent CPU reference oracle for `Block12bppV1` (`docs/protocol/codec-12bpp-v1.md`).
//!
//! All encoder and decoder operations use pure 32-bit integer arithmetic (`u32` / `i32`)
//! with no floating-point math so Rust CPU, macOS Metal (MSL), and Windows D3D12 (HLSL)
//! produce bit-for-bit identical results.

pub const BLOCK_PIXELS: usize = 8;
pub const BLOCK_WORDS: usize = 3;
pub const BLOCK_BYTES: usize = 12;

/// 16 uniform `(bY, bCo, bCg)` bit-allocation templates; every entry sums to 8 bits/pixel.
pub const TEMPLATES: [(u8, u8, u8); 16] = [
    (8, 0, 0), // 0: grayscale / constant chroma
    (6, 1, 1), // 1: near-grayscale / subtle AA
    (6, 2, 0), // 2: luma + Co
    (6, 0, 2), // 3: luma + Cg
    (5, 2, 1), // 4: high-luma + Co
    (5, 1, 2), // 5: high-luma + Cg
    (4, 2, 2), // 6: balanced general
    (4, 3, 1), // 7: balanced Co
    (4, 1, 3), // 8: balanced Cg
    (4, 4, 0), // 9: luma + strong Co
    (4, 0, 4), // 10: luma + strong Cg
    (3, 3, 2), // 11: texture Co
    (3, 2, 3), // 12: texture Cg
    (2, 3, 3), // 13: chroma-heavy
    (2, 4, 2), // 14: strong Co
    (2, 2, 4), // 15: strong Cg
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    InvalidDimensions { width: u32, height: u32 },
    InvalidSliceCount { height: u32, slices: u32 },
    BufferLengthMismatch { expected: usize, actual: usize },
    InvalidReservedBits { mode: u8, word: u32 },
    InvalidEscapeChannel(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockMode {
    Ramp16 = 0,
    DpcmYCoCgLo = 1,
    DpcmYCoCgHi = 2,
    DirectRgbEscape = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb10 {
    pub r: u16,
    pub g: u16,
    pub b: u16,
}

impl Rgb10 {
    #[inline]
    pub const fn new(r: u16, g: u16, b: u16) -> Self {
        Self {
            r: if r > 1023 { 1023 } else { r },
            g: if g > 1023 { 1023 } else { g },
            b: if b > 1023 { 1023 } else { b },
        }
    }

    /// Pack into canonical `DXGI_FORMAT_R10G10B10A2_UNORM` word (R=[9:0], G=[19:10], B=[29:20], A=3).
    #[inline]
    pub const fn pack_rgb10a2(self) -> u32 {
        (self.r as u32 & 0x3FF)
            | ((self.g as u32 & 0x3FF) << 10)
            | ((self.b as u32 & 0x3FF) << 20)
            | (0x3 << 30)
    }

    #[inline]
    pub const fn unpack_rgb10a2(word: u32) -> Self {
        Self {
            r: (word & 0x3FF) as u16,
            g: ((word >> 10) & 0x3FF) as u16,
            b: ((word >> 20) & 0x3FF) as u16,
        }
    }

    /// Pack into macOS `l10r` (`ARGB2101010LEPacked` / `MTLPixelFormatBGR10A2Unorm`) word
    /// (B=[9:0], G=[19:10], R=[29:20], A=3).
    #[inline]
    pub const fn pack_bgr10a2(self) -> u32 {
        (self.b as u32 & 0x3FF)
            | ((self.g as u32 & 0x3FF) << 10)
            | ((self.r as u32 & 0x3FF) << 20)
            | (0x3 << 30)
    }

    #[inline]
    pub const fn unpack_bgr10a2(word: u32) -> Self {
        Self {
            b: (word & 0x3FF) as u16,
            g: ((word >> 10) & 0x3FF) as u16,
            r: ((word >> 20) & 0x3FF) as u16,
        }
    }

    #[inline]
    const fn channel(self, c: usize) -> u32 {
        match c {
            0 => self.r as u32,
            1 => self.g as u32,
            _ => self.b as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Block96 {
    pub words: [u32; BLOCK_WORDS],
}

impl Block96 {
    #[inline]
    pub const fn mode(self) -> BlockMode {
        match self.words[0] & 0x3 {
            0 => BlockMode::Ramp16,
            1 => BlockMode::DpcmYCoCgLo,
            2 => BlockMode::DpcmYCoCgHi,
            _ => BlockMode::DirectRgbEscape,
        }
    }

    #[inline]
    pub fn to_le_bytes(self) -> [u8; BLOCK_BYTES] {
        let mut out = [0u8; BLOCK_BYTES];
        out[0..4].copy_from_slice(&self.words[0].to_le_bytes());
        out[4..8].copy_from_slice(&self.words[1].to_le_bytes());
        out[8..12].copy_from_slice(&self.words[2].to_le_bytes());
        out
    }

    #[inline]
    pub fn from_le_bytes(bytes: [u8; BLOCK_BYTES]) -> Self {
        Self {
            words: [
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
                u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceGeometry {
    pub slice_id: u32,
    pub row_start: u32,
    pub row_count: u32,
    pub block_offset: usize,
    pub block_count: usize,
    pub byte_offset: usize,
    pub byte_len: usize,
}

pub fn slice_geometries(
    width: u32,
    height: u32,
    slice_count: u32,
) -> Result<Vec<SliceGeometry>, CodecError> {
    if width == 0 || height == 0 || !width.is_multiple_of(BLOCK_PIXELS as u32) {
        return Err(CodecError::InvalidDimensions { width, height });
    }
    if slice_count == 0 || slice_count > height {
        return Err(CodecError::InvalidSliceCount {
            height,
            slices: slice_count,
        });
    }
    let blocks_per_row = (width / BLOCK_PIXELS as u32) as usize;
    let base_rows = height / slice_count;
    let extra = height % slice_count;
    let mut out = Vec::with_capacity(slice_count as usize);
    let mut row_start = 0u32;
    let mut block_offset = 0usize;
    for slice_id in 0..slice_count {
        let row_count = base_rows + u32::from(slice_id < extra);
        let block_count = row_count as usize * blocks_per_row;
        out.push(SliceGeometry {
            slice_id,
            row_start,
            row_count,
            block_offset,
            block_count,
            byte_offset: block_offset * BLOCK_BYTES,
            byte_len: block_count * BLOCK_BYTES,
        });
        row_start += row_count;
        block_offset += block_count;
    }
    Ok(out)
}

#[inline]
pub const fn rgb_to_ycocgr(p: Rgb10) -> (i32, i32, i32) {
    let r = p.r as i32;
    let g = p.g as i32;
    let b = p.b as i32;
    let co = r - b;
    let t = b + (co >> 1);
    let cg = g - t;
    let y = t + (cg >> 1);
    (y, co, cg)
}

#[inline]
pub const fn ycocgr_to_rgb(y: i32, co: i32, cg: i32) -> Rgb10 {
    let t = y - (cg >> 1);
    let g = cg + t;
    let b = t - (co >> 1);
    let r = b + co;
    Rgb10 {
        r: clamp_10bit(r),
        g: clamp_10bit(g),
        b: clamp_10bit(b),
    }
}

#[inline]
const fn clamp_10bit(v: i32) -> u16 {
    if v < 0 {
        0
    } else if v > 1023 {
        1023
    } else {
        v as u16
    }
}

#[inline]
pub const fn zigzag_encode(q: i32) -> u32 {
    ((q << 1) ^ (q >> 31)) as u32
}

#[inline]
pub const fn zigzag_decode(z: u32) -> i32 {
    ((z >> 1) as i32) ^ -((z & 1) as i32)
}

#[inline]
pub const fn quantize_delta(delta: i32, shift: u32) -> i32 {
    if shift == 0 {
        delta
    } else {
        (delta + (1 << (shift - 1))) >> shift
    }
}

#[inline]
const fn bits_needed(z: u32) -> u8 {
    (32 - z.leading_zeros()) as u8
}

#[inline]
const fn rgb_sq_err(a: Rgb10, b: Rgb10) -> u32 {
    let dr = a.r as i32 - b.r as i32;
    let dg = a.g as i32 - b.g as i32;
    let db = a.b as i32 - b.b as i32;
    (dr * dr + dg * dg + db * db) as u32
}

#[inline]
const fn pack_anchor(mode: u32, p: Rgb10) -> u32 {
    (mode & 0x3) | ((p.r as u32) << 2) | ((p.g as u32) << 12) | ((p.b as u32) << 22)
}

#[inline]
const fn unpack_anchor(w0: u32) -> Rgb10 {
    Rgb10 {
        r: ((w0 >> 2) & 0x3FF) as u16,
        g: ((w0 >> 12) & 0x3FF) as u16,
        b: ((w0 >> 22) & 0x3FF) as u16,
    }
}

#[inline]
const fn ramp16_level(c0: Rgb10, c1: Rgb10, k: u32) -> Rgb10 {
    let inv = 15 - k;
    Rgb10 {
        r: ((c0.r as u32 * inv + c1.r as u32 * k + 7) / 15) as u16,
        g: ((c0.g as u32 * inv + c1.g as u32 * k + 7) / 15) as u16,
        b: ((c0.b as u32 * inv + c1.b as u32 * k + 7) / 15) as u16,
    }
}

#[inline]
const fn expand4(q: u32) -> u16 {
    (((q << 6) | (q << 2) | (q >> 2)) & 0x3FF) as u16
}

#[inline]
const fn expand3(q: u32) -> u16 {
    (((q << 7) | (q << 4) | (q << 1) | (q >> 2)) & 0x3FF) as u16
}

#[inline]
const fn quant4(v: u16) -> u32 {
    (v as u32 * 15 + 511) / 1023
}

#[inline]
const fn quant3(v: u16) -> u32 {
    (v as u32 * 7 + 511) / 1023
}

#[inline]
fn pick_template(req_y: u8, req_co: u8, req_cg: u8) -> Option<(u32, u8, u8)> {
    for (idx, &(by, bco, bcg)) in TEMPLATES.iter().enumerate() {
        if req_y <= by && req_co <= bco && req_cg <= bcg {
            return Some((idx as u32, by, bco));
        }
    }
    None
}

fn estimate_min_shift(pixels: &[Rgb10; BLOCK_PIXELS]) -> u32 {
    let (mut py, mut pco, mut pcg) = rgb_to_ycocgr(pixels[0]);
    let mut ry = 0u8;
    let mut rco = 0u8;
    let mut rcg = 0u8;
    for &p in &pixels[1..] {
        let (y, co, cg) = rgb_to_ycocgr(p);
        let by = bits_needed(zigzag_encode(y - py));
        let bco = bits_needed(zigzag_encode(co - pco));
        let bcg = bits_needed(zigzag_encode(cg - pcg));
        if by > ry {
            ry = by;
        }
        if bco > rco {
            rco = bco;
        }
        if bcg > rcg {
            rcg = bcg;
        }
        py = y;
        pco = co;
        pcg = cg;
    }
    for s in 0u8..8 {
        if pick_template(
            ry.saturating_sub(s),
            rco.saturating_sub(s),
            rcg.saturating_sub(s),
        )
        .is_some()
        {
            return u32::from(s);
        }
    }
    7
}

fn try_encode_dpcm(pixels: &[Rgb10; BLOCK_PIXELS], shift: u32) -> Option<(Block96, u32)> {
    let (mut py, mut pco, mut pcg) = rgb_to_ycocgr(pixels[0]);
    let mut req_y = 0u8;
    let mut req_co = 0u8;
    let mut req_cg = 0u8;
    let mut sse = 0u32;

    for &p in &pixels[1..] {
        let (y, co, cg) = rgb_to_ycocgr(p);
        let qy = quantize_delta(y - py, shift);
        let qco = quantize_delta(co - pco, shift);
        let qcg = quantize_delta(cg - pcg, shift);

        let by = bits_needed(zigzag_encode(qy));
        let bco = bits_needed(zigzag_encode(qco));
        let bcg = bits_needed(zigzag_encode(qcg));
        if by > req_y {
            req_y = by;
        }
        if bco > req_co {
            req_co = bco;
        }
        if bcg > req_cg {
            req_cg = bcg;
        }

        py += qy << shift;
        pco += qco << shift;
        pcg += qcg << shift;

        if shift > 0 {
            let rec = ycocgr_to_rgb(py, pco, pcg);
            sse += rgb_sq_err(p, rec);
        }
    }

    let (tpl, by, bco) = pick_template(req_y, req_co, req_cg)?;
    let (mut py, mut pco, mut pcg) = rgb_to_ycocgr(pixels[0]);
    let shift_cg = by + bco;
    let mode = if shift >= 4 { 2u32 } else { 1u32 };
    let mut w1 = (shift & 0x3) | (tpl << 2);
    let mut w2 = 0u32;

    for (i, &p) in pixels.iter().enumerate().skip(1) {
        let (y, co, cg) = rgb_to_ycocgr(p);
        let qy = quantize_delta(y - py, shift);
        let qco = quantize_delta(co - pco, shift);
        let qcg = quantize_delta(cg - pcg, shift);
        py += qy << shift;
        pco += qco << shift;
        pcg += qcg << shift;
        let byte =
            zigzag_encode(qy) | (zigzag_encode(qco) << by) | (zigzag_encode(qcg) << shift_cg);
        if i <= 3 {
            w1 |= byte << (i * 8);
        } else {
            w2 |= byte << ((i - 4) * 8);
        }
    }

    let w0 = pack_anchor(mode, pixels[0]);
    Some((
        Block96 {
            words: [w0, w1, w2],
        },
        sse,
    ))
}

fn encode_ramp16(pixels: &[Rgb10; BLOCK_PIXELS], spans: [u32; 3]) -> (Block96, u32) {
    let dom = if spans[0] >= spans[1] && spans[0] >= spans[2] {
        0
    } else if spans[1] >= spans[2] {
        1
    } else {
        2
    };

    let mut i0 = 0usize;
    let mut i1 = 0usize;
    let mut min_v = pixels[0].channel(dom);
    let mut max_v = min_v;
    for (i, p) in pixels.iter().enumerate().skip(1) {
        let v = p.channel(dom);
        if v < min_v {
            min_v = v;
            i0 = i;
        }
        if v > max_v {
            max_v = v;
            i1 = i;
        }
    }

    let c0 = pixels[i0];
    let c1 = pixels[i1];
    let dr = c1.r as i32 - c0.r as i32;
    let dg = c1.g as i32 - c0.g as i32;
    let db = c1.b as i32 - c0.b as i32;
    let len2 = dr * dr + dg * dg + db * db;

    let mut w2 = 0u32;
    let mut sse = 0u32;
    for (i, &p) in pixels.iter().enumerate() {
        let k = if len2 == 0 {
            0u32
        } else {
            let proj = (p.r as i32 - c0.r as i32) * dr
                + (p.g as i32 - c0.g as i32) * dg
                + (p.b as i32 - c0.b as i32) * db;
            let num = proj * 15 + (len2 >> 1);
            if num <= 0 {
                0u32
            } else {
                ((num / len2) as u32).min(15)
            }
        };
        let rec = ramp16_level(c0, c1, k);
        w2 |= k << (4 * i);
        sse += rgb_sq_err(p, rec);
    }

    let w0 = pack_anchor(0, c0);
    let w1 = (c1.r as u32) | ((c1.g as u32) << 10) | ((c1.b as u32) << 20);
    (
        Block96 {
            words: [w0, w1, w2],
        },
        sse,
    )
}

fn encode_escape(pixels: &[Rgb10; BLOCK_PIXELS], spans: [u32; 3]) -> (Block96, u32) {
    let thin = if spans[2] <= spans[0] && spans[2] <= spans[1] {
        0u32
    } else if spans[0] <= spans[1] {
        1u32
    } else {
        2u32
    };

    let mut w0 = 3u32 | (thin << 2);
    let mut w1 = 0u32;
    let mut w2 = 0u32;
    let mut sse = 0u32;

    for (i, &p) in pixels.iter().enumerate() {
        let (code, rec) = match thin {
            0 => {
                let qr = quant4(p.r);
                let qg = quant4(p.g);
                let qb = quant3(p.b);
                (
                    qr | (qg << 4) | (qb << 8),
                    Rgb10 {
                        r: expand4(qr),
                        g: expand4(qg),
                        b: expand3(qb),
                    },
                )
            }
            1 => {
                let qg = quant4(p.g);
                let qb = quant4(p.b);
                let qr = quant3(p.r);
                (
                    qg | (qb << 4) | (qr << 8),
                    Rgb10 {
                        r: expand3(qr),
                        g: expand4(qg),
                        b: expand4(qb),
                    },
                )
            }
            _ => {
                let qb = quant4(p.b);
                let qr = quant4(p.r);
                let qg = quant3(p.g);
                (
                    qb | (qr << 4) | (qg << 8),
                    Rgb10 {
                        r: expand4(qr),
                        g: expand3(qg),
                        b: expand4(qb),
                    },
                )
            }
        };
        sse += rgb_sq_err(p, rec);
        match i {
            0 => w0 |= code << 8,
            1 => w0 |= code << 19,
            2 => {
                w0 |= (code & 0x3) << 30;
                w1 |= code >> 2;
            }
            3 => w1 |= code << 9,
            4 => w1 |= code << 20,
            5 => {
                w1 |= (code & 0x1) << 31;
                w2 |= code >> 1;
            }
            6 => w2 |= code << 10,
            _ => w2 |= code << 21,
        }
    }

    (
        Block96 {
            words: [w0, w1, w2],
        },
        sse,
    )
}

/// Deterministic `Block12bppV1` encoder matching `docs/protocol/codec-12bpp-v1.md` §3.
pub fn encode_block(pixels: &[Rgb10; BLOCK_PIXELS]) -> Block96 {
    let c0 = pixels[0];
    let mut c1 = c0;
    let mut has_c1 = false;
    let mut at_most_two = true;
    for &p in &pixels[1..] {
        if p == c0 {
            continue;
        }
        if !has_c1 {
            c1 = p;
            has_c1 = true;
        } else if p != c1 {
            at_most_two = false;
            break;
        }
    }
    if at_most_two {
        let w0 = pack_anchor(0, c0);
        let w1 = (c1.r as u32) | ((c1.g as u32) << 10) | ((c1.b as u32) << 20);
        let mut w2 = 0u32;
        if has_c1 {
            for (i, &p) in pixels.iter().enumerate() {
                if p != c0 {
                    w2 |= 15u32 << (4 * i);
                }
            }
        }
        return Block96 {
            words: [w0, w1, w2],
        };
    }

    let s_est = estimate_min_shift(pixels);
    if s_est == 0 {
        if let Some((blk, _)) = try_encode_dpcm(pixels, 0) {
            return blk;
        }
    }

    let mut best: Option<(Block96, u32)> = None;
    let mut best_shift = 8u32;
    let s0 = s_est.max(1);
    let s1 = (s0 + 1).min(7);
    if let Some(candidate) = try_encode_dpcm(pixels, s0) {
        best = Some(candidate);
        best_shift = s0;
    } else if s1 != s0 {
        if let Some(candidate) = try_encode_dpcm(pixels, s1) {
            best = Some(candidate);
            best_shift = s1;
        }
    }

    if best_shift == 1 {
        return best.expect("shift=1 candidate present").0;
    }

    let mut min_c = [1023u32; 3];
    let mut max_c = [0u32; 3];
    for p in pixels {
        for c in 0..3 {
            let v = p.channel(c);
            if v < min_c[c] {
                min_c[c] = v;
            }
            if v > max_c[c] {
                max_c[c] = v;
            }
        }
    }
    let spans = [
        max_c[0] - min_c[0],
        max_c[1] - min_c[1],
        max_c[2] - min_c[2],
    ];

    let ramp = encode_ramp16(pixels, spans);
    if best.is_none_or(|(_, sse)| ramp.1 < sse) {
        best = Some(ramp);
    }

    if best_shift >= 4 {
        let escape = encode_escape(pixels, spans);
        if best.is_none_or(|(_, sse)| escape.1 < sse) {
            best = Some(escape);
        }
    }

    best.expect("at least ramp or escape always succeeds").0
}

/// Fast, branch-safe decoder matching GPU shader semantics (ignores reserved bits;
/// maps invalid `thin == 3` to `0`).
pub fn decode_block(block: Block96) -> [Rgb10; BLOCK_PIXELS] {
    let [w0, w1, w2] = block.words;
    let mode = w0 & 0x3;
    let mut out = [Rgb10::default(); BLOCK_PIXELS];
    match mode {
        0 => {
            let c0 = unpack_anchor(w0);
            let c1 = Rgb10 {
                r: (w1 & 0x3FF) as u16,
                g: ((w1 >> 10) & 0x3FF) as u16,
                b: ((w1 >> 20) & 0x3FF) as u16,
            };
            for (i, px) in out.iter_mut().enumerate() {
                let k = (w2 >> (4 * i)) & 0xF;
                *px = ramp16_level(c0, c1, k);
            }
        }
        1 | 2 => {
            let p0 = unpack_anchor(w0);
            let shift = (if mode == 2 { 4 } else { 0 }) + (w1 & 0x3);
            let tpl = ((w1 >> 2) & 0xF) as usize;
            let (by, bco, bcg) = TEMPLATES[tpl];
            let mask_y = (1u32 << by) - 1;
            let mask_co = (1u32 << bco) - 1;
            let mask_cg = (1u32 << bcg) - 1;

            let deltas = [
                (w1 >> 8) & 0xFF,
                (w1 >> 16) & 0xFF,
                (w1 >> 24) & 0xFF,
                w2 & 0xFF,
                (w2 >> 8) & 0xFF,
                (w2 >> 16) & 0xFF,
                (w2 >> 24) & 0xFF,
            ];

            out[0] = p0;
            let (mut py, mut pco, mut pcg) = rgb_to_ycocgr(p0);
            for (i, &byte) in deltas.iter().enumerate() {
                let zy = byte & mask_y;
                let zco = (byte >> by) & mask_co;
                let zcg = (byte >> (by + bco)) & mask_cg;
                py += zigzag_decode(zy) << shift;
                pco += zigzag_decode(zco) << shift;
                pcg += zigzag_decode(zcg) << shift;
                out[i + 1] = ycocgr_to_rgb(py, pco, pcg);
            }
        }
        _ => {
            let thin_raw = (w0 >> 2) & 0x3;
            let thin = if thin_raw == 3 { 0 } else { thin_raw };
            let codes = [
                (w0 >> 8) & 0x7FF,
                (w0 >> 19) & 0x7FF,
                ((w0 >> 30) & 0x3) | ((w1 & 0x1FF) << 2),
                (w1 >> 9) & 0x7FF,
                (w1 >> 20) & 0x7FF,
                ((w1 >> 31) & 0x1) | ((w2 & 0x3FF) << 1),
                (w2 >> 10) & 0x7FF,
                (w2 >> 21) & 0x7FF,
            ];
            for (i, &code) in codes.iter().enumerate() {
                let q_lo = code & 0xF;
                let q_hi = (code >> 4) & 0xF;
                let q_thin = (code >> 8) & 0x7;
                out[i] = match thin {
                    0 => Rgb10 {
                        r: expand4(q_lo),
                        g: expand4(q_hi),
                        b: expand3(q_thin),
                    },
                    1 => Rgb10 {
                        r: expand3(q_thin),
                        g: expand4(q_lo),
                        b: expand4(q_hi),
                    },
                    _ => Rgb10 {
                        r: expand4(q_hi),
                        g: expand3(q_thin),
                        b: expand4(q_lo),
                    },
                };
            }
        }
    }
    out
}

/// Strict validating decoder that rejects non-zero reserved bits and invalid escape channel `3`.
pub fn decode_block_strict(block: Block96) -> Result<[Rgb10; BLOCK_PIXELS], CodecError> {
    let [w0, w1, _] = block.words;
    let mode = (w0 & 0x3) as u8;
    match mode {
        0 => {
            if w1 >> 30 != 0 {
                return Err(CodecError::InvalidReservedBits { mode, word: w1 });
            }
        }
        1 | 2 => {
            if (w1 >> 6) & 0x3 != 0 {
                return Err(CodecError::InvalidReservedBits { mode, word: w1 });
            }
        }
        _ => {
            if (w0 >> 4) & 0xF != 0 {
                return Err(CodecError::InvalidReservedBits { mode, word: w0 });
            }
            let thin = ((w0 >> 2) & 0x3) as u8;
            if thin == 3 {
                return Err(CodecError::InvalidEscapeChannel(thin));
            }
        }
    }
    Ok(decode_block(block))
}

pub fn encode_frame_rgb10a2(
    width: u32,
    height: u32,
    pixels: &[u32],
) -> Result<Vec<u32>, CodecError> {
    if width == 0 || height == 0 || !width.is_multiple_of(BLOCK_PIXELS as u32) {
        return Err(CodecError::InvalidDimensions { width, height });
    }
    let expected = width as usize * height as usize;
    if pixels.len() != expected {
        return Err(CodecError::BufferLengthMismatch {
            expected,
            actual: pixels.len(),
        });
    }
    let total_blocks = expected / BLOCK_PIXELS;
    let mut words = Vec::with_capacity(total_blocks * BLOCK_WORDS);
    for chunk in pixels.as_chunks::<BLOCK_PIXELS>().0 {
        let mut blk_px = [Rgb10::default(); BLOCK_PIXELS];
        for (dst, &src) in blk_px.iter_mut().zip(chunk) {
            *dst = Rgb10::unpack_rgb10a2(src);
        }
        let encoded = encode_block(&blk_px);
        words.extend_from_slice(&encoded.words);
    }
    Ok(words)
}

pub fn decode_frame_rgb10a2(
    width: u32,
    height: u32,
    words: &[u32],
) -> Result<Vec<u32>, CodecError> {
    if width == 0 || height == 0 || !width.is_multiple_of(BLOCK_PIXELS as u32) {
        return Err(CodecError::InvalidDimensions { width, height });
    }
    let total_pixels = width as usize * height as usize;
    let expected_words = (total_pixels / BLOCK_PIXELS) * BLOCK_WORDS;
    if words.len() != expected_words {
        return Err(CodecError::BufferLengthMismatch {
            expected: expected_words,
            actual: words.len(),
        });
    }
    let mut pixels = Vec::with_capacity(total_pixels);
    for chunk in words.as_chunks::<BLOCK_WORDS>().0 {
        let decoded = decode_block(Block96 {
            words: [chunk[0], chunk[1], chunk[2]],
        });
        for p in decoded {
            pixels.push(p.pack_rgb10a2());
        }
    }
    Ok(pixels)
}

#[derive(Debug, Clone, Default)]
pub struct QualityStats {
    pub blocks: usize,
    pub lossless_blocks: usize,
    pub max_channel_error: u16,
    pub total_sse: u64,
    pub mode_counts: [usize; 4],
    pub dpcm_shift_counts: [usize; 8],
}

impl QualityStats {
    pub fn psnr_db(&self) -> f64 {
        if self.blocks == 0 || self.total_sse == 0 {
            return f64::INFINITY;
        }
        let mse = self.total_sse as f64 / (self.blocks * BLOCK_PIXELS * 3) as f64;
        10.0 * ((1023.0_f64 * 1023.0_f64) / mse).log10()
    }

    pub fn lossless_ratio(&self) -> f64 {
        if self.blocks == 0 {
            0.0
        } else {
            self.lossless_blocks as f64 / self.blocks as f64
        }
    }
}

pub fn evaluate_blocks(blocks: &[[Rgb10; BLOCK_PIXELS]]) -> QualityStats {
    let mut stats = QualityStats {
        blocks: blocks.len(),
        ..QualityStats::default()
    };
    for blk in blocks {
        let encoded = encode_block(blk);
        let decoded = decode_block_strict(encoded).expect("encoder output must be strictly valid");
        let mode = (encoded.words[0] & 0x3) as usize;
        stats.mode_counts[mode] += 1;
        if mode == 1 || mode == 2 {
            let shift = ((if mode == 2 { 4 } else { 0 }) + (encoded.words[1] & 0x3)) as usize;
            stats.dpcm_shift_counts[shift] += 1;
        }
        let mut block_sse = 0u64;
        for (a, b) in blk.iter().zip(decoded.iter()) {
            let er = a.r.abs_diff(b.r);
            let eg = a.g.abs_diff(b.g);
            let eb = a.b.abs_diff(b.b);
            stats.max_channel_error = stats.max_channel_error.max(er).max(eg).max(eb);
            block_sse += u64::from(er) * u64::from(er)
                + u64::from(eg) * u64::from(eg)
                + u64::from(eb) * u64::from(eb);
        }
        if block_sse == 0 {
            stats.lossless_blocks += 1;
        }
        stats.total_sse += block_sse;
    }
    stats
}

/// Deterministic golden vectors and 4K synthetic test frame shared by CPU, Metal, and HLSL checks.
pub mod vectors {
    use super::*;

    struct SplitMix64(u64);
    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn range(&mut self, bound: u32) -> u32 {
            (self.next_u64() % u64::from(bound)) as u32
        }
        fn signed(&mut self, half: i32) -> i32 {
            self.range((2 * half + 1) as u32) as i32 - half
        }
    }

    fn make_dpcm_block_for_template(
        tpl_idx: usize,
        shift: u32,
        rng: &mut SplitMix64,
    ) -> [Rgb10; BLOCK_PIXELS] {
        let (by, bco, bcg) = TEMPLATES[tpl_idx];
        let base = Rgb10::new(512, 512, 512);
        let (mut py, mut pco, mut pcg) = rgb_to_ycocgr(base);
        let mut out = [base; BLOCK_PIXELS];
        let max_q = |bits: u8| -> i32 {
            if bits == 0 {
                0
            } else {
                (1i32 << (bits - 1)) - 1
            }
        };
        let min_q = |bits: u8| -> i32 {
            if bits == 0 {
                0
            } else {
                -(1i32 << (bits - 1))
            }
        };
        for (i, slot) in out.iter_mut().enumerate().skip(1) {
            let qy = if i == 1 {
                max_q(by)
            } else if i == 2 {
                min_q(by)
            } else if by == 0 {
                0
            } else {
                rng.signed(max_q(by))
            };
            let qco = if i == 3 {
                max_q(bco)
            } else if i == 4 {
                min_q(bco)
            } else if bco == 0 {
                0
            } else {
                rng.signed(max_q(bco))
            };
            let qcg = if i == 5 {
                max_q(bcg)
            } else if i == 6 {
                min_q(bcg)
            } else if bcg == 0 {
                0
            } else {
                rng.signed(max_q(bcg))
            };
            let step_y = qy << shift;
            let step_co = qco << shift;
            let step_cg = qcg << shift;
            let cand = ycocgr_to_rgb(py + step_y, pco + step_co, pcg + step_cg);
            let (ny, nco, ncg) = rgb_to_ycocgr(cand);
            py = ny;
            pco = nco;
            pcg = ncg;
            *slot = cand;
        }
        out
    }

    /// Generate a comprehensive deterministic vector set covering all modes, templates,
    /// shifts, extreme colors, AA text, gradients, game textures, and escape branches.
    pub fn golden_blocks() -> Vec<[Rgb10; BLOCK_PIXELS]> {
        let mut rng = SplitMix64(0x5555_4531_0000_0003);
        let mut blocks = Vec::with_capacity(4096);

        // 1. Extreme solids.
        for c in [
            Rgb10::new(0, 0, 0),
            Rgb10::new(1023, 1023, 1023),
            Rgb10::new(1023, 0, 0),
            Rgb10::new(0, 1023, 0),
            Rgb10::new(0, 0, 1023),
            Rgb10::new(1023, 1023, 0),
            Rgb10::new(0, 1023, 1023),
            Rgb10::new(1023, 0, 1023),
            Rgb10::new(512, 512, 512),
            Rgb10::new(1, 2, 3),
        ] {
            blocks.push([c; BLOCK_PIXELS]);
        }

        // 2. Sharp two-color UI / text patterns.
        let pairs = [
            (Rgb10::new(0, 0, 0), Rgb10::new(1023, 1023, 1023)),
            (Rgb10::new(80, 96, 120), Rgb10::new(920, 940, 960)),
            (Rgb10::new(1023, 0, 0), Rgb10::new(0, 1023, 1023)),
            (Rgb10::new(40, 44, 52), Rgb10::new(224, 108, 117)),
        ];
        for (a, b) in pairs {
            for mask in [
                0b1010_1010u8,
                0b0001_1000,
                0b1111_0000,
                0b0000_0001,
                0b1000_0000,
            ] {
                let mut blk = [a; BLOCK_PIXELS];
                for (i, slot) in blk.iter_mut().enumerate() {
                    if (mask >> i) & 1 != 0 {
                        *slot = b;
                    }
                }
                blocks.push(blk);
            }
        }

        // 3. Anti-aliased text stems (Ramp16).
        for (bg, fg) in [
            (Rgb10::new(0, 0, 0), Rgb10::new(1023, 1023, 1023)),
            (Rgb10::new(80, 96, 120), Rgb10::new(920, 940, 960)),
            (Rgb10::new(980, 980, 980), Rgb10::new(40, 120, 880)),
        ] {
            let alphas = [0u32, 2, 7, 15, 15, 11, 4, 0];
            let mut blk = [bg; BLOCK_PIXELS];
            for (i, &a) in alphas.iter().enumerate() {
                blk[i] = ramp16_level(bg, fg, a);
            }
            blocks.push(blk);
            // Non-exact alpha blends (1/4, 1/2, 3/4).
            let mut blk2 = [bg; BLOCK_PIXELS];
            for (i, &num) in [0u32, 1, 2, 3, 4, 3, 1, 0].iter().enumerate() {
                blk2[i] = Rgb10::new(
                    ((bg.r as u32 * (4 - num) + fg.r as u32 * num) / 4) as u16,
                    ((bg.g as u32 * (4 - num) + fg.g as u32 * num) / 4) as u16,
                    ((bg.b as u32 * (4 - num) + fg.b as u32 * num) / 4) as u16,
                );
            }
            blocks.push(blk2);
        }

        // 4. Every DPCM template (0..16) across shifts 0..=7.
        for shift in 0u32..=7 {
            for tpl in 0..TEMPLATES.len() {
                blocks.push(make_dpcm_block_for_template(tpl, shift, &mut rng));
            }
        }

        // 5. Explicit DirectRgbEscape blocks favoring thin = 0 (B), 1 (R), 2 (G) via smallest span.
        for thin_bias in 0..3 {
            for _ in 0..32 {
                let mut blk = [Rgb10::default(); BLOCK_PIXELS];
                for px in &mut blk {
                    let hi0 = rng.range(1024) as u16;
                    let hi1 = rng.range(1024) as u16;
                    let lo = (384 + rng.range(256)) as u16;
                    *px = match thin_bias {
                        0 => Rgb10::new(hi0, hi1, lo),
                        1 => Rgb10::new(lo, hi0, hi1),
                        _ => Rgb10::new(hi1, lo, hi0),
                    };
                }
                blocks.push(blk);
            }
        }

        // 6. Smooth 10-bit gradients.
        for step in [1u16, 2, 4, 8] {
            for base in [0u16, 250, 500, 750] {
                let mut blk = [Rgb10::default(); BLOCK_PIXELS];
                for (i, px) in blk.iter_mut().enumerate() {
                    let d = i as u16 * step;
                    *px = Rgb10::new(
                        (base + d).min(1023),
                        (base + d / 2).min(1023),
                        (1023u16.saturating_sub(base + d)).min(1023),
                    );
                }
                blocks.push(blk);
            }
        }

        // 7. Random correlated game-like textures (various step magnitudes).
        for step in [4i32, 12, 24, 56, 120] {
            for _ in 0..256 {
                let mut r = rng.range(1024) as i32;
                let mut g = rng.range(1024) as i32;
                let mut b = rng.range(1024) as i32;
                let mut blk = [Rgb10::default(); BLOCK_PIXELS];
                for px in &mut blk {
                    *px = Rgb10::new(clamp_10bit(r), clamp_10bit(g), clamp_10bit(b));
                    r = (r + rng.signed(step)).clamp(0, 1023);
                    g = (g + rng.signed(step)).clamp(0, 1023);
                    b = (b + rng.signed(step)).clamp(0, 1023);
                }
                blocks.push(blk);
            }
        }

        // 8. Pure uniform white noise stress.
        for _ in 0..512 {
            let mut blk = [Rgb10::default(); BLOCK_PIXELS];
            for px in &mut blk {
                *px = Rgb10::new(
                    rng.range(1024) as u16,
                    rng.range(1024) as u16,
                    rng.range(1024) as u16,
                );
            }
            blocks.push(blk);
        }

        blocks
    }

    /// Generate a deterministic 4K (3840x2160) 4-quadrant test frame packed as `RGB10A2` u32s:
    /// - Top-left: sharp IDE / anti-aliased text & UI grid
    /// - Top-right: smooth 10-bit gradient
    /// - Bottom-left: correlated high-detail game-like texture
    /// - Bottom-right: extreme saturated patterns & pseudo-random noise
    pub fn generate_test_frame_rgb10a2(width: u32, height: u32) -> Vec<u32> {
        let mut pixels = Vec::with_capacity(width as usize * height as usize);
        let half_w = width / 2;
        let half_h = height / 2;
        for y in 0..height {
            for x in 0..width {
                let p = if y < half_h && x < half_w {
                    // IDE / sharp UI + AA text strokes.
                    let bg = Rgb10::new(72, 84, 104);
                    let fg = Rgb10::new(936, 948, 964);
                    let accent = Rgb10::new(220, 812, 540);
                    let cell_x = x % 16;
                    let cell_y = y % 24;
                    if cell_y == 0 || cell_x == 0 {
                        Rgb10::new(112, 128, 152)
                    } else if (4..18).contains(&cell_y) && (3..12).contains(&cell_x) {
                        let hash = ((x / 16).wrapping_mul(31) ^ (y / 24).wrapping_mul(17)) & 7;
                        let target = if hash == 0 { accent } else { fg };
                        let alpha = if cell_x == 3 || cell_x == 11 {
                            5
                        } else if cell_x == 4 || cell_x == 10 {
                            11
                        } else if ((cell_x + cell_y + hash) % 3) == 0 {
                            15
                        } else {
                            0
                        };
                        ramp16_level(bg, target, alpha)
                    } else {
                        bg
                    }
                } else if y < half_h {
                    // Smooth 10-bit gradient.
                    let lx = x - half_w;
                    let r = ((lx * 1023) / half_w.max(1)) as u16;
                    let g = ((y * 1023) / half_h.max(1)) as u16;
                    let b = (((lx + y) * 511) / (half_w + half_h).max(1)) as u16;
                    Rgb10::new(r, g, b)
                } else if x < half_w {
                    // Correlated natural/game-like smooth waves + fine detail.
                    let ly = y - half_h;
                    let wave1 = (((x * 7 + ly * 3) & 255) as i32 - 128).abs() * 4;
                    let wave2 = (((x * 3 + ly * 11) & 127) as i32 - 64).abs() * 6;
                    let fine = (((x.wrapping_mul(2654435761) ^ ly.wrapping_mul(2246822519)) >> 24)
                        & 31) as i32
                        - 16;
                    Rgb10::new(
                        clamp_10bit(200 + wave1 + fine),
                        clamp_10bit(180 + wave2 + fine),
                        clamp_10bit(320 + (wave1 + wave2) / 2 - fine),
                    )
                } else {
                    // High-frequency noise & extreme chroma stress.
                    let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        ^ (y as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    h ^= h >> 30;
                    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
                    h ^= h >> 27;
                    Rgb10::new(
                        (h & 0x3FF) as u16,
                        ((h >> 10) & 0x3FF) as u16,
                        ((h >> 20) & 0x3FF) as u16,
                    )
                };
                pixels.push(p.pack_rgb10a2());
            }
        }
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ycocgr_is_mathematically_reversible() {
        // Exhaustive corners + dense 3D lattice across [0..1023]^3.
        let samples = [0u16, 1, 2, 3, 255, 511, 512, 767, 1021, 1022, 1023];
        for &r in &samples {
            for &g in &samples {
                for &b in &samples {
                    let p = Rgb10::new(r, g, b);
                    let (y, co, cg) = rgb_to_ycocgr(p);
                    assert!((0..=1023).contains(&y));
                    assert!((-1023..=1023).contains(&co));
                    assert!((-1023..=1023).contains(&cg));
                    assert_eq!(ycocgr_to_rgb(y, co, cg), p);
                }
            }
        }
    }

    #[test]
    fn zigzag_is_bijective_over_full_delta_range() {
        for q in -2048..=2048 {
            assert_eq!(zigzag_decode(zigzag_encode(q)), q);
        }
        assert_eq!(zigzag_encode(0), 0);
        assert_eq!(zigzag_encode(-1), 1);
        assert_eq!(zigzag_encode(1), 2);
        assert_eq!(zigzag_encode(-2), 3);
        assert_eq!(zigzag_encode(2), 4);
    }

    #[test]
    fn golden_vectors_cover_all_modes_shifts_templates_and_thin_channels() {
        let blocks = vectors::golden_blocks();
        let mut modes = [0usize; 4];
        let mut shifts = [0usize; 8];
        let mut templates = [0usize; 16];
        let mut thins = [0usize; 3];

        for blk in &blocks {
            let encoded = encode_block(blk);
            let round_bytes = Block96::from_le_bytes(encoded.to_le_bytes());
            assert_eq!(round_bytes, encoded);
            let decoded = decode_block_strict(encoded).expect("valid block");
            assert_eq!(decoded, decode_block(encoded));

            let mode = (encoded.words[0] & 0x3) as usize;
            modes[mode] += 1;
            if mode == 1 || mode == 2 {
                let shift = ((if mode == 2 { 4 } else { 0 }) + (encoded.words[1] & 0x3)) as usize;
                let tpl = ((encoded.words[1] >> 2) & 0xF) as usize;
                shifts[shift] += 1;
                templates[tpl] += 1;
                if shift == 0 {
                    assert_eq!(&decoded, blk, "shift=0 DPCM must be lossless");
                }
            } else if mode == 3 {
                let thin = ((encoded.words[0] >> 2) & 0x3) as usize;
                thins[thin] += 1;
                for (a, b) in blk.iter().zip(decoded.iter()) {
                    assert!(a.r.abs_diff(b.r) <= 73);
                    assert!(a.g.abs_diff(b.g) <= 73);
                    assert!(a.b.abs_diff(b.b) <= 73);
                }
            }
        }

        assert!(modes.iter().all(|&c| c > 0), "modes={modes:?}");
        assert!(shifts.iter().all(|&c| c > 0), "shifts={shifts:?}");
        assert!(templates.iter().all(|&c| c > 0), "templates={templates:?}");
        assert!(thins.iter().all(|&c| c > 0), "thins={thins:?}");
    }

    #[test]
    fn solid_and_two_color_blocks_are_bit_exact_lossless() {
        let a = Rgb10::new(17, 513, 1022);
        let b = Rgb10::new(1000, 5, 333);
        let solid = [a; BLOCK_PIXELS];
        assert_eq!(decode_block_strict(encode_block(&solid)).unwrap(), solid);

        let two = [a, b, b, a, b, a, a, b];
        let enc = encode_block(&two);
        assert_eq!(enc.mode(), BlockMode::Ramp16);
        assert_eq!(decode_block_strict(enc).unwrap(), two);
    }

    #[test]
    fn strict_decoder_rejects_reserved_bits_and_invalid_escape() {
        assert!(matches!(
            decode_block_strict(Block96 {
                words: [0, 1 << 30, 0]
            }),
            Err(CodecError::InvalidReservedBits { mode: 0, .. })
        ));
        assert!(matches!(
            decode_block_strict(Block96 {
                words: [1, 1 << 6, 0]
            }),
            Err(CodecError::InvalidReservedBits { mode: 1, .. })
        ));
        assert!(matches!(
            decode_block_strict(Block96 {
                words: [2, 1 << 7, 0]
            }),
            Err(CodecError::InvalidReservedBits { mode: 2, .. })
        ));
        assert!(matches!(
            decode_block_strict(Block96 {
                words: [3 | (1 << 4), 0, 0]
            }),
            Err(CodecError::InvalidReservedBits { mode: 3, .. })
        ));
        assert!(matches!(
            decode_block_strict(Block96 {
                words: [3 | (3 << 2), 0, 0]
            }),
            Err(CodecError::InvalidEscapeChannel(3))
        ));
        // Unchecked GPU-compatible decoder handles malformed input without panicking.
        let _ = decode_block(Block96 {
            words: [u32::MAX, u32::MAX, u32::MAX],
        });
    }

    #[test]
    fn slice_geometry_for_4k_matches_spec() {
        let slices = slice_geometries(3840, 2160, 32).unwrap();
        assert_eq!(slices.len(), 32);
        let total_rows: u32 = slices.iter().map(|s| s.row_count).sum();
        let total_bytes: usize = slices.iter().map(|s| s.byte_len).sum();
        assert_eq!(total_rows, 2160);
        assert_eq!(total_bytes, 12_441_600);
        assert_eq!(slices[0].row_count, 68);
        assert_eq!(slices[0].byte_len, 391_680);
        assert_eq!(slices[16].row_count, 67);
        assert_eq!(slices[16].byte_len, 385_920);
        assert_eq!(slices[31].row_start + slices[31].row_count, 2160);
    }

    #[test]
    fn frame_roundtrip_and_pixel_pack_swizzle() {
        let p = Rgb10::new(123, 456, 789);
        assert_eq!(Rgb10::unpack_rgb10a2(p.pack_rgb10a2()), p);
        assert_eq!(Rgb10::unpack_bgr10a2(p.pack_bgr10a2()), p);

        let frame = vectors::generate_test_frame_rgb10a2(64, 32);
        let encoded = encode_frame_rgb10a2(64, 32, &frame).unwrap();
        assert_eq!(encoded.len(), (64 / 8) * 32 * 3);
        let decoded = decode_frame_rgb10a2(64, 32, &encoded).unwrap();
        assert_eq!(decoded.len(), frame.len());
    }
}
