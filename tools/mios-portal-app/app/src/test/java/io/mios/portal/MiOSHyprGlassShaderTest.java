package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * JVM unit tests verifying desktop-matched {@code hyprglass} two-pass AGSL shader math,
 * SSOT uniform binding, day/night parity, and removal of legacy hardcoded clamps.
 */
public class MiOSHyprGlassShaderTest {

    private static final float DENSITY = 2.625f; // Pixel 7 Pro 420dpi

    private static MiOSHyprGlassShader.GlassConfig darkSsotConfig(float edgePass, float frostSigma) {
        return new MiOSHyprGlassShader.GlassConfig(
                true,
                DENSITY,
                2.0f,
                0.12f,
                1.0f,
                0.6f,
                0.85f,
                0.8f,
                0.35f,
                10.0f * DENSITY,
                0.0f,
                0.12f,
                0.12f,
                0.18f,
                0.0f,
                0.25f,
                edgePass,
                8.0f * DENSITY,
                frostSigma,
                0.01f,
                0.25f,
                0.08f,
                1.08f,
                0.88f,
                1.0f,
                1.0f,
                1.0f,
                0.1f,
                1.0f,
                0.08f,
                0x14363450,
                0x2EB7C9D7,
                0x1FE7DFD3);
    }

    private static MiOSHyprGlassShader.GlassConfig lightSsotConfig() {
        return new MiOSHyprGlassShader.GlassConfig(
                false,
                DENSITY,
                2.0f,
                0.12f,
                1.0f,
                0.6f,
                0.85f,
                0.8f,
                0.35f,
                10.0f * DENSITY,
                0.0f,
                0.12f,
                0.12f,
                0.18f,
                0.0f,
                0.25f,
                1.0f,
                8.0f * DENSITY,
                1.4142f,
                0.01f,
                0.25f,
                0.08f,
                1.08f,
                0.88f,
                0.85f,
                1.12f,
                0.92f,
                0.0f,
                1.0f,
                0.0f,
                0x1AFFFFFF,
                0x29B7C9D7,
                0x2BFFFFFF);
    }

    @Test
    public void agslSeparatesWideBasePaneFromNarrowEdgePass() {
        String agsl = MiOSHyprGlassShader.getAgslSource();
        assertTrue(agsl.contains("float paneBezelWidth = max(uEdgeThickness * minDim, 1.0);"));
        assertTrue(agsl.contains("float paneEdgeProx = min(exp(bevelSdf / paneBezelWidth), 1.0);"));
        assertTrue(agsl.contains("float edgePassBezelWidth = uEdgePassWidth > 0.001 ? uEdgePassWidth : paneBezelWidth;"));
        assertTrue(agsl.contains("float edgePassProx = min(exp(bevelSdf / edgePassBezelWidth), 1.0);"));

        // Base pane pass uses exact desktop 0.15 / 0.08 / 0.06 constants unconditionally (1.0x)
        assertTrue(agsl.contains("paneEdgeProx * paneEdgeProx * uFresnelStrength * 0.15"));
        assertTrue(agsl.contains("paneEdgeProx * paneEdgeProx * uSpecularStrength * 0.08"));
        assertTrue(agsl.contains("paneEdgeProx * paneEdgeProx * 0.06"));

        // Narrow edge pass adds 0.15 / 0.08 / 0.06 scaled by uEdgeGain over edgePassProx
        assertTrue(agsl.contains("if (uEdgeGain > 0.001)"));
        assertTrue(agsl.contains("edgePassProx * edgePassProx * uFresnelStrength * 0.15 * uEdgeGain"));
        assertTrue(agsl.contains("edgePassProx * edgePassProx * uSpecularStrength * 0.08 * uEdgeGain"));
        assertTrue(agsl.contains("edgePassProx * edgePassProx * 0.06 * uEdgeGain"));
        assertTrue(agsl.contains("color = edgeRgb + color * (1.0 - edgeA);"));

        // Legacy conflated wide-bezel constants and hardcoded 0.96 brightness hack must be absent
        assertFalse(agsl.contains("* 0.32 * uEdgeGain"));
        assertFalse(agsl.contains("* 0.22 * uEdgeGain"));
        assertFalse(agsl.contains("* 0.09 * uEdgeGain"));
    }

    @Test
    public void agslWiresRefractionFlowAdaptiveDimVibrancyAndMultiRingGaussian() {
        String agsl = MiOSHyprGlassShader.getAgslSource();
        assertTrue(agsl.contains("uniform float uRefractionFlow;"));
        assertTrue(agsl.contains("if (uRefractionFlow > 0.001)"));
        assertTrue(agsl.contains("mix(inwardDir, edgeFollowDir, clamp(uRefractionFlow, 0.0, 1.0))"));

        assertTrue(agsl.contains("uniform float uAdaptiveDim;"));
        assertTrue(agsl.contains("smoothstep(0.25, 0.55, blurredLum)"));
        assertTrue(agsl.contains("uBrightness * (1.0 - clamp(uAdaptiveDim, 0.0, 1.0) * lumCurve)"));

        assertTrue(agsl.contains("uniform float uVibrancy;"));
        assertTrue(agsl.contains("uniform float uVibrancyDarkness;"));
        assertTrue(agsl.contains("1.0 - clamp(uVibrancyDarkness, 0.0, 1.0) * (1.0 - blurredLum)"));
        assertTrue(agsl.contains("1.0 + uVibrancy * sat * darkFactor"));
        assertTrue(agsl.contains("min(uBevelSize, (uBevelSize / max(28.0 * uDensity, 1.0)) * minDim)"));

        assertTrue(agsl.contains("getBevelSDF(p, boxHalf, uRadius)"));
        assertTrue(agsl.contains("float lensFade = 1.0 - paneEdgeProx;"));

        // 17-tap multi-ring Gaussian (1 center + 8 ring1 + 8 ring2) sums to ~1.0
        double sum = 0.1442 + 8 * 0.08746 + 8 * 0.01952;
        assertEquals(1.0, sum, 1e-3);
        assertTrue(agsl.contains("0.1442"));
        assertTrue(agsl.contains("0.08746"));
        assertTrue(agsl.contains("0.01952"));
    }

