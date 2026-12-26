#!/usr/bin/env python3
"""Source lifecycle contract for the native launcher; no Android runtime required."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[1]
JAVA = ROOT / 'tools/mios-portal-app/app/src/main/java/io/mios/portal'
ACTIVITY = (JAVA / 'HomeLauncherActivity.java').read_text()
PANEL = (JAVA / 'LauncherPortalPanel.java').read_text()


def method(source, signature):
    start = source.index(signature)
    opened = source.index('{', start)
    depth = 1
    for index in range(opened + 1, len(source)):
        if source[index] == '{':
            depth += 1
        elif source[index] == '}':
            depth -= 1
            if depth == 0:
                return source[opened + 1:index]
    raise AssertionError(f'Unclosed method: {signature}')


class ColdHomeLifecycle(unittest.TestCase):
    def test_late_panel_attachment_inherits_current_host_state(self):
        attach = method(ACTIVITY, 'private void attachPortalPanel()')
        self.assertIn('if (portalPanel != null || root == null) return;', attach)
        created = attach.index('portalPanel = new LauncherPortalPanel(')
        self.assertIn('portalPanel.setHostResumed(resumed);', attach,
                      'Cold HOME first draw attaches after onResume; propagate host state at creation')
        synced = attach.index('portalPanel.setHostResumed(resumed);')
        added = attach.index('root.addView(portalPanel, matchParent());')
        self.assertLess(created, synced)
        self.assertLess(synced, added)

    def test_cold_home_stays_lazy_and_resume_pause_continue_to_propagate(self):
        create = method(ACTIVITY, 'protected void onCreate(')
        self.assertIn('if (resumed && !isDestroyed()) activateLauncher();', create)
        self.assertNotIn('new LauncherPortalPanel', create)
        resume = method(ACTIVITY, 'protected void onResume()')
        self.assertLess(resume.index('resumed = true;'),
                        resume.index('if (firstFrameDrawn) activateLauncher();'))
        self.assertIn('if (portalPanel != null) portalPanel.setHostResumed(true);', resume)
        pause = method(ACTIVITY, 'protected void onPause()')
        self.assertIn('resumed = false;', pause)
        self.assertIn('if (portalPanel != null) portalPanel.setHostResumed(false);', pause)
        self.assertIn('attachPortalPanel();', method(ACTIVITY, 'private void activateLauncher()'))

    def test_first_swipe_keeps_lazy_load_gated_by_actual_visibility(self):
        swipe = method(ACTIVITY, 'public boolean dispatchTouchEvent(')
        self.assertIn('else launchPortalBrowser();', swipe)
        show = method(ACTIVITY, 'private void launchPortalBrowser()')
        self.assertIn('portalPanel.showPanel();', show)
        self.assertIn('scheduleContent();', method(PANEL, 'void showPanel()'))
        self.assertIn('if (!open || !hostResumed) return;', method(PANEL, 'private void ensureContent()'))
        self.assertIn('navigation.shouldArmDeadline(open, hostResumed, state == State.LOADING)',
                      method(PANEL, 'private boolean hasVisiblePendingLoad()'))


if __name__ == '__main__':
    unittest.main()
