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
    @Test public void laterExactFinishCanWitnessRenderingAfterEarlyCommitMismatch() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        nav.begin(HOME);
        assertFalse(nav.canCommit(HOME, null)); // getUrl not updated when early callback arrives
        assertFalse(nav.canRevealFinished(nav.generation(), HOME, true));
        assertTrue(nav.noteFinished(HOME, HOME));
        long witness = nav.generation();
        assertTrue(nav.canRevealFinished(witness, HOME, true));
        assertFalse(nav.canRevealFinished(witness, HOME, false));
        nav.commit(HOME);
        assertFalse(nav.canRevealFinished(witness, HOME, true));
    }

    @Test public void visualFallbackRejectsWrongOriginPathAndStaleSameUrlGeneration() {
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        nav.begin(HOME);
        String foreign = "https://other.example/";
        assertFalse(nav.noteFinished(foreign, foreign));
        assertFalse(nav.noteFinished(HOME, foreign));
        assertFalse(nav.noteFinished(DEVICES, HOME));
        assertTrue(nav.noteFinished(HOME, HOME));
        long stale = nav.generation();
        nav.begin(HOME);
        assertTrue(nav.noteFinished(HOME, HOME));
        assertFalse(nav.canRevealFinished(stale, HOME, true));
        assertFalse(nav.canRevealFinished(nav.generation(), foreign, true));
        assertFalse(nav.canRevealFinished(nav.generation(), DEVICES, true));
    }
    @Test public void homeSpaFragmentDoesNotObscureTheRenderedMainDocument() {
        PortalUriPolicy.Origin origin = PortalUriPolicy.parsePortalOrigin(HOME);
        LauncherPanelNavigation nav = new LauncherPanelNavigation();
        String started = LauncherPanelNavigation.witnessUrl(HOME, origin);
        String rendered = LauncherPanelNavigation.witnessUrl(HOME + "#/home", origin);
        nav.begin(started);
        assertTrue(nav.canCommit(started, rendered));
        assertTrue(nav.noteFinished(started, rendered));
        assertTrue(nav.canRevealFinished(nav.generation(), rendered, true));
        assertNotEquals(started, LauncherPanelNavigation.witnessUrl(HOME + "?machine=x#/home", origin));
        assertNotEquals(started, LauncherPanelNavigation.witnessUrl(DEVICES + "#/home", origin));
        assertNull(LauncherPanelNavigation.witnessUrl("https://other.example/#/home", origin));
        assertNull(LauncherPanelNavigation.witnessUrl("https://portal.example:8443/#/home", origin));
    }

    @Test public void reconnectRequiresAnExactHomeGetAndTransientConnectionFailure() {
        PortalUriPolicy.Origin origin = PortalUriPolicy.parsePortalOrigin(HOME);
        int lost = android.webkit.WebViewClient.ERROR_HOST_LOOKUP;
        assertTrue(LauncherPanelNavigation.canReconnectHome("GET", HOME, HOME, origin, lost));
        assertTrue(LauncherPanelNavigation.canReconnectHome("GET", HOME, HOME, origin,
                android.webkit.WebViewClient.ERROR_CONNECT));
        assertFalse(LauncherPanelNavigation.canReconnectHome("POST", HOME, HOME, origin, lost));
        assertFalse(LauncherPanelNavigation.canReconnectHome("GET", HOME, HOME, origin,
                android.webkit.WebViewClient.ERROR_FAILED_SSL_HANDSHAKE));
        for (String unsafe : new String[]{DEVICES, HOME + "?code=test", HOME + "#/callback", "https://elsewhere.example/"}) {
            assertFalse(LauncherPanelNavigation.canReconnectHome("GET", unsafe, unsafe, origin, lost));
        }
    }
}
