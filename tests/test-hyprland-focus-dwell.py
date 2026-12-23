#!/usr/bin/env python3
"""Static contract for the native dwell patch; runtime test requires rebuilt Hyprland."""
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PATCH = (ROOT / 'usr/share/mios/hyprland/patches/hyprland-focus-dwell.patch').read_text()
ADDED = '\n'.join(line[1:] for line in PATCH.splitlines() if line.startswith('+') and not line.startswith('+++'))
CONFIG = tomllib.loads((ROOT / 'usr/share/mios/mios.toml').read_text())

class FocusDwellContract(unittest.TestCase):
    def test_canonical_default_and_patch_order(self):
        hypr = CONFIG['desktop']['hyprland']
        self.assertEqual(hypr['config']['input']['follow_mouse'], 1)
        self.assertEqual(hypr['config']['input']['follow_mouse_dwell_ms'], 250)
        self.assertTrue(hypr['compositor']['patches'][-1].endswith('hyprland-focus-dwell.patch'))
        self.assertEqual(hypr['compositor']['release_tag'], 'mios6')
        self.assertIn('follow_mouse_dwell_ms = 250', (ROOT / 'usr/share/mios/hyprland/hyprland.conf').read_text())
        self.assertIn('["follow_mouse_dwell_ms"] = 250', (ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text())
        self.assertIn('0, {.min = 0, .max = 2000}', ADDED)

    def test_one_shot_native_event_loop(self):
        self.assertIn('m_focusDwellTimer->updateTimeout(std::chrono::milliseconds(durationMs))', ADDED)
        self.assertIn('m_focusDwellTimer->updateTimeout(std::nullopt)', ADDED)
        self.assertIn('g_pEventLoopManager->addTimer(m_focusDwellTimer)', ADDED)
        self.assertIn('m_focusDwellTimer->cancel()', ADDED)

    def test_motion_click_keyboard_cancel_and_native_click_retained(self):
        for signature in ('onMouseMoved', 'onMouseWarp', 'onMouseButton', 'onKeyboardKey'):
            self.assertRegex(PATCH, rf'{signature}\([^\n]+\{{\n\+    cancelFocusDwell\(\);')
        self.assertIn('!refocus && !PROTO::data->dndActive()', ADDED)
        self.assertIn('if (!dwellHover)', ADDED)
        self.assertIn('else if (pointerMotion)', ADDED)
        self.assertIn('m_events.input.keyboard.focus.listen', ADDED)
        self.assertIn('m_events.window.active.listen', ADDED)

    def test_eligibility_and_hit_test(self):
        for condition in ('!g_pSessionLockManager->isSessionLocked()', '!PROTO::inputCapture->isCaptured()',
                          '!PROTO::data->dndActive()', '!g_layoutManager->dragController()->target()',
                          '!g_pSeatManager->m_seatGrab', '!isConstrained()', 'm_currentlyHeldButtons.empty()',
                          'window->m_isMapped', '!window->isHidden()', 'window->shouldntFocus()',
                          'noFollowMouse().valueOrDefault()', 'getMouseCoordsInternal() == m_focusDwellPosition',
                          'g_pSeatManager->m_state.pointerFocus == surface', 'pFoundWindow == m_focusDwellWindow.lock()',
                          'foundSurface == m_focusDwellSurface.lock()', '!pFoundLayerSurface',
                          'ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE'):
            self.assertIn(condition, ADDED)
        self.assertIn('mouseMoveUnified(0, false, false, std::nullopt, true, false, true)', ADDED)
        self.assertIn('keyboardFocus == nullptr && !dwellHover', ADDED)

if __name__ == '__main__':
    unittest.main()
