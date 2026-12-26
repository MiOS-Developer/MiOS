package io.mios.portal;

/** The hosted Portal's resolved CSS base glass roles, in Android sRGB ARGB. */
final class MiOSHostedGlassMaterial {
    final int overlay, outline, solid, ink;
    final boolean opaque;
    final float saturation, brightness, contrast;

    private MiOSHostedGlassMaterial(int overlay, int outline, int solid, int ink, boolean opaque,
                                    float saturation, float brightness, float contrast) {
        this.overlay = overlay;
        this.outline = outline;
        this.solid = solid;
        this.ink = ink;
        this.opaque = opaque;
        this.saturation = saturation;
        this.brightness = brightness;
        this.contrast = contrast;
    }

    static float alpha(int color) { return (color >>> 24) / 255f; }

    // CSS paints the fill nearest the backdrop, then the preset tint above it.
    // Flatten only those two layers into one ARGB overlay for the native shader.
    static int overlay(int fill, int tint) {
        float ta = alpha(tint);
        float fa = alpha(fill) * (1f - ta);
        float total = ta + fa;
        if (total == 0f) return 0;
        int out = Math.round(total * 255) << 24;
        for (int shift = 0; shift <= 16; shift += 8) {
            int channel = Math.round((((tint >>> shift) & 255) * ta + ((fill >>> shift) & 255) * fa) / total);
            out |= channel << shift;
        }
        return out;
    }

    static MiOSHostedGlassMaterial decode(String result) {
        if (result == null || result.length() > 96 || !result.matches("\\[[0-9, ]+\\]")) return null;
        String[] fields = result.substring(1, result.length() - 1).split(",", -1);
        if (fields.length != 9) return null;
        try {
            int[] argb = new int[9];
            for (int i = 0; i < fields.length; i++) {
                long value = Long.parseLong(fields[i].trim());
                if (value < 0 || value > 0xffffffffL) return null;
                argb[i] = (int) value;
            }
            if (alpha(argb[3]) != 1f || alpha(argb[4]) != 1f || argb[5] > 1 || argb[5] < 0)
                return null;
            for (int i = 6; i <= 8; i++) {
                if (argb[i] < 0 || argb[i] > 4000) return null;
            }
            return new MiOSHostedGlassMaterial(overlay(argb[0], argb[1]), argb[2], argb[3],
                    argb[4], argb[5] == 1, argb[6] / 1000f, argb[7] / 1000f, argb[8] / 1000f);
        } catch (NumberFormatException invalid) {
            return null;
        }
    }
}
