package io.mios.portal;

/** TV remote navigation uses the existing rendered key centers, with no separate layout. */
final class MiOSKeyboardNavigation {
    private MiOSKeyboardNavigation() {}

    static int step(int index, int delta, int count) {
        return Math.max(0, Math.min(count - 1, index + delta));
    }

    static int closest(float center, float[] candidates) {
        int best = 0;
        for (int i = 1; i < candidates.length; i++) {
            if (Math.abs(candidates[i] - center) < Math.abs(candidates[best] - center)) {
                best = i;
            }
        }
        return best;
    }
}
