package io.mios.portal;

/** Portal is left of Home: drag right to reveal, or left from inside Portal’s right edge to return.
 * Android system-edge gutters and the central document are left to their normal gestures. */
final class LauncherPanelGesture {
    private LauncherPanelGesture() {}

    static boolean starts(float xDp, float widthDp, boolean inPortal) {
        if (xDp < 24f || xDp > widthDp - 24f) return false;
        return inPortal ? xDp >= widthDp - Math.min(widthDp * .30f, 120f) : xDp <= widthDp * .64f;
    }

    static boolean moves(float dxDp, float dyDp, boolean inPortal, long milliseconds) {
        float direction = inPortal ? -dxDp : dxDp;
        return milliseconds <= 1000 && direction >= 72f && direction > 1.65f * Math.abs(dyDp);
    }
}
