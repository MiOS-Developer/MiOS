#!/usr/bin/env python3
# AI-hint: task_1007: every agent-pipe module belongs to exactly one plane in mios.toml.
"""task_1007: every agent-pipe module belongs to exactly one plane in mios.toml."""
import sys, unittest, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
PLANES = {"routing", "dispatch", "memory", "tools", "transport", "runtime"}


def load():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)["agent_pipe"].get("planes", {})


def modules():
    mods = {p.stem for p in PIPE.glob("*.py") if not p.name.startswith("test_")}
    mods |= {p.name for p in PIPE.iterdir() if p.is_dir() and (p / "__init__.py").exists()}
    return mods


def owners(planes):
    seen = {}
    for plane, mods in planes.items():
        for m in mods:
            seen.setdefault(m, []).append(plane)
    return seen


class Planes(unittest.TestCase):
    def test_plane_names(self):
        self.assertEqual(set(load()), PLANES)

    def test_every_module_assigned_once(self):
        seen = owners(load())
        self.assertEqual(sorted(modules() - set(seen)), [], "module without a plane")
        self.assertEqual(sorted(set(seen) - modules()), [], "plane names a missing module")
        self.assertEqual({m: p for m, p in seen.items() if len(p) > 1}, {})

    def test_negative_controls(self):
        planes = {k: list(v) for k, v in load().items()}
        planes["routing"].remove("mios_router")
        self.assertIn("mios_router", modules() - set(owners(planes)))
        planes["tools"].append("mios_mcp_transport")
        self.assertEqual(len(owners(planes)["mios_mcp_transport"]), 2)
        planes["memory"].append("mios_nonexistent")
        self.assertIn("mios_nonexistent", set(owners(planes)) - modules())


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
