#!/usr/bin/env python3
"""task_1625: `miosd packages list|enabled` parity with the packages.sh awk helpers.

Static checks always run. The differential check runs when a built miosd is
found (MIOSD_BIN, or the lane target dir); it enumerates EVERY [packages.*]
section of usr/share/mios/mios.toml plus synthetic edge cases through both
resolvers (MIOS_PACKAGES_NATIVE=0 = awk, =1 = binary).
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

try:
    import tomllib
except ImportError:  # pragma: no cover
    tomllib = None

ROOT = Path(__file__).resolve().parent.parent
PKG_SH = ROOT / "automation/lib/packages.sh"
MAIN_RS = ROOT / "src/mios-rs/miosd/src/main.rs"
VENDOR = ROOT / "usr/share/mios/mios.toml"


def find_bin():
    cands = [os.environ.get("MIOSD_BIN", "")]
    for prof in ("debug", "release"):
        cands.append(f"/var/tmp/mios-lane-x570-t1625/target/{prof}/miosd")
    for c in cands:
        if c and os.access(c, os.X_OK):
            return c
    return None


def batch(sections, toml, native, binary, home):
    """One shell per mode (sourcing packages.sh is slow): {section: (pkgs_rc, sorted pkgs, enabled_rc)}."""
    env = {
        "PATH": os.environ["PATH"],
        "HOME": home,
        "MIOS_TOML": str(toml),
        "MIOS_PACKAGES_NATIVE": "1" if native else "0",
        "MIOSD_BIN": binary or "",
    }
    cmd = (
        f'source "{PKG_SH}" >/dev/null 2>&1; for s in {" ".join(sections)}; do '
        'p=$(get_packages "$s" 2>/dev/null); r=$?; _is_section_enabled "$s"; e=$?; '
        'printf "%s|%s|%s|%s\\n" "$s" "$r" "$e" "$p"; done'
    )
    r = subprocess.run(["bash", "-c", cmd], env=env, capture_output=True, text=True, timeout=1500)
    out = {}
    for line in r.stdout.splitlines():
        sec, rc, en, pk = line.split("|", 3)
        out[sec] = (int(rc), sorted(set(pk.split())), int(en))
    return out


class Static(unittest.TestCase):
    def test_subcommand_present(self):
        src = MAIN_RS.read_text()
        self.assertIn("Packages {", src)
        self.assertIn("fn run_packages(", src)
        self.assertIn("requires_sections", src)

    def test_shell_calls_binary_with_awk_fallback(self):
        sh = PKG_SH.read_text()
        self.assertIn("_miosd_packages list", sh)
        self.assertIn("_miosd_packages enabled", sh)
        self.assertIn("MIOS_PACKAGES_NATIVE", sh)
        # awk helpers stay as the fallback, and dnf stays shell
        self.assertIn("_get_pkgs_from_single_toml", sh)
        self.assertIn("_dnf_retry_exec", sh)

    def test_negative_unknown_action_is_rejected(self):
        # the shell must not treat a usage error (rc 2/64) as a native answer
        sh = PKG_SH.read_text()
        self.assertRegex(sh, re.compile(r"0\|1\|12\|13\) return 0"))


@unittest.skipUnless(find_bin() and tomllib, "built miosd not available")
class Differential(unittest.TestCase):
    def setUp(self):
        self.bin = find_bin()
        self.home = tempfile.mkdtemp(prefix="mios-pkg-home-")

    def compare(self, toml, sections):
        awk = batch(sections, toml, False, self.bin, self.home)
        nat = batch(sections, toml, True, self.bin, self.home)
        self.assertEqual(set(awk), set(sections))
        for sec in sections:
            self.assertEqual(awk[sec], nat[sec], f"[{sec}] diverges: awk={awk[sec]} native={nat[sec]}")
        return nat

    def test_every_vendor_section(self):
        sections = sorted(tomllib.loads(VENDOR.read_text()).get("packages", {}))
        self.assertGreater(len(sections), 30)
        self.compare(VENDOR, sections)

    def test_edge_cases(self):
        toml = Path(self.home) / "edge.toml"
        toml.write_text(
            '[packages.leaf]\npkgs = [\n  "a", "b", # c\n  "a",\n]\n\n'
            '[packages.root]\nrequires_sections = ["leaf"]\npkgs = ["r", "b"]\n\n'
            '[packages.off]\nenable = false\npkgs = ["x"]\n\n'
            '[packages.needs-off]\nrequires_sections = ["off"]\npkgs = ["y"]\n\n'
            '[packages.cyc-a]\nrequires_sections = ["cyc-b"]\npkgs = ["p"]\n\n'
            '[packages.cyc-b]\nrequires_sections = ["cyc-a"]\npkgs = ["q"]\n\n'
            '[packages.empty]\npkgs = []\n'
        )
        nat = self.compare(toml, ["leaf", "root", "off", "needs-off", "cyc-a", "empty", "absent"])
        self.assertEqual(nat["root"], (0, ["a", "b", "r"], 0))

    def test_negative_disabled_and_missing(self):
        toml = Path(self.home) / "neg.toml"
        toml.write_text('[packages.off]\nenable = false\npkgs = ["x"]\n[packages.n]\nrequires_sections = ["off"]\npkgs=["y"]\n')
        nat = batch(["off", "n"], toml, True, self.bin, self.home)
        self.assertEqual(nat["off"][2], 1)
        self.assertEqual(nat["n"][0], 1)
        # bad usage must fall back to awk, not report an answer
        r = subprocess.run([self.bin, "packages", "bogus", "x"], capture_output=True)
        self.assertEqual(r.returncode, 64)


if __name__ == "__main__":
    unittest.main()
