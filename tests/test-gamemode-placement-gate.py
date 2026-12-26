#!/usr/bin/env python3
# AI-hint: GameMode offload waits for a mapped-game placement stamp, restores only after game processes exit, skips cache reclaim under zram pressure, preserves Discord/ChatGPT, and never stops K3s or voting-member control-plane units.
# AI-related: usr/libexec/mios/mios-gamemode-helper, usr/libexec/mios/mios-gamemode-watch, usr/share/mios/mios.toml [gaming.offload]
"""Placement and exit gates for GameMode offload."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
HELPER_PATH = ROOT / "usr/libexec/mios/mios-gamemode-helper"
WATCH_PATH = ROOT / "usr/libexec/mios/mios-gamemode-watch"


def _load(name: str, path: Path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _proc(root: Path, pid: int, comm: str, cgroup: str, cmdline: bytes) -> Path:
    d = root / str(pid)
    d.mkdir()
    (d / "comm").write_text(comm + "\n", encoding="utf-8")
    (d / "cgroup").write_text(cgroup + "\n", encoding="utf-8")
    (d / "cmdline").write_bytes(cmdline)
    (d / "oom_score_adj").write_text("0\n", encoding="utf-8")
    (d / "stat").write_text(f"{pid} ({comm}) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0\n")
    return d


class TestGamemodePlacementGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.helper = _load("mios_gamemode_helper_gate", HELPER_PATH)
        cls.watch = _load("mios_gamemode_watch_gate", WATCH_PATH)
        with (ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            cls.ssot = tomllib.load(fh)

    def test_ssot_requires_placement_and_preserves_chat_apps(self):
        cfg = self.ssot["gaming"]["offload"]
        self.assertTrue(cfg["require_placement"])
        self.assertEqual(cfg["placed_stamp"], "/run/mios-power/gamemode.placed")
        preserved = {n.lower() for n in cfg["preserved_process_names"]}
        self.assertIn("discord", preserved)
        self.assertIn("chatgpt", preserved)
        for banned in ("discord", "chatgpt", "vesktop"):
            self.assertNotIn(banned, {n.lower() for n in cfg["bg_process_names"]})
        for unit in cfg["quiesce_system_units"]:
            self.assertFalse(self.helper.is_protected_unit(unit), unit)
        for must in (
            "k3s.service", "k3s-agent.service", "mios-k3s.service",
            "mios-k3s-cluster-config.service", "mios-system-pod.service",
        ):
            self.assertTrue(self.helper.is_protected_unit(must), must)

    def test_watch_requires_a_mapped_game_window_before_start(self):
        src = WATCH_PATH.read_text(encoding="utf-8")
        self.assertIn("mapped_game_window", src)
        self.assertIn("write_placed_stamp", src)
        self.assertIn('c.get("mapped") is True', src)
        self.assertIn("stamp.is_file()", src)
        self.assertNotIn("clear_placed_stamp()", src.split("if current:")[-1])
        self.assertNotIn("EVIOCGRAB", src)

    def test_start_without_placement_does_not_offload_and_end_needs_exit(self):
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            state_dir = tdir / "state"
            overlay = tdir / "overlay.toml"
            mesh = tdir / "mesh.toml"
            mesh.write_text("", encoding="utf-8")
            proc = tdir / "proc"
            proc.mkdir()
            (proc / "meminfo").write_text(
                "MemTotal: 14000000 kB\nMemAvailable: 3100000 kB\nSwapTotal: 7000000 kB\nSwapFree: 500000 kB\n",
                encoding="utf-8",
            )
            game = _proc(
                proc, 1111, "forzahorizon6.e",
                "0::/user.slice/user-1000.slice/app.slice/app-steam-app2483190-1111.scope",
                b"forzahorizon6.e\x00",
            )
            discord = _proc(proc, 3333, "discord", "0::/user.slice/session-2.scope", b"/usr/bin/discord\x00")
            fake_root = tdir / "root"
            (fake_root / "etc/mios").mkdir(parents=True)
            (fake_root / "etc/mios/mios.toml").write_text(
                '[gaming.offload]\nquiesce_system_units = ["mios-whisper.service","k3s.service"]\n'
                "drop_caches = true\ncompact_memory = true\nprobe_timeout_s = 0.2\n",
                encoding="utf-8",
            )
            calls: list[str] = []

            def fake_systemctl(_bin, args, timeout_s=15.0):
                calls.append(" ".join(args))
                if args[:1] == ["show"]:
                    unit = args[-1]
                    if unit == "mios-whisper.service":
                        out = "LoadState=loaded\nActiveState=active\nSubState=running\n"
                    elif unit == "k3s.service":
                        out = "LoadState=loaded\nActiveState=active\nSubState=running\n"
                    else:
                        out = "LoadState=not-found\nActiveState=inactive\nSubState=dead\n"
                    return subprocess.CompletedProcess([_bin, *args], 0, out, "")
                return subprocess.CompletedProcess([_bin, *args], 0, "", "")

            common = [
                "--root", str(fake_root), "--proc-root", str(proc),
                "--state-dir", str(state_dir), "--overlay-path", str(overlay),
                "--mesh-lanes-path", str(mesh),
            ]
            with mock.patch.object(self.helper, "_systemctl", side_effect=fake_systemctl):
                self.assertEqual(self.helper.main(["start", *common]), 0)
                self.assertFalse((state_dir / "gamemode.active").exists())
                self.assertNotIn("stop mios-whisper.service", calls)
                status = json.loads((state_dir / "gamemode-status.json").read_text())
                self.assertTrue(status["pending_placement"])

                (state_dir / "gamemode.placed").write_text('{"placed": true}\n', encoding="utf-8")
                self.assertEqual(self.helper.main(["start", *common]), 0)
                self.assertTrue((state_dir / "gamemode.active").is_file())
                self.assertIn("stop mios-whisper.service", calls)
                self.assertFalse(any(c.endswith(" k3s.service") for c in calls))
                self.assertEqual(discord.joinpath("oom_score_adj").read_text().strip(), "0")
                started = json.loads((state_dir / "gamemode-status.json").read_text())
                self.assertTrue(started["reclaim"]["skipped_zram_pressure"])
                self.assertFalse(started["reclaim"]["drop_caches"])

                self.assertEqual(self.helper.main(["end", *common]), 0)
                self.assertTrue((state_dir / "gamemode.active").is_file())
                ended_early = json.loads((state_dir / "gamemode-status.json").read_text())
                self.assertTrue(ended_early["pending_exit"])

                for child in game.iterdir():
                    child.unlink()
                game.rmdir()
                self.assertEqual(self.helper.main(["end", *common]), 0)
                self.assertFalse((state_dir / "gamemode.active").exists())
                self.assertIn("start mios-whisper.service", calls)

    def test_k3s_protection_does_not_mask_or_cordon(self):
        helper = HELPER_PATH.read_text(encoding="utf-8")
        watch = WATCH_PATH.read_text(encoding="utf-8")
        for text in (helper, watch):
            for needle in ("kubectl cordon", "kubectl drain", "etcdctl", "mask k3s", "systemctl mask"):
                self.assertNotIn(needle, text)


if __name__ == "__main__":
    unittest.main()
