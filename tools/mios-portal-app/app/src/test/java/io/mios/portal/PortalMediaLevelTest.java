package io.mios.portal;

import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.Test;
import static org.junit.Assert.*;

public final class PortalMediaLevelTest {
    @Test public void quietSamplesAndEmptyReadsAreZero() {
        assertEquals(0, PortalMediaLevel.percent(new short[]{0, 1, -1}, 3));
        assertEquals(0, PortalMediaLevel.percent(new short[]{Short.MAX_VALUE}, 0));
    }

    @Test public void levelIsBoundedAndUsesOnlyReportedSamples() {
        assertEquals(100, PortalMediaLevel.percent(new short[]{Short.MIN_VALUE}, 12));
        assertEquals(0, PortalMediaLevel.percent(new short[]{0, Short.MAX_VALUE}, 1));
        int voiced = PortalMediaLevel.percent(new short[]{1000, -1000, 1000}, 3);
        assertTrue(voiced > 0 && voiced < 100);
    }

    @Test public void nativePreviewDoesNotGrantWebPermissionsOrStartOnOsGrant() throws Exception {
        Path main = java.nio.file.Paths.get("src/main/java/io/mios/portal");
        if (!Files.isDirectory(main)) main = java.nio.file.Paths.get("app").resolve(main);
        String browser = new String(Files.readAllBytes(main.resolve("MainActivity.java")), java.nio.charset.StandardCharsets.UTF_8);
        String preview = new String(Files.readAllBytes(main.resolve("PortalMediaPreview.java")), java.nio.charset.StandardCharsets.UTF_8);
        assertTrue(browser.contains("request.deny();"));
        assertFalse(browser.contains("request.grant("));
        int result = preview.indexOf("boolean permissionResult(");
        int next = preview.indexOf("private boolean sameCamera", result);
        assertTrue(result >= 0 && next > result);
        String callback = preview.substring(result, next);
        assertFalse(callback.contains("startMic("));
        assertFalse(callback.contains("openCamera("));
        assertTrue(browser.contains("setForeground(false);"));
        assertTrue(browser.contains("root.addView(mediaPreview, matchParent());"));
        assertTrue(browser.indexOf("root.addView(mediaPreview, matchParent());")
                < browser.indexOf("root.addView(chromeOverlay"));
    }
    @Test public void cameraStageAndControlsUseSeparateBottomInsets() throws Exception {
        Path main = java.nio.file.Paths.get("src/main/java/io/mios/portal");
        if (!Files.isDirectory(main)) main = java.nio.file.Paths.get("app").resolve(main);
        String preview = new String(Files.readAllBytes(main.resolve("PortalMediaPreview.java")), java.nio.charset.StandardCharsets.UTF_8);
        int stage = preview.indexOf("addView(viewfinder, new LayoutParams(MATCH_PARENT, MATCH_PARENT))");
        int controls = preview.indexOf("addView(controls, new LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM))");
        assertTrue(stage >= 0 && controls > stage);
        assertFalse(preview.contains("stageParams.setMargins"));
        assertTrue(preview.contains("private boolean fillFrame = true;"));
        assertTrue(preview.contains("orientation, degrees, fillFrame"));
        assertTrue(preview.contains("overlayParams.setMargins(left + spacing, top + spacing, right + spacing,"));
        assertTrue(preview.contains("bottom + dockClearance + spacing"));
        assertTrue(preview.contains("MiOSGlassDrawable.Variant.RAISED, value.cornerRadiusPx, this"));
    }
    @Test public void liveGlassUsesLocalBoundedFramesAndClearsThemOnStop() throws Exception {
        Path main = java.nio.file.Paths.get("src/main/java/io/mios/portal");
        if (!Files.isDirectory(main)) main = java.nio.file.Paths.get("app").resolve(main);
        String preview = new String(Files.readAllBytes(main.resolve("PortalMediaPreview.java")), java.nio.charset.StandardCharsets.UTF_8);
        String browser = new String(Files.readAllBytes(main.resolve("MainActivity.java")), java.nio.charset.StandardCharsets.UTF_8);
        assertTrue(preview.contains("!tokens.reducedTransparency && active && foreground"));
        assertTrue(preview.contains("512f / Math.max(width, height)"));
        assertTrue(preview.contains("lastGlassRead >= 150L"));
        assertTrue(preview.contains("preview.getBitmap(nextGlassFrame)"));
        assertTrue(preview.contains("nextGlassFrame = previous;"));
        assertTrue(preview.contains("glassFrame = null;\n        nextGlassFrame = null;") ||
                (preview.contains("glassFrame = null;") && preview.contains("nextGlassFrame = null;")));
        assertTrue(preview.indexOf("clearGlassFrame();", preview.indexOf("private void stopCamera()"))
                < preview.indexOf("private void stopMic()"));
        assertTrue(browser.contains("tokens.cornerRadiusPx, dockBackdrop"));
        assertTrue(browser.contains("mediaOpen() ? mediaPreview.getBackdropBitmap()"));
    }
}
