// NNRemote offline-compiled D3D11 HLSL shaders (compiled once to DXBC bytecode;
// NNRemote.exe embeds the resulting bytecode and has ZERO runtime d3dcompiler_47.dll dependency).
//
// Shader Model: cs_5_0 (primary Typed UAV single-pass path) + vs_5_0 / ps_5_0
// (controlled 2-pass RTV fallback when P010/NV12 Typed UAV creation is unsupported).

cbuffer HdrParams : register(b0)
{
    uint srcWidth;
    uint srcHeight;
    uint dstWidth;
    uint dstHeight;
    float sdrWhiteNits;
    uint flags;
    float2 _pad;
};

Texture2D<float4> srcTex : register(t0);

// Primary compute outputs
RWTexture2D<unorm float> dstPlaneY : register(u0);
RWTexture2D<unorm float2> dstPlaneUV : register(u1);
RWTexture2D<unorm float4> dstPacked : register(u0);

float3 load_clamped(uint x, uint y)
{
    uint sx = min(x, max(srcWidth, 1u) - 1u);
    uint sy = min(y, max(srcHeight, 1u) - 1u);
    return srcTex.Load(int3(sx, sy, 0)).rgb;
}

// ITU-R BT.709 (scRGB primaries) -> ITU-R BT.2020 linear matrix (ITU-R BT.2087)
float3 bt709_to_bt2020(float3 c)
{
    return float3(
        dot(c, float3(0.6274039, 0.3292830, 0.0433131)),
        dot(c, float3(0.0690973, 0.9195404, 0.0113623)),
        dot(c, float3(0.0163914, 0.0880133, 0.8955953))
    );
}

// SMPTE ST.2084 PQ OETF (input linear luminance normalized so 1.0 = 10,000 nits)
float3 linear_to_pq(float3 L)
{
    const float m1 = 2610.0 / 16384.0;
    const float m2 = 2523.0 / 32.0;
    const float c1 = 3424.0 / 4096.0;
    const float c2 = 2413.0 / 128.0;
    const float c3 = 2392.0 / 128.0;
    float3 Ym1 = pow(max(L, 0.0), m1);
    return saturate(pow((c1 + c2 * Ym1) / (1.0 + c3 * Ym1), m2));
}

// Step 1 (shared across all HDR10 paths): Windows scRGB (1.0 = 80 nits) -> BT.2020 PQ RGB [0, 1]
float3 scrgb_to_pq2020_rgb(float3 scrgb)
{
    float3 lin709 = max(scrgb, 0.0) * (80.0 / 10000.0);
    float3 lin2020 = saturate(bt709_to_bt2020(lin709));
    return linear_to_pq(lin2020);
}

// Step 3 (YUV backends only): BT.2020 NCL YCbCr 10-bit Video Range (Y in [64, 940], Cb/Cr in [64, 960])
float3 pq2020_rgb_to_ycbcr10(float3 rgb)
{
    float y  = 0.2627 * rgb.r + 0.6780 * rgb.g + 0.0593 * rgb.b;
    float cb = (rgb.b - y) / 1.8814;
    float cr = (rgb.r - y) / 1.4746;
    float y10  = clamp(round(y * 876.0 + 64.0), 64.0, 940.0);
    float cb10 = clamp(round(cb * 896.0 + 512.0), 64.0, 960.0);
    float cr10 = clamp(round(cr * 896.0 + 512.0), 64.0, 960.0);
    return float3(y10, cb10, cr10);
}

// Smooth C1 soft-knee highlight compression preserving SDR [0, 0.85] desktop contrast
// while compressing > 1.0 HDR highlights gracefully into (0.85, 1.0) without clipping.
float3 tonemap_scrgb_to_srgb(float3 scrgb)
{
    float white = clamp(sdrWhiteNits, 80.0, 1000.0);
    float3 lin = max(scrgb, 0.0) * (80.0 / white);
    const float knee = 0.85;
    float3 excess = max(lin - knee, 0.0);
    float3 shoulder = knee + (1.0 - knee) * (excess / (excess + (1.0 - knee)));
    float3 mapped = (lin <= knee) ? lin : shoulder;
    mapped = saturate(mapped);
    float3 lo = mapped * 12.92;
    float3 hi = 1.055 * pow(max(mapped, 1e-6), 1.0 / 2.4) - 0.055;
    return (mapped <= 0.0031308) ? lo : hi;
}

// BT.709 Video-Range 8-bit YCbCr normalized to UNORM8 [0, 1] (Y in [16, 235], Cb/Cr in [16, 240])
float3 srgb_to_bt709_ycbcr8_unorm(float3 rgb)
{
    float y  = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    float cb = (rgb.b - y) / 1.8556;
    float cr = (rgb.r - y) / 1.5748;
    float y8  = clamp(round(y * 219.0 + 16.0), 16.0, 235.0) / 255.0;
    float cb8 = clamp(round(cb * 224.0 + 128.0), 16.0, 240.0) / 255.0;
    float cr8 = clamp(round(cr * 224.0 + 128.0), 16.0, 240.0) / 255.0;
    return float3(y8, cb8, cr8);
}

