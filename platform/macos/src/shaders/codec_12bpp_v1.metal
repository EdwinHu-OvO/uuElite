// Block12bppV1 Metal Compute Encoder matching docs/protocol/codec-12bpp-v1.md.
// Division-free 32-bit integer arithmetic + packed YCoCg-R + zero thread-local spills.

#include <metal_stdlib>
using namespace metal;

struct EncodeParams {
    uint width;
    uint blocks_per_row;
    uint row_start;
    uint row_count;
    uint block_base;
};

constant uchar3 TEMPLATES[16] = {
    uchar3(8, 0, 0),
    uchar3(6, 1, 1),
    uchar3(6, 2, 0),
    uchar3(6, 0, 2),
    uchar3(5, 2, 1),
    uchar3(5, 1, 2),
    uchar3(4, 2, 2),
    uchar3(4, 3, 1),
    uchar3(4, 1, 3),
    uchar3(4, 4, 0),
    uchar3(4, 0, 4),
    uchar3(3, 3, 2),
    uchar3(3, 2, 3),
    uchar3(2, 3, 3),
    uchar3(2, 4, 2),
    uchar3(2, 2, 4),
};

inline uint3 unpack_px(uint w) {
    return uint3(w & 0x3FFu, (w >> 10) & 0x3FFu, (w >> 20) & 0x3FFu);
}

inline int3 rgb_to_ycocgr(uint3 rgb) {
    int r = int(rgb.x);
    int g = int(rgb.y);
    int b = int(rgb.z);
    int co = r - b;
    int t = b + (co >> 1);
    int cg = g - t;
    int y = t + (cg >> 1);
    return int3(y, co, cg);
}

inline uint pack_ycc(int3 ycc) {
    return uint(ycc.x) | (uint(ycc.y + 1023) << 10) | (uint(ycc.z + 1023) << 21);
}

inline int3 unpack_ycc(uint w) {
    return int3(
        int(w & 0x3FFu),
        int((w >> 10) & 0x7FFu) - 1023,
        int((w >> 21) & 0x7FFu) - 1023
    );
}

inline uint3 ycocgr_to_rgb(int3 ycocg) {
    int t = ycocg.x - (ycocg.z >> 1);
    int g = ycocg.z + t;
    int b = t - (ycocg.y >> 1);
    int r = b + ycocg.y;
    return uint3(
        uint(clamp(r, 0, 1023)),
        uint(clamp(g, 0, 1023)),
        uint(clamp(b, 0, 1023))
    );
}

inline uint zigzag_encode(int q) {
    return uint((q << 1) ^ (q >> 31));
}

inline uint bits_needed(uint z) {
    return 32u - clz(z);
}

inline int quantize_delta(int delta, uint shift) {
    return (shift == 0u) ? delta : ((delta + (1 << (shift - 1u))) >> shift);
}

inline uint rgb_sq_err(uint3 a, uint3 b) {
    int3 d = int3(a) - int3(b);
    return uint(d.x * d.x + d.y * d.y + d.z * d.z);
}

inline uint pack_anchor(uint mode, uint3 p) {
    return (mode & 3u) | (p.x << 2) | (p.y << 12) | (p.z << 22);
}

// Exact integer division by 15 for all x in [0, 15359].
inline uint3 div15_u3(uint3 x) {
    return (x * 4369u + 4369u) >> 16;
}

// Exact integer division by 1023 for all x in [0, 19999].
inline uint div1023_u(uint x) {
    uint t = x + 1u;
    return (t + (t >> 10)) >> 10;
}

// Exact min(15, u / d) in 4 conditional subtractions (zero integer divider).
inline uint div_clamped_15(uint u, uint d) {
    uint k = 0u;
    if (u >= (d << 3)) { u -= (d << 3); k |= 8u; }
    if (u >= (d << 2)) { u -= (d << 2); k |= 4u; }
    if (u >= (d << 1)) { u -= (d << 1); k |= 2u; }
    if (u >= d)        { k |= 1u; }
    return k;
}

inline uint3 ramp16_level(uint3 c0, uint3 c1, uint k) {
    return div15_u3(c0 * (15u - k) + c1 * k + 7u);
}

