package io.mios.portal;

/**
 * Pure-Java geometry and optical math mirroring MiOS desktop glass:
 * - {@code usr/share/mios/quickshell/GlassSurface.qml} (superellipse corner cubic handle)
 * - {@code usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py} (bevel offset vector)
 * - {@code usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py} (hyprglass frost sigma)
 */
public final class MiOSGlassGeometry {

    private MiOSGlassGeometry() {
    }

    /**
     * Superellipse corner cubic Bezier handle fraction:
     * {@code k = (2^(-1/p) - 0.5) / 0.375} for {@code p > 2.0001}, else {@code 0} (circular arc).
     */
    public static float superellipseHandle(float power) {
        if (power <= 2.0001f || Float.isNaN(power)) {
            return 0f;
        }
        double p = Math.max(2.0, power);
        return (float) ((Math.pow(2.0, -1.0 / p) - 0.5) / 0.375);
    }

    /**
     * Directional bevel inset shadow/highlight offset vector in pixels:
     * {@code dx = -sin(turn) * (bevelSize / 4)}, {@code dy = cos(turn) * (bevelSize / 4)}.
     */
    public static float[] bevelOffset(float angleDeg, float bevelSizePx) {
        double rad = Math.toRadians(angleDeg);
        float mag = Math.max(0f, bevelSizePx) / 4f;
        float dx = (float) (-Math.sin(rad) * mag);
        float dy = (float) (Math.cos(rad) * mag);
        return new float[]{dx, dy};
    }

    /**
     * Exact hyprglass frost gaussian sigma formula shared across MiOS desktop & web Portal:
     * {@code sigma = 4 * max(strength, 0) * sqrt(clamp(iterations, 1, 5))}.
     */
    public static float frostSigma(float strength, float iterations) {
        double s = Math.max(0.0, strength);
        double it = Math.min(Math.max(iterations, 1.0), 5.0);
        return (float) (4.0 * s * Math.sqrt(it));
    }

    /** Scale the alpha channel of an ARGB color by {@code factor} (clamped to 0..1). */
    public static int scaleAlpha(int argb, float factor) {
        int a = (argb >>> 24) & 0xFF;
        int na = Math.max(0, Math.min(255, Math.round(a * clamp01(factor))));
        return (na << 24) | (argb & 0x00FFFFFF);
    }

    /** Replace the alpha channel of an ARGB color with {@code alpha} (0..1). */
    public static int withAlpha(int argb, float alpha) {
        int na = Math.max(0, Math.min(255, Math.round(clamp01(alpha) * 255f)));
        return (na << 24) | (argb & 0x00FFFFFF);
    }

    /** Alpha-composite {@code overlay} over {@code base} in sRGB space. */
    public static int compositeOver(int base, int overlay) {
        float oa = ((overlay >>> 24) & 0xFF) / 255f;
        float inv = 1f - oa;
        int r = Math.round(((overlay >>> 16) & 0xFF) * oa + ((base >>> 16) & 0xFF) * inv);
        int g = Math.round(((overlay >>> 8) & 0xFF) * oa + ((base >>> 8) & 0xFF) * inv);
        int b = Math.round((overlay & 0xFF) * oa + (base & 0xFF) * inv);
        return (0xFF << 24) | (clampByte(r) << 16) | (clampByte(g) << 8) | clampByte(b);
    }

    public static float clamp01(float v) {
        if (Float.isNaN(v)) return 0f;
        return Math.max(0f, Math.min(1f, v));
    }

    private static int clampByte(int v) {
        return Math.max(0, Math.min(255, v));
    }
}
