package io.mios.portal;

import org.junit.Test;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertThrows;

/**
 * Static manifest and fast-start invariant gate for the MiOS Glass Android Launcher.
 */
public class LauncherManifestInvariantsTest {

    private static Path resolveAppRoot() {
        Path cwd = Paths.get("").toAbsolutePath();
        if (Files.isDirectory(cwd.resolve("src/main/java"))) {
            return cwd;
        }
        return cwd.resolve("app");
    }

    @Test
    public void nativeDockMarkerIsTopDocumentAndExactHttpsOriginOnly() {
        String script = MainActivity.nativeDockPresentationScript(
                PortalUriPolicy.parsePortalOrigin("https://portal.example:8443/"));
        assertTrue(script.contains("window.top===window"));
        assertTrue(script.contains("window.location.origin==='https://portal.example:8443'"));
        assertTrue(script.contains("setAttribute('data-mios-native-dock','true')"));
        assertTrue(MainActivity.nativeDockPresentationScript(null).isEmpty());
        assertTrue(MainActivity.nativeDockPresentationScript(
                new PortalUriPolicy.Origin("http", "portal.example", 80)).isEmpty());
    }

    @Test
    public void manifestKeepsHomeRoleSeparateFromStandaloneBrowserIcon() throws IOException {
        Path manifest = resolveAppRoot().resolve("src/main/AndroidManifest.xml");
        String xml = new String(Files.readAllBytes(manifest), StandardCharsets.UTF_8);

        assertTrue("QUERY_ALL_PACKAGES permission required for app drawer",
                xml.contains("android.permission.QUERY_ALL_PACKAGES"));
        assertTrue("SET_WALLPAPER permission required for Aurora wallpaper sync",
                xml.contains("android.permission.SET_WALLPAPER"));
        assertTrue("cleartext traffic must stay disabled",
                xml.contains("android:usesCleartextTraffic=\"false\""));
        assertTrue("backup must stay disabled",
                xml.contains("android:allowBackup=\"false\""));

        int launcherIdx = xml.indexOf("android:name=\".HomeLauncherActivity\"");
        int mainIdx = xml.indexOf("android:name=\".MainActivity\"");
        assertTrue("HomeLauncherActivity must be declared", launcherIdx >= 0);
        assertTrue("MainActivity must be declared", mainIdx >= 0);

        String launcherBlock = xml.substring(launcherIdx, mainIdx);
        assertTrue("HomeLauncherActivity must be exported", launcherBlock.contains("android:exported=\"true\""));
        assertTrue("HomeLauncherActivity must use singleTask", launcherBlock.contains("android:launchMode=\"singleTask\""));
        assertTrue("HomeLauncherActivity must set stateNotNeeded", launcherBlock.contains("android:stateNotNeeded=\"true\""));
        assertTrue("HomeLauncherActivity must set clearTaskOnLaunch", launcherBlock.contains("android:clearTaskOnLaunch=\"true\""));
        assertTrue("HomeLauncherActivity must declare ACTION_MAIN", launcherBlock.contains("android.intent.action.MAIN"));
        assertTrue("HomeLauncherActivity must declare CATEGORY_HOME", launcherBlock.contains("android.intent.category.HOME"));
        assertTrue("HomeLauncherActivity must declare CATEGORY_DEFAULT", launcherBlock.contains("android.intent.category.DEFAULT"));
        assertTrue("HomeLauncherActivity must declare CATEGORY_LAUNCHER", launcherBlock.contains("android.intent.category.LAUNCHER"));

        int browserAlias = xml.indexOf("android:name=\".PortalBrowserLauncher\"");
        int aliasEnd = xml.indexOf("</activity-alias>", browserAlias);
        assertTrue(browserAlias > mainIdx && aliasEnd > browserAlias);
        String mainBlock = xml.substring(mainIdx, browserAlias);
        String aliasBlock = xml.substring(browserAlias, aliasEnd);
        assertTrue(aliasBlock.contains("android:targetActivity=\".MainActivity\""));
        assertTrue(aliasBlock.contains("android:icon=\"@drawable/mios_portal_browser_icon\""));
        assertTrue(aliasBlock.contains("android:label=\"@string/app_name\""));
        assertTrue(aliasBlock.contains("android.intent.action.MAIN"));
        assertTrue(aliasBlock.contains("android.intent.category.LAUNCHER"));
        assertFalse(aliasBlock.contains("android.intent.category.HOME"));
        assertFalse(aliasBlock.contains("android.intent.action.VIEW"));
        assertTrue(launcherBlock.contains("android:label=\"@string/launcher_home_app_label\""));
        assertTrue("MainActivity must remain exported", mainBlock.contains("android:exported=\"true\""));
        assertFalse("MainActivity must NOT declare CATEGORY_LAUNCHER",
                mainBlock.contains("android.intent.category.LAUNCHER"));
        assertTrue("MainActivity must retain ACTION_VIEW", mainBlock.contains("android.intent.action.VIEW"));
        assertTrue("MainActivity must accept https VIEW intents", mainBlock.contains("android:scheme=\"https\""));
        assertTrue("MainActivity must accept http VIEW intents", mainBlock.contains("android:scheme=\"http\""));
    }

