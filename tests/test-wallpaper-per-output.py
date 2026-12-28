#!/usr/bin/env python3
# AI-hint: Wallpaper host contract: one mios-wallpaper layer per output, including outputs added later
# (headless RDP). Static checks always run; MIOS_LIVE_WALLPAPER_TEST=1 also adds a temporary headless
# output to the running Hyprland session, counts layers per monitor, and removes it.
# AI-related: usr/share/mios/wallpaper/Host.qml, usr/lib/systemd/user/mios-wallpaper.service
"""Per-output wallpaper layer tests (positive and negative controls)."""

from __future__ import annotations

import json
import os
import re
import subprocess
import time
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
HOST = os.path.join(_ROOT, "usr", "share", "mios", "wallpaper", "Host.qml")


def contract_errors(qml: str) -> list[str]:
    """Why a Host.qml would stack its copies on one output (empty = per-output)."""
    errors = []
    if "Qt.application.screens" not in qml or "Instantiator" not in qml:
        errors.append("one delegate per Qt screen (Instantiator over Qt.application.screens)")
    # Qt re-derives a shown window's screen from its position: (0,0) is always the first output.
    if not re.search(r"^\s*x:\s*modelData\.virtualX\s*$", qml, re.M):
        errors.append("window x must be its output's virtualX")
    if not re.search(r"^\s*y:\s*modelData\.virtualY\s*$", qml, re.M):
        errors.append("window y must be its output's virtualY")
    if re.search(r"^\s*LayerShell\.Window\.screen\s*:", qml, re.M):
        errors.append("LayerShell.Window.screen takes a QScreen; QML only has QQuickScreenInfo (stays null)")
    if re.search(r"^\s*LayerShell\.Window\.screenConfiguration\s*:", qml, re.M):
        errors.append("deprecated screenConfiguration")
    if not re.search(r"LayerShell\.Window\.wantsToBeOnActiveScreen:\s*false", qml):
        errors.append("wantsToBeOnActiveScreen must be false (else the focused output gets every copy)")
    if not re.search(r"^\s*visible:\s*false\s*$", qml, re.M):
        errors.append("windows must be shown only after the screen is assigned")
    return errors


# The pre-fix hosts: the original (screenConfiguration, shown at once) and the untested coordinator
# edit (LayerShell.Window.screen bound to a QQuickScreenInfo, no position).
OLD_HOST = """Instantiator { model: Qt.application.screens
 delegate: Window {
            visible: true
            screen: modelData
            LayerShell.Window.screenConfiguration: LayerShell.Window.ScreenFromQWindow
 } }"""
EDIT_HOST = """Instantiator { model: Qt.application.screens
 delegate: Window {
            visible: false
            screen: modelData
            LayerShell.Window.wantsToBeOnActiveScreen: false
            LayerShell.Window.screen: win.modelData
 } }"""


class StaticContract(unittest.TestCase):
    def test_positive_shipped_host_is_per_output(self):
        with open(HOST, encoding="utf-8") as f:
            self.assertEqual(contract_errors(f.read()), [])

    def test_negative_original_host_is_rejected(self):
        errs = contract_errors(OLD_HOST)
        self.assertTrue(any("virtualX" in e for e in errs), errs)
        self.assertTrue(any("screenConfiguration" in e for e in errs), errs)

    def test_negative_unpositioned_screen_binding_is_rejected(self):
        errs = contract_errors(EDIT_HOST)
        self.assertTrue(any("QQuickScreenInfo" in e for e in errs), errs)
        self.assertTrue(any("virtualY" in e for e in errs), errs)


def _hc(*args: str) -> str:
    return subprocess.run(["hyprctl", *args], capture_output=True, text=True, timeout=10).stdout


def _wallpaper_layers() -> dict[str, int]:
    out: dict[str, int] = {}
    for mon, v in json.loads(_hc("-j", "layers")).items():
        for level in v["levels"].values():
            for layer in level:
                if layer["namespace"] == "mios-wallpaper":
                    out[mon] = out.get(mon, 0) + 1
    return out


def _monitors() -> list[str]:
    return [m["name"] for m in json.loads(_hc("-j", "monitors"))]


@unittest.skipUnless(os.environ.get("MIOS_LIVE_WALLPAPER_TEST") == "1", "live session test (MIOS_LIVE_WALLPAPER_TEST=1)")
class LiveSession(unittest.TestCase):
    OUT = "MIOS-WPTEST"

    def test_hot_added_output_gets_exactly_one_layer(self):
        before = _monitors()
        self.assertNotIn(self.OUT, before)
        # Baseline: one layer per existing output, none for the output not yet added.
        self.assertEqual(_wallpaper_layers(), {m: 1 for m in before})
        _hc("output", "create", "headless", self.OUT)
        try:
            for _ in range(40):
                time.sleep(0.25)
                if _wallpaper_layers().get(self.OUT):
                    break
            time.sleep(1)
            self.assertEqual(_wallpaper_layers(), {m: 1 for m in before + [self.OUT]})
        finally:
            _hc("output", "remove", self.OUT)
            for _ in range(40):
                time.sleep(0.25)
                if self.OUT not in _monitors():
                    break
        time.sleep(1)
        self.assertEqual(_wallpaper_layers(), {m: 1 for m in before})



