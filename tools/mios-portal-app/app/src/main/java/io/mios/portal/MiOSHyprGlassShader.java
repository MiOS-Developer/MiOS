package io.mios.portal;

import android.annotation.TargetApi;
import android.graphics.BitmapShader;
import android.graphics.RuntimeShader;
import android.os.Build;

/**
 * Direct Android 13+ (API 33+) AGSL {@link RuntimeShader} port of the real MiOS desktop
 * {@code hyprglass} "mios" preset fragment shader ({@code usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch}).
 *
 * Implements desktop-matched two-pass separation:
 * - Base pane pass (1.0x): wide {@code paneBezelWidth = max(uEdgeThickness * minDim, 1.0)} driving
 *   crease-free {@code getBevelSDF} edge proximity, {@code uRefractionFlow}-blended refraction,
 *   interior dome lens distortion, chromatic aberration, 17-tap multi-ring Gaussian frost matching
 *   {@code glass_frost}, adaptive dim & vibrancy tone mapping, SSOT tint + shell fill, and base
 *   pane edge lights (0.15 fresnel, 0.08 specular, 0.06 bottom shadow, bevel ring).
 * - Edge pass ({@code uEdgeGain = t.edgePass}): narrow {@code edgePassBezelWidth = uEdgePassWidth}
 *   (8dp SSOT {@code edge_pass_width}) compositing sharp desktop perimeter bevel/fresnel (0.15 * uEdgeGain),
 *   specular (0.08 * uEdgeGain), and bottom shadow (0.06 * uEdgeGain) over the pane without
 *   over-brightening the wide pane bezel.
 */
@TargetApi(Build.VERSION_CODES.TIRAMISU)
public final class MiOSHyprGlassShader {

    /** Pure-Java SSOT optical configuration decoupling shader math from Android {@code Resources}. */
    public static final class GlassConfig {
        public final boolean isDark;
        public final float density;
        public final float cornerPower;
        public final float edgeThickness;
        public final float refractionStrength;
        public final float refractionFlow;
        public final float refractionSpread;
        public final float lensDistortion;
        public final float chromaticAberration;
        public final float bevelSizePx;
        public final float bevelAngleDeg;
        public final float bevelStrength;
        public final float bevelShadow;
        public final float fresnelStrength;
        public final float specularAngleDeg;
        public final float specularStrength;
        public final float edgePass;
        public final float edgePassWidthPx;
        public final float frostSigmaPx;
        public final float blurNoise;
        public final float blurVibrancy;
        public final float blurVibrancyDarkness;
        public final float blurContrast;
        public final float blurBrightness;
        public final float saturation;
        public final float brightness;
        public final float contrast;
        public final float adaptiveDim;
        public final float glassOpacity;
        public final float tintAlpha;
        public final int glassTint;
        public final int glassFresnel;
        public final int glassBevelLight;

        public GlassConfig(
                boolean isDark,
                float density,
                float cornerPower,
                float edgeThickness,
                float refractionStrength,
                float refractionFlow,
                float refractionSpread,
                float lensDistortion,
                float chromaticAberration,
                float bevelSizePx,
                float bevelAngleDeg,
                float bevelStrength,
                float bevelShadow,
                float fresnelStrength,
                float specularAngleDeg,
                float specularStrength,
                float edgePass,
                float edgePassWidthPx,
                float frostSigmaPx,
                float blurNoise,
                float blurVibrancy,
                float blurVibrancyDarkness,
                float blurContrast,
                float blurBrightness,
                float saturation,
                float brightness,
                float contrast,
                float adaptiveDim,
                float glassOpacity,
                float tintAlpha,
                int glassTint,
                int glassFresnel,
                int glassBevelLight) {
            this.isDark = isDark;
            this.density = density;
            this.cornerPower = cornerPower;
            this.edgeThickness = edgeThickness;
            this.refractionStrength = refractionStrength;
            this.refractionFlow = refractionFlow;
            this.refractionSpread = refractionSpread;
            this.lensDistortion = lensDistortion;
            this.chromaticAberration = chromaticAberration;
            this.bevelSizePx = bevelSizePx;
            this.bevelAngleDeg = bevelAngleDeg;
            this.bevelStrength = bevelStrength;
            this.bevelShadow = bevelShadow;
            this.fresnelStrength = fresnelStrength;
            this.specularAngleDeg = specularAngleDeg;
            this.specularStrength = specularStrength;
            this.edgePass = edgePass;
            this.edgePassWidthPx = edgePassWidthPx;
            this.frostSigmaPx = frostSigmaPx;
            this.blurNoise = blurNoise;
            this.blurVibrancy = blurVibrancy;
            this.blurVibrancyDarkness = blurVibrancyDarkness;
            this.blurContrast = blurContrast;
            this.blurBrightness = blurBrightness;
            this.saturation = saturation;
            this.brightness = brightness;
            this.contrast = contrast;
            this.adaptiveDim = adaptiveDim;
            this.glassOpacity = glassOpacity;
            this.tintAlpha = tintAlpha;
            this.glassTint = glassTint;
            this.glassFresnel = glassFresnel;
            this.glassBevelLight = glassBevelLight;
        }
    }

