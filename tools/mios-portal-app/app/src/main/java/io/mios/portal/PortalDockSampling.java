package io.mios.portal;

/** UI-thread budget and capture geometry for the browser dock; camera/overlays keep their own path. */
final class PortalDockSampling {
    static final long MIN_INTERVAL_MS = 80L;
    static final long MAX_INTERVAL_MS = 400L;
    static final long SETTLE_MS = 140L;

    private PortalDockSampling() {}

    static long delayMs(long nowMs, long lastMs, double lastCostMs) {
        if (lastMs == 0) return 0L;
        // Native UI capture can take time inside WebView.draw(). Leave ~7/8 of the interval for input/draw.
        long cadence = Math.max(MIN_INTERVAL_MS, Math.min(MAX_INTERVAL_MS, (long) Math.ceil(lastCostMs * 8)));
        return Math.max(0L, cadence - Math.max(0L, nowMs - lastMs));
    }

    static int[] crop(int parentWidth, int parentHeight, int left, int top, int width, int height, int halo) {
        if (parentWidth < 16 || parentHeight < 16 || width <= 0 || height <= 0 || halo < 0) return null;
        int x = Math.max(0, left - halo), y = Math.max(0, top - halo);
        int xEnd = Math.min(parentWidth, left + width + halo), yEnd = Math.min(parentHeight, top + height + halo);
        return xEnd - x < 16 || yEnd - y < 16 ? null : new int[]{x, y, xEnd - x, yEnd - y};
    }
}
