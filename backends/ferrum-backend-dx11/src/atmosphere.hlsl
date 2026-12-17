// SM4. Single scattering in a low mist layer, using the broad sun map.
// lightDir points towards the sun. Call only with a valid shadow pass.
// strength = 1 for a 35 m courtyard. The input and output are linear HDR.
float3 airShade(float3 rgb, float3 p, float3 cameraPos, float3 lightDir, float strength)
{
    float3 ray = p - cameraPos;
    float len2 = dot(ray, ray);
    if (strength <= 0.0 || len2 < 1e-6) return rgb;

    float3 dir = ray * rsqrt(len2);
    float distanceLimit = min(sqrt(len2), 35.0);
    float3 stepRay = dir * (distanceLimit / 6.0);
    // Increment homogeneous coordinates, avoiding a matrix multiply per tap.
    float4 stepLight = mul(sunCamera, float4(stepRay, 0.0));
    float4 h = mul(sunCamera, float4(cameraPos, 1.0)) + 0.5 * stepLight;
    float height = cameraPos.y + 0.5 * stepRay.y;
    float density = 0.0;
    float lit = 0.0;
    [unroll] for (int i = 0; i < 6; ++i)
    {
        float layer = saturate(1.0 - height * 0.105);
        float amount = 0.26 + 0.74 * layer * layer;
        float3 q = h.xyz / max(h.w, 1e-5);
        float2 uv = q.xy * float2(0.5, -0.5) + 0.5;
        float visible = sunTex.SampleCmpLevelZero(compareDepth, uv, q.z - 0.00035);
        // Fade to open sky instead of extending edge occluders beyond the map.
        float edge = max(max(abs(q.x), abs(q.y)), abs(2.0 * q.z - 1.0));
        visible = lerp(1.0, visible, saturate((1.0 - edge) * 16.0));
        lit += amount * visible;
        density += amount;
        h += stepLight;
        height += stepRay.y;
    }
    float mu = saturate(dot(dir, lightDir));
    float mu2 = mu * mu;
    float phase = 0.50 + 1.85 * mu2 * mu2;
    float sun = phase * saturate(5.0 * lightDir.y) * lit / density;
    float3 haze = float3(0.17, 0.24, 0.37) + float3(1.0, 0.71, 0.39) * sun;
    float transmittance = exp2(-0.0065 * strength * distanceLimit * density);
    return lerp(haze, rgb, transmittance);
}
