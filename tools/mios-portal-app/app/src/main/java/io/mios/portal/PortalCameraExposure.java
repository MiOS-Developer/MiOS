package io.mios.portal;

/** Hardware AE indices are discrete; the supplied rational converts an index to EV. */
final class PortalCameraExposure {
    final int min, max;
    final double step;
    final boolean lock;

    private PortalCameraExposure(int min, int max, double step, boolean lock) {
        this.min = min;
        this.max = max;
        this.step = step;
        this.lock = lock;
    }

    static PortalCameraExposure advertised(boolean aeOn, int min, int max, double step, boolean lock) {
        if (!aeOn) return null;
        boolean ev = min <= 0 && max >= 0 && max > min && Double.isFinite(step) && step > 0d;
        if (!ev && !lock) return null;
        return new PortalCameraExposure(ev ? min : 0, ev ? max : 0, ev ? step : 0d, lock);
    }

    boolean adjusts() { return max > min; }

    int next(int current, int direction) {
        long candidate = (long) current + Integer.signum(direction);
        return (int) Math.max(min, Math.min(max, candidate));
    }

    double ev(int index) { return step * index; }
}
