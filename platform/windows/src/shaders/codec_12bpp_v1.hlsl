// Block12bppV1 HLSL Compute Decoder matching docs/protocol/codec-12bpp-v1.md.
// Coalesced ByteAddressBuffer::Load3 + zero local arrays; writes exact 10-bit RGB to R10G10B10A2_UNORM.

cbuffer DecodeParams : register(b0) {
    uint g_width;
    uint g_blocks_per_row;
    uint g_row_start;
    uint g_row_count;
    uint g_block_base;
};

ByteAddressBuffer g_blocks : register(t0);
RWTexture2D<unorm float4> g_output : register(u0);

static const uint3 TEMPLATES[16] = {
    uint3(8, 0, 0),
    uint3(6, 1, 1),
    uint3(6, 2, 0),
    uint3(6, 0, 2),
    uint3(5, 2, 1),
    uint3(5, 1, 2),
    uint3(4, 2, 2),
    uint3(4, 3, 1),
    uint3(4, 1, 3),
    uint3(4, 4, 0),
    uint3(4, 0, 4),
    uint3(3, 3, 2),
    uint3(3, 2, 3),
    uint3(2, 3, 3),
    uint3(2, 4, 2),
    uint3(2, 2, 4),
};

int3 rgb_to_ycocgr(uint3 rgb) {
    int r = int(rgb.x);
    int g = int(rgb.y);
    int b = int(rgb.z);
    int co = r - b;
    int t = b + (co >> 1);
    int cg = g - t;
    int y = t + (cg >> 1);
    return int3(y, co, cg);
}

uint3 ycocgr_to_rgb(int3 ycocg) {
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

int zigzag_decode(uint z) {
    return int(z >> 1) ^ -int(z & 1u);
}

uint expand4(uint q) {
    return ((q << 6) | (q << 2) | (q >> 2)) & 0x3FFu;
}

uint expand3(uint q) {
    return ((q << 7) | (q << 4) | (q << 1) | (q >> 2)) & 0x3FFu;
}

void write_pixel(uint x, uint y, uint3 rgb) {
    g_output[uint2(x, y)] = float4(
        float(rgb.x) * (1.0f / 1023.0f),
        float(rgb.y) * (1.0f / 1023.0f),
        float(rgb.z) * (1.0f / 1023.0f),
        1.0f
    );
}

uint3 decode_escape_code(uint code, uint thin) {
    uint q_lo = code & 0xFu;
    uint q_hi = (code >> 4) & 0xFu;
    uint q_thin = (code >> 8) & 7u;
    if (thin == 0u) {
        return uint3(expand4(q_lo), expand4(q_hi), expand3(q_thin));
    } else if (thin == 1u) {
        return uint3(expand3(q_thin), expand4(q_lo), expand4(q_hi));
    } else {
        return uint3(expand4(q_hi), expand3(q_thin), expand4(q_lo));
    }
}

void dpcm_step(
    inout int3 pred,
    uint byte_val,
    uint mask_y,
    uint mask_co,
    uint mask_cg,
    uint shift_co,
    uint shift_cg,
    uint shift,
    uint x,
    uint y
) {
    pred.x += zigzag_decode(byte_val & mask_y) << shift;
    pred.y += zigzag_decode((byte_val >> shift_co) & mask_co) << shift;
    pred.z += zigzag_decode((byte_val >> shift_cg) & mask_cg) << shift;
    write_pixel(x, y, ycocgr_to_rgb(pred));
}

[numthreads(32, 4, 1)]
void cs_decode_12bpp_v1(uint3 tid : SV_DispatchThreadID) {
    uint bx = tid.x;
    uint ly = tid.y;
    if (bx >= g_blocks_per_row || ly >= g_row_count) {
        return;
    }

    uint block_idx = g_block_base + ly * g_blocks_per_row + bx;
    uint3 w = g_blocks.Load3(block_idx * 12u);
    uint w0 = w.x;
    uint w1 = w.y;
    uint w2 = w.z;

    uint mode = w0 & 3u;
    uint x0 = bx * 8u;
    uint y = g_row_start + ly;

    if (mode == 0u) {
        uint3 c0 = uint3((w0 >> 2) & 0x3FFu, (w0 >> 12) & 0x3FFu, (w0 >> 22) & 0x3FFu);
        uint3 c1 = uint3(w1 & 0x3FFu, (w1 >> 10) & 0x3FFu, (w1 >> 20) & 0x3FFu);
        [unroll]
        for (uint i = 0u; i < 8u; ++i) {
            uint k = (w2 >> (i * 4u)) & 0xFu;
            uint inv = 15u - k;
            uint3 s = c0 * inv + c1 * k + 7u;
            write_pixel(x0 + i, y, (s * 4369u + 4369u) >> 16);
        }
    } else if (mode == 1u || mode == 2u) {
        uint3 p0 = uint3((w0 >> 2) & 0x3FFu, (w0 >> 12) & 0x3FFu, (w0 >> 22) & 0x3FFu);
        uint shift = ((mode == 2u) ? 4u : 0u) + (w1 & 3u);
        uint tpl = (w1 >> 2) & 0xFu;
        uint3 bits = TEMPLATES[tpl];
        uint mask_y = (1u << bits.x) - 1u;
        uint mask_co = (1u << bits.y) - 1u;
        uint mask_cg = (1u << bits.z) - 1u;
        uint shift_co = bits.x;
        uint shift_cg = bits.x + bits.y;

        write_pixel(x0, y, p0);
        int3 pred = rgb_to_ycocgr(p0);
        dpcm_step(pred, (w1 >> 8) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 1u, y);
        dpcm_step(pred, (w1 >> 16) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 2u, y);
        dpcm_step(pred, (w1 >> 24) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 3u, y);
        dpcm_step(pred, w2 & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 4u, y);
        dpcm_step(pred, (w2 >> 8) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 5u, y);
        dpcm_step(pred, (w2 >> 16) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 6u, y);
        dpcm_step(pred, (w2 >> 24) & 0xFFu, mask_y, mask_co, mask_cg, shift_co, shift_cg, shift, x0 + 7u, y);
    } else {
        uint thin_raw = (w0 >> 2) & 3u;
        uint thin = (thin_raw == 3u) ? 0u : thin_raw;
        write_pixel(x0, y, decode_escape_code((w0 >> 8) & 0x7FFu, thin));
        write_pixel(x0 + 1u, y, decode_escape_code((w0 >> 19) & 0x7FFu, thin));
        write_pixel(x0 + 2u, y, decode_escape_code(((w0 >> 30) & 3u) | ((w1 & 0x1FFu) << 2), thin));
        write_pixel(x0 + 3u, y, decode_escape_code((w1 >> 9) & 0x7FFu, thin));
        write_pixel(x0 + 4u, y, decode_escape_code((w1 >> 20) & 0x7FFu, thin));
        write_pixel(x0 + 5u, y, decode_escape_code(((w1 >> 31) & 1u) | ((w2 & 0x3FFu) << 1), thin));
        write_pixel(x0 + 6u, y, decode_escape_code((w2 >> 10) & 0x7FFu, thin));
        write_pixel(x0 + 7u, y, decode_escape_code((w2 >> 21) & 0x7FFu, thin));
    }
}
