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
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

@RunWith(AndroidJUnit4.class)
public class TvBrowserInstrumentedTest {
    @Test
    public void tvPackageHasBrowserEntryButNoHomeRoleAndFocusableDock() {
        assumeTrue(BuildConfig.MIOS_TV_BROWSER);
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                Intent home = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
                        .setPackage(activity.getPackageName());
                assertTrue(activity.getPackageManager().queryIntentActivities(home, 0).isEmpty());
                Intent leanback = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LEANBACK_LAUNCHER)
                        .setPackage(activity.getPackageName());
                assertEquals(1, activity.getPackageManager().queryIntentActivities(leanback, 0).size());
                ViewGroup dock = activity.getDockRowForTest();
                assertTrue(dock.getChildCount() >= 4);
                for (int i = 0; i < dock.getChildCount(); i++) {
                    View control = dock.getChildAt(i);
                    assertTrue(control.isFocusable());
                    assertTrue(control.isClickable());
                    assertNotNull(control.getForeground());
                    if (control.isEnabled()) {
                        assertTrue(control.requestFocus());
                        assertTrue(control.hasFocus());
                    }
                }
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