def idle_throttle_errors(qml: str) -> list[str]:
    """Static contract for idle-output frame throttling without disabling mios-wallpaper."""
    errors = []
    if not re.search(r"readonly property bool appSuspended:\s*Qt\.application\.state === Qt\.ApplicationSuspended", qml):
        errors.append("missing appSuspended check for ApplicationSuspended")
    if "Qt.ApplicationHidden" not in qml:
        errors.append("missing ApplicationHidden suspension check")
    if "Qt.ApplicationInactive" in qml:
        errors.append("must not pause unfocused desktop windows on ApplicationInactive")
    if re.search(r"\bwin\.active\b", qml):
        errors.append("must not pause background layer windows when unfocused (win.active)")
    if not re.search(r"readonly property bool hasActiveOutput:.*host\.activeOutputs > 0.*!host\.appSuspended", qml):
        errors.append("hasActiveOutput must require activeOutputs > 0 and !appSuspended")
    if not re.search(r"running:\s*host\.fixedSteps === 0 && !host\.paced && host\.hasActiveOutput", qml):
        errors.append("clock Timer must pause when !host.hasActiveOutput")
    if not re.search(r'readonly property bool isVirtualOutput:.*startsWith\("Virtual-"\)', qml, re.S):
        errors.append("missing Virtual-* software virtio-gpu output check")
    if not re.search(r"readonly property bool outputActive:.*win\.visible.*Window\.Hidden.*Window\.Minimized.*win\.width > 0 && win\.height > 0", qml, re.S):
        errors.append("outputActive must check visible, non-Hidden, non-Minimized, and positive size")
    if not re.search(r"function onTick\(t\)\s*\{\s*if \(!win\.outputActive \|\| host\.appSuspended\)\s*return\s*if \(win\.isVirtualOutput && ocean\.requested\)\s*return", qml, re.S):
        errors.append("onTick must skip unmapped/suspended outputs and in-flight Virtual-* steps")
    if not re.search(r"onAfterAnimating:\s*\{\s*if \(!host\.paced \|\| !win\.outputActive \|\| host\.appSuspended\)\s*return", qml, re.S):
        errors.append("onAfterAnimating must skip unmapped/suspended outputs")
    if not re.search(r"Component\.onDestruction:\s*\{\s*if \(win\.countedActive\)", qml, re.S):
        errors.append("onDestruction must decrement activeOutputs when a counted screen is removed")
    # Never kill or hide the host solely because an output became idle.
    for line in qml.splitlines():
        stripped = line.strip()
        if "Qt.quit()" in stripped and "host.quitAfter" not in qml:
            errors.append("unexpected Qt.quit() outside deterministic quitAfter mode")
        if re.search(r"win\.visible\s*=\s*false", stripped):
            errors.append("must not force win.visible = false during idle throttling")
    if qml.count("Qt.quit()") != 1:
        errors.append("Qt.quit() must remain strictly limited to deterministic quitAfter capture mode")
    return errors


def _strip_qml_comments_and_strings(qml: str) -> str:
    out = []
    last = ""
    i, n = 0, len(qml)
    while i < n:
        c = qml[i]
        if c == "/" and i + 1 < n and qml[i + 1] == "/":
            i = qml.find("\n", i)
            if i < 0:
                break
        elif c == "/" and i + 1 < n and qml[i + 1] == "*":
            end = qml.find("*/", i + 2)
            i = n if end < 0 else end + 2
        elif c == "/" and last in ("", "(", "=", ",", ":", "[", "!", "?", "&", "|", ";", "{", "}"):
            i += 1
            in_class = False
            while i < n:
                ch = qml[i]
                if ch == "\\":
                    i += 2
                    continue
                if ch == "[":
                    in_class = True
                elif ch == "]":
                    in_class = False
                elif ch == "/" and not in_class:
                    i += 1
                    break
                i += 1
        elif c in ('"', "'"):
            q = c
            i += 1
            while i < n:
                if qml[i] == "\\":
                    i += 2
                    continue
                if qml[i] == q:
                    i += 1
                    break
                i += 1
            last = q
        else:
            out.append(c)
            if not c.isspace():
                last = c
            i += 1
    return "".join(out)


class _WinModel:
    def __init__(self, host, name, width=1280, height=720, visible=True, visibility="Windowed"):
        self.host = host
        self.name = name
        self.width = width
        self.height = height
        self.visible = visible
        self.visibility = visibility
        self.counted_active = False
        self.requested = False
        self.steps = 0
        self.updates = 0
        self.destroyed = False
        self.sync()

    @property
    def is_virtual(self):
        return self.name.startswith("Virtual-")

    @property
    def output_active(self):
        return (self.visible and self.visibility not in ("Hidden", "Minimized")
                and self.width > 0 and self.height > 0 and self.name is not None)

    def sync(self):
        nxt = self.output_active
        if nxt == self.counted_active:
            return
        self.host.set_output_active(self.counted_active, nxt)
        self.counted_active = nxt
        if nxt and self.host.paced and not self.host.app_suspended:
            self.updates += 1

    def tick(self):
        if not self.output_active or self.host.app_suspended:
            return
        if self.is_virtual and self.requested:
            return
        self.requested = True
        self.steps += 1

    def complete_step(self):
        self.requested = False

    def destroy(self):
        self.destroyed = True
        if self.counted_active:
            self.host.set_output_active(True, False)
            self.counted_active = False


