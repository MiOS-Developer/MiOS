package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public final class LauncherPanelGestureTest {
    @Test public void homeNeedsDeliberateRightSwipeAwayFromSystemEdges() {
        assertTrue(LauncherPanelGesture.starts(130f, 480f, false));
        assertFalse(LauncherPanelGesture.starts(380f, 480f, false));
        assertFalse(LauncherPanelGesture.starts(10f, 480f, false));
        assertTrue(LauncherPanelGesture.moves(110f, 12f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(60f, -80f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(-110f, 0f, false, 280L));
        assertFalse(LauncherPanelGesture.moves(110f, 0f, false, 1500L));
    }

    @Test public void portalLeftReturnUsesInnerRightEdgeToLeaveContentGesturesAlone() {
        assertFalse(LauncherPanelGesture.starts(472f, 480f, true));
        assertTrue(LauncherPanelGesture.starts(438f, 480f, true));
        assertFalse(LauncherPanelGesture.starts(240f, 480f, true));
        assertTrue(LauncherPanelGesture.moves(-115f, 18f, true, 200L));
        assertFalse(LauncherPanelGesture.moves(115f, 18f, true, 200L));
        assertFalse(LauncherPanelGesture.moves(-85f, 60f, true, 200L));
    }
}
