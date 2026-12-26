package io.mios.portal;

/** Bounded level from mono PCM; the native preview stores and returns only this scalar. */
final class PortalMediaLevel {
    private PortalMediaLevel() {}

    static int percent(short[] pcm, int count) {
        int n = Math.max(0, Math.min(pcm.length, count));
        if (n == 0) return 0;
        double total = 0;
        for (int i = 0; i < n; i++) {
            double sample = pcm[i] / 32768.0;
            total += sample * sample;
        }
        double rms = Math.sqrt(total / n);
        if (rms <= 0.001) return 0;
        // A 60 dB range keeps spoken levels legible without displaying raw samples.
        return Math.max(0, Math.min(100, (int) Math.round(100 + 100 * Math.log10(rms) / 3)));
    }
}