class _HostModel:
    def __init__(self, paced=False):
        self.paced = paced
        self.app_suspended = False
        self.active_outputs = 0
        self.wins = []

    @property
    def has_active_output(self):
        return len(self.wins) > 0 and self.active_outputs > 0 and not self.app_suspended

    @property
    def clock_running(self):
        return not self.paced and self.has_active_output

    def set_output_active(self, was_active, now_active):
        if was_active != now_active:
            self.active_outputs = max(0, self.active_outputs + (1 if now_active else -1))

    def add(self, *args, **kwargs):
        w = _WinModel(self, *args, **kwargs)
        self.wins.append(w)
        return w

    def remove(self, w):
        w.destroy()
        self.wins.remove(w)

    def fire_clock(self):
        if not self.clock_running:
            return
        for w in self.wins:
            w.tick()


class IdleOutputThrottling(unittest.TestCase):
    def test_shipped_host_satisfies_idle_throttle_contract_and_delimiters(self):
        with open(HOST, encoding="utf-8") as f:
            qml = f.read()
        self.assertEqual(idle_throttle_errors(qml), [])
        stripped = _strip_qml_comments_and_strings(qml)
        stack = []
        pairs = {"}": "{", ")": "(", "]": "["}
        for ch in stripped:
            if ch in "{([":
                stack.append(ch)
            elif ch in "})]":
                self.assertTrue(stack and stack[-1] == pairs[ch], f"unmatched {ch}")
                stack.pop()
        self.assertEqual(stack, [], f"unclosed delimiters: {stack}")

    def test_negative_controls_rejected(self):
        with open(HOST, encoding="utf-8") as f:
            good = f.read()
        self.assertTrue(idle_throttle_errors(good.replace("host.hasActiveOutput && ", "")))
        self.assertTrue(idle_throttle_errors(good.replace("Qt.ApplicationHidden", "Qt.ApplicationInactive")))
        self.assertTrue(idle_throttle_errors(good.replace("if (win.isVirtualOutput && ocean.requested)", "if (false)")))
        self.assertTrue(idle_throttle_errors(good + "\nwin.visible = false\n"))
        self.assertTrue(idle_throttle_errors(good + "\nQt.quit()\n"))

    def test_virtual_output_pauses_when_unmapped_and_resumes_when_mapped(self):
        host = _HostModel()
        v = host.add("Virtual-1", width=1080, height=2400)
        self.assertTrue(host.clock_running)
        host.fire_clock()
        self.assertEqual(v.steps, 1)
        # Stall consumer: do not queue unbounded steps behind an in-flight render.
        host.fire_clock()
        host.fire_clock()
        self.assertEqual(v.steps, 1)
        v.complete_step()
        host.fire_clock()
        self.assertEqual(v.steps, 2)
        # Unmap/hide virtual output: clock pauses, wallpaper stays alive.
        v.visible = False
        v.sync()
        self.assertFalse(host.clock_running)
        self.assertEqual(host.active_outputs, 0)
        host.fire_clock()
        self.assertEqual(v.steps, 2)
        # Remap virtual output: resumes cleanly.
        v.complete_step()
        v.visible = True
        v.sync()
        self.assertTrue(host.clock_running)
        host.fire_clock()
        self.assertEqual(v.steps, 3)
        # Minimize and zero-size pause too.
        v.visibility = "Minimized"
        v.sync()
        self.assertFalse(host.clock_running)
        v.visibility = "Windowed"
        v.width = 0
        v.sync()
        self.assertFalse(host.clock_running)
        v.width = 1080
        v.sync()
        self.assertTrue(host.clock_running)
        # App suspension pauses, destruction decrements to 0 cleanly.
        host.app_suspended = True
        self.assertFalse(host.clock_running)
        host.app_suspended = False
        self.assertTrue(host.clock_running)
        host.remove(v)
        self.assertEqual(host.active_outputs, 0)
        self.assertFalse(host.clock_running)

    def test_multi_output_and_paced_wake(self):
        host = _HostModel()
        dp = host.add("DP-1", width=2560, height=1440)
        virt = host.add("Virtual-1", width=1080, height=2400, visible=False)
        self.assertEqual(host.active_outputs, 1)
        host.fire_clock()
        self.assertEqual((dp.steps, virt.steps), (1, 0))
        paced = _HostModel(paced=True)
        pv = paced.add("Virtual-1", width=1080, height=2400, visible=False)
        self.assertEqual(pv.updates, 0)
        pv.visible = True
        pv.sync()
        self.assertEqual(pv.updates, 1)


if __name__ == "__main__":
    unittest.main()