// -----------------------------------------------------------------------------
// 1. scRGB RGBA16F -> P010 (10-bit 4:2:0 HDR10 PQ BT.2020 Video Range)
//    P010 stores 10-bit code in high 10 bits of 16-bit channel: round(code10) * 64.0 / 65535.0
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void scrgb_to_p010_cs(uint3 tid : SV_DispatchThreadID)
{
    uint px = tid.x * 2u;
    uint py = tid.y * 2u;
    if (px >= dstWidth || py >= dstHeight)
    {
        return;
    }

    float3 pq00 = scrgb_to_pq2020_rgb(load_clamped(px, py));
    float3 pq10 = scrgb_to_pq2020_rgb(load_clamped(px + 1u, py));
    float3 pq01 = scrgb_to_pq2020_rgb(load_clamped(px, py + 1u));
    float3 pq11 = scrgb_to_pq2020_rgb(load_clamped(px + 1u, py + 1u));

    const float p010Scale = 64.0 / 65535.0;
    dstPlaneY[uint2(px, py)] = pq2020_rgb_to_ycbcr10(pq00).x * p010Scale;
    if (px + 1u < dstWidth)
    {
        dstPlaneY[uint2(px + 1u, py)] = pq2020_rgb_to_ycbcr10(pq10).x * p010Scale;
    }
    if (py + 1u < dstHeight)
    {
        dstPlaneY[uint2(px, py + 1u)] = pq2020_rgb_to_ycbcr10(pq01).x * p010Scale;
    }
    if (px + 1u < dstWidth && py + 1u < dstHeight)
    {
        dstPlaneY[uint2(px + 1u, py + 1u)] = pq2020_rgb_to_ycbcr10(pq11).x * p010Scale;
    }

    float3 pqAvg = 0.25 * (pq00 + pq10 + pq01 + pq11);
    float3 yuvAvg = pq2020_rgb_to_ycbcr10(pqAvg);
    dstPlaneUV[tid.xy] = yuvAvg.yz * p010Scale;
}

// -----------------------------------------------------------------------------
// 2. scRGB RGBA16F -> Y410 (10-bit 4:4:4 HDR10 PQ BT.2020 Video Range)
//    DXGI_FORMAT_Y410 memory layout viewed as R10G10B10A2_UNORM: (U, Y, V, A)
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void scrgb_to_y410_cs(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= dstWidth || tid.y >= dstHeight)
    {
        return;
    }
    float3 pq = scrgb_to_pq2020_rgb(load_clamped(tid.x, tid.y));
    float3 yuv10 = pq2020_rgb_to_ycbcr10(pq);
    dstPacked[tid.xy] = float4(yuv10.y / 1023.0, yuv10.x / 1023.0, yuv10.z / 1023.0, 1.0);
}

// -----------------------------------------------------------------------------
// 3. scRGB RGBA16F -> ABGR10 / ARGB10 PQ RGB (RD-057 pre-YCbCr branch for NVENC)
//    Directly outputs 10-bit PQ RGB without YCbCr matrix or video-range offset.
//    flags bit 0 == 0: R10G10B10A2 (NV_ENC_BUFFER_FORMAT_ABGR10)
//    flags bit 0 == 1: B10G10R10A2 (NV_ENC_BUFFER_FORMAT_ARGB10)
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void scrgb_to_abgr10_pq_rgb_cs(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= dstWidth || tid.y >= dstHeight)
    {
        return;
    }
    float3 pq = scrgb_to_pq2020_rgb(load_clamped(tid.x, tid.y));
    float3 outRgb = ((flags & 1u) != 0u) ? pq.bgr : pq.rgb;
    dstPacked[tid.xy] = float4(outRgb, 1.0);
}

// -----------------------------------------------------------------------------
// 4. scRGB RGBA16F -> SDR NV12 (Host tone-mapped BT.709 Video Range 8-bit 4:2:0)
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void scrgb_to_sdr_nv12_cs(uint3 tid : SV_DispatchThreadID)
{
    uint px = tid.x * 2u;
    uint py = tid.y * 2u;
    if (px >= dstWidth || py >= dstHeight)
    {
        return;
    }

    float3 s00 = tonemap_scrgb_to_srgb(load_clamped(px, py));
    float3 s10 = tonemap_scrgb_to_srgb(load_clamped(px + 1u, py));
    float3 s01 = tonemap_scrgb_to_srgb(load_clamped(px, py + 1u));
    float3 s11 = tonemap_scrgb_to_srgb(load_clamped(px + 1u, py + 1u));

    dstPlaneY[uint2(px, py)] = srgb_to_bt709_ycbcr8_unorm(s00).x;
    if (px + 1u < dstWidth)
    {
        dstPlaneY[uint2(px + 1u, py)] = srgb_to_bt709_ycbcr8_unorm(s10).x;
    }
    if (py + 1u < dstHeight)
    {
        dstPlaneY[uint2(px, py + 1u)] = srgb_to_bt709_ycbcr8_unorm(s01).x;
    }
    if (px + 1u < dstWidth && py + 1u < dstHeight)
    {
        dstPlaneY[uint2(px + 1u, py + 1u)] = srgb_to_bt709_ycbcr8_unorm(s11).x;
    }

    float3 sAvg = 0.25 * (s00 + s10 + s01 + s11);
    dstPlaneUV[tid.xy] = srgb_to_bt709_ycbcr8_unorm(sAvg).yz;
}

