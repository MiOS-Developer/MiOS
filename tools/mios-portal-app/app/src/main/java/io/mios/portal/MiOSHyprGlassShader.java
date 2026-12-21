package io.mios.portal;

import android.annotation.TargetApi;
import android.graphics.BitmapShader;
import android.graphics.RuntimeShader;
import android.os.Build;

/**
 * Direct Android 13+ (API 33+) AGSL {@link RuntimeShader} port of the real MiOS desktop
 * {@code hyprglass} "mios" preset fragment shader ({@code usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch}).
 *
 * Implements:
 * - Rounded-box SDF with superellipse {@code lpNorm} corner power
 * - Exponential edge proximity ({@code exp(sdf / bezelWidthPx)})
 * - Optical bezel refraction & dome lens distortion bending live backdrop pixels
 * - R/G/B chromatic aberration dispersion along the curved glass rim
 * - Multi-tap Gaussian frost + vibrancy/contrast/brightness + film-grain noise
 * - Directional bevel lit/shadow ring, Fresnel rim glow, specular top sheen, bottom inner shadow
 * - Translucent SSOT tint + razor-thin hairline outline
 */
@TargetApi(Build.VERSION_CODES.TIRAMISU)
public final class MiOSHyprGlassShader {

    private static final String AGSL = ""
            + "uniform shader backdrop;\n"
            + "uniform vec2 uSize;\n"
            + "uniform vec2 uBackdropOffset;\n"
            + "uniform vec2 uBackdropScale;\n"
            + "uniform float uRadius;\n"
            + "uniform float uCornerPower;\n"
            + "uniform float uEdgeThickness;\n"
            + "uniform float uRefractionStrength;\n"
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
            + "uniform float uFrostRadius;\n"
            + "uniform float uNoise;\n"
            + "uniform float uSaturation;\n"
            + "uniform float uBrightness;\n"
            + "uniform float uContrast;\n"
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
            + "    float rad = uFrostRadius * uBackdropScale.x;\n"
            + "    vec3 acc = backdrop.eval(base).rgb * 0.24;\n"
            + "    acc += backdrop.eval(base + vec2(rad, 0.0)).rgb * 0.11;\n"
            + "    acc += backdrop.eval(base + vec2(-rad, 0.0)).rgb * 0.11;\n"
            + "    acc += backdrop.eval(base + vec2(0.0, rad)).rgb * 0.11;\n"
            + "    acc += backdrop.eval(base + vec2(0.0, -rad)).rgb * 0.11;\n"
            + "    float d = rad * 0.7071;\n"
            + "    acc += backdrop.eval(base + vec2(d, d)).rgb * 0.08;\n"
            + "    acc += backdrop.eval(base + vec2(-d, d)).rgb * 0.08;\n"
            + "    acc += backdrop.eval(base + vec2(d, -d)).rgb * 0.08;\n"
            + "    acc += backdrop.eval(base + vec2(-d, -d)).rgb * 0.08;\n"
            + "    return acc;\n"
            + "}\n"
            + "\n"
            + "half4 main(vec2 fragCoord) {\n"
            + "    vec2 halfSize = uSize * 0.5;\n"
            + "    vec2 p = fragCoord - halfSize;\n"
            + "    float sdf = sdRoundedBox(p, halfSize - vec2(0.5), uRadius, uCornerPower);\n"
            + "    float alpha = 1.0 - smoothstep(-1.0, 0.75, sdf);\n"
            + "    if (alpha < 0.002) return half4(0.0);\n"
            + "\n"
            + "    vec2 uv = clamp(fragCoord / max(uSize, vec2(1.0)), 0.0, 1.0);\n"
            + "    float minDim = min(uSize.x, uSize.y);\n"
            + "    float bezelWidth = max(uEdgeThickness * minDim, 1.0);\n"
            + "    float edgeProx = min(exp(sdf / bezelWidth), 1.0);\n"
            + "    vec2 outward = sdfNormal(p, halfSize - vec2(0.5), uRadius, uCornerPower);\n"
            + "    vec2 inward = -outward;\n"
            + "\n"
            + "    // Refraction + dome lens distortion (hyprglass Shaders.hpp)\n"
            + "    float depth = max(-sdf, 0.0);\n"
            + "    float tailWindow = 1.0 - smoothstep(1.5 * bezelWidth, 3.0 * bezelWidth, depth);\n"
            + "    float lensFalloff = mix(edgeProx * tailWindow, edgeProx, uRefractionSpread);\n"
            + "    float refractPx = lensFalloff * uRefractionStrength * (0.14 * minDim);\n"
            + "    vec2 c = (uv - 0.5) * 2.0;\n"
            + "    vec2 dome = vec2(-4.0 * c.x * (1.0 - c.y * c.y), -4.0 * c.y * (1.0 - c.x * c.x))\n"
            + "              * (uLensDistortion * 1.8 * uDensity);\n"
            + "    vec2 baseShift = inward * refractPx + dome;\n"
            + "\n"
            + "    // Chromatic aberration R/G/B dispersion near the glass rim\n"
            + "    float disp = uChromaticAberration * edgeProx * 2.4 * uDensity;\n"
            + "    vec3 color;\n"
            + "    if (disp > 0.05) {\n"
            + "        color.r = sampleFrost(fragCoord + baseShift + inward * disp).r;\n"
            + "        color.g = sampleFrost(fragCoord + baseShift).g;\n"
            + "        color.b = sampleFrost(fragCoord + baseShift - inward * disp).b;\n"
            + "    } else {\n"
            + "        color = sampleFrost(fragCoord + baseShift);\n"
            + "    }\n"
            + "\n"
            + "    // Saturation / brightness / contrast matching decoration.blur & hyprglass\n"
            + "    float luma = dot(color, vec3(0.2126, 0.7152, 0.0722));\n"
            + "    color = mix(vec3(luma), color, uSaturation);\n"
            + "    color = (color - 0.5) * uContrast + 0.5;\n"
            + "    color *= uBrightness;\n"
            + "    color = clamp(color, 0.0, 1.0);\n"
            + "\n"
            + "    // Subtle film-grain noise (decoration.blur.noise = 0.010)\n"
            + "    color += hash12(fragCoord) * uNoise * 2.0;\n"
            + "\n"
            + "    // Translucent SSOT tint + glass fill (22% shell fill + 8% preset tint)\n"
            + "    color = mix(color, uFillColor, uFillAlpha);\n"
            + "    color = mix(color, uTintColor, uTintAlpha);\n"
            + "\n"
            + "    // Bevel ring (exact Shaders.hpp core = 0.25*sizePx, tail = sizePx)\n"
            + "    if (uBevelStrength > 0.001) {\n"
            + "        float sizePx = max(min(uBevelSize, (uBevelSize / 28.0) * minDim), 1.5);\n"
            + "        float core = 0.25 * sizePx;\n"
            + "        float ring = (1.0 - smoothstep(-core, 0.0, sdf)) * smoothstep(-sizePx, -core, sdf);\n"
            + "        float facing = clamp(dot(outward, lightDir(uBevelAngle)) * 0.5 + 0.5, 0.0, 1.0);\n"
            + "        float bLit = ring * facing * uBevelStrength * uEdgeGain;\n"
            + "        float bDark = ring * (1.0 - facing) * uBevelShadow * uEdgeGain;\n"
            + "        color = mix(mix(color, uBevelColor, clamp(bLit, 0.0, 1.0)), vec3(0.0), clamp(bDark, 0.0, 1.0));\n"
            + "    }\n"
            + "\n"
            + "    // Fresnel rim glow\n"
            + "    if (uFresnelStrength > 0.001) {\n"
            + "        float fresnel = edgeProx * edgeProx * uFresnelStrength * 0.32 * uEdgeGain;\n"
            + "        color += uFresnelColor * fresnel;\n"
            + "    }\n"
            + "\n"
            + "    // Directional top specular sheen\n"
            + "    if (uSpecularStrength > 0.001) {\n"
            + "        float specT = max(1.0 - uv.y, 0.0);\n"
            + "        if (abs(uSpecularAngle) > 0.001) {\n"
            + "            specT = clamp(0.5 + dot(uv - 0.5, lightDir(uSpecularAngle)), 0.0, 1.0);\n"
            + "        }\n"
            + "        float spec = pow(specT, 2.0) * edgeProx * edgeProx * uSpecularStrength * 0.22 * uEdgeGain;\n"
            + "        color += vec3(1.0, 0.99, 0.97) * spec;\n"
            + "    }\n"
            + "\n"
            + "    // Bottom inner shadow (Shaders.hpp: 0.06)\n"
            + "    float botShadow = pow(max(uv.y, 0.0), 2.0) * edgeProx * edgeProx * 0.09 * uEdgeGain;\n"
            + "    color *= (1.0 - botShadow);\n"
            + "\n"
            + "    // Razor-thin hairline outer outline (outline_opacity_pct = 14%)\n"
            + "    float rimLine = 1.0 - smoothstep(0.0, max(1.1, uDensity * 0.65), abs(sdf + 0.5));\n"
            + "    color = mix(color, uOutlineColor, rimLine * uOutlineAlpha);\n"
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

