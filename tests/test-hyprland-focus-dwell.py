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
        self.assertEqual(hypr['config']['input']['follow_mouse_dwell_deadband_px'], 2.0)
        patches = hypr['compositor']['patches']
        focus = 'usr/share/mios/hyprland/patches/hyprland-focus-dwell.patch'
        sdr = 'usr/share/mios/hyprland/patches/hyprland-sdr-white-level.patch'
        self.assertIn(focus, patches)
        self.assertIn(sdr, patches)
        self.assertLess(patches.index(focus), patches.index(sdr))
        self.assertEqual(hypr['compositor']['release_tag'], 'mios8')
        self.assertIn('tests/test-hyprland-focus-dwell.py', CONFIG['ci']['tiers']['unit'])
        self.assertIn('follow_mouse_dwell_ms = 250', (ROOT / 'usr/share/mios/hyprland/hyprland.conf').read_text())
        self.assertIn('["follow_mouse_dwell_ms"] = 250', (ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text())
        self.assertIn('0, {.min = 0, .max = 2000}', ADDED)
        self.assertIn('follow_mouse_dwell_deadband_px = 2', (ROOT / 'usr/share/mios/hyprland/hyprland.conf').read_text())
        self.assertIn('["follow_mouse_dwell_deadband_px"] = 2', (ROOT / 'usr/share/mios/hyprland/hyprland.lua').read_text())
        self.assertIn('0, {.min = 0, .max = 12}', ADDED)

    def test_one_shot_native_event_loop(self):
        self.assertIn('m_focusDwellTimer->updateTimeout(std::chrono::milliseconds(durationMs))', ADDED)
        self.assertIn('m_focusDwellTimer->updateTimeout(std::nullopt)', ADDED)
        self.assertIn('g_pEventLoopManager->addTimer(m_focusDwellTimer)', ADDED)
        self.assertIn('m_focusDwellTimer->cancel()', ADDED)

    def test_motion_click_keyboard_cancel_and_native_click_retained(self):
        for signature in ('onMouseButton', 'onMouseWheel', 'onKeyboardKey'):
            self.assertRegex(PATCH, rf'{signature}\([^\n]+\{{\n\+    cancelFocusDwell\(\);')
        self.assertIn('const bool dwellHover = *PFOLLOWMOUSE == 1 && *PFOCUSMOUSEDWELL > 0 && !refocus', ADDED)
        self.assertIn('} else if (!dwellHover || focusDwellEligible())', ADDED)
        self.assertNotRegex(PATCH, r'onMouseMoved\([^\n]+\{\n\+    cancelFocusDwell\(\);')
        self.assertNotRegex(PATCH, r'onMouseWarp\([^\n]+\{\n\+    cancelFocusDwell\(\);')
        self.assertIn('!dwellCommit && !pointerOnly && !pointerMotion', ADDED)
        self.assertIn('pointerMotion && m_focusDwellPending && (!dwellHover || !focusDwellEligible() || !focusDwellWithinAnchor(mouseCoords))', ADDED)
        self.assertIn('if (!dwellHover)', ADDED)
        self.assertIn('else if (pointerMotion)', ADDED)
        self.assertIn('m_events.input.keyboard.focus.listen', ADDED)
        self.assertIn('m_events.window.active.listen', ADDED)

    def test_eligibility_and_hit_test(self):
        for condition in ('!g_pSessionLockManager->isSessionLocked()', '!PROTO::inputCapture->isCaptured()',
                          '!PROTO::data->dndActive()', '!g_layoutManager->dragController()->target()',
                          '!g_pSeatManager->m_seatGrab', '!isConstrained()', 'm_currentlyHeldButtons.empty()',
                          'window->m_isMapped', '!window->isHidden()', 'window->shouldntFocus()',
                          'noFollowMouse().valueOrDefault()', 'focusDwellWithinAnchor(getMouseCoordsInternal())',
                          'g_pSeatManager->m_state.pointerFocus == surface', 'pFoundWindow == m_focusDwellWindow.lock()',
                          'foundSurface == m_focusDwellSurface.lock()', '!pFoundLayerSurface',
                          'ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE'):
            self.assertIn(condition, ADDED)
        self.assertIn('mouseMoveUnified(0, false, false, std::nullopt, true, false, true)', ADDED)
        self.assertIn('keyboardFocus == nullptr && !dwellHover', ADDED)

    def test_anchored_jitter_does_not_move_deadline(self):
        self.assertIn('position.distance(m_focusDwellPosition) <= m_focusDwellDeadband', ADDED)
        self.assertIn('surface == m_focusDwellSurface.lock() && durationMs == m_focusDwellDurationMs', ADDED)
        self.assertIn('*DEADBAND == m_focusDwellDeadband && focusDwellWithinAnchor(position)', ADDED)
        self.assertEqual(ADDED.count('m_focusDwellPosition = position;'), 1)
        self.assertLess(ADDED.index('focusDwellWithinAnchor(position)'), ADDED.index('m_focusDwellPosition = position;'))
        self.assertIn('*DWELL == m_focusDwellDurationMs && *DEADBAND == m_focusDwellDeadband', ADDED)
        self.assertIn('pFoundWindow != m_focusDwellWindow.lock() || foundSurface != m_focusDwellSurface.lock()', ADDED)

    def test_layer_hover_does_not_take_keyboard_but_click_is_native(self):
        self.assertIn('(!dwellHover || pFoundLayerSurface->m_layerSurface->m_current.keyboardInteractivity == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE)', ADDED)
        self.assertIn('const bool hybridEnabled = *PFOLLOWMOUSE == 1 && *PFOCUSMOUSEDWELL > 0', ADDED)
        self.assertIn('const bool clickLayer = pointerLayer &&', ADDED)
        self.assertIn('ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_ON_DEMAND', ADDED)
        self.assertIn('clickLayer || (w && Desktop::focusState()->window() != w)', ADDED)
        self.assertIn('!clickLayer && Desktop::focusState()->window() == w', ADDED)

if __name__ == '__main__':
    unittest.main()
