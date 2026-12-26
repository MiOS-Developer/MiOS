package io.mios.portal;

import android.view.View;
import android.view.ViewGroup;

import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;

/**
 * On-device instrumentation tests verifying navigation policy, multi-tab switching,
 * SSOT day/night + NanoKVM agent_glow tokens, two-pass glass rendering, single 56dp bottom dock,
 * floating glass panes (Omnibox, Tabs, Tools/AI Mode, Settings), and 100% edge-to-edge canvas.
 */
@RunWith(AndroidJUnit4.class)
public class PortalBrowserInstrumentedTest {

    @Test
    public void mediaAndBrowserShareOneDockWithDetailsCollapsedOnEntry() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                ViewGroup browser = activity.getDockRowForTest();
                ViewGroup camera = activity.getMediaDockRowForTest();
                assertSame(activity.getBottomDockForTest(), browser.getParent());
                assertSame(browser.getParent(), camera.getParent());
                assertEquals(View.VISIBLE, browser.getVisibility());
                assertEquals(View.GONE, camera.getVisibility());
                assertFalse(activity.isOmniboxVisibleForTest());
                activity.openMediaForTest();
                assertEquals(View.GONE, browser.getVisibility());
                assertEquals(View.VISIBLE, camera.getVisibility());
                assertEquals(5, camera.getChildCount());
                for (int i = 0; i < camera.getChildCount(); i++) {
                    assertTrue(camera.getChildAt(i) instanceof android.widget.ImageButton);
                    android.widget.ImageButton button = (android.widget.ImageButton) camera.getChildAt(i);
                    assertTrue(button.getDrawable().getIntrinsicWidth() >= activity.getResources()
                            .getDisplayMetrics().density * 23f);
                    assertTrue(button.getContentDescription().length() > 0);
                }
                View frame = camera.getChildAt(2);
                assertEquals(activity.getString(R.string.portal_media_use_full_frame), frame.getContentDescription());
                frame.performClick();
                assertEquals(activity.getString(R.string.portal_media_use_fill), frame.getContentDescription());
                frame.performClick();
                assertEquals(activity.getString(R.string.portal_media_use_full_frame), frame.getContentDescription());
                assertEquals(activity.getString(R.string.portal_media_show_controls),
                        camera.getChildAt(3).getContentDescription());
                camera.getChildAt(3).performClick();
                assertEquals(activity.getString(R.string.portal_media_hide_controls),
                        camera.getChildAt(3).getContentDescription());
                camera.getChildAt(4).performClick();
                assertEquals(View.GONE, camera.getVisibility());
                assertEquals(View.VISIBLE, browser.getVisibility());
            });
        }
    }

    @Test
    public void blocksCleartextAndUnsafeSchemesWithErrorUi() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                activity.navigateForTest("http://example.com/");
                assertTrue(activity.isErrorVisibleForTest());
                assertEquals(TabModel.ErrorKind.CLEARTEXT, activity.getTabModelForTest().getActiveTab().errorKind);

                activity.navigateForTest("javascript:alert(1)");
                assertTrue(activity.isErrorVisibleForTest());
                assertEquals(TabModel.ErrorKind.BLOCKED_SCHEME, activity.getTabModelForTest().getActiveTab().errorKind);
            });
        }
    }

    @Test
    public void switchesBetweenDayAndNightSsotPalettesAndSingle56dpBottomDock() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                activity.setThemeModeForTest(PortalPreferences.ThemeMode.LIGHT);
                MiOSThemeTokens light = activity.getTokensForTest();
                assertFalse(light.isDark);
                assertEquals(0f, light.tintAlpha, 1e-5f);
                assertEquals(0f, light.adaptiveDim, 1e-5f);
                assertEquals(1.12f, light.brightness, 1e-4f);

                activity.setThemeModeForTest(PortalPreferences.ThemeMode.DARK);
                MiOSThemeTokens dark = activity.getTokensForTest();
                assertTrue(dark.isDark);
                assertEquals(0.08f, dark.tintAlpha, 1e-5f);
                assertEquals(0.1f, dark.adaptiveDim, 1e-5f);
                assertEquals(0.6f, dark.refractionFlow, 1e-5f);
                assertEquals(1.0f, dark.edgePass, 1e-5f);
                assertEquals(dark.dp(56f), dark.dockHeightPx);
                assertEquals(dark.dp(22f), Math.round(dark.cornerRadiusSmPx));
                assertEquals(dark.dp(20f), Math.round(dark.portalRadiusPx));
                assertEquals(dark.dp(48f), dark.heroPx);
                assertEquals(0.08f, dark.blurVibrancyDarkness, 1e-5f);
                assertEquals(220, dark.panelTransitionMs);
                assertTrue(dark.agentGlowEnabled);
                assertEquals(45, dark.agentGlowPausedAlphaPct);

                assertNotEquals(light.pageBg, dark.pageBg);
                assertNotEquals(light.textPrimary, dark.textPrimary);
                assertTrue(dark.cornerRadiusPx > 0f);
                assertTrue(dark.edgePassWidthPx > 0f);
                assertTrue(dark.frostSigmaPx > 0f);

                activity.captureBackdropForTest();
                assertFalse(activity.hasTopBarForTest());
                ViewGroup chrome = activity.getChromeOverlayForTest();
                assertEquals(2, chrome.getChildCount());

                // Verify one desktop-token dock with compact browsing controls
                View bottomDock = activity.getBottomDockForTest();
                assertTrue(bottomDock.getBackground() instanceof MiOSGlassLayerDrawable);
                assertEquals(dark.dockHeightPx, bottomDock.getHeight());
                ViewGroup dockRow = activity.getDockRowForTest();
                assertEquals(4, dockRow.getChildCount());
                for (int i = 0; i < dockRow.getChildCount(); i++) {
                    View child = dockRow.getChildAt(i);
                    assertTrue("dock child " + i + " clipped", child.getRight() <= dockRow.getWidth());
                }

                // Verify 100% edge-to-edge top-to-bottom WebView container behind system bars
                View root = activity.getRootViewForTest();
                View webContainer = activity.getWebContainerForTest();
                assertEquals(0, webContainer.getLeft());
                assertEquals(0, webContainer.getTop());
                assertEquals(root.getWidth(), webContainer.getWidth());
                assertEquals(root.getHeight(), webContainer.getHeight());
                assertEquals(0, webContainer.getPaddingTop());
                assertEquals(0, webContainer.getPaddingLeft());
                assertEquals(0, webContainer.getPaddingRight());

                // Verify floating glass panes open cleanly
                activity.openOmniboxForTest();
                assertTrue(activity.isOmniboxVisibleForTest());
                assertTrue(activity.getOmniboxCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);

                activity.openToolsForTest();
                assertTrue(activity.isToolsVisibleForTest());
                assertFalse(activity.isOmniboxVisibleForTest());
                assertTrue(activity.getToolsCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);

                activity.openSettingsForTest();
                assertTrue(activity.isSettingsVisibleForTest());
                assertFalse(activity.isToolsVisibleForTest());
                assertTrue(activity.getSettingsCardForTest().getBackground() instanceof MiOSGlassLayerDrawable);

                activity.setReducedTransparencyForTest(true);
                assertTrue(activity.getTokensForTest().reducedTransparency);
                activity.setReducedTransparencyForTest(false);
                assertFalse(activity.getTokensForTest().reducedTransparency);

                activity.setThemeModeForTest(PortalPreferences.ThemeMode.SYSTEM);
            });
        }
    }

    @Test
    public void multiTabAndLifecycleRestorePreservesTabs() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                TabModel model = activity.getTabModelForTest();
                TabModel.Tab second = model.createTab("https://developer.android.com/", "Android Docs", true);
                assertEquals(2, model.count());
                assertEquals(second.id, model.getActiveTabId());
                activity.openTabSwitcherForTest();
                assertTrue(activity.isTabSwitcherVisibleForTest());
                MiOSThemeTokens tokens = activity.getTokensForTest();
                assertTrue(activity.getTabSwitcherOverlayForTest().getPaddingLeft() >= tokens.gapPx);
                assertTrue(activity.getTabSwitcherOverlayForTest().getPaddingRight() >= tokens.gapPx);
            });

            scenario.recreate();

            scenario.onActivity(activity -> {
                TabModel restored = activity.getTabModelForTest();
                assertEquals(2, restored.count());
                assertEquals("Android Docs", restored.getActiveTab().title);
            });
        }
    }
}
