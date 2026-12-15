cbuffer YuvParams : register(b0) {
    uint width;
    uint height;
    uint is_444;
    uint u_word_offset;
    uint v_word_offset;
};

StructuredBuffer<uint> src_words : register(t0);
RWTexture2D<unorm float4> dst_tex : register(u0);

float3 yuv10_bt709_to_rgb(uint y10, uint u10, uint v10) {
    float yn = (float(y10) - 64.0) * (1.0 / 876.0);
    float cb = (float(u10) - 512.0) * (1.0 / 896.0);
    float cr = (float(v10) - 512.0) * (1.0 / 896.0);
    float r = saturate(yn + 1.5748 * cr);
    float g = saturate(yn - 0.187324 * cb - 0.468124 * cr);
    float b = saturate(yn + 1.8556 * cb);
    return float3(r, g, b);
}

[numthreads(32, 4, 1)]
void cs_yuv10_to_rgb10(uint3 dtid : SV_DispatchThreadID) {
    uint pair_x = dtid.x;
    uint y = dtid.y;
    uint x0 = pair_x * 2u;
    if (x0 + 1u >= width || y >= height) {
        return;
    }

    uint y_pair_idx = y * (width >> 1u) + pair_x;
    uint y_packed = src_words[y_pair_idx];
    uint y0 = y_packed & 0x3FFu;
    uint y1 = (y_packed >> 16u) & 0x3FFu;

    uint u0, u1, v0, v1;
    if (is_444 != 0u) {
        uint u_packed = src_words[u_word_offset + y_pair_idx];
        uint v_packed = src_words[v_word_offset + y_pair_idx];
        u0 = u_packed & 0x3FFu;
        u1 = (u_packed >> 16u) & 0x3FFu;
        v0 = v_packed & 0x3FFu;
        v1 = (v_packed >> 16u) & 0x3FFu;
    } else {
        uint c_width = width >> 1u;
        uint c_idx = y * c_width + pair_x;
        uint c_word = c_idx >> 1u;
        uint c_shift = (c_idx & 1u) * 16u;
        uint u_val = (src_words[u_word_offset + c_word] >> c_shift) & 0x3FFu;
        uint v_val = (src_words[v_word_offset + c_word] >> c_shift) & 0x3FFu;
        u0 = u_val;
        u1 = u_val;
        v0 = v_val;
        v1 = v_val;
    }

    dst_tex[uint2(x0, y)] = float4(yuv10_bt709_to_rgb(y0, u0, v0), 1.0);
    dst_tex[uint2(x0 + 1u, y)] = float4(yuv10_bt709_to_rgb(y1, u1, v1), 1.0);
}
