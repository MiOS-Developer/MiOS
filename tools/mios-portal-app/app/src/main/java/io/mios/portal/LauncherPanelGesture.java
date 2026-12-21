package io.mios.portal;

/** Deliberate horizontal launcher-panel gestures, excluding the Android system edges. */
final class LauncherPanelGesture {
    private LauncherPanelGesture() {}

    static boolean starts(float xDp, float widthDp, boolean inPortal) {
        if (xDp < 24f || xDp > widthDp - 24f) return false;
        return inPortal ? xDp <= Math.min(widthDp * .30f, 120f) : xDp >= widthDp * .36f;
    }

    static boolean moves(float dxDp, float dyDp, boolean inPortal, long milliseconds) {
        float direction = inPortal ? dxDp : -dxDp;
        return milliseconds <= 1000 && direction >= 72f && direction > 1.65f * Math.abs(dyDp);
    }
}