    @Test
    public void homeLauncherActivityHasZeroWebViewAndUsesMiosGlass() throws IOException {
        Path launcherFile = resolveAppRoot().resolve("src/main/java/io/mios/portal/HomeLauncherActivity.java");
        String src = new String(Files.readAllBytes(launcherFile), StandardCharsets.UTF_8);

        assertFalse("HomeLauncherActivity must NEVER import android.webkit", src.contains("android.webkit"));
        assertFalse("HomeLauncherActivity must NEVER instantiate WebView", src.contains("new WebView"));
        // Exactly one clock and one battery on screen: the MiOS top island may show them only because it replaces
        // (hides) Android's status bar on the home screen, as the desktop top island does.
        boolean replacesStatusBar = src.contains("hide(WindowInsets.Type.statusBars())");
        assertTrue("HomeLauncherActivity must NOT duplicate native status bar clock",
                !src.contains("ACTION_TIME_TICK") || replacesStatusBar);
        assertTrue("HomeLauncherActivity must NOT duplicate native battery indicator",
                !src.contains("ACTION_BATTERY_CHANGED") || replacesStatusBar);
        assertFalse("HomeLauncherActivity must NOT render a hero clock view",
                src.contains("heroClockText"));
        assertFalse("HomeLauncherActivity must NOT run continuous 120ms backdrop capture loop",
                src.contains("livingPulseRunnable"));
        assertTrue("HomeLauncherActivity must use ping-pong backdropBuffers",
                src.contains("backdropBuffers") && src.contains("prepareToDraw()"));
        assertTrue("HomeLauncherActivity must support uninstalling non-system apps",
                src.contains("Intent.ACTION_DELETE") && src.contains("ApplicationInfo.FLAG_SYSTEM"));
        assertTrue("HomeLauncherActivity must sync Aurora system wallpaper",
                src.contains("renderAuroraBitmap") && src.contains("WallpaperManager.FLAG_SYSTEM"));
        assertTrue("HomeLauncherActivity must use MiOSBackdropView", src.contains("MiOSBackdropView"));
        assertTrue("HomeLauncherActivity must use MiOSGlassLayerDrawable", src.contains("MiOSGlassLayerDrawable"));
        assertTrue("HomeLauncherActivity must use SSOT dockHeightPx", src.contains("tokens.dockHeightPx"));
        assertTrue("HomeLauncherActivity must use SSOT panelTransitionMs", src.contains("tokens.panelTransitionMs"));
        assertTrue("HomeLauncherActivity must use agentGlowRing", src.contains("BrowserChromeIcons.agentGlowRing"));
    }

    @Test
    public void mainActivityDefersWebViewPastFirstFrame() throws IOException {
        Path mainFile = resolveAppRoot().resolve("src/main/java/io/mios/portal/MainActivity.java");
        String src = new String(Files.readAllBytes(mainFile), StandardCharsets.UTF_8);

        assertTrue("MainActivity must schedule post-first-frame WebView init",
                src.contains("Choreographer.getInstance().postFrameCallback"));
        int create = src.indexOf("protected void onCreate(");
        int resume = src.indexOf("protected void onResume(", create);
        String cold = src.substring(create, resume);
        assertFalse("MainActivity must not capture glass before the first frame",
                cold.contains("scheduleBackdropCapture("));
        assertTrue("MainActivity glass capture waits for the first frame",
                src.contains("if (!firstFrameDrawn || !resumed"));
        assertTrue("MainActivity must include Mesh Portal preset",
                src.contains("preset_mesh_portal"));
        assertTrue("MainActivity must include MiOS Home action",
                src.contains("action_mios_home"));
        assertTrue("MainActivity must use ping-pong backdropBuffers with prepareToDraw()",
                src.contains("backdropBuffers") && src.contains("prepareToDraw()"));
        int pulseStart = src.indexOf("livingPulseRunnable = new Runnable()");
        assertTrue("expected livingPulseRunnable", pulseStart >= 0);
        int pulseEnd = src.indexOf("};", pulseStart);
        String pulseBlock = src.substring(pulseStart, pulseEnd > pulseStart ? pulseEnd : pulseStart + 400);
        assertFalse("MainActivity livingPulseRunnable must not capture backdrop every 120ms",
                pulseBlock.contains("scheduleBackdropCapture"));
        assertTrue("MainActivity must move loadingPlaceholderHost outside backdropLayer",
                src.contains("root.addView(loadingPlaceholderHost"));
        assertTrue("MainActivity must configure cutout mode ALWAYS",
                src.contains("LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS"));
        assertTrue("MainActivity must forward WindowInsets to webContainer",
                src.contains("webContainer.dispatchApplyWindowInsets(insets)"));
        assertTrue("MainActivity must inject idempotent CSS safe-area variables",
                src.contains("mios-native-safe-area") && src.contains("--mh-safe-top"));
    }

