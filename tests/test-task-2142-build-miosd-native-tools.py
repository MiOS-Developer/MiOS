#!/usr/bin/env python3
"""Task 2142: native binaries build with cargo-auditable (embedded dependency manifest)."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def policy(text):
    return tomllib.loads(text)["build"]["native"]["linux"]


def build_uses_auditable(lib_rs):
    """True when the `build` verb gets the `auditable` subcommand, gated on the policy flag."""
    return bool(re.search(
        r'verb == "build" && policy\.auditable\s*\{\s*cmd\.arg\("auditable"\)', lib_rs))


def containerfile_ok(text):
    return ("cargo install --locked cargo-auditable" in text
            and "55-native-build.sh" in text
            and re.search(r'cargo-auditable.*binaries\.tsv', text.replace("\\\n", " ")) is not None)


class AuditableBuild(unittest.TestCase):
    def setUp(self):
        self.toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.lib = (ROOT / "src/mios-rs/mios-build/src/lib.rs").read_text()
        self.cf = (ROOT / "Containerfile").read_text()

    def test_ssot_enables_auditable(self):
        self.assertIs(policy(self.toml).get("auditable"), True)

    def test_ssot_negative(self):
        off = self.toml.replace("auditable = true", "auditable = false", 1)
        self.assertIsNot(policy(off).get("auditable"), True)

    def test_builder_wires_flag(self):
        self.assertTrue(build_uses_auditable(self.lib))
        self.assertIn("pub auditable: bool", self.lib)

    def test_builder_negative(self):
        self.assertFalse(build_uses_auditable(self.lib.replace("policy.auditable", "false")))
        # clippy must not go through `cargo auditable`
        self.assertNotIn('verb == "clippy" && policy.auditable', self.lib)

    def test_containerfile(self):
        self.assertTrue(containerfile_ok(self.cf))

    def test_containerfile_negative(self):
        self.assertFalse(containerfile_ok(self.cf.replace("cargo install --locked cargo-auditable", "true")))


if __name__ == "__main__":
    unittest.main()
