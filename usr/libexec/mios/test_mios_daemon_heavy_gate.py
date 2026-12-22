#!/usr/bin/env python3
# AI-hint: Runs mios-daemon with stub commands to prove it never enables or starts the gated heavy lane: it only reads SSOT [ai].heavy_engine (a declared [containers.mios-llm-heavy.engine.*] name) and logs a hint.
# AI-doc: usr/share/doc/mios/manual/mios.md
"""The daemon's heavy-lane hint at start-up follows the settings and changes nothing."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
DAEMON = ["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-daemon"]
ENGINES = ("auto", "llamacpp", "llamacpp-vulkan", "vllm", "sglang")
DECLARED = "[containers.mios-llm-heavy.engine]\nselect = 'ai.heavy_engine'\n" + "".join(
    f"[containers.mios-llm-heavy.engine.{name}.Container]\n" for name in ENGINES)
PROBE = "nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits"
ASK = "systemctl is-enabled --quiet mios-llm-heavy.service"


class HeavyLane(unittest.TestCase):
    def start(self, settings, vram=24576, enabled=False):
        """Start and stop the daemon on `settings`; the commands it ran, and whether it gave the hint."""
        with tempfile.TemporaryDirectory() as made:
            work = Path(made)
            (work / "bin").mkdir()
            for name, action in (("nvidia-smi", f"echo {vram}"), ("journalctl", "exit 0"),
                                 ("systemctl", f"exit {0 if enabled else 1}")):
                stub = work / "bin" / name
                log = "" if name == "journalctl" else f'echo "{name} $*" >> {work}/calls\n'
                stub.write_text(f"#!/bin/sh\n{log}{action}\n")
                stub.chmod(0o755)
            (work / "calls").touch()
            (work / "mios.toml").write_text(settings)
            before = set(work.rglob("*"))
            env = {"PATH": f"{work}/bin:/usr/bin:/bin", "HOME": made, "MIOS_TOML": f"{work}/mios.toml",
                   "MIOS_HOST_TOML": f"{work}/none", "MIOS_USER_TOML": f"{work}/none",
                   "MIOS_DAEMON_STATE_DIR": f"{work}/state", "MIOS_DAEMON_CRON_TOML": f"{work}/none",
                   "MIOS_DAEMON_AGENT_PORT": "0",
                   **{k: v for k, v in os.environ.items() if k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}}
            daemon = subprocess.Popen(DAEMON, env=env, stderr=subprocess.PIPE, text=True)
            said = []
            try:
                for line in daemon.stderr:
                    said.append(line)
                    if "starting:" in line:
                        break
                else:
                    if daemon.wait() == 127:
                        self.skipTest("".join(said).strip())
                    self.fail("the daemon did not start: " + "".join(said))
                calls = (work / "calls").read_text().splitlines()
            finally:
                daemon.terminate()
                daemon.communicate(timeout=20)
            made_files = {str(p.relative_to(work)) for p in set(work.rglob("*")) - before}
            self.assertLessEqual(made_files, {"state", "state/state.json"})
        return calls, any("mios-llm-heavy.service is not enabled" in line for line in said)

    def test_no_selected_engine_probes_nothing(self):
        for name, settings in (
            ("empty engine", "[ai]\nheavy_engine = ''\n" + DECLARED),
            ("no [ai] table", DECLARED),
            ("undeclared engine", "[ai]\nheavy_engine = 'tensorrt'\n" + DECLARED),
            ("no engine tables", "[ai]\nheavy_engine = 'vllm'\n"),
            ("unreadable settings", "[ai\nheavy_engine = 'auto'\n" + DECLARED),
            ("only an engine's own enable", "[ai.vllm]\nenable = true\n[ai.sglang]\nenable = true\n" + DECLARED),
        ):
            with self.subTest(name):
                self.assertEqual(self.start(settings), ([], False))

    def test_a_selected_engine_only_gets_a_hint(self):
        for engine in ENGINES:
            for enabled in (False, True):
                with self.subTest(engine, enabled=enabled):
                    settings = f"[ai]\nheavy_engine = '{engine}'\n" + DECLARED
                    self.assertEqual(self.start(settings, enabled=enabled), ([PROBE, ASK], not enabled))

    def test_a_small_gpu_gets_no_unit_query(self):
        settings = "[ai]\nheavy_engine = 'auto'\n" + DECLARED
        self.assertEqual(self.start(settings, vram=4096), ([PROBE], False))


if __name__ == "__main__":
    unittest.main()
