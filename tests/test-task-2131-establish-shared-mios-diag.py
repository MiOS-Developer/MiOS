#!/usr/bin/env python3
"""Task 2131: the shared mios-diag crate exists, is a workspace member, exports
the Result alias + span-carrying TOML helper, and is consumed by a verb."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "tools" / "native"


def read(p):
    try:
        return p.read_text(encoding="utf-8")
    except OSError:
        return ""


def member_listed(cargo_toml, name):
    return re.search(r'^\s*"%s",\s*$' % re.escape(name), cargo_toml, re.M) is not None


def has_dep(manifest, name):
    return re.search(r"^%s\s*(=|\.workspace)" % re.escape(name), manifest, re.M) is not None


class MiosDiag(unittest.TestCase):
    def test_crate_manifest_deps(self):
        m = read(NATIVE / "mios-diag" / "Cargo.toml")
        self.assertIn('name = "mios-diag"', m)
        for d in ("thiserror", "miette"):
            self.assertTrue(has_dep(m, d), d)

    def test_exports(self):
        s = read(NATIVE / "mios-diag" / "src" / "lib.rs")
        self.assertIn("pub type Result<T>", s)
        self.assertRegex(s, r"pub fn toml_error\(")
        self.assertRegex(s, r"pub enum DiagError")
        self.assertIn("derive(Debug, Error, Diagnostic)", s)

    def test_byte_offsets_not_chars(self):
        s = read(NATIVE / "mios-diag" / "src" / "lib.rs")
        self.assertIn("is_char_boundary", s)
        self.assertNotIn(".chars().count()", s)

    def test_workspace_member(self):
        self.assertTrue(member_listed(read(NATIVE / "Cargo.toml"), "mios-diag"))

    def test_consumed_by_a_verb(self):
        consumers = [
            d.name for d in NATIVE.iterdir()
            if d.name != "mios-diag" and "mios-diag" in read(d / "Cargo.toml")
            and "mios_diag::" in "".join(read(f) for f in (d / "src").glob("*.rs"))
        ]
        self.assertTrue(consumers, "no crate uses mios-diag")

    # negative controls: the checkers reject broken inputs
    def test_negative_member_missing(self):
        self.assertFalse(member_listed('members = [\n    "mios-task",\n]', "mios-diag"))

    def test_negative_dep_missing(self):
        self.assertFalse(has_dep('[dependencies]\ntoml.workspace = true\n', "miette"))


if __name__ == "__main__":
    unittest.main()