    /** Computed GPU uniform snapshot suitable for both {@link RuntimeShader} upload and JVM unit testing. */
    public static final class Uniforms {
        public final float width;
        public final float height;
        public final float offsetX;
        public final float offsetY;
        public final float scaleX;
        public final float scaleY;
        public final float radiusPx;
        public final float cornerPower;
        public final float edgeThickness;
        public final float refractionStrength;
        public final float refractionFlow;
        public final float refractionSpread;
        public final float lensDistortion;
        public final float chromaticAberration;
        public final float bevelSize;
        public final float bevelAngle;
        public final float bevelStrength;
        public final float bevelShadow;
        public final float fresnelStrength;
        public final float specularAngle;
        public final float specularStrength;
        public final float edgeGain;
        public final float edgePassWidth;
        public final float frostRadius;
        public final float noise;
        public final float saturation;
        public final float brightness;
        public final float contrast;
        public final float vibrancy;
        public final float vibrancyDarkness;
        public final float adaptiveDim;
        public final float glassOpacity;
        public final float tintAlpha;
        public final float fillAlpha;
        public final float outlineAlpha;
        public final float density;
        public final int tintColor;
        public final int fillColor;
        public final int fresnelColor;
        public final int bevelColor;
        public final int outlineColor;

        private Uniforms(
                float width,
                float height,
                float offsetX,
                float offsetY,
                float scaleX,
                float scaleY,
                float radiusPx,
                float cornerPower,
                float edgeThickness,
                float refractionStrength,
                float refractionFlow,
                float refractionSpread,
                float lensDistortion,
                float chromaticAberration,
                float bevelSize,
                float bevelAngle,
                float bevelStrength,
                float bevelShadow,
                float fresnelStrength,
                float specularAngle,
                float specularStrength,
                float edgeGain,
                float edgePassWidth,
                float frostRadius,
                float noise,
                float saturation,
                float brightness,
                float contrast,
                float vibrancy,
                float vibrancyDarkness,
                float adaptiveDim,
                float glassOpacity,
                float tintAlpha,
                float fillAlpha,
                float outlineAlpha,
                float density,
                int tintColor,
                int fillColor,
                int fresnelColor,
                int bevelColor,
                int outlineColor) {
            this.width = width;
            this.height = height;
            this.offsetX = offsetX;
            this.offsetY = offsetY;
            this.scaleX = scaleX;
            this.scaleY = scaleY;
            this.radiusPx = radiusPx;
            this.cornerPower = cornerPower;
            this.edgeThickness = edgeThickness;
            this.refractionStrength = refractionStrength;
            this.refractionFlow = refractionFlow;
            this.refractionSpread = refractionSpread;
            this.lensDistortion = lensDistortion;
            this.chromaticAberration = chromaticAberration;
            this.bevelSize = bevelSize;
            this.bevelAngle = bevelAngle;
            this.bevelStrength = bevelStrength;
            this.bevelShadow = bevelShadow;
            this.fresnelStrength = fresnelStrength;
            this.specularAngle = specularAngle;
            this.specularStrength = specularStrength;
            this.edgeGain = edgeGain;
            this.edgePassWidth = edgePassWidth;
            this.frostRadius = frostRadius;
            this.noise = noise;
            this.saturation = saturation;
            this.brightness = brightness;
            this.contrast = contrast;
            this.vibrancy = vibrancy;
            this.vibrancyDarkness = vibrancyDarkness;
            this.adaptiveDim = adaptiveDim;
            this.glassOpacity = glassOpacity;
            this.tintAlpha = tintAlpha;
            this.fillAlpha = fillAlpha;
            this.outlineAlpha = outlineAlpha;
            this.density = density;
            this.tintColor = tintColor;
            this.fillColor = fillColor;
            this.fresnelColor = fresnelColor;
            this.bevelColor = bevelColor;
            this.outlineColor = outlineColor;
        }
    }

