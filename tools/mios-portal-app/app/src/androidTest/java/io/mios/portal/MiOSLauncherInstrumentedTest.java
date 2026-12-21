package io.mios.portal;

import android.content.res.Configuration;

import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * On-device instrumentation tests for the MiOS Glass Android Launcher verifying:
 * - Instant glass surface rendering (Status Island, Hero Cards, 56dp bottom dock)
 * - Orientation-aware Favorites grid column count (4 portrait / 6 landscape)
 * - All-Apps drawer open/close, category filters, and search filtering
 * - Quick Controls Day/Night/System + Reduced Transparency syncing
 * - Root Home Back contract (never finishes launcher; closes overlays cleanly)
 */
@RunWith(AndroidJUnit4.class)
public class MiOSLauncherInstrumentedTest {

    @Test
    public void rendersGlassSurfacesAndSingle56dpDock() {
        try (ActivityScenario<HomeLauncherActivity> scenario = ActivityScenario.launch(HomeLauncherActivity.class)) {
            scenario.onActivity(activity -> {
                MiOSThemeTokens tokens = activity.getTokensForTest();
                assertTrue(activity.getHeaderPillForTest().getBackground() instanceof MiOSGlassLayerDrawable);
                assertFalse("Home canvas must render zero duplicate clock or battery readouts",
                        activity.hasDuplicateClockViewsForTest());
                assertTrue(activity.getHeroPortalCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);
                assertTrue(activity.getHeroVmCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);
                assertTrue(activity.getHeroTailscaleCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);
                assertTrue(activity.getBottomDockForTest().getBackground() instanceof MiOSGlassLayerDrawable);
                assertEquals(tokens.dockHeightPx, activity.getBottomDockForTest().getHeight());

                boolean landscape = activity.getResources().getConfiguration().orientation
                        == Configuration.ORIENTATION_LANDSCAPE;
                assertEquals(LauncherModel.gridColumnsForOrientation(landscape),
                        activity.getFavoritesColumnCountForTest());
            });
        }
    }

    @Test
    public void drawerFilteringQuickControlsAndBackContractWork() {
        try (ActivityScenario<HomeLauncherActivity> scenario = ActivityScenario.launch(HomeLauncherActivity.class)) {
            scenario.onActivity(activity -> {
                activity.openDrawerForTest();
                assertTrue(activity.isDrawerVisibleForTest());
                assertTrue(activity.getDrawerCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);

                activity.setDrawerFilterForTest(LauncherModel.FilterMode.MIOS_AND_SYSTEM);
                assertTrue(activity.getDrawerTitleForTest().startsWith("All Apps ("));

                activity.setDrawerSearchForTest("portal");
                assertTrue(activity.getDrawerTitleForTest().contains("("));

                assertTrue(activity.handleBackPressForTest());
                assertFalse("Back should close drawer", activity.isDrawerVisibleForTest());
                assertFalse("Back must not finish HomeLauncherActivity", activity.isFinishing());

                activity.openQuickControlsForTest();
                assertTrue(activity.isQuickControlVisibleForTest());
                assertTrue(activity.getQuickCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);

                activity.setThemeModeForTest(PortalPreferences.ThemeMode.LIGHT);
                assertFalse(activity.getTokensForTest().isDark);
                activity.setThemeModeForTest(PortalPreferences.ThemeMode.DARK);
                assertTrue(activity.getTokensForTest().isDark);

                activity.setReducedTransparencyForTest(true);
                assertTrue(activity.getTokensForTest().reducedTransparency);
                activity.setReducedTransparencyForTest(false);
                assertFalse(activity.getTokensForTest().reducedTransparency);

                assertTrue(activity.handleBackPressForTest());
                assertFalse("Back should close quick controls", activity.isQuickControlVisibleForTest());
                assertFalse("Back at root must never finish launcher", activity.handleBackPressForTest());
                assertFalse(activity.isFinishing());

                activity.setThemeModeForTest(PortalPreferences.ThemeMode.SYSTEM);
            });
        }
    }
    @Test public void launcherPortalKeepsTheSamePhysicalBackdropAndBackRestoresDrawer() {
        try (ActivityScenario<HomeLauncherActivity> scenario = ActivityScenario.launch(HomeLauncherActivity.class)) {
            scenario.onActivity(activity -> {
                MiOSBackdropView backdrop = activity.getBackdropViewForTest();
                activity.openLauncherPortalForTest();
                org.junit.Assert.assertTrue(activity.isLauncherPortalOpenForTest());
                android.view.ViewGroup panel = activity.getLauncherPortalPanelForTest();
                org.junit.Assert.assertEquals(1, panel.getChildCount());
                org.junit.Assert.assertTrue(panel.getChildAt(0) instanceof android.widget.FrameLayout);
                org.junit.Assert.assertSame(backdrop, activity.getBackdropViewForTest());
                org.junit.Assert.assertTrue(activity.handleBackPressForTest());
                org.junit.Assert.assertFalse(activity.isLauncherPortalOpenForTest());
                org.junit.Assert.assertSame(backdrop, activity.getBackdropViewForTest());
                activity.openDrawerForTest();
                org.junit.Assert.assertTrue(activity.isDrawerVisibleForTest());
                activity.closeDrawerForTest();
            });
        }
    }
}