// -----------------------------------------------------------------------------
// 5. scRGB RGBA16F -> SDR AYUV (Host tone-mapped BT.709 Video Range 8-bit 4:4:4)
//    DXGI_FORMAT_AYUV memory order (V, U, Y, A) viewed as R8G8B8A8_UNORM
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void scrgb_to_sdr_ayuv_cs(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= dstWidth || tid.y >= dstHeight)
    {
        return;
    }
    float3 srgb = tonemap_scrgb_to_srgb(load_clamped(tid.x, tid.y));
    float3 yuv8 = srgb_to_bt709_ycbcr8_unorm(srgb);
    dstPacked[tid.xy] = float4(yuv8.z, yuv8.y, yuv8.x, 1.0);
}

// -----------------------------------------------------------------------------
// 6. SDR BGRA8 -> SDR AYUV (BT.709 Video Range 8-bit 4:4:4)
//    DXGI SRV swizzles B8G8R8A8_UNORM to .rgba automatically.
// -----------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void bgra_to_ayuv_cs(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= dstWidth || tid.y >= dstHeight)
    {
        return;
    }
    float3 srgb = saturate(load_clamped(tid.x, tid.y));
    float3 yuv8 = srgb_to_bt709_ycbcr8_unorm(srgb);
    dstPacked[tid.xy] = float4(yuv8.z, yuv8.y, yuv8.x, 1.0);
}

// -----------------------------------------------------------------------------
// 7. Controlled 2-Pass Pixel Shader Fallback (for GPUs lacking P010/NV12 Typed UAV)
// -----------------------------------------------------------------------------
struct VsOut
{
    float4 pos : SV_Position;
};

VsOut fullscreen_vs(uint vid : SV_VertexID)
{
    VsOut o;
    float2 uv = float2((vid << 1) & 2, vid & 2);
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

float scrgb_to_p010_y_ps(VsOut input) : SV_Target0
{
    uint2 coord = uint2(input.pos.xy);
    float3 pq = scrgb_to_pq2020_rgb(load_clamped(coord.x, coord.y));
    return pq2020_rgb_to_ycbcr10(pq).x * (64.0 / 65535.0);
}

float2 scrgb_to_p010_uv_ps(VsOut input) : SV_Target0
{
    uint2 coord = uint2(input.pos.xy) * 2u;
    float3 pq00 = scrgb_to_pq2020_rgb(load_clamped(coord.x, coord.y));
    float3 pq10 = scrgb_to_pq2020_rgb(load_clamped(coord.x + 1u, coord.y));
    float3 pq01 = scrgb_to_pq2020_rgb(load_clamped(coord.x, coord.y + 1u));
    float3 pq11 = scrgb_to_pq2020_rgb(load_clamped(coord.x + 1u, coord.y + 1u));
    float3 pqAvg = 0.25 * (pq00 + pq10 + pq01 + pq11);
    return pq2020_rgb_to_ycbcr10(pqAvg).yz * (64.0 / 65535.0);
}

float scrgb_to_sdr_nv12_y_ps(VsOut input) : SV_Target0
{
    uint2 coord = uint2(input.pos.xy);
    float3 srgb = tonemap_scrgb_to_srgb(load_clamped(coord.x, coord.y));
    return srgb_to_bt709_ycbcr8_unorm(srgb).x;
}

float2 scrgb_to_sdr_nv12_uv_ps(VsOut input) : SV_Target0
{
    uint2 coord = uint2(input.pos.xy) * 2u;
    float3 s00 = tonemap_scrgb_to_srgb(load_clamped(coord.x, coord.y));
    float3 s10 = tonemap_scrgb_to_srgb(load_clamped(coord.x + 1u, coord.y));
    float3 s01 = tonemap_scrgb_to_srgb(load_clamped(coord.x, coord.y + 1u));
    float3 s11 = tonemap_scrgb_to_srgb(load_clamped(coord.x + 1u, coord.y + 1u));
    float3 sAvg = 0.25 * (s00 + s10 + s01 + s11);
    return srgb_to_bt709_ycbcr8_unorm(sAvg).yz;
}
