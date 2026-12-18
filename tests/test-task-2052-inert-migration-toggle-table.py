#!/usr/bin/env python3
"""Task 2052: inert [migration] toggles and check_migration_toggles."""
import re, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
BASE = ROOT / "usr/share/mios/reference/env-baseline.txt"
SCRIPT = ROOT / "automation/98-drift-checks.sh"
INERT = ("use_rust_names_registry", "use_rust_version_check")


def run_check(toml_path):
    """Run the real check_migration_toggles function against a given TOML."""
    src = SCRIPT.read_text()
    m = re.search(r"^check_migration_toggles\(\) \{.*?^\}\n", src, re.S | re.M)
    if not m:
        return 99, "check_migration_toggles not defined"
    prog = (
        'violations=0; _violation(){ echo "VIOLATION: $*"; violations=1; }\n'
        '_violations_from(){ while IFS= read -r l; do [ -n "$l" ] && _violation "$1$l"; done <<<"$2"; }\n'
        '_need_python(){ return 0; }\n' + m.group(0) +
        'check_migration_toggles; exit $violations\n')
    r = subprocess.run(["bash", "-c", prog], env={"PATH": "/usr/bin:/bin", "ROOT": str(ROOT),
                       "MIOS_VENDOR_TOML": str(toml_path)}, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


class MigrationToggles(unittest.TestCase):
    def test_table_has_inert_defaults(self):
        t = tomllib.loads(TOML.read_text())["migration"]
        for k in INERT:
            self.assertIs(t.get(k), False, k)

    def test_baseline_lists_keys(self):
        lines = BASE.read_text().splitlines()
        for k in INERT:
            self.assertIn(f"MIOS_MIGRATION_{k.upper()}=false", lines)

    def test_check_green(self):
        rc, out = run_check(TOML)
        self.assertEqual(rc, 0, out)

    def _mutated(self, fn):
        d = tempfile.mkdtemp()
        p = Path(d) / "m.toml"
        p.write_text(fn(TOML.read_text()))
        return p

    def test_flipped_default_fails(self):
        p = self._mutated(lambda s: s.replace("use_rust_version_check = false", "use_rust_version_check = true"))
        rc, out = run_check(p)
        self.assertNotEqual(rc, 0)
        self.assertIn("use_rust_version_check", out)

    def test_missing_table_fails(self):
        p = self._mutated(lambda s: s.replace("\n[migration]\n", "\n[migration_gone]\n", 1))
        rc, _ = run_check(p)
        self.assertNotEqual(rc, 0)


if __name__ == "__main__":
    unittest.main()