    private static final String AGSL = ""
            + "uniform shader backdrop;\n"
            + "uniform vec2 uSize;\n"
            + "uniform vec2 uBackdropOffset;\n"
            + "uniform vec2 uBackdropScale;\n"
            + "uniform float uRadius;\n"
            + "uniform float uCornerPower;\n"
            + "uniform float uEdgeThickness;\n"
            + "uniform float uRefractionStrength;\n"
            + "uniform float uRefractionFlow;\n"
            + "uniform float uRefractionSpread;\n"
            + "uniform float uLensDistortion;\n"
            + "uniform float uChromaticAberration;\n"
            + "uniform float uBevelSize;\n"
            + "uniform float uBevelAngle;\n"
            + "uniform float uBevelStrength;\n"
            + "uniform float uBevelShadow;\n"
            + "uniform float uFresnelStrength;\n"
            + "uniform float uSpecularAngle;\n"
            + "uniform float uSpecularStrength;\n"
            + "uniform float uEdgeGain;\n"
            + "uniform float uEdgePassWidth;\n"
            + "uniform float uFrostRadius;\n"
            + "uniform float uNoise;\n"
            + "uniform float uSaturation;\n"
            + "uniform float uBrightness;\n"
            + "uniform float uContrast;\n"
            + "uniform float uVibrancy;\n"
            + "uniform float uVibrancyDarkness;\n"
            + "uniform float uAdaptiveDim;\n"
            + "uniform float uGlassOpacity;\n"
            + "uniform float uTintAlpha;\n"
            + "uniform float uFillAlpha;\n"
            + "uniform float uOutlineAlpha;\n"
            + "uniform float uDensity;\n"
            + "uniform vec3 uTintColor;\n"
            + "uniform vec3 uFillColor;\n"
            + "uniform vec3 uFresnelColor;\n"
            + "uniform vec3 uBevelColor;\n"
            + "uniform vec3 uOutlineColor;\n"
            + "\n"
            + "float lpNorm(vec2 v, float p) {\n"
            + "    vec2 a = max(abs(v), vec2(1e-5));\n"
            + "    return pow(pow(a.x, p) + pow(a.y, p), 1.0 / p);\n"
            + "}\n"
            + "\n"
            + "float sdRoundedBox(vec2 p, vec2 halfSize, float r, float power) {\n"
            + "    float cr = min(r, min(halfSize.x, halfSize.y));\n"
            + "    vec2 q = abs(p) - halfSize + cr;\n"
            + "    float outer = power > 2.01 ? lpNorm(max(q, 0.0), power) : length(max(q, 0.0));\n"
            + "    return min(max(q.x, q.y), 0.0) + outer - cr;\n"
            + "}\n"
            + "\n"
            + "float getBevelSDF(vec2 signedP, vec2 H, float radius) {\n"
            + "    float h = min(H.x, H.y);\n"
            + "    float r = min(radius, h);\n"
            + "    vec2 pAbs = abs(signedP);\n"
            + "    vec2 a = pAbs - H + r;\n"
            + "    float d = min(r - a.x, r - a.y);\n"
            + "    float B = 4.0 * (a.x + a.y) - 2.0 * r;\n"
            + "    float C = dot(a, a) - r * r;\n"
            + "    float disc = B * B - 28.0 * C;\n"
            + "    if (disc >= 0.0) {\n"
            + "        float dc = (-B + sqrt(disc)) / 14.0;\n"
            + "        if (a.x + 2.0 * dc >= 0.0 && a.y + 2.0 * dc >= 0.0) {\n"
            + "            d = dc;\n"
            + "        }\n"
            + "    }\n"
            + "    vec2 s = pAbs - H + h;\n"
            + "    return -max(d, h - length(max(s, 0.0)) - min(max(s.x, s.y), 0.0));\n"
            + "}\n"
            + "\n"
            + "vec2 sdfNormal(vec2 p, vec2 halfSize, float r, float power) {\n"
            + "    float e = 1.0;\n"
            + "    float dx = sdRoundedBox(p + vec2(e, 0.0), halfSize, r, power)\n"
            + "             - sdRoundedBox(p - vec2(e, 0.0), halfSize, r, power);\n"
            + "    float dy = sdRoundedBox(p + vec2(0.0, e), halfSize, r, power)\n"
            + "             - sdRoundedBox(p - vec2(0.0, e), halfSize, r, power);\n"
            + "    vec2 g = vec2(dx, dy);\n"
            + "    float len = length(g);\n"
            + "    return len > 1e-4 ? g / len : vec2(0.0, -1.0);\n"
            + "}\n"
            + "\n"
            + "vec2 lightDir(float deg) {\n"
            + "    float rad = radians(deg);\n"
            + "    return vec2(sin(rad), -cos(rad));\n"
            + "}\n"
            + "\n"
            + "float hash12(vec2 p) {\n"
            + "    vec3 p3 = fract(vec3(p.xyx) * 0.1031);\n"
            + "    p3 += dot(p3, p3.yzx + 33.33);\n"
            + "    return fract((p3.x + p3.y) * p3.z) - 0.5;\n"
            + "}\n"
            + "\n"
            + "vec3 sampleFrost(vec2 localPx) {\n"
            + "    vec2 base = (localPx + uBackdropOffset) * uBackdropScale;\n"
            + "    if (uFrostRadius <= 0.001) {\n"
            + "        return backdrop.eval(base).rgb;\n"
            + "    }\n"
            + "    vec2 sigma = uFrostRadius * uBackdropScale;\n"
            + "    vec3 acc = backdrop.eval(base).rgb * 0.1442;\n"
            + "    vec2 r1 = sigma;\n"
            + "    vec2 d1 = sigma * 0.7071;\n"
            + "    acc += backdrop.eval(base + vec2( r1.x,  0.0)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2(-r1.x,  0.0)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2(  0.0, r1.y)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2(  0.0,-r1.y)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2( d1.x, d1.y)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2(-d1.x, d1.y)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2( d1.x,-d1.y)).rgb * 0.08746;\n"
            + "    acc += backdrop.eval(base + vec2(-d1.x,-d1.y)).rgb * 0.08746;\n"
            + "    vec2 r2 = sigma * 2.0;\n"
            + "    vec2 d2 = sigma * 1.4142;\n"
            + "    acc += backdrop.eval(base + vec2( r2.x,  0.0)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2(-r2.x,  0.0)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2(  0.0, r2.y)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2(  0.0,-r2.y)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2( d2.x, d2.y)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2(-d2.x, d2.y)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2( d2.x,-d2.y)).rgb * 0.01952;\n"
            + "    acc += backdrop.eval(base + vec2(-d2.x,-d2.y)).rgb * 0.01952;\n"
            + "    return acc;\n"
            + "}\n"
            + "\n"
            + "half4 main(vec2 fragCoord) {\n"
            + "    vec2 halfSize = uSize * 0.5;\n"
            + "    vec2 p = fragCoord - halfSize;\n"
            + "    vec2 boxHalf = max(halfSize - vec2(0.5), vec2(0.5));\n"
            + "    float sdf = sdRoundedBox(p, boxHalf, uRadius, uCornerPower);\n"
            + "    float alpha = (1.0 - smoothstep(-1.0, 0.75, sdf)) * clamp(uGlassOpacity, 0.0, 1.0);\n"
            + "    if (alpha < 0.002) return half4(0.0);\n"
            + "\n"
            + "    vec2 uv = clamp(fragCoord / max(uSize, vec2(1.0)), 0.0, 1.0);\n"
            + "    float minDim = min(uSize.x, uSize.y);\n"
            + "    float bevelSdf = uCornerPower <= 2.01 ? getBevelSDF(p, boxHalf, uRadius) : sdf;\n"
            + "    float paneBezelWidth = max(uEdgeThickness * minDim, 1.0);\n"
            + "    float paneEdgeProx = min(exp(bevelSdf / paneBezelWidth), 1.0);\n"
            + "    float edgePassBezelWidth = uEdgePassWidth > 0.001 ? uEdgePassWidth : paneBezelWidth;\n"
            + "    float edgePassProx = min(exp(bevelSdf / edgePassBezelWidth), 1.0);\n"
            + "    vec2 outward = sdfNormal(p, boxHalf, uRadius, uCornerPower);\n"
            + "\n"
            + "    // Pass 1 (base pane): edge refraction with uRefractionFlow + dome lens distortion (Shaders.hpp)\n"
            + "    float depth = max(-bevelSdf, 0.0);\n"
            + "    float tailWindow = 1.0 - smoothstep(1.5 * paneBezelWidth, 3.0 * paneBezelWidth, depth);\n"
            + "    float lensFalloff = mix(paneEdgeProx * tailWindow, paneEdgeProx, clamp(uRefractionSpread, 0.0, 1.0));\n"
            + "    float refractPx = lensFalloff * uRefractionStrength * (0.14 * minDim);\n"
            + "\n"
            + "    vec2 toCenterPx = (vec2(0.5) - uv) * uSize;\n"
            + "    float centerLen = length(toCenterPx);\n"
            + "    vec2 inwardDir = centerLen > 0.1 ? toCenterPx / centerLen : -outward;\n"
            + "    vec2 dir = inwardDir;\n"
            + "    if (uRefractionFlow > 0.001) {\n"
            + "        vec2 n = abs(p) / max(halfSize, vec2(1.0));\n"
            + "        vec2 g = sign(p) * pow(max(n, vec2(1e-5)), vec2(7.0)) / max(halfSize, vec2(1.0));\n"
            + "        float gLen = length(g);\n"
            + "        vec2 edgeFollowDir = gLen > 1e-6 ? -g / gLen : inwardDir;\n"
            + "        vec2 mixedDir = mix(inwardDir, edgeFollowDir, clamp(uRefractionFlow, 0.0, 1.0));\n"
            + "        float mixedLen = length(mixedDir);\n"
            + "        dir = mixedLen > 1e-4 ? mixedDir / mixedLen : inwardDir;\n"
            + "    }\n"
            + "\n"
            + "    vec2 c = (uv - 0.5) * 2.0;\n"
            + "    float lensFade = 1.0 - paneEdgeProx;\n"
            + "    vec2 dome = vec2(-4.0 * c.x * (1.0 - c.y * c.y), -4.0 * c.y * (1.0 - c.x * c.x))\n"
            + "              * (uLensDistortion * 1.8 * uDensity * lensFade);\n"
            + "\n"
            + "    // Chromatic aberration R/G/B dispersion near the glass rim\n"
            + "    float chromaSpread = uChromaticAberration * 0.35;\n"
            + "    vec2 baseShift = dir * refractPx + dome;\n"
            + "    vec3 color;\n"
            + "    if (uChromaticAberration > 0.001 && paneEdgeProx > 0.01) {\n"
            + "        vec2 shiftR = dir * (refractPx * (1.0 - chromaSpread)) + dome;\n"
            + "        vec2 shiftB = dir * (refractPx * (1.0 + chromaSpread)) + dome;\n"
            + "        color.r = sampleFrost(fragCoord + shiftR).r;\n"
            + "        color.g = sampleFrost(fragCoord + baseShift).g;\n"
            + "        color.b = sampleFrost(fragCoord + shiftB).b;\n"
            + "    } else {\n"
            + "        color = sampleFrost(fragCoord + baseShift);\n"
            + "    }\n"
            + "\n"
            + "    // Tone mapping matching hyprglass Shaders.hpp (saturation, adaptive_dim, brightness, contrast, vibrancy)\n"
            + "    float blurredLum = dot(color, vec3(0.2126, 0.7152, 0.0722));\n"
            + "    color = mix(vec3(blurredLum), color, uSaturation);\n"
            + "    float lumCurve = smoothstep(0.25, 0.55, blurredLum);\n"
            + "    color *= uBrightness * (1.0 - clamp(uAdaptiveDim, 0.0, 1.0) * lumCurve);\n"
            + "    color = mix(vec3(0.5), color, uContrast);\n"
            + "    float currentLum = dot(color, vec3(0.2126, 0.7152, 0.0722));\n"
            + "    float sat = max(color.r, max(color.g, color.b)) - min(color.r, min(color.g, color.b));\n"
            + "    float darkFactor = 1.0 - clamp(uVibrancyDarkness, 0.0, 1.0) * (1.0 - blurredLum);\n"
            + "    color = mix(vec3(currentLum), color, 1.0 + uVibrancy * sat * darkFactor);\n"
            + "    color = clamp(color, 0.0, 1.0);\n"
            + "\n"
            + "    // Subtle film-grain noise (decoration.blur.noise = 0.010)\n"
            + "    color += hash12(fragCoord) * uNoise * 2.0;\n"
            + "    color = clamp(color, 0.0, 1.0);\n"
            + "\n"
            + "    // Translucent SSOT tint + shell fill (8% dark preset tint + 22% shell fill)\n"
            + "    color = mix(color, uTintColor, clamp(uTintAlpha, 0.0, 1.0));\n"
            + "    color = mix(color, uFillColor, clamp(uFillAlpha, 0.0, 1.0));\n"
            + "\n"
            + "    // Pass 1 (base pane, 1.0x): bevel ring + wide-bezel fresnel (0.15) + specular (0.08) + bottom shadow (0.06)\n"
            + "    float sizePx = max(min(uBevelSize, (uBevelSize / max(28.0 * uDensity, 1.0)) * minDim), 1.0);\n"
            + "    float core = 0.25 * sizePx;\n"
            + "    float ring = (1.0 - smoothstep(-core, 0.0, sdf)) * smoothstep(-sizePx, -core, sdf);\n"
            + "    float facing = clamp(dot(outward, lightDir(uBevelAngle)) * 0.5 + 0.5, 0.0, 1.0);\n"
            + "    if (uBevelStrength > 0.001) {\n"
            + "        float b1 = clamp(ring * facing * uBevelStrength, 0.0, 1.0);\n"
            + "        float s1 = uBevelShadow > 0.001 ? clamp(ring * (1.0 - facing) * uBevelShadow, 0.0, 1.0) : 0.0;\n"
            + "        color = mix(mix(color, uBevelColor, b1), vec3(0.0), s1);\n"
            + "    }\n"
            + "    if (uFresnelStrength > 0.001) {\n"
            + "        float fresnel1 = paneEdgeProx * paneEdgeProx * uFresnelStrength * 0.15;\n"
            + "        color += uFresnelColor * fresnel1;\n"
            + "    }\n"
            + "    float specT = max(1.0 - uv.y, 0.0);\n"
            + "    if (abs(uSpecularAngle) > 0.001) {\n"
            + "        specT = clamp(0.5 + dot(uv - 0.5, lightDir(uSpecularAngle)), 0.0, 1.0);\n"
            + "    }\n"
            + "    float topBias = pow(specT, 2.0);\n"
            + "    if (uSpecularStrength > 0.001) {\n"
            + "        float spec1 = topBias * paneEdgeProx * paneEdgeProx * uSpecularStrength * 0.08;\n"
            + "        color += vec3(1.0, 0.99, 0.97) * spec1;\n"
            + "    }\n"
            + "    float bottomBias = pow(max(uv.y, 0.0), 2.0);\n"
            + "    float shadow1 = bottomBias * paneEdgeProx * paneEdgeProx * 0.06;\n"
            + "    color *= (1.0 - shadow1);\n"
            + "\n"
            + "    // Pass 2 (edge pass, uEdgeGain): sharp narrow perimeter edgePassBezelWidth (8dp) highlights\n"
            + "    if (uEdgeGain > 0.001) {\n"
            + "        float b2 = 0.0;\n"
            + "        float s2 = 0.0;\n"
            + "        if (uBevelStrength > 0.001) {\n"
            + "            b2 = clamp(ring * facing * uBevelStrength * uEdgeGain, 0.0, 1.0);\n"
            + "            s2 = uBevelShadow > 0.001 ? clamp(ring * (1.0 - facing) * uBevelShadow * uEdgeGain, 0.0, 1.0) : 0.0;\n"
            + "        }\n"
            + "        vec3 edgeF = vec3(0.0);\n"
            + "        if (uFresnelStrength > 0.001) {\n"
            + "            edgeF += uFresnelColor * (edgePassProx * edgePassProx * uFresnelStrength * 0.15 * uEdgeGain);\n"
            + "        }\n"
            + "        if (uSpecularStrength > 0.001) {\n"
            + "            edgeF += vec3(1.0, 0.99, 0.97) * (topBias * edgePassProx * edgePassProx * uSpecularStrength * 0.08 * uEdgeGain);\n"
            + "        }\n"
            + "        float h2 = clamp(bottomBias * edgePassProx * edgePassProx * 0.06 * uEdgeGain, 0.0, 1.0);\n"
            + "        vec3 edgeRgb = (1.0 - h2) * ((1.0 - s2) * uBevelColor * b2 + edgeF);\n"
            + "        float edgeA = 1.0 - (1.0 - h2) * (1.0 - s2) * (1.0 - b2);\n"
            + "        color = edgeRgb + color * (1.0 - edgeA);\n"
            + "    }\n"
            + "\n"
            + "    // Razor-thin hairline outer outline (outline_opacity_pct = 14%)\n"
            + "    float rimLine = 1.0 - smoothstep(0.0, max(1.1, uDensity * 0.65), abs(sdf + 0.5));\n"
            + "    color = mix(color, uOutlineColor, rimLine * clamp(uOutlineAlpha, 0.0, 1.0));\n"
            + "\n"
            + "    color = clamp(color, 0.0, 1.0);\n"
            + "    return half4(color * alpha, alpha);\n"
            + "}\n";

