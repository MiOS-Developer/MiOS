package io.mios.portal;

import android.content.Intent;
import android.view.View;
import android.view.ViewGroup;

import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

@RunWith(AndroidJUnit4.class)
public class AppOnlyBrowserInstrumentedTest {
    @Test
    public void appOnlyPackageHasSingleLauncherEntryWithoutHomeLeanbackOrImeRole() {
        assumeTrue(BuildConfig.MIOS_APP_ONLY);
        assertFalse(BuildConfig.MIOS_TV_BROWSER);
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                String pkg = activity.getPackageName();
                assertEquals("io.mios.portal.app", pkg);
                Intent home = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
                        .setPackage(pkg);
                assertTrue(activity.getPackageManager().queryIntentActivities(home, 0).isEmpty());
                Intent leanback = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LEANBACK_LAUNCHER)
                        .setPackage(pkg);
                assertTrue(activity.getPackageManager().queryIntentActivities(leanback, 0).isEmpty());
                Intent launcher = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
                        .setPackage(pkg);
                assertEquals(1, activity.getPackageManager().queryIntentActivities(launcher, 0).size());
                Intent ime = new Intent("android.view.InputMethod").setPackage(pkg);
                assertTrue(activity.getPackageManager().queryIntentServices(ime, 0).isEmpty());
                activity.openToolsForTest();
                ViewGroup card = (ViewGroup) activity.getToolsCardForTest();
                boolean foundHiddenHome = false;
                for (int i = 0; i < card.getChildCount(); i++) {
                    View child = card.getChildAt(i);
                    if (child instanceof android.widget.TextView &&
                            ((android.widget.TextView) child).getText().toString()
                                .equals(activity.getString(R.string.action_mios_home))) {
                        assertEquals(View.GONE, child.getVisibility());
                        assertFalse(child.isShown());
                        foundHiddenHome = true;
                    }
                }
                assertTrue(foundHiddenHome);
            });
        }
    }
}
