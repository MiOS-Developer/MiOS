#include <metal_stdlib>
using namespace metal;

// Exact 1:1 Metal Shading Language port of MiOSHyprGlassShader.java (AGSL) and desktop
// hyprglass "mios" preset (usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch).
//
// Two-pass separation:
// - Pass 1 (base pane, 1.0x): wide paneBezelWidth = max(u.uEdgeThickness * minDim, 1.0)
//   driving crease-free getBevelSDF edge proximity, uRefractionFlow-blended refraction,
//   interior dome lens distortion, R/G/B chromatic aberration, 17-tap multi-ring Gaussian
//   frost matching glass_frost, adaptive dim & vibrancy tone mapping, SSOT tint + shell fill,
//   and base pane edge lights (0.15 fresnel, 0.08 specular, 0.06 bottom shadow, bevel ring).
// - Pass 2 (edge pass, u.uEdgeGain): narrow edgePassBezelWidth = u.uEdgePassWidth (8pt SSOT
//   edge_pass_width) compositing sharp perimeter bevel/fresnel (0.15 * uEdgeGain),
//   specular (0.08 * uEdgeGain), and bottom shadow (0.06 * uEdgeGain) over the base pane.

struct MiOSGlassUniforms {
    float2 uSize;
    float2 uBackdropOffset;
    float2 uBackdropScale;
    float uRadius;
    float uCornerPower;
    float uEdgeThickness;
    float uRefractionStrength;
    float uRefractionFlow;
    float uRefractionSpread;
    float uLensDistortion;
    float uChromaticAberration;
    float uBevelSize;
    float uBevelAngle;
    float uBevelStrength;
    float uBevelShadow;
    float uFresnelStrength;
    float uSpecularAngle;
    float uSpecularStrength;
    float uEdgeGain;
    float uEdgePassWidth;
    float uFrostRadius;
    float uNoise;
    float uSaturation;
    float uBrightness;
    float uContrast;
    float uVibrancy;
    float uVibrancyDarkness;
    float uAdaptiveDim;
    float uGlassOpacity;
    float uTintAlpha;
    float uFillAlpha;
    float uOutlineAlpha;
    float uDensity;
    float4 uTintColor;
    float4 uFillColor;
    float4 uFresnelColor;
    float4 uBevelColor;
    float4 uOutlineColor;
};

struct VertexOut {
    float4 position [[position]];
    float2 fragCoord;
};

vertex VertexOut miosGlassVertex(
    uint vertexID [[vertex_id]],
    constant MiOSGlassUniforms& u [[buffer(0)]]
) {
    constexpr float2 corners[4] = {
        float2(0.0, 0.0),
        float2(1.0, 0.0),
        float2(0.0, 1.0),
        float2(1.0, 1.0)
    };
    float2 uv = corners[vertexID];
    float2 ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    VertexOut out;
    out.position = float4(ndc, 0.0, 1.0);
    out.fragCoord = uv * u.uSize;
    return out;
}

static inline float lpNorm(float2 v, float p) {
    float2 a = max(abs(v), float2(1e-5));
    return pow(pow(a.x, p) + pow(a.y, p), 1.0 / p);
}

static inline float sdRoundedBox(float2 p, float2 halfSize, float r, float power) {
    float cr = min(r, min(halfSize.x, halfSize.y));
    float2 q = abs(p) - halfSize + cr;
    float outer = power > 2.01 ? lpNorm(max(q, 0.0), power) : length(max(q, 0.0));
    return min(max(q.x, q.y), 0.0) + outer - cr;
}

static inline float getBevelSDF(float2 signedP, float2 H, float radius) {
    float h = min(H.x, H.y);
    float r = min(radius, h);
    float2 pAbs = abs(signedP);
    float2 a = pAbs - H + r;
    float d = min(r - a.x, r - a.y);
    float B = 4.0 * (a.x + a.y) - 2.0 * r;
    float C = dot(a, a) - r * r;
    float disc = B * B - 28.0 * C;
    if (disc >= 0.0) {
        float dc = (-B + sqrt(disc)) / 14.0;
        if (a.x + 2.0 * dc >= 0.0 && a.y + 2.0 * dc >= 0.0) {
            d = dc;
        }
    }
    float2 s = pAbs - H + h;
    return -max(d, h - length(max(s, 0.0)) - min(max(s.x, s.y), 0.0));
}

