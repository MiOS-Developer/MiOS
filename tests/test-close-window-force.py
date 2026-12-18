#!/usr/bin/env python3
# AI-hint: Hermetic proof of the owner's answer of 5 December 02:00: close_window mode "force" kills the window's process, on the Hyprland desktop and through the Windows executor, and "graceful" never does.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-window, usr/libexec/mios/mios-pc-control, usr/share/mios/windows/mios-oscontrol-server.ps1, usr/share/mios/windows/mios-pc-control.ps1, usr/lib/mios/agent-pipe/mios_template.py
"""WHEN a person asks for close_window with mode "force" THE SYSTEM SHALL end that window's process.

Runs unprivileged: the only process it kills is a `sleep` it started itself. hyprctl and curl are stand-ins in a
private folder at the front of PATH, so nothing live is asked."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WINDOW = ROOT / "usr/libexec/mios/mios-window"


def ssot():
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def stand_in(folder: Path, name: str, body: str) -> None:
    path = folder / name
    path.write_text("#!/bin/bash\n" + body, encoding="utf-8")
    path.chmod(0o755)


class CloseWindowForce(unittest.TestCase):
    def setUp(self):
        if os.geteuid() == 0:
            self.skipTest("never as root: the stand-ins work through PATH")
        self.dir = Path(tempfile.mkdtemp(prefix="close-force-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        self.env = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.dir), "LANG": "C.UTF-8",
                    "MIOS_OSCONTROL_EXECUTOR": ""}

    def run_window(self, *args):
        return subprocess.run(["bash", str(WINDOW), *args], env=self.env, capture_output=True, text=True, timeout=30)

    def test_the_verb_passes_the_mode_on(self):
        sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
        import mios_template
        verb = ssot()["verbs"]["close_window"]
        self.assertIn("{mode", verb["cmd"], "the mode the model chose must reach mios-window")
        line = mios_template.compile_template(verb["cmd"]).render("close_window", {"title": "Notes", "mode": "force"})
        self.assertEqual(line, "mios-window close Notes --mode force")
        self.assertNotIn("unsupported", verb["desc"].lower())

    def test_force_kills_the_process_of_the_hyprland_window(self):
        target = subprocess.Popen(["sleep", "300"])
        try:
            clients = [{"title": "Other", "class": "foot", "pid": 1},
                       {"title": "Notes - Draft", "class": "org.example.Notes", "pid": target.pid}]
            stand_in(self.bin, "hyprctl", f"echo '{json.dumps(clients)}'\n")
            done = self.run_window("close", "Notes", "--mode", "force")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(json.loads(done.stdout)["pid"], target.pid)
            self.assertEqual(target.wait(timeout=10), -9, "the window's process must be killed")
        finally:
            if target.poll() is None:
                target.kill()

    def test_force_ends_one_process_only_when_its_windows_are_all_named(self):
        first, second = subprocess.Popen(["sleep", "300"]), subprocess.Popen(["sleep", "300"])
        try:
            clients = [{"title": "Notes - Draft", "class": "org.example.Notes", "pid": first.pid},
                       {"title": "Notes - Ideas", "class": "org.example.Notes", "pid": first.pid},
                       {"title": "Release notes", "class": "org.example.Browser", "pid": second.pid}]
            stand_in(self.bin, "hyprctl", f"echo '{json.dumps(clients)}'\n")
            two = self.run_window("close", "notes", "--mode", "force")
            self.assertNotEqual(two.returncode, 0)
            self.assertIn("2 processes", two.stderr)
            other = self.run_window("close", "Draft", "--mode", "force")
            self.assertNotEqual(other.returncode, 0)
            self.assertIn("Notes - Ideas", other.stderr, "the window that would be lost too is named")
            time.sleep(0.3)
            self.assertIsNone(first.poll(), "no window is lost that nobody asked for")
            self.assertIsNone(second.poll())
            done = self.run_window("close", "org.example.Notes", "--mode", "force")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(first.wait(timeout=10), -9, "the program named with all its windows ends")
            self.assertIsNone(second.poll())
        finally:
            for p in (first, second):
                if p.poll() is None:
                    p.kill()
                    p.wait()

    def test_graceful_never_kills(self):
        target = subprocess.Popen(["sleep", "300"])
        try:
            stand_in(self.bin, "hyprctl", f"echo '[{{\"title\": \"Notes\", \"pid\": {target.pid}}}]'\n")
            stand_in(self.bin, "mios-pc-control", "echo no executor >&2; exit 1\n")
            self.run_window("close", "Notes")
            time.sleep(0.3)
            self.assertIsNone(target.poll(), "graceful must not kill")
        finally:
            target.kill()

    def test_force_reaches_the_windows_executor(self):
        sent = self.dir / "sent.json"
        stand_in(self.bin, "curl", f'for a in "$@"; do case "$prev" in --data) printf %s "$a" > {sent};; esac; prev="$a"; done\n'
                                   'echo \'{"ok": true}\'\n')
        self.env["MIOS_OSCONTROL_EXECUTOR"] = "http://192.0.2.1:8950"
        done = self.run_window("close", "Notes", "Draft", "--mode", "force")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(sent.read_text()), {"title": "Notes Draft", "force": True})
        self.run_window("close", "Notes")
        self.assertEqual(json.loads(sent.read_text()), {"title": "Notes"}, "graceful sends no force")

    def test_graceful_never_kills_a_flatpak_either(self):
        killed = self.dir / "killed"
        stand_in(self.bin, "curl", "echo '{\"ok\": true}'\n")
        stand_in(self.bin, "flatpak", f'[ "$1" = ps ] && {{ echo org.example.Notes; exit 0; }}\necho "$@" >> {killed}\n')
        self.env["MIOS_OSCONTROL_EXECUTOR"] = "http://192.0.2.1:8950"
        done = self.run_window("close", "Notes")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertFalse(killed.exists(), "graceful asks the window; it never ends the app")
        self.run_window("close", "Notes", "--mode", "force")
        self.assertIn("kill org.example.Notes", killed.read_text())

    def test_the_windows_side_ends_the_process_only_for_force(self):
        server = (ROOT / "usr/share/mios/windows/mios-oscontrol-server.ps1").read_text(encoding="utf-8")
        self.assertIn("$force = ($b.force -eq $true)", server)
        self.assertIn("force refused:", server, "one process, and all of its windows named")
        self.assertIn("Stop-Process -Id $procId -Force", server)
        helper = (ROOT / "tools/native/mios-pc-control/src/run.rs").read_text(encoding="utf-8")
        self.assertIn('eq_ignore_ascii_case("--force")', helper)
        pc = (ROOT / "usr/libexec/mios/mios-pc-control").read_text(encoding="utf-8")
        self.assertIn('payload["force"] = True', pc)


if __name__ == "__main__":
    unittest.main()