    public void configure(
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
        shader.setInputShader("backdrop", backdrop);
        shader.setFloatUniform("uSize", Math.max(1f, width), Math.max(1f, height));
        shader.setFloatUniform("uBackdropOffset", offsetX, offsetY);
        shader.setFloatUniform("uBackdropScale", scaleX, scaleY);
        shader.setFloatUniform("uRadius", Math.max(0f, radiusPx));
        shader.setFloatUniform("uCornerPower", t.cornerPower);
        shader.setFloatUniform("uEdgeThickness", t.edgeThickness);
        shader.setFloatUniform("uRefractionStrength", t.refractionStrength);
        shader.setFloatUniform("uRefractionSpread", t.refractionSpread);
        shader.setFloatUniform("uLensDistortion", t.lensDistortion);
        shader.setFloatUniform("uChromaticAberration", t.chromaticAberration);
        shader.setFloatUniform("uBevelSize", t.bevelSizePx);
        shader.setFloatUniform("uBevelAngle", t.bevelAngleDeg);
        shader.setFloatUniform("uBevelStrength", t.bevelStrength);
        shader.setFloatUniform("uBevelShadow", t.bevelShadow);
        shader.setFloatUniform("uFresnelStrength", t.fresnelStrength);
        shader.setFloatUniform("uSpecularAngle", t.specularAngleDeg);
        shader.setFloatUniform("uSpecularStrength", t.specularStrength);
        shader.setFloatUniform("uEdgeGain", t.edgePass);
        shader.setFloatUniform("uFrostRadius", Math.max(6f, t.frostSigmaPx * t.density * 2.2f));
        shader.setFloatUniform("uNoise", t.blurNoise);
        shader.setFloatUniform("uSaturation", Math.max(0.8f, t.saturation + t.blurVibrancy * 0.5f));
        shader.setFloatUniform("uBrightness", t.isDark ? Math.min(1.0f, t.brightness * 0.96f) : Math.min(1.12f, t.brightness));
        shader.setFloatUniform("uContrast", t.blurContrast);
        shader.setFloatUniform("uTintAlpha", t.tintAlpha);
        shader.setFloatUniform("uFillAlpha", fillAlpha);
        shader.setFloatUniform("uOutlineAlpha", outlineAlpha);
        shader.setFloatUniform("uDensity", t.density);
        setRgb("uTintColor", t.glassTint);
        setRgb("uFillColor", fillColor);
        setRgb("uFresnelColor", t.glassFresnel);
        setRgb("uBevelColor", t.glassBevelLight);
        setRgb("uOutlineColor", outlineColor);
    }

    private void setRgb(String name, int argb) {
        shader.setFloatUniform(name,
                ((argb >>> 16) & 0xFF) / 255f,
                ((argb >>> 8) & 0xFF) / 255f,
                (argb & 0xFF) / 255f);
    }
}
