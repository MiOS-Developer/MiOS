package io.mios.portal;

import android.content.Context;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.ViewGroup;
import android.webkit.WebView;

import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Predicate;

import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.assertNotNull;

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

    private static boolean awaitActivity(ActivityScenario<HomeLauncherActivity> scenario,
                                         Predicate<HomeLauncherActivity> ready) {
        long deadline = SystemClock.uptimeMillis() + 5_000L;
        AtomicBoolean result = new AtomicBoolean();
        do {
            scenario.onActivity(activity -> result.set(ready.test(activity)));
            if (result.get()) return true;
            SystemClock.sleep(25L); // instrumentation thread, never the HOME UI thread
        } while (SystemClock.uptimeMillis() < deadline);
        return false;
    }

    private static void sendSwipeEvent(long downTime, int action, float x, float y) {
        MotionEvent event = MotionEvent.obtain(downTime, SystemClock.uptimeMillis(),
                action, x, y, 0);
        event.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        try {
            InstrumentationRegistry.getInstrumentation().sendPointerSync(event);
        } finally {
            event.recycle();
        }
    }

    @Test public void coldHomeFirstSwipeCreatesWebViewWithoutLeavingHome() {
        // Never contact an operator's real Portal during this test. The local,
        // closed HTTPS endpoint may fail; we care that the first load starts.
        Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
        SharedPreferences prefs = context.getSharedPreferences("mios_portal_prefs", Context.MODE_PRIVATE);
        String key = "portal_home_url";
        boolean hadPrevious = prefs.contains(key);
        String previous = prefs.getString(key, null);
        assertTrue(prefs.edit().putString(key, "https://127.0.0.1:1/").commit());
        try (ActivityScenario<HomeLauncherActivity> scenario = ActivityScenario.launch(HomeLauncherActivity.class)) {
            assertTrue("First HOME frame must attach the panel lazily", awaitActivity(scenario,
                    activity -> activity.getLauncherPortalPanelForTest() != null));
            Rect area = new Rect();
            float[] density = new float[1];
            scenario.onActivity(activity -> {
                assertFalse(activity.isLauncherPortalOpenForTest());
                assertTrue(activity.getHomeScrollForTest().getGlobalVisibleRect(area));
                density[0] = activity.getTokensForTest().density;
                ViewGroup page = (ViewGroup) activity.getLauncherPortalPanelForTest().getChildAt(0);
                assertEquals("Cold HOME must not create a WebView", 1, page.getChildCount());
            });
            float x = area.left + area.width() * .25f;
            float endX = area.left + area.width() * .75f;
            float y = area.exactCenterY();
            assertTrue(LauncherPanelGesture.starts((x - area.left) / density[0], area.width() / density[0], false));
            assertTrue(LauncherPanelGesture.moves((endX - x) / density[0], 0f, false, 200L));
            long downTime = SystemClock.uptimeMillis();
            sendSwipeEvent(downTime, MotionEvent.ACTION_DOWN, x, y);
            SystemClock.sleep(50L);
            sendSwipeEvent(downTime, MotionEvent.ACTION_MOVE, (x + endX) / 2f, y);
            SystemClock.sleep(50L);
            sendSwipeEvent(downTime, MotionEvent.ACTION_UP, endX, y);
            assertTrue("First swipe must open inline Portal and start its lazy WebView", awaitActivity(scenario,
                    activity -> {
                        if (!activity.isLauncherPortalOpenForTest()) return false;
                        ViewGroup panel = activity.getLauncherPortalPanelForTest();
                        assertNotNull(panel);
                        ViewGroup page = (ViewGroup) panel.getChildAt(0);
                        return page.getChildCount() > 1 && page.getChildAt(0) instanceof WebView;
                    }));
            scenario.onActivity(activity -> {
                assertFalse("Inline Portal must not finish HOME", activity.isFinishing());
                assertTrue(activity.handleBackPressForTest());
                assertFalse(activity.isLauncherPortalOpenForTest());
            });
        } finally {
            SharedPreferences.Editor restored = prefs.edit();
            if (hadPrevious) restored.putString(key, previous);
            else restored.remove(key);
            assertTrue(restored.commit());
        }
    }
}
