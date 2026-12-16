#!/usr/bin/env python3
# AI-hint: Proves mios-agent-pipe's llama.cpp no-tool-choice lane hint follows the derived iGPU port at the default and through a layered override during stage-34 rendering.
# AI-related: usr/lib/systemd/system/mios-agent-pipe.service, usr/share/mios/mios.toml, automation/34-render-quadlets.sh
"""Focused stage-34 regression for the agent-pipe llama.cpp lane hint."""
from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


def renderer() -> str | None:
    candidates = (
        os.environ.get("MIOS_RENDER_QUADLETS_BIN", ""),
        str(ROOT / "tools/native/target/release/mios-render-quadlets"),
        str(ROOT / "tools/native/target/debug/mios-render-quadlets"),
        "/usr/libexec/mios/mios-render-quadlets",
        shutil.which("mios-render-quadlets") or "",
    )
    return next((path for path in candidates if path and os.access(path, os.X_OK)), None)


class TestAgentPipeLaneHintRender(unittest.TestCase):
    def render_hint(self, override: tuple[int, int] | None) -> str:
        binary = renderer()
        self.assertIsNotNone(binary, "build mios-render-quadlets before running this regression")
        with tempfile.TemporaryDirectory(prefix="mios-agent-pipe-hint-") as tmp:
            root = Path(tmp)
            unit = root / "usr/lib/systemd/system/mios-agent-pipe.service"
            unit.parent.mkdir(parents=True)
            shutil.copy2(ROOT / "usr/lib/systemd/system/mios-agent-pipe.service", unit)
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True)
            shutil.copy2(ROOT / "usr/share/mios/mios.toml", vendor)
            if override is not None:
                host = root / "etc/mios/mios.toml"
                host.parent.mkdir(parents=True)
                host.write_text(
                    "[ports.categories.inference.pinned]\n"
                    f"igpu = {override[0]}\n"
                    f"win_llm_light = {override[1]}\n",
                    encoding="utf-8",
                )

            env = {key: value for key, value in os.environ.items() if not key.startswith("MIOS_")}
            env["HOME"] = tmp
            result = subprocess.run(
                [binary, "--root", str(root)], env=env, capture_output=True, text=True, check=False
            )
            self.assertEqual(0, result.returncode, result.stdout + result.stderr)
            rendered = unit.read_text(encoding="utf-8")
            expected_igpu, expected_light = override if override is not None else (11436, 11450)
            self.assertIn(f"Environment=MIOS_NO_TOOL_CHOICE_HINTS={expected_igpu}\n", rendered)
            self.assertIn(
                f"Environment=MIOS_KV_PAGING_HINTS={expected_igpu},{expected_light}\n", rendered
            )
            self.assertNotIn("${MIOS_PORTS_", rendered)
            return rendered

    def test_default_lane_hint_renders_from_port_registry(self):
        self.render_hint(None)

    def test_layered_igpu_port_override_moves_lane_hint(self):
        self.render_hint((18436, 18450))


if __name__ == "__main__":
    unittest.main()
