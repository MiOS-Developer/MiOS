package io.mios.portal;

/** Scale the naturally oriented TextureView frame, then compensate only for display rotation. */
final class PortalCameraFit {
    final int rotation;
    final float scaleX, scaleY;
    private PortalCameraFit(int rotation, float scaleX, float scaleY) {
        this.rotation = rotation;
        this.scaleX = scaleX;
        this.scaleY = scaleY;
    }

    static PortalCameraFit forPreview(int vw, int vh, int bw, int bh, int sensor, int display) {
        return forPreview(vw, vh, bw, bh, sensor, display, false);
    }

    static PortalCameraFit forPreview(int vw, int vh, int bw, int bh, int sensor, int display, boolean fill) {
        boolean naturalSwap = Math.floorMod(sensor, 180) == 90;
        float nw = naturalSwap ? bh : bw, nh = naturalSwap ? bw : bh;
        boolean displaySwap = Math.floorMod(display, 180) == 90;
        float fitWidth = vw / (displaySwap ? nh : nw);
        float fitHeight = vh / (displaySwap ? nw : nh);
        // The two axes share one true display-space scale. Only Fill intentionally crops.
        float fit = fill ? Math.max(fitWidth, fitHeight) : Math.min(fitWidth, fitHeight);
        return new PortalCameraFit(-display, nw * fit / vw, nh * fit / vh);
    }
}
