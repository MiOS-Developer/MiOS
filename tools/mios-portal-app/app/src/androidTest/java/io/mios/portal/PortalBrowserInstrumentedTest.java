package io.mios.portal;

import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;

/**
 * On-device instrumentation tests verifying navigation policy, multi-tab switching,
 * SSOT day/night palette switching, glass rendering, and activity recreation restore.
 */
@RunWith(AndroidJUnit4.class)
public class PortalBrowserInstrumentedTest {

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
    public void switchesBetweenDayAndNightSsotPalettesWithoutCrash() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                activity.setThemeModeForTest(PortalPreferences.ThemeMode.LIGHT);
                MiOSThemeTokens light = activity.getTokensForTest();
                assertFalse(light.isDark);

                activity.setThemeModeForTest(PortalPreferences.ThemeMode.DARK);
                MiOSThemeTokens dark = activity.getTokensForTest();
                assertTrue(dark.isDark);

                assertNotEquals(light.pageBg, dark.pageBg);
                assertNotEquals(light.textPrimary, dark.textPrimary);
                assertTrue(dark.cornerRadiusPx > 0f);
                assertTrue(dark.frostSigmaPx > 0f);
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