inline uint quant4(uint v) {
    return div1023_u(v * 15u + 511u);
}

inline uint quant3(uint v) {
    return div1023_u(v * 7u + 511u);
}

inline uint expand4(uint q) {
    return ((q << 6) | (q << 2) | (q >> 2)) & 0x3FFu;
}

inline uint expand3(uint q) {
    return ((q << 7) | (q << 4) | (q << 1) | (q >> 2)) & 0x3FFu;
}

inline uint pick_template(uint ry, uint rco, uint rcg) {
    if (ry + rco + rcg > 8u) return 16u;
    if (rco == 0u && rcg == 0u) return 0u;
    if (ry <= 6u) {
        if (rco <= 1u && rcg <= 1u) return 1u;
        if (rco <= 2u && rcg == 0u) return 2u;
        if (rco == 0u && rcg <= 2u) return 3u;
    }
    if (ry <= 5u) {
        if (rco <= 2u && rcg <= 1u) return 4u;
        if (rco <= 1u && rcg <= 2u) return 5u;
    }
    if (ry <= 4u) {
        if (rco <= 2u && rcg <= 2u) return 6u;
        if (rco <= 3u && rcg <= 1u) return 7u;
        if (rco <= 1u && rcg <= 3u) return 8u;
        if (rco <= 4u && rcg == 0u) return 9u;
        if (rco == 0u && rcg <= 4u) return 10u;
    }
    if (ry <= 3u) {
        if (rco <= 3u && rcg <= 2u) return 11u;
        if (rco <= 2u && rcg <= 3u) return 12u;
    }
    if (ry <= 2u) {
        if (rco <= 3u && rcg <= 3u) return 13u;
        if (rco <= 4u && rcg <= 2u) return 14u;
        if (rco <= 2u && rcg <= 4u) return 15u;
    }
    return 16u;
}

inline bool try_encode_dpcm(
    thread const uint px[8],
    thread const uint ycc[8],
    uint shift,
    thread uint3& out_words,
    thread uint& out_sse
) {
    uint3 p0 = unpack_px(px[0]);
    int3 pred = unpack_ycc(ycc[0]);
    uint req_y = 0u;
    uint req_co = 0u;
    uint req_cg = 0u;
    uint sse = 0u;

    for (uint i = 1u; i < 8u; ++i) {
        int3 cur = unpack_ycc(ycc[i]);
        int qy = quantize_delta(cur.x - pred.x, shift);
        int qco = quantize_delta(cur.y - pred.y, shift);
        int qcg = quantize_delta(cur.z - pred.z, shift);

        req_y = max(req_y, bits_needed(zigzag_encode(qy)));
        req_co = max(req_co, bits_needed(zigzag_encode(qco)));
        req_cg = max(req_cg, bits_needed(zigzag_encode(qcg)));

        pred.x += qy << shift;
        pred.y += qco << shift;
        pred.z += qcg << shift;

        if (shift > 0u) {
            sse += rgb_sq_err(unpack_px(px[i]), ycocgr_to_rgb(pred));
        }
    }

    uint tpl = pick_template(req_y, req_co, req_cg);
    if (tpl >= 16u) {
        return false;
    }

    uchar3 t = TEMPLATES[tpl];
    uint by = uint(t.x);
    uint shift_cg = by + uint(t.y);
    uint mode = (shift >= 4u) ? 2u : 1u;
    uint w1 = (shift & 3u) | (tpl << 2);
    uint w2 = 0u;

    pred = unpack_ycc(ycc[0]);
    for (uint i = 1u; i < 8u; ++i) {
        int3 cur = unpack_ycc(ycc[i]);
        int qy = quantize_delta(cur.x - pred.x, shift);
        int qco = quantize_delta(cur.y - pred.y, shift);
        int qcg = quantize_delta(cur.z - pred.z, shift);
        pred.x += qy << shift;
        pred.y += qco << shift;
        pred.z += qcg << shift;
        uint b = zigzag_encode(qy) | (zigzag_encode(qco) << by) | (zigzag_encode(qcg) << shift_cg);
        if (i <= 3u) {
            w1 |= b << (i * 8u);
        } else {
            w2 |= b << ((i - 4u) * 8u);
        }
    }

    out_words = uint3(pack_anchor(mode, p0), w1, w2);
    out_sse = sse;
    return true;
}

