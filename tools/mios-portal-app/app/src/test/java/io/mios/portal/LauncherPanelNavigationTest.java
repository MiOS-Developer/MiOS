package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public final class LauncherPanelNavigationTest {
    private static final String HOME = "https://portal.example/";
    private static final String DEVICES = "https://portal.example/portal/devices";

    @Test public void hiddenAndStaleErrorsCannotReplaceCommittedHome() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        nav.begin(HOME);
        assertFalse(nav.shouldDeferHiddenNavigation(false));
        nav.commit(HOME);
        assertTrue(nav.shouldDeferHiddenNavigation(false));
        assertFalse(nav.shouldDeferHiddenNavigation(true));
        assertFalse(nav.shouldReplaceWithError(HOME, HOME, true));
        nav.begin(DEVICES);
        assertFalse(nav.shouldReplaceWithError(DEVICES, DEVICES, false));
        assertFalse(nav.shouldReplaceWithError(DEVICES, HOME, true));
        assertFalse(nav.shouldReplaceWithError(null, HOME, true));
        assertTrue(nav.hasCommittedPage());
    }

    @Test public void matchingInitialAndVisibleNavigationFailuresStillSurface() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        nav.begin(HOME);
        assertTrue(nav.shouldReplaceWithError(HOME, null, true));
        assertFalse(nav.shouldReplaceWithError(DEVICES, HOME, true));
        nav.commit(HOME);
        nav.begin(DEVICES);
        assertTrue(nav.shouldReplaceWithError(DEVICES, DEVICES, true));
        nav.reset();
        assertFalse(nav.hasCommittedPage());
    }

    @Test public void commitMustMatchCurrentDestinationAndMostRecentStartedNavigation() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        nav.begin(HOME);
        assertTrue(nav.canCommit(HOME, HOME));
        nav.begin(DEVICES);
        assertFalse(nav.canCommit(HOME, HOME));
        assertFalse(nav.canCommit(DEVICES, HOME));
        assertTrue(nav.canCommit(DEVICES, DEVICES));
    }
    @Test public void deadlineOnlyArmsForAnExistingPendingNavigationWhileVisibleAndResumed() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        assertFalse(nav.shouldArmDeadline(true, true, true));
        nav.begin(HOME);
        assertTrue(nav.shouldArmDeadline(true, true, true));
        assertFalse(nav.shouldArmDeadline(false, true, true)); // Home panel hidden
        assertFalse(nav.shouldArmDeadline(true, false, true)); // host backgrounded
        assertTrue(nav.shouldArmDeadline(true, true, true)); // resume same navigation
        assertFalse(nav.shouldArmDeadline(true, true, false)); // lifecycle is no longer loading
        nav.commit(HOME);
        assertFalse(nav.shouldArmDeadline(true, true, true));
    }
}
