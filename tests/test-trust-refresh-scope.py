#!/usr/bin/env python3
"""Exercise only mios-pull's extracted trust function, with every command replaced by a private stub."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class PullTrustScope(unittest.TestCase):
    def test_refresh_uses_only_the_trust_api_then_official_database_update(self):
        source = (ROOT / "usr/bin/mios-pull").read_text()
        body = re.search(r"^trust_new_programs\(\) \{.*?^\}", source, re.M | re.S).group()
        with tempfile.TemporaryDirectory(prefix="mios-trust-scope-") as tmp:
            root = Path(tmp)
            log = root / "calls"
            for name in ("systemctl", "miosd", "fapolicyd-cli", "mios-unit-presets"):
                stub = root / name
                stub.write_text('#!/bin/bash\nprintf "%s\\n" "' + name + ' $*" >>"$CONTROL_LOG"\n')
                stub.chmod(0o755)
            for name in ("miosd", "mios-unit-presets"):
                body = body.replace("/usr/libexec/mios/" + name, str(root / name))
            fixture = root / "function.sh"
            fixture.write_text('NS=""\nwarn() { printf "%s\\n" "$*" >&2; }\n' + body + "\ntrust_new_programs\n")
            done = subprocess.run([shutil.which("bash"), str(fixture)],
                                  env={"PATH": str(root), "CONTROL_LOG": str(log)},
                                  capture_output=True, text=True, timeout=5)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(log.read_text().splitlines(), [
                "systemctl -q is-active fapolicyd.service",
                "miosd harden --refresh-trust-only",
                "fapolicyd-cli --update",
                "mios-unit-presets --help",
            ])


class BuildFolder(unittest.TestCase):
    def test_only_the_owner_runs_programs_and_only_from_the_build_folder(self):
        ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        folder = ssot["paths"]["build_dir"]
        rules = [r for r in (ROOT / "etc/fapolicyd/fapolicyd.rules").read_text().splitlines() if r and r[0] != "#"]
        mine = f"allow perm=execute uid=1000 : dir={folder}/"
        self.assertEqual([r for r in rules if folder in r], [mine])
        self.assertLess(rules.index(mine), rules.index("deny_audit perm=execute all : all"))
        # Nobody else may write there.
        self.assertIn(f"d {folder} 0755 1000 1000 -\n", (ROOT / "usr/lib/tmpfiles.d/50-mios.conf").read_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