    private final RuntimeShader shader;

    public MiOSHyprGlassShader() {
        this.shader = new RuntimeShader(AGSL);
    }

    public RuntimeShader getShader() {
        return shader;
    }

    public static String getAgslSource() {
        return AGSL;
    }

    public static Uniforms computeUniforms(
            float width,
            float height,
            float offsetX,
            float offsetY,
            float scaleX,
            float scaleY,
            float radiusPx,
            GlassConfig cfg,
            int fillColor,
            float fillAlpha,
            int outlineColor,
            float outlineAlpha) {
        float safeWidth = Math.max(1f, width);
        float safeHeight = Math.max(1f, height);
        float safeDensity = Math.max(0.5f, cfg.density);
        float frostRadius = Math.max(0f, cfg.frostSigmaPx) * safeDensity;
        float brightness = cfg.isDark
                ? Math.max(0f, cfg.brightness * cfg.blurBrightness)
                : Math.max(0f, cfg.brightness);
        float contrast = Math.max(0f, cfg.contrast * cfg.blurContrast);
        return new Uniforms(
                safeWidth,
                safeHeight,
                offsetX,
                offsetY,
                scaleX,
                scaleY,
                Math.max(0f, radiusPx),
                Math.max(2f, cfg.cornerPower),
                Math.max(0f, cfg.edgeThickness),
                Math.max(0f, cfg.refractionStrength),
                Math.max(0f, Math.min(1f, cfg.refractionFlow)),
                Math.max(0f, Math.min(1f, cfg.refractionSpread)),
                Math.max(0f, cfg.lensDistortion),
                Math.max(0f, cfg.chromaticAberration),
                Math.max(0f, cfg.bevelSizePx),
                cfg.bevelAngleDeg,
                Math.max(0f, cfg.bevelStrength),
                Math.max(0f, cfg.bevelShadow),
                Math.max(0f, cfg.fresnelStrength),
                cfg.specularAngleDeg,
                Math.max(0f, cfg.specularStrength),
                Math.max(0f, cfg.edgePass),
                Math.max(0f, cfg.edgePassWidthPx),
                frostRadius,
                Math.max(0f, cfg.blurNoise),
                Math.max(0f, cfg.saturation),
                brightness,
                contrast,
                Math.max(0f, cfg.blurVibrancy),
                Math.max(0f, Math.min(1f, cfg.blurVibrancyDarkness)),
                Math.max(0f, Math.min(1f, cfg.adaptiveDim)),
                Math.max(0f, Math.min(1f, cfg.glassOpacity)),
                Math.max(0f, Math.min(1f, cfg.tintAlpha)),
                Math.max(0f, Math.min(1f, fillAlpha)),
                Math.max(0f, Math.min(1f, outlineAlpha)),
                safeDensity,
                cfg.glassTint,
                fillColor,
                cfg.glassFresnel,
                cfg.glassBevelLight,
                outlineColor);
    }

