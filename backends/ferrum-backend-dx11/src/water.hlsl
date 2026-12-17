// SM4, Y up. Pass world position, unit directions towards eye and sun,
// and seconds. Returns linear HDR radiance for the display pass.
// Four analytic slopes, no texture fetches or screen derivatives. Safe to
// call from a material branch. Wrap time at 200*pi seconds if needed.
float3 waterShade(float3 p, float3 viewDir, float3 sunDir, float time)
{
    const float4 kx = float4(1.73, -2.36, 6.85, 13.14);
    const float4 kz = float4(0.82, 3.40, 4.26, -9.60);
    float4 phase = kx * p.x + kz * p.z
                 - float4(2.14, 3.22, 4.58, 6.73) * time;
    float grazing = saturate(viewDir.y * 4.0);
    float4 slopes = cos(phase) * float4(0.052, 0.021, 0.007, 0.0027);
    slopes.zw *= float2(grazing, grazing * grazing);
    float3 n = normalize(float3(-dot(kx, slopes), 1.0, -dot(kz, slopes)));
    float3 r = reflect(-viewDir, n);

    // Schlick Fresnel for air to water (IOR 1.333).
    float f = 1.0 - saturate(dot(n, viewDir));
    float f2 = f * f;
    float fresnel = 0.0204 + 0.9796 * f2 * f2 * f;
    float daylight = saturate(sunDir.y * 5.0);
    float alignment = saturate(dot(r, sunDir));
    float a2 = alignment * alignment;
    float a4 = a2 * a2;
    float a8 = a4 * a4;
    float a16 = a8 * a8;
    float a32 = a16 * a16;
    float a64 = a32 * a32;
    float a128 = a64 * a64;

    // Warm horizon and blue zenith. Limit below-horizon wave reflections.
    float3 warm = float3(1.0, 0.72, 0.42);
    float3 sky = lerp(float3(0.92, 0.62, 0.43), float3(0.13, 0.29, 0.55),
                      sqrt(saturate(r.y)));
    sky += warm * (0.38 * a8 + 1.8 * a64 + 24.0 * a128 * a128) * daylight;
    float3 body = lerp(float3(0.018, 0.097, 0.16), float3(0.04, 0.36, 0.39),
                       saturate(dot(n, sunDir)) * daylight);
    return lerp(body, sky, fresnel);
}