inline uint3 encode_ramp16(thread const uint px[8], uint3 spans, thread uint& out_sse) {
    uint dom = (spans.x >= spans.y && spans.x >= spans.z) ? 0u : ((spans.y >= spans.z) ? 1u : 2u);
    uint shift_dom = dom * 10u;

    uint i0 = 0u;
    uint i1 = 0u;
    uint min_v = (px[0] >> shift_dom) & 0x3FFu;
    uint max_v = min_v;
    for (uint i = 1u; i < 8u; ++i) {
        uint v = (px[i] >> shift_dom) & 0x3FFu;
        if (v < min_v) {
            min_v = v;
            i0 = i;
        }
        if (v > max_v) {
            max_v = v;
            i1 = i;
        }
    }

    uint3 c0 = unpack_px(px[i0]);
    uint3 c1 = unpack_px(px[i1]);
    int3 d = int3(c1) - int3(c0);
    int len2 = d.x * d.x + d.y * d.y + d.z * d.z;
    uint ulen2 = uint(len2);

    uint w2 = 0u;
    uint sse = 0u;
    for (uint i = 0u; i < 8u; ++i) {
        uint3 p = unpack_px(px[i]);
        uint k = 0u;
        if (len2 != 0) {
            int3 dp = int3(p) - int3(c0);
            int proj = dp.x * d.x + dp.y * d.y + dp.z * d.z;
            int num = proj * 15 + (len2 >> 1);
            if (num > 0) {
                k = div_clamped_15(uint(num), ulen2);
            }
        }
        w2 |= k << (4u * i);
        sse += rgb_sq_err(p, ramp16_level(c0, c1, k));
    }

    uint w0 = pack_anchor(0u, c0);
    uint w1 = c1.x | (c1.y << 10) | (c1.z << 20);
    out_sse = sse;
    return uint3(w0, w1, w2);
}

inline uint3 encode_escape(thread const uint px[8], uint3 spans, thread uint& out_sse) {
    uint thin = (spans.z <= spans.x && spans.z <= spans.y) ? 0u : ((spans.x <= spans.y) ? 1u : 2u);
    uint w0 = 3u | (thin << 2);
    uint w1 = 0u;
    uint w2 = 0u;
    uint sse = 0u;

    for (uint i = 0u; i < 8u; ++i) {
        uint3 p = unpack_px(px[i]);
        uint code;
        uint3 rec;
        if (thin == 0u) {
            uint qr = quant4(p.x);
            uint qg = quant4(p.y);
            uint qb = quant3(p.z);
            code = qr | (qg << 4) | (qb << 8);
            rec = uint3(expand4(qr), expand4(qg), expand3(qb));
        } else if (thin == 1u) {
            uint qg = quant4(p.y);
            uint qb = quant4(p.z);
            uint qr = quant3(p.x);
            code = qg | (qb << 4) | (qr << 8);
            rec = uint3(expand3(qr), expand4(qg), expand4(qb));
        } else {
            uint qb = quant4(p.z);
            uint qr = quant4(p.x);
            uint qg = quant3(p.y);
            code = qb | (qr << 4) | (qg << 8);
            rec = uint3(expand4(qr), expand3(qg), expand4(qb));
        }
        sse += rgb_sq_err(p, rec);
        if (i == 0u) {
            w0 |= code << 8;
        } else if (i == 1u) {
            w0 |= code << 19;
        } else if (i == 2u) {
            w0 |= (code & 3u) << 30;
            w1 |= code >> 2;
        } else if (i == 3u) {
            w1 |= code << 9;
        } else if (i == 4u) {
            w1 |= code << 20;
        } else if (i == 5u) {
            w1 |= (code & 1u) << 31;
            w2 |= code >> 1;
        } else if (i == 6u) {
            w2 |= code << 10;
        } else {
            w2 |= code << 21;
        }
    }

    out_sse = sse;
    return uint3(w0, w1, w2);
}

