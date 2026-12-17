// SM4. Coordinates in screen half-heights, +Y down and +Z towards the eye.
struct Frame {
    float4 clip : SV_Position;
    float2 xy : TEXCOORD0;
    nointerpolation float4 lamp : TEXCOORD1;
    nointerpolation float4 a : TEXCOORD2;
    nointerpolation float4 b : TEXCOORD3;
};

float4 unpackObject(float2 words)
{
    float2 hi = floor(words / 4096.0);
    float2 lo = words - hi * 4096.0;
    return float4(hi.x, lo.x, hi.y, lo.y) / 1024.0 - 2.0;
}

Frame VSMain(float2 p : POSITION, float2 uv : TEXCOORD, float4 c : COLOR)
{
    Frame f;
    f.clip = float4(p, 0, 1);
    f.xy = p * float2(16.0 / 9.0, -1);
    f.lamp = unpackObject(uv);
    f.a = unpackObject(c.xy);
    f.b = unpackObject(c.zw);
    return f;
}

Texture2D relief : register(t0);
SamplerState surfaceSampler : register(s0);

// Closest point on the segment to the lamp. Use squared distances for
// the penumbra and keep a narrow transition at contact.
float visibility(float3 p, float3 ray, float invLen2, float4 sphere)
{
    float3 delta = sphere.xyz - p;
    float t = saturate(dot(delta, ray) * invLen2);
    float3 miss = delta - t * ray;
    float width = max(0.0015, t * 0.075);
    float edge = dot(miss, miss) - sphere.w * sphere.w;
    return saturate(0.5 + edge / (4.0 * sphere.w * width));
}

void hit(float4 s, float2 xy, float id, inout float z, inout float3 n, inout float owner)
{
    float2 delta = xy - s.xy;
    float q = s.w * s.w - dot(delta, delta);
    if (q > 0.0) {
        float dz = sqrt(q);
        if (s.z + dz > z) {
            z = s.z + dz;
            n = float3(delta, dz) / s.w;
            owner = id;
        }
    }
}

float4 PSMain(Frame f) : SV_Target
{
    float4 texel = relief.Sample(surfaceSampler, f.xy * 1.7);
    float2 slope = (texel.rg * 255.0 - 128.0) / 127.0;
    float3 n = float3(slope, sqrt(saturate(1.0 - dot(slope, slope))));
    float z = 0.0;
    float owner = 0.0;
    hit(f.a, f.xy, 1.0, z, n, owner);
    hit(f.b, f.xy, 2.0, z, n, owner);
    float3 p = float3(f.xy, z);
    float3 ray = f.lamp.xyz - p;
    float len2 = max(dot(ray, ray), 0.00001);
    float inv = 1.0 / len2;
    float va = owner == 1.0 ? 1.0 : visibility(p, ray, inv, f.a);
    float vb = owner == 2.0 ? 1.0 : visibility(p, ray, inv, f.b);
    float3 l = ray * rsqrt(len2);
    float direct = saturate(dot(n, l)) * min(va, vb) * f.lamp.w / (0.38 + len2);
    float3 base = owner == 0.0 ? float3(0.51, 0.24, 0.13) :
                  (owner == 1.0 ? float3(0.055, 0.34, 0.43) : float3(0.72, 0.41, 0.09));
    float ao = owner == 0.0 ? texel.b : 1.0;
    float3 sky = float3(0.15, 0.21, 0.31) * (1.0 - 0.45 * n.y) * ao;
    float gloss = saturate(2.0 * dot(n, l) * n.z - l.z);
    gloss *= gloss;
    gloss *= gloss;
    gloss *= gloss;
    gloss *= gloss;
    float spec = owner == 0.0 ? gloss * 0.035 : gloss * gloss * 0.68;
    float3 rgb = base * sky + (base + spec) * direct * float3(1.12, 0.97, 0.79);
    return float4(sqrt(saturate(rgb)), 1.0);
}
