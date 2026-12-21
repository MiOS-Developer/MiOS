package io.mios.portal;

/** Visual rules from the desktop QuickShell KeyboardLayout.qml and Glass.qml. */
final class MiOSKeyboardGlass {
    private MiOSKeyboardGlass() {}

    static float keyRadius(float width, float height, float themeRounding) {
        // KeyboardLayout passes min(width, height) / 2 to Glass.cornerFor, which halves it again.
        return Math.max(0f, Math.min(themeRounding, Math.min(width, height) / 4f));
    }

    static int keyFill(int foreground, int accent, int outlinePercent, boolean modifier, boolean selected) {
        // Held and selected desktop keys use Theme.selectionOpacity (65%).
        float outline = outlinePercent / 100f;
        return MiOSGlassGeometry.withAlpha(selected ? accent : foreground,
                selected ? 0.65f : modifier ? outline : outline / 2f);
    }
}