static inline float2 sdfNormal(float2 p, float2 halfSize, float r, float power) {
    float e = 1.0;
    float dx = sdRoundedBox(p + float2(e, 0.0), halfSize, r, power)
             - sdRoundedBox(p - float2(e, 0.0), halfSize, r, power);
    float dy = sdRoundedBox(p + float2(0.0, e), halfSize, r, power)
             - sdRoundedBox(p - float2(0.0, e), halfSize, r, power);
    float2 g = float2(dx, dy);
    float len = length(g);
    return len > 1e-4 ? g / len : float2(0.0, -1.0);
}

static inline float2 lightDir(float deg) {
    float rad = deg * (M_PI_F / 180.0);
    return float2(sin(rad), -cos(rad));
}

static inline float hash12(float2 p) {
    float3 p3 = fract(float3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z) - 0.5;
}

static inline float3 sampleBackdropPx(
    texture2d<float, access::sample> backdrop,
    sampler samp,
    float2 coordPx
) {
    float2 maxCoord = float2(max(1u, backdrop.get_width()) - 1u, max(1u, backdrop.get_height()) - 1u);
    float2 clamped = clamp(coordPx, float2(0.0), maxCoord);
    return backdrop.sample(samp, clamped).rgb;
}

static inline float3 sampleFrost(
    texture2d<float, access::sample> backdrop,
    sampler samp,
    constant MiOSGlassUniforms& u,
    float2 localPx
) {
    float2 base = (localPx + u.uBackdropOffset) * u.uBackdropScale;
    if (u.uFrostRadius <= 0.001) {
        return sampleBackdropPx(backdrop, samp, base);
    }
    float2 sigma = u.uFrostRadius * u.uBackdropScale;
    float3 acc = sampleBackdropPx(backdrop, samp, base) * 0.1442;
    float2 r1 = sigma;
    float2 d1 = sigma * 0.7071;
    acc += sampleBackdropPx(backdrop, samp, base + float2( r1.x,  0.0)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-r1.x,  0.0)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2(  0.0, r1.y)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2(  0.0,-r1.y)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2( d1.x, d1.y)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-d1.x, d1.y)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2( d1.x,-d1.y)) * 0.08746;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-d1.x,-d1.y)) * 0.08746;
    float2 r2 = sigma * 2.0;
    float2 d2 = sigma * 1.4142;
    acc += sampleBackdropPx(backdrop, samp, base + float2( r2.x,  0.0)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-r2.x,  0.0)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2(  0.0, r2.y)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2(  0.0,-r2.y)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2( d2.x, d2.y)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-d2.x, d2.y)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2( d2.x,-d2.y)) * 0.01952;
    acc += sampleBackdropPx(backdrop, samp, base + float2(-d2.x,-d2.y)) * 0.01952;
    return acc;
}

