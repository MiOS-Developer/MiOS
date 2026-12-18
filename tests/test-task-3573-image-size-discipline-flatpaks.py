#!/usr/bin/env python3
"""task_3573: flatpaks ship via preinstall.d; the Rust toolchain is dev-profile only."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def check(t):
    """Return a list of violations for a parsed SSOT."""
    v = []
    fp = t.get("flatpak", {})
    if fp.get("delivery") != "preinstall.d":
        v.append("flatpak.delivery must be preinstall.d")
    d = fp.get("preinstall_dir", "")
    if not d.startswith("/usr/share/flatpak/preinstall.d") or d.startswith("/var"):
        v.append("flatpak.preinstall_dir must be under /usr/share/flatpak/preinstall.d")
    try:
        major, minor = (int(x) for x in str(fp.get("min_flatpak", "0")).split(".")[:2])
        if (major, minor) < (1, 17):
            v.append("flatpak.min_flatpak below 1.17")
    except ValueError:
        v.append("flatpak.min_flatpak unparsable")
    tc = t.get("build", {}).get("toolchain", {})
    profs = tc.get("profiles")
    if profs != ["dev"]:
        v.append("build.toolchain.profiles must be exactly ['dev'] (toolchain/cargo only in dev)")
    return v


class Task3573(unittest.TestCase):
    def setUp(self):
        self.t = tomllib.loads(TOML.read_text())

    def test_ssot_passes(self):
        self.assertEqual(check(self.t), [])

    def test_negative_bake_into_var(self):
        t = tomllib.loads(TOML.read_text())
        t["flatpak"]["delivery"] = "bake"
        t["flatpak"]["preinstall_dir"] = "/var/lib/flatpak"
        self.assertEqual(len(check(t)), 2)

    def test_negative_old_flatpak(self):
        t = tomllib.loads(TOML.read_text())
        t["flatpak"]["min_flatpak"] = "1.16"
        self.assertTrue(check(t))

    def test_negative_toolchain_in_core(self):
        t = tomllib.loads(TOML.read_text())
        t["build"]["toolchain"]["profiles"] = ["dev", "core"]
        self.assertTrue(any("toolchain" in x for x in check(t)))
        del t["build"]["toolchain"]["profiles"]
        self.assertTrue(check(t))


if __name__ == "__main__":
    unittest.main()
