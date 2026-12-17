// SM4 metallic/roughness BRDF. Inputs use Ferrum's linear lighting convention.
// Key is pre-shadowed, scaled so white Lambert gives key * N.L (pi cancelled).
// Sky and reflection include ambient visibility. Directions must be unit length.
float3 pbrShade(float3 baseColor, float metal, float roughness, float3 n, float3 v,
                float3 lightDir, float3 key, float3 sky, float3 refl)
{
    float m = saturate(metal);
    float r = max(0.12, saturate(roughness));
    float3 albedo = saturate(baseColor);
    float3 f0 = lerp(float3(0.04, 0.04, 0.04), albedo, m);
    float3 diffuse = albedo * (1.0 - m);
    float nv = max(0.001, saturate(dot(n, v)));
    float nl = saturate(dot(n, lightDir));
    float3 hv = v + lightDir;
    float3 h = hv * rsqrt(max(dot(hv, hv), 1e-7));
    float nh = saturate(dot(n, h));
    float vh = saturate(dot(v, h));

    // GGX distribution times pi, with Schlick-Smith masking for direct light.
    float alpha = r * r;
    float a2 = alpha * alpha;
    float d = 1.0 + nh * nh * (a2 - 1.0);
    float k = (r + 1.0) * (r + 1.0) * 0.125;
    float visDen = (nv * (1.0 - k) + k) * (nl * (1.0 - k) + k);
    float spec = a2 / max(4.0 * d * d * visDen, 1e-9);

    float x = 1.0 - vh;
    float x2 = x * x;
    float3 fresnel = f0 + (1.0 - f0) * (x2 * x2 * x);
    float3 direct = (diffuse * (1.0 - fresnel) + fresnel * spec) * key * nl;

    // Approximate rough environment filtering with the hemispherical average.
    float y = 1.0 - nv;
    float y2 = y * y;
    float3 envF = f0 + max(1.0 - r - f0, 0.0) * (y2 * y2 * y);
    float3 indirect = sky * diffuse * (1.0 - envF) + lerp(refl, sky, alpha) * envF;
    return direct + indirect;
}
