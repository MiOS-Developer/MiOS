#!/usr/bin/env python3
# AI-hint: Task 183 (FBM-04) review fixes for the dock model-provisioning tile. Loads usr/share/mios/quickshell/ModelProvision.qml in
#          offscreen quickshell (private HOME, fake progress/sentinel files, resolver fixture over the repo's mios.toml) and feeds it the
#          sequence the first-boot provisioner writes: hidden when idle, visible with the SSOT text per progress step, hidden after
#          completion, visible again when a later run starts; a stale "Complete" at startup never shows. Also: no label/glyph literal
#          in the QML, the strings live in [desktop.dock.model_provision]. Skips the live half if quickshell is not runnable.
#          Run: python3 tests/test-task-183-model-tile-fixes.py   (fails on the pre-fix tree: negative control)
# AI-related: usr/share/mios/quickshell/ModelProvision.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/mios.toml
import os, re, shutil, subprocess, sys, tempfile, threading, time, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
QS = os.path.join(ROOT, "usr/share/mios/quickshell")
TILE = open(os.path.join(QS, "ModelProvision.qml"), encoding="utf-8").read()
SSOT = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
SECTION = SSOT.get("desktop", {}).get("dock", {}).get("model_provision", {})
LINGER_MS = 600

SHELL = """import QtQuick
import QtQuick.Window
import Quickshell
ShellRoot {
    Theme { id: th }
    Window { visible: true; width: 300; height: 100
        Row { ModelProvision { id: t; theme: th; progressPath: Quickshell.env("T_PROG"); sentinelPath: Quickshell.env("T_DONE")
            property string last: ""
            function report() { const s = "STATE visible=" + visible + " text=" + t.labelText; if (s !== last) { last = s; console.log(s) } } } } }
    Timer { interval: 50; running: true; repeat: true; onTriggered: t.report() }
}
"""
RESOLVER = """#!/usr/bin/env python3
import json, sys, tomllib
d = tomllib.load(open(sys.argv[1], "rb"))
for k in sys.argv[3].split("."):
    d = d[k]
d = dict(d); d["linger_ms"] = %d
print(json.dumps(d))
""" % LINGER_MS


class Static(unittest.TestCase):
    def test_strings_come_from_ssot(self):
        for k in ("label_progress", "label_complete", "label_failed", "icon_progress", "icon_complete", "icon_failed"):
            self.assertTrue(SECTION.get(k), f"[desktop.dock.model_provision].{k} missing")
        self.assertIn("{pct}", SECTION.get("label_progress", ""))
        self.assertGreater(SECTION.get("linger_ms", 0), 0)

    def test_no_label_literal_in_qml(self):
        code = "\n".join(l for l in TILE.splitlines() if not l.lstrip().startswith("//"))
        self.assertNotRegex(code, r'"[^"]*\bModels?\b[^"]*"', "label string hardcoded in ModelProvision.qml")
        self.assertIsNone(re.search("[\U000F0000-\U000FFFFF-]", code), "glyph hardcoded in ModelProvision.qml")
        self.assertIn("model_provision", code)

    def test_tile_still_docked(self):
        self.assertRegex(open(os.path.join(QS, "Sidebar.qml"), encoding="utf-8").read(), r"ModelProvision\s*\{")


@unittest.skipUnless(shutil.which("quickshell"), "quickshell not installed: live half skipped")
class Live(unittest.TestCase):
    def start(self, prog=None, done=False):
        self.tmp = tempfile.mkdtemp(prefix="t183-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        for f in ("ModelProvision.qml", "Theme.qml"):
            shutil.copy(os.path.join(QS, f), self.tmp)
        open(os.path.join(self.tmp, "shell.qml"), "w").write(SHELL)
        res = os.path.join(self.tmp, "res.py")
        open(res, "w").write(RESOLVER)
        os.chmod(res, 0o755)
        # resolver fixture: repo toml, section requested by the tile
        wrapper = os.path.join(self.tmp, "res.sh")
        open(wrapper, "w").write(f'#!/bin/sh\nexec python3 "{res}" "{os.path.join(ROOT, "usr/share/mios/mios.toml")}" "$@"\n')
        os.chmod(wrapper, 0o755)
        os.makedirs(os.path.join(self.tmp, "home"))
        self.p, self.d = os.path.join(self.tmp, "p"), os.path.join(self.tmp, "d")
        if prog is not None:
            open(self.p, "w").write(prog)
        if done:
            open(self.d, "w").close()
        env = dict(os.environ, HOME=os.path.join(self.tmp, "home"), QT_QPA_PLATFORM="offscreen", T_PROG=self.p, T_DONE=self.d,
                   MIOS_TOML_GET=wrapper, XDG_RUNTIME_DIR=self.tmp)
        self.lines = []
        self.proc = subprocess.Popen(["quickshell", "-p", os.path.join(self.tmp, "shell.qml"), "--log-rules", "qml.debug=true"],
                                     env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
        self.addCleanup(self.proc.kill)
        def pump():
            for l in self.proc.stdout:
                m = re.search(r"STATE visible=(\w+) text=(.*)$", l)
                if m:
                    self.lines.append((m.group(1) == "true", m.group(2).strip()))
        threading.Thread(target=pump, daemon=True).start()

    def last(self):
        return self.lines[-1] if self.lines else None

    def expect(self, visible, text=None, timeout=8):
        end = time.time() + timeout
        while time.time() < end:
            l = self.last()
            if l and l[0] == visible and (text is None or l[1] == text):
                return
            time.sleep(0.05)
        self.fail(f"wanted visible={visible} text={text!r}; saw {self.lines[-4:]}")

    def test_full_run_sequence(self):
        L = SECTION["label_progress"]
        self.start()
        self.expect(False)                                    # idle (no files): hidden
        for body, pct in (("1/4\nmodel-a", 25), ("2/4\nmodel-b", 50), ("4/4\nmodel-d", 100)):
            open(self.p, "w").write(body)
            self.expect(True, L.replace("{pct}", str(pct)))   # visible with the SSOT text for this step
        open(self.p, "w").write("Complete")
        open(self.d, "w").close()
        self.expect(True, SECTION["label_complete"])          # ready shown ...
        self.expect(False, timeout=LINGER_MS / 1000 + 6)      # ... then hidden after completion
        time.sleep(0.5)
        self.assertFalse(self.last()[0], "tile came back by itself after completion")
        open(self.p, "w").write("1/2\nmodel-a")               # a later run starts
        os.unlink(self.d)
        self.expect(True, L.replace("{pct}", "50"))
        open(self.p, "w").write("Incomplete: model-a")
        self.expect(True, SECTION["label_failed"])

    def test_stale_complete_never_shows(self):
        self.start(prog="Complete", done=True)
        time.sleep(2.5)
        self.assertTrue(self.lines, "tile never reported")
        self.assertFalse(any(v for v, _ in self.lines), f"stale Complete showed the tile: {self.lines}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
