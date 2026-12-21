package io.mios.portal;

/** Fit the full naturally oriented TextureView frame, then compensate only for display rotation. */
final class PortalCameraFit {
    final int rotation;
    final float scaleX, scaleY;
    private PortalCameraFit(int rotation, float scaleX, float scaleY) {
        this.rotation = rotation;
        this.scaleX = scaleX;
        this.scaleY = scaleY;
    }

    static PortalCameraFit forPreview(int vw, int vh, int bw, int bh, int sensor, int display) {
        boolean naturalSwap = Math.floorMod(sensor, 180) == 90;
        float nw = naturalSwap ? bh : bw, nh = naturalSwap ? bw : bh;
        boolean displaySwap = Math.floorMod(display, 180) == 90;
        float fit = Math.min(vw / (displaySwap ? nh : nw), vh / (displaySwap ? nw : nh));
        return new PortalCameraFit(-display, nw * fit / vw, nh * fit / vh);
    }
}
