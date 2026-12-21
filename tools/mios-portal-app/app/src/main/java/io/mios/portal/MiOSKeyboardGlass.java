package io.mios.portal;

/** Visual rules from the desktop QuickShell KeyboardLayout.qml and Glass.qml. */
final class MiOSKeyboardGlass {
    private MiOSKeyboardGlass() {}

    static float keyRadius(float width, float height, float themeRounding) {
        // KeyboardLayout passes min(width, height) / 2 to Glass.cornerFor, which halves it again.
        return Math.max(0f, Math.min(themeRounding, Math.min(width, height) / 4f));
    }

    static int panelFill(int background, int panelPercent, boolean opaque) {
        return MiOSGlassGeometry.withAlpha(background, opaque ? 1f : panelPercent / 100f);
    }

    static int keyFill(int foreground, int accent, int outlinePercent, int selectionPercent,
                       boolean modifier, boolean selected) {
        float outline = outlinePercent / 100f;
        return MiOSGlassGeometry.withAlpha(selected ? accent : foreground,
                selected ? selectionPercent / 100f : modifier ? outline : outline / 2f);
    }
}
