package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.assertEquals;

public class MiOSKeyboardNavigationTest {
    @Test public void remoteHorizontalEdgesClampWithoutWrapping() {
        assertEquals(0, MiOSKeyboardNavigation.step(0, -1, 10));
        assertEquals(9, MiOSKeyboardNavigation.step(9, 1, 10));
        assertEquals(3, MiOSKeyboardNavigation.step(2, 1, 10));
    }

    @Test public void verticalNavigationChoosesClosestRenderedKeyCenter() {
        assertEquals(1, MiOSKeyboardNavigation.closest(52f, new float[]{10f, 55f, 90f}));
        assertEquals(0, MiOSKeyboardNavigation.closest(0f, new float[]{15f, 45f}));
        assertEquals(2, MiOSKeyboardNavigation.closest(99f, new float[]{5f, 40f, 85f}));
    }
}