    public Uniforms configure(
            BitmapShader backdrop,
            float width,
            float height,
            float offsetX,
            float offsetY,
            float scaleX,
            float scaleY,
            float radiusPx,
            MiOSThemeTokens t,
            int fillColor,
            float fillAlpha,
            int outlineColor,
            float outlineAlpha) {
        Uniforms u = computeUniforms(
                width, height, offsetX, offsetY, scaleX, scaleY, radiusPx,
                t.toGlassConfig(), fillColor, fillAlpha, outlineColor, outlineAlpha);
        shader.setInputShader("backdrop", backdrop);
        shader.setFloatUniform("uSize", u.width, u.height);
        shader.setFloatUniform("uBackdropOffset", u.offsetX, u.offsetY);
        shader.setFloatUniform("uBackdropScale", u.scaleX, u.scaleY);
        shader.setFloatUniform("uRadius", u.radiusPx);
        shader.setFloatUniform("uCornerPower", u.cornerPower);
        shader.setFloatUniform("uEdgeThickness", u.edgeThickness);
        shader.setFloatUniform("uRefractionStrength", u.refractionStrength);
        shader.setFloatUniform("uRefractionFlow", u.refractionFlow);
        shader.setFloatUniform("uRefractionSpread", u.refractionSpread);
        shader.setFloatUniform("uLensDistortion", u.lensDistortion);
        shader.setFloatUniform("uChromaticAberration", u.chromaticAberration);
        shader.setFloatUniform("uBevelSize", u.bevelSize);
        shader.setFloatUniform("uBevelAngle", u.bevelAngle);
        shader.setFloatUniform("uBevelStrength", u.bevelStrength);
        shader.setFloatUniform("uBevelShadow", u.bevelShadow);
        shader.setFloatUniform("uFresnelStrength", u.fresnelStrength);
        shader.setFloatUniform("uSpecularAngle", u.specularAngle);
        shader.setFloatUniform("uSpecularStrength", u.specularStrength);
        shader.setFloatUniform("uEdgeGain", u.edgeGain);
        shader.setFloatUniform("uEdgePassWidth", u.edgePassWidth);
        shader.setFloatUniform("uFrostRadius", u.frostRadius);
        shader.setFloatUniform("uNoise", u.noise);
        shader.setFloatUniform("uSaturation", u.saturation);
        shader.setFloatUniform("uBrightness", u.brightness);
        shader.setFloatUniform("uContrast", u.contrast);
        shader.setFloatUniform("uVibrancy", u.vibrancy);
        shader.setFloatUniform("uVibrancyDarkness", u.vibrancyDarkness);
        shader.setFloatUniform("uAdaptiveDim", u.adaptiveDim);
        shader.setFloatUniform("uGlassOpacity", u.glassOpacity);
        shader.setFloatUniform("uTintAlpha", u.tintAlpha);
        shader.setFloatUniform("uFillAlpha", u.fillAlpha);
        shader.setFloatUniform("uOutlineAlpha", u.outlineAlpha);
        shader.setFloatUniform("uDensity", u.density);
        setRgb("uTintColor", u.tintColor);
        setRgb("uFillColor", u.fillColor);
        setRgb("uFresnelColor", u.fresnelColor);
        setRgb("uBevelColor", u.bevelColor);
        setRgb("uOutlineColor", u.outlineColor);
        return u;
    }

    /** The captured hosted page already owns its page tint. Do not add it or native blur modifiers again. */
    void applyHostedMaterial(MiOSHostedGlassMaterial hosted) {
        shader.setFloatUniform("uFillAlpha", MiOSHostedGlassMaterial.alpha(hosted.overlay));
        shader.setFloatUniform("uTintAlpha", 0f);
        shader.setFloatUniform("uOutlineAlpha", MiOSHostedGlassMaterial.alpha(hosted.outline));
        setRgb("uFillColor", hosted.overlay);
        setRgb("uOutlineColor", hosted.outline);
        shader.setFloatUniform("uNoise", 0f);
        shader.setFloatUniform("uVibrancy", 0f);
        shader.setFloatUniform("uAdaptiveDim", 0f);
        shader.setFloatUniform("uSaturation", hosted.saturation);
        shader.setFloatUniform("uBrightness", hosted.brightness);
        shader.setFloatUniform("uContrast", hosted.contrast);
    }

    private void setRgb(String name, int argb) {
        shader.setFloatUniform(name,
                ((argb >>> 16) & 0xFF) / 255f,
                ((argb >>> 8) & 0xFF) / 255f,
                (argb & 0xFF) / 255f);
    }
}