inline uint3 encode_block_12bpp_v1(thread const uint px[8]) {
    uint p0_word = px[0];
    uint p1_word = p0_word;
    bool has_c1 = false;
    bool at_most_two = true;
    for (uint i = 1u; i < 8u; ++i) {
        uint w = px[i];
        if (w == p0_word) {
            continue;
        }
        if (!has_c1) {
            p1_word = w;
            has_c1 = true;
        } else if (w != p1_word) {
            at_most_two = false;
            break;
        }
    }
    if (at_most_two) {
        uint3 c0 = unpack_px(p0_word);
        uint3 c1 = unpack_px(p1_word);
        uint w0 = pack_anchor(0u, c0);
        uint w1 = c1.x | (c1.y << 10) | (c1.z << 20);
        uint w2 = 0u;
        if (has_c1) {
            for (uint i = 0u; i < 8u; ++i) {
                if (px[i] != p0_word) {
                    w2 |= 15u << (4u * i);
                }
            }
        }
        return uint3(w0, w1, w2);
    }

    uint ycc[8];
    int3 prev = rgb_to_ycocgr(unpack_px(px[0]));
    ycc[0] = pack_ycc(prev);
    uint ry = 0u;
    uint rco = 0u;
    uint rcg = 0u;
    for (uint i = 1u; i < 8u; ++i) {
        int3 cur = rgb_to_ycocgr(unpack_px(px[i]));
        ycc[i] = pack_ycc(cur);
        ry = max(ry, bits_needed(zigzag_encode(cur.x - prev.x)));
        rco = max(rco, bits_needed(zigzag_encode(cur.y - prev.y)));
        rcg = max(rcg, bits_needed(zigzag_encode(cur.z - prev.z)));
        prev = cur;
    }

    // Lower-bound start shift: ry+rco+rcg <= 8 + 3*s => s >= ceil((sum - 8) / 3).
    uint sum_req = ry + rco + rcg;
    uint s_start = (sum_req <= 8u) ? 0u : min(7u, ((sum_req - 6u) * 21846u) >> 16);
    uint s_est = 7u;
    for (uint s = s_start; s < 8u; ++s) {
        uint sy = (ry > s) ? (ry - s) : 0u;
        uint sco = (rco > s) ? (rco - s) : 0u;
        uint scg = (rcg > s) ? (rcg - s) : 0u;
        if (pick_template(sy, sco, scg) < 16u) {
            s_est = s;
            break;
        }
    }

    uint3 best_words = uint3(0u);
    uint best_sse = 0xFFFFFFFFu;
    if (s_est == 0u && try_encode_dpcm(px, ycc, 0u, best_words, best_sse)) {
        return best_words;
    }

    uint best_shift = 8u;
    uint s0 = max(1u, s_est);
    uint s1 = min(7u, s0 + 1u);
    if (try_encode_dpcm(px, ycc, s0, best_words, best_sse)) {
        best_shift = s0;
    } else if (s1 != s0 && try_encode_dpcm(px, ycc, s1, best_words, best_sse)) {
        best_shift = s1;
    }

    if (best_shift == 1u) {
        return best_words;
    }

    uint3 min_c = unpack_px(px[0]);
    uint3 max_c = min_c;
    for (uint i = 1u; i < 8u; ++i) {
        uint3 p = unpack_px(px[i]);
        min_c = min(min_c, p);
        max_c = max(max_c, p);
    }
    uint3 spans = max_c - min_c;

    uint ramp_sse;
    uint3 ramp_words = encode_ramp16(px, spans, ramp_sse);
    if (ramp_sse < best_sse) {
        best_words = ramp_words;
        best_sse = ramp_sse;
    }

    if (best_shift >= 4u) {
        uint esc_sse;
        uint3 esc_words = encode_escape(px, spans, esc_sse);
        if (esc_sse < best_sse) {
            best_words = esc_words;
        }
    }

    return best_words;
}

inline uint bgr10_to_rgb10(uint w) {
    return ((w >> 20) & 0x3FFu) | (w & 0x000FFC00u) | ((w & 0x3FFu) << 20);
}

