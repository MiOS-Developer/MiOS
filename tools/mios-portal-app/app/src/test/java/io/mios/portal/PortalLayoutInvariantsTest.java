package io.mios.portal;

import org.junit.Test;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * Static layout & SSOT invariant gate verifying the Android MiOS Portal browser uses:
 * - NO top bar and NO double-stacked bottom bars
 * - ONE single 56dp ({@code dockHeightPx}) floating bottom dock hosting all controls
 * - 100% edge-to-edge top-to-bottom webpage canvas
 * - Floating MiOS glass panes ({@code panelTransitionMs} = 220ms) & NanoKVM {@code agent_glow}
 */
public class PortalLayoutInvariantsTest {

    private static Path resolveAppRoot() {
        Path cwd = Paths.get("").toAbsolutePath();
        if (Files.isDirectory(cwd.resolve("src/main/java"))) {
            return cwd;
        }
        return cwd.resolve("app");
    }

    @Test
    public void launcherColdStartNeverScansPackagesOrCapturesGlassBeforeFirstDraw() throws IOException {
        Path activity = resolveAppRoot().resolve("src/main/java/io/mios/portal/HomeLauncherActivity.java");
        String src = new String(Files.readAllBytes(activity), StandardCharsets.UTF_8);
        int create = src.indexOf("protected void onCreate(");
        int resume = src.indexOf("protected void onResume(", create);
        String cold = src.substring(create, resume);
        assertTrue(cold.indexOf("buildUi();") < cold.indexOf("addOnDrawListener"));
        assertTrue(cold.contains("if (resumed && !isDestroyed()) activateLauncher();"));
        assertFalse(cold.contains("reloadCatalogAndViews();"));
        assertFalse(cold.contains("scheduleBackdropCapture("));
        assertFalse(cold.contains("rebuildDockPinnedApps();"));
        assertFalse(cold.contains("new LauncherPortalPanel"));
        assertTrue(src.contains("attachPortalPanel();"));
        int load = src.indexOf("private void reloadCatalogAndViews()");
        String scan = src.substring(load, src.indexOf("private void applyLauncherCatalog", load));
        assertTrue(scan.contains("!firstFrameDrawn"));
        assertTrue(scan.indexOf("catalogExecutor.execute") < scan.indexOf("launcherApps.getActivityList"));
        assertTrue(scan.contains("if (isDestroyed()) return;"));
    }

    @Test
    public void mainActivityIsSingleRowBottomDockAndEdgeToEdge() throws IOException {
        Path mainActivity = resolveAppRoot().resolve("src/main/java/io/mios/portal/MainActivity.java");
        String src = new String(Files.readAllBytes(mainActivity), StandardCharsets.UTF_8);

        assertFalse("topBar must not exist in bottom-bar-only layout", src.contains("topBar"));
        assertFalse("addressPill must not exist in bottom-bar-only layout", src.contains("addressPill"));
        assertFalse("dockAddressRow stacked row must not exist", src.contains("dockAddressRow"));
        assertFalse("dockNavRow stacked row must not exist", src.contains("dockNavRow"));

        assertTrue("bottomDock must use SSOT dockHeightPx (56dp)", src.contains("tokens.dockHeightPx"));
        assertTrue("bottomDock must host single horizontal dockRow", src.contains("bottomDock.addView(dockRow"));
        assertTrue("webContainer must remain 100% edge-to-edge behind system bars",
                src.contains("webContainer.setPadding(0, 0, 0, keyboardOpen ? insetBottom : 0)"));
        assertTrue("floating panes must use SSOT panelTransitionMs", src.contains("tokens.panelTransitionMs"));
        assertTrue("tools button must bind SSOT agent_glow ring", src.contains("BrowserChromeIcons.agentGlowRing"));
        assertTrue("tabSwitcherOverlay & toolsOverlay must apply inset + gap horizontal margin",
                src.contains("new FrameLayout[]{tabSwitcherOverlay, toolsOverlay}")
                        && src.contains("overlay.setPadding("));

        Path backdropView = resolveAppRoot().resolve("src/main/java/io/mios/portal/MiOSBackdropView.java");
        String bdSrc = new String(Files.readAllBytes(backdropView), StandardCharsets.UTF_8);
        assertFalse("MiOSBackdropView must not use arbitrary 6x frost multiplier",
                bdSrc.contains("* 6f"));
        assertTrue("MiOSBackdropView must scale frostSigmaPx cleanly with density",
                bdSrc.contains("tokens.frostSigmaPx * tokens.density"));
    }

    @Test
    public void floatingSheetsUseTheCurrentKeyboardStateInTheSameInsetsPass() throws IOException {
        Path activity = resolveAppRoot().resolve("src/main/java/io/mios/portal/MainActivity.java");
        String src = new String(Files.readAllBytes(activity), StandardCharsets.UTF_8);
        int listener = src.indexOf("root.setOnApplyWindowInsetsListener");
        int end = src.indexOf("private void applyOverlayInsets()", listener);
        assertTrue("Expected one root window-insets listener", listener >= 0 && end > listener);
        String insetsPass = src.substring(listener, end);
        int state = insetsPass.indexOf("imeVisible = keyboardOpen;");
        int sheets = insetsPass.indexOf("applyOverlayInsets();");
        assertTrue("Update keyboard visibility before calculating floating-sheet clearance",
                state >= 0 && sheets > state);
    }

    @Test
    public void backdropCaptureIsBoundedWhileResumedAndRestoresCanvas() throws IOException {
        Path activity = resolveAppRoot().resolve("src/main/java/io/mios/portal/MainActivity.java");
        String src = new String(Files.readAllBytes(activity), StandardCharsets.UTF_8);
        int pause = src.indexOf("protected void onPause()");
        int next = src.indexOf("protected void onNewIntent", pause);
        assertTrue(src.substring(pause, next).contains("captureScheduled = false;"));
        assertTrue(src.contains("if (!firstFrameDrawn || !resumed || tokens == null || tokens.reducedTransparency || captureScheduled)"));
        assertTrue(src.contains("Math.max(delayMs, spacing)"));
        assertTrue(src.contains("} finally {") && src.contains("backCanvas.restoreToCount(checkpoint);"));
    }
}
