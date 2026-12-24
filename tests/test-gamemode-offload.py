#!/usr/bin/env python3
# AI-hint: Unit tests for MiOS GameMode offload overlay probing, idempotent unit quiesce/restore, protected-unit guardrails, OOM adjustment classification, gamemode.ini, and polkit rules.
# AI-related: usr/libexec/mios/mios-gamemode-helper, usr/libexec/mios/mios-gamemode, etc/gamemode.ini, usr/share/polkit-1/rules.d/50-mios-gamemode.rules, usr/share/mios/mios.toml
"""Tests for GameMode RAM reclamation and verified mesh offload."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import tomllib
import unittest

ROOT = Path(__file__).resolve().parent.parent
MIOSD = ROOT / "tools/lib/miosd.sh"


# Answers `show UNIT` from units/UNIT beside it and logs every call.
SYSTEMCTL = """#!/bin/sh
echo "$*" >> "$0.calls"
[ "$1" = show ] || exit 0
for unit; do :; done
cat "${0%/*}/units/$unit" 2>/dev/null || printf 'LoadState=not-found\\nActiveState=inactive\\nSubState=dead\\n'
"""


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
        with (ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            cls.ssot = tomllib.load(fh)

    def helper(self, args: list[str]) -> int:
        done = subprocess.run([str(MIOSD), "mios-gamemode-helper", *args], capture_output=True, text=True)
        if done.returncode == 127:
            self.skipTest(done.stderr.strip())
        self.assertEqual(done.stderr, "")
        return done.returncode

    def stub_systemctl(self, folder: Path, states: dict[str, tuple[str, str, str]]) -> Path:
        (folder / "units").mkdir()
        for unit, (load, active, sub) in states.items():
            (folder / "units" / unit).write_text(f"LoadState={load}\nActiveState={active}\nSubState={sub}\n")
        stub = folder / "systemctl"
        stub.write_text(SYSTEMCTL)
        stub.chmod(0o755)
        return stub

    def test_ssot_table_has_no_protected_units(self):
        cfg = self.ssot["gaming"]["offload"]
        self.assertTrue(cfg["enabled"])
        self.assertEqual(cfg["overlay_path"], "/etc/mios/mios.d/98-gamemode-offload.toml")
        protected = [
            "k3s.service", "k3s-agent.service", "mios-k3s.service",
            "mios-k3s-cluster-config.service", "mios-system-pod.service",
            "tailscaled.service", "sshd.service", "NetworkManager.service",
            "mios-login-db.service", "mios-pgvector.service", "mios-agent-pipe.service",
            "greetd.service", "mios-inputd.service", "pipewire.service",
            "wireplumber.service", "mios-shell.service", "mios-framerate.service",
        ]
        units = [*cfg["quiesce_system_units"], *protected]
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            systemctl = self.stub_systemctl(tdir, {unit: ("loaded", "active", "running") for unit in units})
            (tdir / "etc/mios").mkdir(parents=True)
            (tdir / "etc/mios/mios.toml").write_text(f"[gaming.offload]\nquiesce_system_units = {json.dumps(units)}\n")
            self.assertEqual(self.helper([
                "start", "--dry-run", "--root", tmp, "--proc-root", f"{tmp}/proc", "--state-dir", f"{tmp}/state",
                "--overlay-path", f"{tmp}/overlay.toml", "--mesh-lanes-path", f"{tmp}/mesh.toml", "--systemctl", str(systemctl),
            ]), 0)
            status = json.loads((tdir / "state/gamemode-status.json").read_text())
        self.assertEqual(status["skipped_protected"], protected)
        self.assertEqual([u["unit"] for u in status["paused_units"]], cfg["quiesce_system_units"])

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

                systemctl = self.stub_systemctl(tdir, {
                    "mios-whisper.service": ("loaded", "active", "running"),
                    "mios-cpu-node.service": ("loaded", "activating", "auto-restart"),
                    "mios-guacd.service": ("loaded", "failed", "failed"),
                    "k3s.service": ("loaded", "active", "running"),
                    "k3s-agent.service": ("loaded", "active", "running"),
                    "mios-k3s.service": ("loaded", "active", "running"),
                    "mios-k3s-cluster-config.service": ("loaded", "activating", "start"),
                    "mios-system-pod.service": ("loaded", "active", "running"),
                })
                fake_root = tdir / "root"
                (fake_root / "etc/mios").mkdir(parents=True)
                (fake_root / "etc/mios/mios.toml").write_text(
                    '[gaming.offload]\nquiesce_system_units = ["mios-whisper.service","mios-cpu-node.service","mios-guacd.service","k3s.service","k3s-agent.service","mios-k3s.service","mios-k3s-cluster-config.service","mios-system-pod.service"]\ndrop_caches = false\ncompact_memory = false\nprobe_timeout_s = 1.0\n'
                )
                common = ["--root", str(fake_root), "--proc-root", str(proc), "--state-dir", str(state_dir), "--overlay-path", str(overlay), "--mesh-lanes-path", str(mesh), "--systemctl", str(systemctl)]

                self.assertEqual(self.helper(["start", *common]), 0)
                self.assertTrue((state_dir / "gamemode.active").is_file())
                with overlay.open("rb") as fh:
                    ov = tomllib.load(fh)
                self.assertEqual(list(ov["nodes"].keys()), ["ok-node"])
                self.assertNotIn("ai", ov)
                self.assertNotIn("search", ov)
                self.assertEqual((gp / "oom_score_adj").read_text().strip(), "-500")
                self.assertEqual((bp / "oom_score_adj").read_text().strip(), "300")
                paused_before = json.loads((state_dir / "gamemode-paused-units.json").read_text())
                self.assertEqual([u["unit"] for u in paused_before["units"]], ["mios-whisper.service", "mios-cpu-node.service"])

                self.assertEqual(self.helper(["start", *common]), 0)
                self.assertEqual(json.loads((state_dir / "gamemode-paused-units.json").read_text())["units"], paused_before["units"])

                self.assertEqual(self.helper(["end", *common]), 0)
                self.assertFalse(overlay.exists())
                self.assertFalse((state_dir / "gamemode.active").exists())
                self.assertFalse((state_dir / "gamemode-paused-units.json").exists())
                self.assertEqual((bp / "oom_score_adj").read_text().strip(), "0")
                calls = Path(f"{systemctl}.calls").read_text().splitlines()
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