    @Test
    public void safeAreaCssClearsCutoutAndFloatingDock() {
        String css = MainActivity.buildSafeAreaCss(48, 0, 0, 96);
        assertTrue(css.contains("--mh-safe-top:max(env(safe-area-inset-top,0px),48px) !important;"));
        assertTrue(css.contains("--mh-safe-bottom:max(env(safe-area-inset-bottom,0px),96px) !important;"));
        assertTrue(css.contains(".mh-top{margin-top:calc(var(--mh-shell-gap,8px) + 48px) !important;"));
        assertTrue(css.contains("html[data-mios-native-dock=true]:not(:has(.mh-shell,#view>#stream)) body{"));
        assertTrue(css.contains("--mios-safe-bottom:var(--mh-safe-bottom);"));
        assertTrue(css.contains("bottom:var(--mios-safe-bottom);width:auto;height:auto;"));
        assertTrue(css.contains("bottom:max(var(--mios-safe-bottom),var(--mios-osk-h,0px))"));
        assertFalse(css.contains("html:not(:has(.mh-shell)) body{"));
        assertTrue(css.contains("inset:0!important;width:auto!important;height:auto!important;"));
        assertTrue(css.contains("bottom:var(--mios-osk-h,0px)!important;"));
        assertTrue(css.contains("scroll-padding-top:56px;"));
        assertTrue(css.contains("scroll-padding-bottom:104px;"));
    }

    @Test
    public void desktopPipPreservesAspectAndClampsExtremeWindows() {
        assertArrayEquals(new int[]{1440,3120}, DesktopPip.aspect(1440,3120));
        assertArrayEquals(new int[]{239,100}, DesktopPip.aspect(3200,600));
        assertArrayEquals(new int[]{100,239}, DesktopPip.aspect(600,3200));
        assertArrayEquals(new int[]{100,239}, DesktopPip.aspect(100,239));
        assertThrows(IllegalArgumentException.class, () -> DesktopPip.aspect(0,1080));
    }

    @Test
    public void onlyTheConfiguredInteractiveDesktopCanReplaceBrowserControls() {
        String base = "https://portal.example";
        PortalUriPolicy.Origin o = PortalUriPolicy.parsePortalOrigin(base + "/");
        assertTrue(MainActivity.isDesktopStream(base + "/portal/desktop?c=YQ%3D%3D", o));
        assertTrue(MainActivity.isDesktopStream(base + "/portal/desktop?own=1", o));
        for (String path : new String[] {"/", "/login", "/portal/desktop", "/portal/desktop?c=",
                "/portal/desktop?c=abc&embed=1", "/portal/desktop-other?c=a", "/#/portal/desktop?c=a"})
            assertFalse(MainActivity.isDesktopStream(base + path, o));
        assertFalse(MainActivity.isDesktopStream("https://portal.example.net/portal/desktop?c=a", o));
        assertFalse(MainActivity.isDesktopStream("https://portal.example:8443/portal/desktop?c=a", o));
        assertFalse(MainActivity.isDesktopStream(null, o));
    }

    @Test
    public void terminalPairRequiresTheFullMobileBrowserOnAndroid12LOrLater() {
        assertFalse(MainActivity.supportsTerminalPair(31, false, false));
        assertTrue(MainActivity.supportsTerminalPair(32, false, false));
        assertTrue(MainActivity.supportsTerminalPair(37, false, false));
        assertFalse(MainActivity.supportsTerminalPair(37, true, false));
        assertFalse(MainActivity.supportsTerminalPair(37, false, true));
    }

    @Test
    public void pairedLaunchUsesOnlyTerminalsOwnLauncherAndKeepsItsTask() throws IOException {
        String src = new String(Files.readAllBytes(resolveAppRoot().resolve(
                "src/main/java/io/mios/portal/MainActivity.java")), StandardCharsets.UTF_8);
        String method = src.substring(src.indexOf("private Intent terminalPairIntent()"),
                src.indexOf("private void showTools()"));
        assertTrue(method.contains("getLaunchIntentForPackage(LauncherModel.TERMINAL_PACKAGE)"));
        assertTrue(method.contains("Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_LAUNCH_ADJACENT"));
        assertTrue(method.contains("ActivityNotFoundException | SecurityException"));
        assertFalse(method.contains("FLAG_ACTIVITY_CLEAR"));
        assertFalse(method.contains("FLAG_ACTIVITY_MULTIPLE_TASK"));
        assertFalse(method.contains("putExtra("));
        assertFalse(method.contains("setData("));
    }

    @Test
    public void browserAndHomeHaveDistinctTaskAffinityForSplitScreen() throws IOException {
        String xml = new String(Files.readAllBytes(resolveAppRoot().resolve(
                "src/main/AndroidManifest.xml")), StandardCharsets.UTF_8);
        int home = xml.indexOf("android:name=\".HomeLauncherActivity\"");
        int browser = xml.indexOf("android:name=\".MainActivity\"");
        assertTrue(home > 0 && browser > home);
        assertFalse(xml.substring(home, xml.indexOf('>', home)).contains("android:taskAffinity="));
        assertTrue(xml.substring(browser, xml.indexOf('>', browser))
                .contains("android:taskAffinity=\"${applicationId}.browser\""));
    }
}
