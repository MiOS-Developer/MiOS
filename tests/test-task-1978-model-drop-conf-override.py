#!/usr/bin/env python3
"""Task 1978: every shipped systemd drop-in fragment is declared in the SSOT.

System drop-ins are `[units."<unit>.d/<n>.conf".*]`, user ones
`[user_units."<unit>.d/<n>.conf".*]`; each must also render byte-identical
(mios-unit-gen --render) when the binary is on PATH.
"""
import pathlib
import shutil
import subprocess
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
BASES = {"units": ROOT / "usr/lib/systemd/system", "user_units": ROOT / "usr/lib/systemd/user"}


def shipped(base):
    return {str(p.relative_to(base)) for p in base.glob("*.d/*.conf")}


def declared(doc, table):
    return {k for k in doc.get(table, {}) if ".d/" in k}


def undeclared(doc, files_by_table):
    return {t: sorted(files - declared(doc, t)) for t, files in files_by_table.items()}


class DropinSsot(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.doc = tomllib.loads(SSOT.read_text())
        cls.files = {t: shipped(b) for t, b in BASES.items()}

    def test_every_fragment_declared(self):
        self.assertEqual(undeclared(self.doc, self.files), {"units": [], "user_units": []})

    def test_declared_fragments_have_files(self):
        for t, base in BASES.items():
            self.assertEqual(sorted(declared(self.doc, t) - self.files[t]), [], t)

    def test_scope_dropins_present(self):
        self.assertIn("init.scope.d/10-oom-protect.conf", self.doc["units"])
        self.assertIn("tmux-spawn-.scope.d/10-mios-oom.conf", self.doc["user_units"])

    def test_negative_undeclared_fragment_detected(self):
        files = {t: set(f) for t, f in self.files.items()}
        files["units"].add("ghost.service.d/99-ghost.conf")
        self.assertEqual(undeclared(self.doc, files)["units"], ["ghost.service.d/99-ghost.conf"])

    @unittest.skipUnless(shutil.which("mios-unit-gen"), "mios-unit-gen not installed")
    def test_scope_dropins_render_byte_identical(self):
        for unit, flag, base in (
            ("init.scope.d/10-oom-protect.conf", [], BASES["units"]),
            ("tmux-spawn-.scope.d/10-mios-oom.conf", ["--user"], BASES["user_units"]),
        ):
            out = subprocess.run(["mios-unit-gen", "--render", unit, *flag], cwd=ROOT,
                                 capture_output=True, text=True, check=True).stdout
            self.assertEqual(out, (base / unit).read_text(), unit)

    def test_negative_wrong_value_would_differ(self):
        self.assertNotEqual(self.doc["units"]["init.scope.d/10-oom-protect.conf"]["Scope"]["OOMScoreAdjust"], "0")


if __name__ == "__main__":
    unittest.main()
