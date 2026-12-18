#!/usr/bin/env python3
"""task_2069: compiled-resolver ADR (0032) and the [migration] rollback contract."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ADR = ROOT / "usr/share/doc/mios/adr/0032-compiled-resolver-continuation-and-rollback-contract.md"
PIECES = ("alias-derivation.tsv", "figment", "proptest", "[migration]")
TOGGLES = ("use_rust_resolver_shell", "use_rust_resolver_powershell",
           "use_rust_resolver_python", "use_rust_resolver_install_env")


def adr_problems(text):
    bad = [p for p in PIECES if p not in text]
    for w in ("golden", "insta", "trycmd", "byte-identical"):
        if w not in text:
            bad.append(w)
    if not re.search(r"^status: accepted$", text, re.M):
        bad.append("status")
    return bad


def toggle_problems(migration):
    return [k for k in TOGGLES if not isinstance(migration.get(k), bool)]


class T(unittest.TestCase):
    def test_adr_records_four_pieces(self):
        self.assertTrue(ADR.is_file(), "ADR-0032 missing")
        self.assertEqual(adr_problems(ADR.read_text()), [])

    def test_adr_negative(self):
        self.assertIn("figment", adr_problems("alias-derivation.tsv proptest [migration] golden insta trycmd byte-identical\nstatus: accepted"))
        self.assertIn("status", adr_problems("alias-derivation.tsv figment proptest [migration] golden insta trycmd byte-identical"))

    def test_adr_indexed(self):
        self.assertIn("0032-compiled-resolver-continuation-and-rollback-contract.md", (ROOT / "ADR.md").read_text())
        self.assertIn("32 file(s)", (ROOT / "ADR.md").read_text())

    def test_toggles_declared_and_documented(self):
        raw = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertEqual(toggle_problems(tomllib.loads(raw)["migration"]), [])
        self.assertIn("Rollback contract (ADR-0032)", raw)

    def test_toggle_negative(self):
        self.assertEqual(toggle_problems({"use_rust_resolver_shell": "yes"}), list(TOGGLES))


if __name__ == "__main__":
    unittest.main()
