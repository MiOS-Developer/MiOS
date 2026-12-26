#!/usr/bin/env python3
# AI-hint: Runs automation/45-firewall.sh over a real miosd: the shipped container isolation matrix passes the bake, one that names an unknown port or mode fails it, and a missing miosd fails it.
# AI-doc: usr/share/doc/mios/manual/ch28-dynamic-network-and-firewall-management.md
from __future__ import annotations

import os
import subprocess
import tempfile
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_VENDOR = os.path.join(_ROOT, "usr/share/mios/mios.toml")
_BINS = [os.path.join(_ROOT, "src/mios-rs/target", d, "miosd") for d in ("release", "debug")]
_MIOSD = next((b for b in [os.environ.get("MIOS_MIOSD_BIN", ""), *_BINS, "/usr/bin/miosd"] if os.access(b, os.X_OK)), None)
_MODE = 'mode     = "observe"'


@unittest.skipUnless(_MIOSD, "miosd is not built (cargo build -p miosd)")
class TestBakeStep(unittest.TestCase):
    def bake(self, old: str = "", new: str = "", miosd: str | None = None):
        with open(_VENDOR, encoding="utf-8") as fh:
            text = fh.read()
        if old:
            self.assertEqual(1, text.count(old))
            text = text.replace(old, new)
        with tempfile.TemporaryDirectory(prefix="mios-fw-bake-") as root:
            os.makedirs(os.path.join(root, "usr/share/mios"))
            with open(os.path.join(root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
                fh.write(text)
            env = {"PATH": "/usr/bin:/bin", "HOME": root, "MIOS_ROOT": root,
                   "MIOS_VENDOR_TOML": os.path.join(root, "usr/share/mios/mios.toml"), "MIOS_MIOSD_BIN": miosd or _MIOSD}
            return subprocess.run(["bash", os.path.join(_ROOT, "automation/45-firewall.sh")],
                                  env=env, capture_output=True, text=True, timeout=60)

    def test_the_shipped_matrix_passes(self):
        r = self.bake()
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("Container isolation rules verified", r.stdout + r.stderr)

    def test_a_bad_matrix_fails_the_bake(self):
        for old, new, said in ((_MODE, 'mode = "on"', "observe"),
                               ('["searxng", "searxng_internal"]', '["fixture_undeclared"]', "fixture_undeclared")):
            with self.subTest(new=new):
                r = self.bake(old, new)
                self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
                self.assertIn(said, r.stderr)

    def test_malformed_or_missing_ssot_fails_closed(self):
        """FIREWALL-01 (#978): malformed TOML or missing SSOT must fail the bake closed."""
        with tempfile.TemporaryDirectory(prefix="mios-fw-malformed-") as root:
            os.makedirs(os.path.join(root, "usr/share/mios"))
            bad_toml = os.path.join(root, "usr/share/mios/mios.toml")
            with open(bad_toml, "w", encoding="utf-8") as fh:
                fh.write("[network.firewall.container_matrix\nrules = [\n")
            env = {
                "PATH": "/usr/bin:/bin",
                "HOME": root,
                "MIOS_ROOT": root,
                "MIOS_VENDOR_TOML": bad_toml,
                "MIOS_MIOSD_BIN": _MIOSD,
            }
            r = subprocess.run(
                ["bash", os.path.join(_ROOT, "automation/45-firewall.sh")],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(0, r.returncode, "malformed SSOT must fail closed")

            os.remove(bad_toml)
            r_missing = subprocess.run(
                ["bash", os.path.join(_ROOT, "automation/45-firewall.sh")],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(0, r_missing.returncode, "missing SSOT must fail closed")


if __name__ == "__main__":
    unittest.main()
