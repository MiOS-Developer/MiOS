#!/usr/bin/env python3
# AI-hint: task 1983 gate: the Python unit oracle renders the contract and the Rust proptest differential suite is wired to it.
import json
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ORACLE = ROOT / "tools" / "mios-unit-oracle.py"
CRATE = ROOT / "tools" / "native" / "mios-unit-gen"


def render(doc):
    return subprocess.run([sys.executable, "-I", str(ORACLE)], input=doc.encode(),
                          capture_output=True, check=True).stdout.decode()


DOC = '''
[units."a.service"]
comment = "# hi"
[units."a.service".Install]
WantedBy = "multi-user.target"
[units."a.service".Service]
ExecStart = "/bin/true"
Environment = ["A=1", "B=", 7]
"Environment#2" = "C=3"
comment_1 = "# note"
Remain = true
Count = 3
Skip = 1.5
[units."empty.timer"]
'''


class OracleContract(unittest.TestCase):
    def test_renders_contract(self):
        out = json.loads(render(DOC))
        self.assertEqual(list(out), ["a.service"])
        self.assertEqual(out["a.service"],
            "# hi\n\n[Service]\nExecStart=/bin/true\nEnvironment=A=1\nEnvironment=B=\n"
            "Environment=C=3\n# note\nRemain=yes\nCount=3\n\n[Install]\nWantedBy=multi-user.target\n")

    def test_negative_malformed_toml_fails(self):
        with self.assertRaises(subprocess.CalledProcessError):
            render("[units\n")

    def test_negative_no_units_is_empty(self):
        self.assertEqual(json.loads(render('[other]\nx = 1\n')), {})


class DifferentialWiring(unittest.TestCase):
    def test_proptest_dev_dependency(self):
        self.assertRegex((CRATE / "Cargo.toml").read_text(), r'(?m)^proptest\s*=')

    def test_suite_diffs_rust_against_oracle(self):
        src = (CRATE / "tests" / "differential.rs").read_text()
        for needle in ("proptest!", "render_units(", "mios-unit-oracle.py", "prop_assert_eq!"):
            self.assertIn(needle, src)

    def test_negative_wiring_requires_both_sides(self):
        src = (CRATE / "tests" / "differential.rs").read_text()
        self.assertNotIn("render_units(&doc).unwrap_or_default", src)
        self.assertTrue(ORACLE.is_file())


if __name__ == "__main__":
    unittest.main()