fragment half4 miosGlassFragment(
    VertexOut in [[stage_in]],
    texture2d<float, access::sample> backdrop [[texture(0)]],
    constant MiOSGlassUniforms& u [[buffer(0)]]
) {
    constexpr sampler backdropSampler(coord::pixel, address::clamp_to_edge, filter::linear);

    float2 fragCoord = in.fragCoord;
    float2 halfSize = u.uSize * 0.5;
    float2 p = fragCoord - halfSize;
    float2 boxHalf = max(halfSize - float2(0.5), float2(0.5));
    float sdf = sdRoundedBox(p, boxHalf, u.uRadius, u.uCornerPower);
    float alpha = (1.0 - smoothstep(-1.0, 0.75, sdf)) * clamp(u.uGlassOpacity, 0.0, 1.0);
    if (alpha < 0.002) {
        return half4(0.0);
    }

    float2 uv = clamp(fragCoord / max(u.uSize, float2(1.0)), 0.0, 1.0);
    float minDim = min(u.uSize.x, u.uSize.y);
    float bevelSdf = u.uCornerPower <= 2.01 ? getBevelSDF(p, boxHalf, u.uRadius) : sdf;
    float paneBezelWidth = max(u.uEdgeThickness * minDim, 1.0);
    float paneEdgeProx = min(exp(bevelSdf / paneBezelWidth), 1.0);
    float edgePassBezelWidth = u.uEdgePassWidth > 0.001 ? u.uEdgePassWidth : paneBezelWidth;
    float edgePassProx = min(exp(bevelSdf / edgePassBezelWidth), 1.0);
    float2 outward = sdfNormal(p, boxHalf, u.uRadius, u.uCornerPower);

    // Pass 1 (base pane): edge refraction with uRefractionFlow + dome lens distortion (Shaders.hpp)
    float depth = max(-bevelSdf, 0.0);
    float tailWindow = 1.0 - smoothstep(1.5 * paneBezelWidth, 3.0 * paneBezelWidth, depth);
    float lensFalloff = mix(paneEdgeProx * tailWindow, paneEdgeProx, clamp(u.uRefractionSpread, 0.0, 1.0));
    float refractPx = lensFalloff * u.uRefractionStrength * (0.14 * minDim);

    float2 toCenterPx = (float2(0.5) - uv) * u.uSize;
    float centerLen = length(toCenterPx);
    float2 inwardDir = centerLen > 0.1 ? toCenterPx / centerLen : -outward;
    float2 dir = inwardDir;
    if (u.uRefractionFlow > 0.001) {
        float2 n = abs(p) / max(halfSize, float2(1.0));
        float2 g = sign(p) * pow(max(n, float2(1e-5)), float2(7.0)) / max(halfSize, float2(1.0));
        float gLen = length(g);
        float2 edgeFollowDir = gLen > 1e-6 ? -g / gLen : inwardDir;
        float2 mixedDir = mix(inwardDir, edgeFollowDir, clamp(u.uRefractionFlow, 0.0, 1.0));
        float mixedLen = length(mixedDir);
        dir = mixedLen > 1e-4 ? mixedDir / mixedLen : inwardDir;
    }

    float2 c = (uv - 0.5) * 2.0;
    float lensFade = 1.0 - paneEdgeProx;
    float2 dome = float2(-4.0 * c.x * (1.0 - c.y * c.y), -4.0 * c.y * (1.0 - c.x * c.x))
                * (u.uLensDistortion * 1.8 * u.uDensity * lensFade);

    // Chromatic aberration R/G/B dispersion near the glass rim
    float chromaSpread = u.uChromaticAberration * 0.35;
    float2 baseShift = dir * refractPx + dome;
    float3 color;
    if (u.uChromaticAberration > 0.001 && paneEdgeProx > 0.01) {
        float2 shiftR = dir * (refractPx * (1.0 - chromaSpread)) + dome;
        float2 shiftB = dir * (refractPx * (1.0 + chromaSpread)) + dome;
        color.r = sampleFrost(backdrop, backdropSampler, u, fragCoord + shiftR).r;
        color.g = sampleFrost(backdrop, backdropSampler, u, fragCoord + baseShift).g;
        color.b = sampleFrost(backdrop, backdropSampler, u, fragCoord + shiftB).b;
    } else {
        color = sampleFrost(backdrop, backdropSampler, u, fragCoord + baseShift);
    }

    // Tone mapping matching hyprglass Shaders.hpp (saturation, adaptive_dim, brightness, contrast, vibrancy)
    float blurredLum = dot(color, float3(0.2126, 0.7152, 0.0722));
    color = mix(float3(blurredLum), color, u.uSaturation);
    float lumCurve = smoothstep(0.25, 0.55, blurredLum);
    color *= u.uBrightness * (1.0 - clamp(u.uAdaptiveDim, 0.0, 1.0) * lumCurve);
    color = mix(float3(0.5), color, u.uContrast);
    float currentLum = dot(color, float3(0.2126, 0.7152, 0.0722));
    float sat = max(color.r, max(color.g, color.b)) - min(color.r, min(color.g, color.b));
    float darkFactor = 1.0 - clamp(u.uVibrancyDarkness, 0.0, 1.0) * (1.0 - blurredLum);
    color = mix(float3(currentLum), color, 1.0 + u.uVibrancy * sat * darkFactor);
    color = clamp(color, 0.0, 1.0);

    // Subtle film-grain noise (decoration.blur.noise)
    color += hash12(fragCoord) * u.uNoise * 2.0;
    color = clamp(color, 0.0, 1.0);

    // Translucent SSOT tint + shell fill
    color = mix(color, u.uTintColor.rgb, clamp(u.uTintAlpha, 0.0, 1.0));
    color = mix(color, u.uFillColor.rgb, clamp(u.uFillAlpha, 0.0, 1.0));

    // Pass 1 (base pane, 1.0x): bevel ring + wide-bezel fresnel (0.15) + specular (0.08) + bottom shadow (0.06)
    float sizePx = max(min(u.uBevelSize, (u.uBevelSize / max(28.0 * u.uDensity, 1.0)) * minDim), 1.0);
    float core = 0.25 * sizePx;
    float ring = (1.0 - smoothstep(-core, 0.0, sdf)) * smoothstep(-sizePx, -core, sdf);
    float facing = clamp(dot(outward, lightDir(u.uBevelAngle)) * 0.5 + 0.5, 0.0, 1.0);
    if (u.uBevelStrength > 0.001) {
        float b1 = clamp(ring * facing * u.uBevelStrength, 0.0, 1.0);
        float s1 = u.uBevelShadow > 0.001 ? clamp(ring * (1.0 - facing) * u.uBevelShadow, 0.0, 1.0) : 0.0;
        color = mix(mix(color, u.uBevelColor.rgb, b1), float3(0.0), s1);
    }
    if (u.uFresnelStrength > 0.001) {
        float fresnel1 = paneEdgeProx * paneEdgeProx * u.uFresnelStrength * 0.15;
        color += u.uFresnelColor.rgb * fresnel1;
    }
    float specT = max(1.0 - uv.y, 0.0);
    if (abs(u.uSpecularAngle) > 0.001) {
        specT = clamp(0.5 + dot(uv - 0.5, lightDir(u.uSpecularAngle)), 0.0, 1.0);
    }
    float topBias = pow(max(specT, 0.0), 2.0);
    if (u.uSpecularStrength > 0.001) {
        float spec1 = topBias * paneEdgeProx * paneEdgeProx * u.uSpecularStrength * 0.08;
        color += float3(1.0, 0.99, 0.97) * spec1;
    }
    float bottomBias = pow(max(uv.y, 0.0), 2.0);
    float shadow1 = bottomBias * paneEdgeProx * paneEdgeProx * 0.06;
    color *= (1.0 - shadow1);

    // Pass 2 (edge pass, uEdgeGain): sharp narrow perimeter edgePassBezelWidth (8pt) highlights
    if (u.uEdgeGain > 0.001) {
        float b2 = 0.0;
        float s2 = 0.0;
        if (u.uBevelStrength > 0.001) {
            b2 = clamp(ring * facing * u.uBevelStrength * u.uEdgeGain, 0.0, 1.0);
            s2 = u.uBevelShadow > 0.001 ? clamp(ring * (1.0 - facing) * u.uBevelShadow * u.uEdgeGain, 0.0, 1.0) : 0.0;
        }
        float3 edgeF = float3(0.0);
        if (u.uFresnelStrength > 0.001) {
            edgeF += u.uFresnelColor.rgb * (edgePassProx * edgePassProx * u.uFresnelStrength * 0.15 * u.uEdgeGain);
        }
        if (u.uSpecularStrength > 0.001) {
            edgeF += float3(1.0, 0.99, 0.97) * (topBias * edgePassProx * edgePassProx * u.uSpecularStrength * 0.08 * u.uEdgeGain);
        }
        float h2 = clamp(bottomBias * edgePassProx * edgePassProx * 0.06 * u.uEdgeGain, 0.0, 1.0);
        float3 edgeRgb = (1.0 - h2) * ((1.0 - s2) * u.uBevelColor.rgb * b2 + edgeF);
        float edgeA = 1.0 - (1.0 - h2) * (1.0 - s2) * (1.0 - b2);
        color = edgeRgb + color * (1.0 - edgeA);
    }

    // Razor-thin hairline outer outline (SSOT outline_opacity_pct)
    float rimLine = 1.0 - smoothstep(0.0, max(1.1, u.uDensity * 0.65), abs(sdf + 0.5));
    color = mix(color, u.uOutlineColor.rgb, rimLine * clamp(u.uOutlineAlpha, 0.0, 1.0));

    color = clamp(color, 0.0, 1.0);
    return half4(half3(color * alpha), half(alpha));
}