    @Test
    public void darkSsotUniformsBindTwoPassAndOpticalTokens() {
        MiOSHyprGlassShader.GlassConfig cfg = darkSsotConfig(1.0f, 1.4142f);
        MiOSHyprGlassShader.Uniforms u = MiOSHyprGlassShader.computeUniforms(
                900f, 130f, 40f, 20f, 0.25f, 0.25f, 999f,
                cfg, 0xFF425780, 0.22f, 0xFFE7DFD3, 0.14f);

        assertEquals(1.0f, u.edgeGain, 1e-6f);
        assertEquals(8.0f * DENSITY, u.edgePassWidth, 1e-4f);
        assertEquals(0.12f, u.edgeThickness, 1e-6f);
        assertEquals(0.6f, u.refractionFlow, 1e-6f);
        assertEquals(0.1f, u.adaptiveDim, 1e-6f);
        assertEquals(0.08f, u.tintAlpha, 1e-6f);
        assertEquals(1.0f, u.glassOpacity, 1e-6f);
        assertEquals(0.25f, u.vibrancy, 1e-6f);
        assertEquals(0.08f, u.vibrancyDarkness, 1e-6f);
        assertEquals(1.0f, u.saturation, 1e-6f);
        assertEquals(0.88f, u.brightness, 1e-5f); // 1.0 * blurBrightness(0.88), no 0.96f hack
        assertEquals(1.08f, u.contrast, 1e-5f);   // 1.0 * blurContrast(1.08)
        assertEquals(1.4142f * DENSITY, u.frostRadius, 1e-4f); // no max(6f, ... * 2.2f) clamp
    }

    @Test
    public void lightSsotUniformsBindLightToneAndZeroAdaptiveDim() {
        MiOSHyprGlassShader.GlassConfig cfg = lightSsotConfig();
        MiOSHyprGlassShader.Uniforms u = MiOSHyprGlassShader.computeUniforms(
                900f, 130f, 0f, 0f, 0.25f, 0.25f, 999f,
                cfg, 0xFFF8F7F6, 0.32f, 0xFF363450, 0.14f);

        assertEquals(1.12f, u.brightness, 1e-5f);
        assertEquals(0.92f * 1.08f, u.contrast, 1e-5f);
        assertEquals(0.85f, u.saturation, 1e-6f);
        assertEquals(0.0f, u.adaptiveDim, 1e-6f);
        assertEquals(0.0f, u.tintAlpha, 1e-6f);
        assertEquals(0.6f, u.refractionFlow, 1e-6f);
        assertEquals(1.4142f * DENSITY, u.frostRadius, 1e-4f);
    }

    @Test
    public void edgePassZeroPreservesBasePaneAndZeroFrostDisablesBlurRadius() {
        MiOSHyprGlassShader.GlassConfig cfg = darkSsotConfig(0.0f, 0.0f);
        MiOSHyprGlassShader.Uniforms u = MiOSHyprGlassShader.computeUniforms(
                400f, 200f, 0f, 0f, 0.25f, 0.25f, 28f * DENSITY,
                cfg, 0xFF425780, 0.22f, 0xFFE7DFD3, 0.14f);

        assertEquals(0.0f, u.edgeGain, 1e-6f);
        assertEquals(0.0f, u.frostRadius, 1e-6f);
        assertEquals(8.0f * DENSITY, u.edgePassWidth, 1e-4f);
        assertEquals(0.12f, u.edgeThickness, 1e-6f);
    }

    @Test
    public void uniformsClampInvalidInputsSafely() {
        MiOSHyprGlassShader.GlassConfig weird = new MiOSHyprGlassShader.GlassConfig(
                true, 0.1f, 1.0f, -0.5f, -1f, 2.5f, -0.2f, -1f, -1f,
                -4f, 0f, -1f, -1f, -1f, 0f, -1f, -2f, -5f, -3f,
                -0.1f, -0.5f, -0.2f, 1.0f, 0.88f, -1f, 1.0f, 1.0f, 3.0f, 2.0f, -1f,
                0, 0, 0);
        MiOSHyprGlassShader.Uniforms u = MiOSHyprGlassShader.computeUniforms(
                -10f, 0f, 0f, 0f, 0.25f, 0.25f, -5f,
                weird, 0, 2.0f, 0, -1.0f);

        assertEquals(1.0f, u.width, 1e-6f);
        assertEquals(1.0f, u.height, 1e-6f);
        assertEquals(0.5f, u.density, 1e-6f);
        assertEquals(2.0f, u.cornerPower, 1e-6f);
        assertEquals(0.0f, u.radiusPx, 1e-6f);
        assertEquals(1.0f, u.refractionFlow, 1e-6f);
        assertEquals(0.0f, u.refractionSpread, 1e-6f);
        assertEquals(1.0f, u.adaptiveDim, 1e-6f);
        assertEquals(1.0f, u.glassOpacity, 1e-6f);
        assertEquals(0.0f, u.tintAlpha, 1e-6f);
        assertEquals(1.0f, u.fillAlpha, 1e-6f);
        assertEquals(0.0f, u.outlineAlpha, 1e-6f);
        assertEquals(0.0f, u.frostRadius, 1e-6f);
        assertEquals(0.0f, u.edgeGain, 1e-6f);
    }
}
