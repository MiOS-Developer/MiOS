package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public final class LauncherPanelGestureTest {
    @Test public void homeNeedsDeliberateLeftSwipeAwayFromSystemEdges() {
        assertTrue(LauncherPanelGesture.starts(350f, 480f, false));
        assertFalse(LauncherPanelGesture.starts(100f, 480f, false));
        assertFalse(LauncherPanelGesture.starts(470f, 480f, false));
        assertTrue(LauncherPanelGesture.moves(-110f, 12f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(-60f, -80f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(110f, 0f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(-110f, 0f, false, 1500L));
    }

    @Test public void portalRightReturnUsesInnerEdgeToLeaveContentGesturesAlone() {
        assertFalse(LauncherPanelGesture.starts(8f, 480f, true));
        assertTrue(LauncherPanelGesture.starts(42f, 480f, true));
        assertFalse(LauncherPanelGesture.starts(240f, 480f, true));
        assertTrue(LauncherPanelGesture.moves(115f, 18f, true, 200L));
        assertFalse(LauncherPanelGesture.moves(-115f, 18f, true, 200L));
        assertFalse(LauncherPanelGesture.moves(85f, 60f, true, 200L));
    }
}
