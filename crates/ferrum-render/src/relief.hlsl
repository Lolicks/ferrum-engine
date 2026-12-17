// DX11 ps_4_0. Linear UNORM: normal.xy, ambient visibility, sun visibility.
// UV axes point right and down. The key light comes from upper left.
Texture2D relief : register(t0);
SamplerState surfaceSampler : register(s0);

float4 PSMain(float2 uv : TEXCOORD, float4 material : COLOR) : SV_Target
{
    float4 map = relief.Sample(surfaceSampler, uv);
    float2 xy = map.rg * (255.0 / 127.0) - (128.0 / 127.0);
    float3 n = float3(xy, sqrt(saturate(1.0 - dot(xy, xy))));
    const float3 light = normalize(float3(-1.0, -1.0, 0.75));
    const float3 halfDir = normalize(light + float3(0, 0, 1));
    float sun = saturate(dot(n, light)) * map.a;
    float3 sky = lerp(float3(0.09, 0.07, 0.06), float3(0.26, 0.33, 0.44),
                      saturate(0.5 - 0.5 * n.y)) * map.b;
    float nh = saturate(dot(n, halfDir));
    float nh2 = nh * nh;
    float nh4 = nh2 * nh2;
    float nh8 = nh4 * nh4;
    float nh16 = nh8 * nh8;
    float nh32 = nh16 * nh16;
    float spec = lerp(nh32 * nh32 * 0.42, nh8 * 0.055, saturate(material.a));
    float3 key = float3(1.28, 1.13, 0.94) * sun;
    float3 linearColor = saturate(material.rgb) * (sky + key) + spec * key;
    return float4(sqrt(saturate(linearColor)), 1.0);
}
