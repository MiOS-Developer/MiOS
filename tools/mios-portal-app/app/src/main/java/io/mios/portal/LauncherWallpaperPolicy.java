package io.mios.portal;

/** HOME shows its static theme until the activity has drawn and can safely animate. */
final class LauncherWallpaperPolicy {
    private LauncherWallpaperPolicy() {}

    static boolean canAnimate(boolean drewFirstFrame, boolean resumed, boolean focused,
                              boolean reducedTransparency, boolean supportedGpu, boolean animationsEnabled) {
        return drewFirstFrame && resumed && focused && !reducedTransparency && supportedGpu && animationsEnabled;
    }
}
