#include <metal_stdlib>
using namespace metal;

struct Vertex {
    float4 position [[position]];
    float2 uv;
};

// Full-screen triangle. Texture row zero maps to the top of the drawable.
vertex Vertex videoVertex(uint id [[vertex_id]]) {
    float2 p = float2((id << 1) & 2, id & 2);
    return {float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), p};
}

fragment float4 videoFragment(Vertex v [[stage_in]], texture2d<float> rgba [[texture(0)]]) {
    constexpr sampler linearClamp(coord::normalized, address::clamp_to_edge, filter::linear);
    return float4(rgba.sample(linearClamp, v.uv).rgb, 1.0);
}

// NV12 -> nonlinear R'G'B' for the sRGB layer (no additional gamma pass).
fragment float4 nv12Fragment(Vertex v [[stage_in]],
                             texture2d<float> luma [[texture(0)]],
                             texture2d<float> chroma [[texture(1)]],
                             constant float4 &color [[buffer(0)]],
                             constant float4 &crop [[buffer(1)]]) {
    constexpr sampler linearClamp(coord::pixel, address::clamp_to_edge, filter::linear);
    // Clamp to *visible* texel centers so a magnified edge never blends
    // with macroblock padding. Crop origin is chroma aligned.
    float2 xy = crop.xy + v.uv * crop.zw;
    float2 yPos = clamp(xy, crop.xy + 0.5f, crop.xy + crop.zw - 0.5f);
    float2 uvOrigin = crop.xy * 0.5f;
    float2 uvPos = clamp(xy * 0.5f, uvOrigin + 0.5f, uvOrigin + ceil(crop.zw * 0.5f) - 0.5f);
    float black = color.z == 219.0f ? 16.0f : 0.0f;
    float y = (luma.sample(linearClamp, yPos).r * 255.0f - black) / color.z;
    float2 cbcr = (chroma.sample(linearClamp, uvPos).rg * 255.0f - 128.0f) / color.w;
    float kr = color.x, kb = color.y;
    float r = y + (2.0f - 2.0f * kr) * cbcr.y;
    float b = y + (2.0f - 2.0f * kb) * cbcr.x;
    float g = (y - kr * r - kb * b) / (1.0f - kr - kb);
    return float4(r, g, b, 1.0f);
}
