#!/usr/bin/env python3
# AI-hint: Two real docks (quickshell, offscreen) and one stand-in for the login database's pins: both show the same ordered list, an offline edit arrives later, and a stale one never wins.
# AI-related: usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/quickshell/DockConfig.qml, usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py
"""The dock's side of the account's pins. The database's side is usr/lib/mios/agent-pipe/test_mios_dock_pins.py."""

import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

QS = shutil.which("quickshell")
SHELL = Path(__file__).resolve().parents[1] / "usr/share/mios/quickshell"


class Service(ThreadingHTTPServer):
    """GET and PUT /portal/dock-pins with one list and its version."""
    daemon_threads = True

    def __init__(self):
        self.revision, self.pins, self.down, self.puts = 0, None, False, 0
        super().__init__(("127.0.0.1", 0), Answer)
        threading.Thread(target=self.serve_forever, daemon=True).start()


class Answer(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, status):
        body = json.dumps({"revision": self.server.revision, "pins": self.server.pins}).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply(503 if self.server.down else 200 if self.path == "/portal/dock-pins" else 404)

    def do_PUT(self):
        asked = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.server.down:
            return self.reply(503)
        self.server.puts += 1
        if asked["revision"] != self.server.revision:
            return self.reply(409)
        self.server.revision, self.server.pins = self.server.revision + 1, asked["pins"]
        self.reply(200)


class Dock:
    """One machine's dock with its own files."""

    def __init__(self, port, prefs=None, every=1000):
        self.dir = Path(tempfile.mkdtemp(prefix="mios-pins-"))
        shutil.copytree(SHELL, self.dir / "qs")
        self.shell = self.dir / "qs/shell.qml"
        self.shell.write_text("import QtQuick\nimport Quickshell\nShellRoot { Component.onCompleted: DockLamp.flushDockWrite() }\n")
        self.prefs = self.dir / "dock-prefs.json"
        if prefs is not None:
            self.prefs.write_text(json.dumps(prefs))
        get = self.dir / "toml-get"
        get.write_text(f"#!/bin/sh\necho '{json.dumps({'pins_sync_ms': every})}'\n")
        get.chmod(0o755)
        (self.dir / "run").mkdir(mode=0o700)
        self.env = {k: v for k, v in os.environ.items() if k not in ("HYPRLAND_INSTANCE_SIGNATURE", "WAYLAND_DISPLAY", "DISPLAY")}
        self.env.update(XDG_RUNTIME_DIR=str(self.dir / "run"), HOME=str(self.dir), QT_QPA_PLATFORM="offscreen", MIOS_DOCK_PREFS_JSON=str(self.prefs),
                        XDG_CONFIG_HOME=str(self.dir / "config"), MIOS_PORTS_AGENT_PIPE=str(port), MIOS_TOML_GET=str(get))
        self.start()

    def start(self):
        self.log = open(self.dir / "log", "w")
        self.process = subprocess.Popen([QS, "--path", str(self.shell)], env=self.env, stdout=self.log, stderr=subprocess.STDOUT)

    def stop(self):
        self.process.terminate()
        self.process.wait(10)
        self.log.close()

    def close(self):
        self.stop()
        shutil.rmtree(self.dir, ignore_errors=True)

    def call(self, *args):
        return subprocess.run([QS, "ipc", "--path", str(self.shell), "call", "docklamp", *args], env=self.env, capture_output=True,
                              text=True, timeout=15).stdout.strip()

    def wait(self, wanted, why, seconds=12):
        end, state = time.monotonic() + seconds, {}
        while time.monotonic() < end:
            text = self.call("state")
            state = json.loads(text) if text.startswith("{") else {}
            if state and wanted(state):
                return state
            time.sleep(0.1)
        raise AssertionError(f"{why}: {state.get('custom_pinned')} {state.get('pins_sync')} {(self.dir / 'log').read_text()[-1500:]}")

    def shows(self, pins, why):
        return self.wait(lambda s: s["custom_pinned"] == pins and not s["pins_sync"]["unsent"], why)


@unittest.skipUnless(QS, "quickshell missing")
class SamePinsEverywhere(unittest.TestCase):
    def setUp(self):
        self.service = Service()
        self.addCleanup(self.service.server_close)
        self.addCleanup(self.service.shutdown)

    def dock(self, prefs=None, **more):
        dock = Dock(self.service.server_port, prefs, **more)
        self.addCleanup(dock.close)
        return dock

    def test_a_list_reaches_the_other_machine_in_order_and_both_can_change_it(self):
        a = self.dock({"pinned": ["z", "a", "m"], "starred": ["s"]})
        a.shows(["z", "a", "m"], "the first list is shared")
        b = self.dock()
        b.shows(["z", "a", "m"], "a machine without a list takes it")
        b.call("movePin", "m", "-1")
        a.shows(["z", "m", "a"], "a move on the other machine")
        a.call("unpin", "z")
        b.shows(["m", "a"], "an unpin on the first")
        self.assertEqual(a.wait(lambda s: True, "")["starred_apps"], ["s"])

    def test_the_shared_list_wins_the_first_time_and_the_old_one_is_kept(self):
        self.service.revision, self.service.pins = 4, ["shared"]
        a = self.dock({"pinned": ["mine"]})
        self.assertEqual(a.shows(["shared"], "the shared list")["pins_sync"]["before"], ["mine"])
        self.assertEqual(self.service.puts, 0)
        self.assertEqual(json.loads(a.prefs.read_text())["before_sync"], ["mine"])

    def test_an_offline_edit_survives_a_restart_and_is_sent_later(self):
        a = self.dock({"pinned": ["a"]})
        a.shows(["a"], "shared")
        self.service.down = True
        a.call("pin", "b")
        a.wait(lambda s: s["custom_pinned"] == ["a", "b"] and s["pins_sync"]["status"] == 503, "the dock keeps working")
        a.stop()
        a.start()
        a.wait(lambda s: s["custom_pinned"] == ["a", "b"] and s["pins_sync"]["unsent"], "after a restart")
        self.service.down = False
        a.shows(["a", "b"], "sent")
        self.assertEqual(self.service.pins, ["a", "b"])

    def test_an_offline_edit_never_replaces_a_newer_list(self):
        a = self.dock({"pinned": ["a"]})
        a.shows(["a"], "shared")
        self.service.down = True
        a.call("pin", "stale")
        a.wait(lambda s: s["pins_sync"]["status"] == 503, "offline")
        self.service.revision, self.service.pins, self.service.down = 2, ["newer"], False
        a.shows(["newer"], "the newer list is shown")
        self.assertEqual(self.service.pins, ["newer"])

    def test_an_empty_or_missing_list_is_not_shared(self):
        a = self.dock({"pinned": [], "starred": ["s"]})
        a.wait(lambda s: s["pins_sync"]["revision"] == 0 and not s["pins_sync"]["unsent"], "asked")
        time.sleep(1.5)
        self.assertEqual(self.service.puts, 0)

    def test_switched_off_it_asks_nobody(self):
        self.service.revision, self.service.pins = 1, ["shared"]
        a = self.dock({"pinned": ["mine"]}, every=0)
        time.sleep(2.5)
        self.assertEqual(a.wait(lambda s: True, "")["custom_pinned"], ["mine"])


if __name__ == "__main__":
    unittest.main()