kernel void cs_encode_12bpp_v1_r32uint(
    texture2d<uint, access::read> src_tex [[texture(0)]],
    device uint* dst_blocks [[buffer(0)]],
    constant EncodeParams& params [[buffer(1)]],
    uint2 tid [[thread_position_in_grid]]
) {
    uint bx = tid.x;
    uint ly = tid.y;
    if (bx >= params.blocks_per_row || ly >= params.row_count) {
        return;
    }
    uint x0 = bx * 8u;
    uint y = params.row_start + ly;
    uint raw[8];
    uint p0 = src_tex.read(uint2(x0, y)).x & 0x3FFFFFFFu;
    raw[0] = p0;
    uint p1 = p0;
    bool has_c1 = false;
    bool at_most_two = true;
    for (uint i = 1u; i < 8u; ++i) {
        uint w = src_tex.read(uint2(x0 + i, y)).x & 0x3FFFFFFFu;
        raw[i] = w;
        if (w == p0) {
            continue;
        }
        if (!has_c1) {
            p1 = w;
            has_c1 = true;
        } else if (w != p1) {
            at_most_two = false;
        }
    }
    uint3 words;
    if (at_most_two) {
        uint3 c0 = unpack_px(bgr10_to_rgb10(p0));
        uint3 c1 = unpack_px(bgr10_to_rgb10(p1));
        uint w0 = pack_anchor(0u, c0);
        uint w1 = c1.x | (c1.y << 10) | (c1.z << 20);
        uint w2 = 0u;
        if (has_c1) {
            for (uint i = 0u; i < 8u; ++i) {
                if (raw[i] != p0) {
                    w2 |= 15u << (4u * i);
                }
            }
        }
        words = uint3(w0, w1, w2);
    } else {
        uint px[8];
        for (uint i = 0u; i < 8u; ++i) {
            px[i] = bgr10_to_rgb10(raw[i]);
        }
        words = encode_block_12bpp_v1(px);
    }
    uint base = (params.block_base + ly * params.blocks_per_row + bx) * 3u;
    dst_blocks[base] = words.x;
    dst_blocks[base + 1u] = words.y;
    dst_blocks[base + 2u] = words.z;
}

kernel void cs_encode_12bpp_v1_texture(
    texture2d<float, access::read> src_tex [[texture(0)]],
    device uint* dst_blocks [[buffer(0)]],
    constant EncodeParams& params [[buffer(1)]],
    uint2 tid [[thread_position_in_grid]]
) {
    uint bx = tid.x;
    uint ly = tid.y;
    if (bx >= params.blocks_per_row || ly >= params.row_count) {
        return;
    }
    uint x0 = bx * 8u;
    uint y = params.row_start + ly;
    uint px[8];
    for (uint i = 0u; i < 8u; ++i) {
        float4 col = src_tex.read(uint2(x0 + i, y));
        uint r = uint(rint(clamp(col.r, 0.0f, 1.0f) * 1023.0f));
        uint g = uint(rint(clamp(col.g, 0.0f, 1.0f) * 1023.0f));
        uint b = uint(rint(clamp(col.b, 0.0f, 1.0f) * 1023.0f));
        px[i] = r | (g << 10) | (b << 20);
    }
    uint3 words = encode_block_12bpp_v1(px);
    uint base = (params.block_base + ly * params.blocks_per_row + bx) * 3u;
    dst_blocks[base] = words.x;
    dst_blocks[base + 1u] = words.y;
    dst_blocks[base + 2u] = words.z;
}

kernel void cs_encode_12bpp_v1_packed_rgb10a2(
    device const uint* src_pixels [[buffer(0)]],
    device uint* dst_blocks [[buffer(1)]],
    constant EncodeParams& params [[buffer(2)]],
    uint2 tid [[thread_position_in_grid]]
) {
    uint bx = tid.x;
    uint ly = tid.y;
    if (bx >= params.blocks_per_row || ly >= params.row_count) {
        return;
    }
    uint x0 = bx * 8u;
    uint y = params.row_start + ly;
    uint row_offset = y * params.width + x0;
    uint px[8];
    for (uint i = 0u; i < 8u; ++i) {
        px[i] = src_pixels[row_offset + i] & 0x3FFFFFFFu;
    }
    uint3 words = encode_block_12bpp_v1(px);
    uint base = (params.block_base + ly * params.blocks_per_row + bx) * 3u;
    dst_blocks[base] = words.x;
    dst_blocks[base + 1u] = words.y;
    dst_blocks[base + 2u] = words.z;
}
