// Things that GLSL is strict about
Texture2D<float4> screen : register(t0); SamplerState smp : register(s0);
cbuffer C : register(b0) { float T; float S; float2 R; float4 BG; };
struct PS { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
static const float3x3 M = { 1, 0, 0,  0, 1, 0,  0, 0, 1 };
static const float weights[] = { 0.25, 0.5, 0.25 };
float luma(float3 c) { return dot(c, float3(0.299, 0.587, 0.114)); }
float luma(float4 c) { return luma(c.rgb); }
void warp(inout float2 uv, float amount = 0.03) { float2 d = uv * 2 - 1; uv = (d * (1 + amount * d.yx * d.yx)) / 2 + .5; }
float4 main(PS i) : SV_Target {
    float2 uv = i.uv; warp(uv);
    if (any(uv < 0) || any(uv > 1)) return float4(0.2, 0, 0, 1);
    float3 sum = 0; uint w, h; screen.GetDimensions(w, h);
    [unroll] for (int k = 0, j = 2; k < 3; k++, --j) sum += screen.Sample(smp, uv + float2(k - 1, 0) / float2(w, h)) * weights[j];
    float3 c = mul(M, sum); c = pow(saturate(c), 1.1);
    float s, co; sincos(uv.y * R.y * 3.14159 / 2, s, co);
    c *= (s > 0 ? 1.0 : 0.7).xxx; c.b += luma(c) % 1 * 0.3; c = lerp(c, c.gbr, step(0.5, uv.x));
    c += screen.Load(int3(5, 5, 0)).a > 2 ? 1 : 0;
    return float4(c, screen[uint2(1, 1)].a);
}
