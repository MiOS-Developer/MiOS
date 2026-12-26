package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public class LauncherWallpaperPolicyTest {
    @Test public void staticBeforeFirstDrawAndWhenBackgroundedOrUnfocused() {
        assertFalse(LauncherWallpaperPolicy.canAnimate(false, true, true, false, true, true));
        assertFalse(LauncherWallpaperPolicy.canAnimate(true, false, true, false, true, true));
        assertFalse(LauncherWallpaperPolicy.canAnimate(true, true, false, false, true, true));
    }

    @Test public void respectAccessibilityAndRendererSupport() {
        assertFalse(LauncherWallpaperPolicy.canAnimate(true, true, true, true, true, true));
        assertFalse(LauncherWallpaperPolicy.canAnimate(true, true, true, false, false, true));
        assertFalse(LauncherWallpaperPolicy.canAnimate(true, true, true, false, true, false));
        assertTrue(LauncherWallpaperPolicy.canAnimate(true, true, true, false, true, true));
    }
}
