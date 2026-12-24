#!/usr/bin/env python3
# AI-hint: Unit tests for MiOS GameMode offload overlay probing, idempotent unit quiesce/restore, protected-unit guardrails, OOM adjustment classification, gamemode.ini, and polkit rules.
# AI-related: usr/libexec/mios/mios-gamemode-helper, usr/libexec/mios/mios-gamemode, etc/gamemode.ini, usr/share/polkit-1/rules.d/50-mios-gamemode.rules, usr/share/mios/mios.toml
"""Tests for GameMode RAM reclamation and verified mesh offload."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, HTTPServer
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import socket
import subprocess
from unittest import mock
import tempfile
import threading
import tomllib
import unittest

ROOT = Path(__file__).resolve().parent.parent
HELPER_PATH = ROOT / "usr/libexec/mios/mios-gamemode-helper"


def _load_helper():
    loader = importlib.machinery.SourceFileLoader("mios_gamemode_helper", str(HELPER_PATH))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class _StatusHandler(BaseHTTPRequestHandler):
    routes: dict[str, int] = {}

    def do_GET(self):  # noqa: N802
        code = self.routes.get(self.path, 404)
        self.send_response(code)
        self.end_headers()
        self.wfile.write(b'{"status":"ok"}' if 200 <= code < 300 else b"err")

    def log_message(self, _format, *_args):
        pass


class TestGamemodeOffload(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.helper = _load_helper()
        with (ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            cls.ssot = tomllib.load(fh)

    def test_ssot_table_has_no_protected_units(self):
        cfg = self.ssot["gaming"]["offload"]
        self.assertTrue(cfg["enabled"])
        self.assertEqual(cfg["overlay_path"], "/etc/mios/mios.d/98-gamemode-offload.toml")
        for unit in cfg["quiesce_system_units"]:
            self.assertFalse(self.helper.is_protected_unit(unit), f"protected: {unit}")
        for must in (
            "k3s.service", "k3s-agent.service", "mios-k3s.service",
            "mios-k3s-cluster-config.service", "mios-system-pod.service",
            "tailscaled.service", "sshd.service", "NetworkManager.service",
            "mios-login-db.service", "mios-pgvector.service", "mios-agent-pipe.service",
            "greetd.service", "mios-inputd.service", "pipewire.service",
            "wireplumber.service", "mios-shell.service", "mios-framerate.service",
        ):
            self.assertTrue(self.helper.is_protected_unit(must), must)

    def test_gamemode_ini_and_polkit_rules(self):
        ini = (ROOT / "etc/gamemode.ini").read_text(encoding="utf-8")
        for needle in (
            "desiredgov=performance", "igpu_power_threshold=-1", "disable_splitlock=1",
            "inhibit_screensaver=1", "start=/usr/libexec/mios/mios-gamemode start",
            "end=/usr/libexec/mios/mios-gamemode end",
        ):
            self.assertIn(needle, ini)
        rules = (ROOT / "usr/share/polkit-1/rules.d/50-mios-gamemode.rules").read_text(encoding="utf-8")
        self.assertEqual(rules.count("{"), rules.count("}"))
        for needle in ("mios-gamemode-start.service", "mios-gamemode-end.service", 'subject.isInGroup("gamemode")', "subject.active && subject.local"):
            self.assertIn(needle, rules)

    def test_probe_writes_only_2xx_and_idempotent_start_end(self):
        class OkH(_StatusHandler):
            routes = {"/health": 200}

        class BadH(_StatusHandler):
            routes = {"/health": 503}

        ok_srv = HTTPServer(("127.0.0.1", 0), OkH)
        bad_srv = HTTPServer(("127.0.0.1", 0), BadH)
        ok_port, bad_port = ok_srv.server_address[1], bad_srv.server_address[1]
        threading.Thread(target=ok_srv.serve_forever, daemon=True).start()
        threading.Thread(target=bad_srv.serve_forever, daemon=True).start()
        dead_port = _free_port()
        try:
            with tempfile.TemporaryDirectory() as tmp:
                tdir = Path(tmp)
                state_dir, overlay, mesh = tdir / "state", tdir / "98-gamemode-offload.toml", tdir / "67-mesh-lanes.toml"
                mesh.write_text(
                    f'[nodes.ok-node]\nendpoint = "http://127.0.0.1:{ok_port}/v1"\nmodel = "m"\nlane = "cpu"\napi = "llamacpp"\nblade = "ok"\nsub_lane = "ok-node"\nrole = "research"\nhealth_gate = true\n'
                    f'[nodes.bad-node]\nendpoint = "http://127.0.0.1:{bad_port}/v1"\nmodel = "m"\nlane = "cpu"\napi = "llamacpp"\nblade = "bad"\nsub_lane = "bad-node"\nrole = "research"\nhealth_gate = true\n'
                    f'[nodes.dead-node]\nendpoint = "http://127.0.0.1:{dead_port}/v1"\nmodel = "m"\nlane = "cpu"\napi = "llamacpp"\nblade = "dead"\nsub_lane = "dead-node"\nrole = "research"\nhealth_gate = true\n',
                    encoding="utf-8",
                )
                proc = tdir / "proc"
                proc.mkdir()
                (proc / "meminfo").write_text("MemTotal: 14000000 kB\nMemAvailable: 3100000 kB\nSwapTotal: 7000000 kB\nSwapFree: 500000 kB\n")
                gp = proc / "1111"
                gp.mkdir()
                (gp / "comm").write_text("forzahorizon6.e\n")
                (gp / "cgroup").write_text("0::/user.slice/user-1000.slice/app.slice/app-steam-app2483190-1111.scope\n")
                (gp / "cmdline").write_bytes(b"forzahorizon6.e\x00")
                (gp / "oom_score_adj").write_text("0\n")
                (gp / "stat").write_text("1111 (forzahorizon6.e) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0\n")
                bp = proc / "2222"
                bp.mkdir()
                (bp / "comm").write_text("opencode.exe\n")
                (bp / "cgroup").write_text("0::/user.slice/user-1000.slice/session-2.scope\n")
                (bp / "cmdline").write_bytes(b"/usr/bin/opencode.exe\x00")
                (bp / "oom_score_adj").write_text("0\n")
                (bp / "stat").write_text("2222 (opencode.exe) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 67890 0 0\n")
                dp = proc / "3333"
                dp.mkdir()
                (dp / "comm").write_text("discord\n")
                (dp / "cgroup").write_text("0::/user.slice/user-1000.slice/session-2.scope\n")
                (dp / "cmdline").write_bytes(b"/usr/bin/discord\x00")
                (dp / "oom_score_adj").write_text("0\n")
                (dp / "stat").write_text("3333 (discord) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 11111 0 0\n")
                cp = proc / "4444"
                cp.mkdir()
                (cp / "comm").write_text("chatgpt\n")
                (cp / "cgroup").write_text("0::/user.slice/user-1000.slice/session-2.scope\n")
                (cp / "cmdline").write_bytes(b"/usr/bin/chatgpt\x00")
                (cp / "oom_score_adj").write_text("0\n")
                (cp / "stat").write_text("4444 (chatgpt) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 22222 0 0\n")

                calls: list[str] = []
                states = {
                    "mios-whisper.service": ("loaded", "active", "running"),
                    "mios-cpu-node.service": ("loaded", "activating", "auto-restart"),
                    "mios-guacd.service": ("loaded", "failed", "failed"),
                    "k3s.service": ("loaded", "active", "running"),
                    "k3s-agent.service": ("loaded", "active", "running"),
                    "mios-k3s.service": ("loaded", "active", "running"),
                    "mios-k3s-cluster-config.service": ("loaded", "activating", "start"),
                    "mios-system-pod.service": ("loaded", "active", "running"),
                }

                def fake_systemctl(_bin, args, timeout_s=15.0):
                    calls.append(" ".join(args))
                    if args[:1] == ["show"]:
                        s = states.get(args[-1])
                        out = f"LoadState={s[0]}\nActiveState={s[1]}\nSubState={s[2]}\n" if s else "LoadState=not-found\nActiveState=inactive\nSubState=dead\n"
                        return subprocess.CompletedProcess([_bin, *args], 0, out, "")
                    return subprocess.CompletedProcess([_bin, *args], 0, "", "")

                fake_root = tdir / "root"
                (fake_root / "etc/mios").mkdir(parents=True)
                (fake_root / "etc/mios/mios.toml").write_text(
                    '[gaming.offload]\nquiesce_system_units = ["mios-whisper.service","mios-cpu-node.service","mios-guacd.service","k3s.service","k3s-agent.service","mios-k3s.service","mios-k3s-cluster-config.service","mios-system-pod.service"]\ndrop_caches = false\ncompact_memory = false\nprobe_timeout_s = 1.0\n'
                )
                common = ["--root", str(fake_root), "--proc-root", str(proc), "--state-dir", str(state_dir), "--overlay-path", str(overlay), "--mesh-lanes-path", str(mesh)]

                with mock.patch.object(self.helper, "_systemctl", side_effect=fake_systemctl):
                    self.assertEqual(self.helper.main(["start", *common]), 0)
                    self.assertFalse((state_dir / "gamemode.active").exists())
                    self.assertFalse((state_dir / "gamemode-paused-units.json").exists())
                    state_dir.mkdir(parents=True, exist_ok=True)
                    (state_dir / "gamemode.placed").write_text('{"placed": true}\n', encoding="utf-8")
                    self.assertEqual(self.helper.main(["start", *common]), 0)
                    self.assertTrue((state_dir / "gamemode.active").is_file())
                    with overlay.open("rb") as fh:
                        ov = tomllib.load(fh)
                    self.assertEqual(list(ov["nodes"].keys()), ["ok-node"])
                    self.assertNotIn("ai", ov)
                    self.assertNotIn("search", ov)
                    self.assertEqual((gp / "oom_score_adj").read_text().strip(), "-500")
                    self.assertEqual((bp / "oom_score_adj").read_text().strip(), "300")
                    self.assertEqual((dp / "oom_score_adj").read_text().strip(), "0")
                    self.assertEqual((cp / "oom_score_adj").read_text().strip(), "0")
                    paused_before = json.loads((state_dir / "gamemode-paused-units.json").read_text())
                    self.assertEqual([u["unit"] for u in paused_before["units"]], ["mios-whisper.service", "mios-cpu-node.service"])

                    self.assertEqual(self.helper.main(["start", *common]), 0)
                    self.assertEqual(json.loads((state_dir / "gamemode-paused-units.json").read_text())["units"], paused_before["units"])

                    self.assertEqual(self.helper.main(["end", *common]), 0)
                    self.assertTrue((state_dir / "gamemode.active").is_file())
                    for child in gp.iterdir():
                        child.unlink()
                    gp.rmdir()
                    self.assertEqual(self.helper.main(["end", *common]), 0)
                self.assertFalse(overlay.exists())
                self.assertFalse((state_dir / "gamemode.active").exists())
                self.assertFalse((state_dir / "gamemode-paused-units.json").exists())
                self.assertEqual((bp / "oom_score_adj").read_text().strip(), "0")
                self.assertIn("stop mios-whisper.service", calls)
                self.assertIn("stop mios-cpu-node.service", calls)
                for unit in ("k3s.service", "k3s-agent.service", "mios-k3s.service",
                             "mios-k3s-cluster-config.service", "mios-system-pod.service"):
                    self.assertFalse(any(call.endswith(f" {unit}") for call in calls), unit)
                self.assertNotIn("stop mios-guacd.service", calls)
                self.assertIn("start mios-whisper.service", calls)
                self.assertNotIn("start mios-cpu-node.service", calls)
                st = json.loads((state_dir / "gamemode-status.json").read_text())
                self.assertFalse(st["active"])
                self.assertEqual(st["restored_units"], ["mios-whisper.service"])
                self.assertEqual(st["skipped_unhealthy_units"], ["mios-cpu-node.service"])
        finally:
            ok_srv.shutdown(); bad_srv.shutdown()
            ok_srv.server_close(); bad_srv.server_close()


if __name__ == "__main__":
    unittest.main()
