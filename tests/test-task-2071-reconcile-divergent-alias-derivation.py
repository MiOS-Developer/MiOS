#!/usr/bin/env python3
# AI-hint: task_2071 -- the names registry carries the alias surface and matches mios_toml.get_aliases.
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECK = ROOT / "tools" / "check-alias-parity.py"
REGISTRY = "usr/share/mios/names.generated.txt"


def run_check(root):
    if not CHECK.exists():
        return subprocess.CompletedProcess([], 127, "", "check-alias-parity.py missing")
    return subprocess.run([sys.executable, str(CHECK), str(root)], capture_output=True, text=True)


class AliasParity(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-alias-parity-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        (self.tmp / "usr/share/mios").mkdir(parents=True)
        (self.tmp / "usr/lib").mkdir(parents=True)
        (self.tmp / "usr/lib/mios").symlink_to(ROOT / "usr/lib/mios")
        shutil.copy(ROOT / "usr/share/mios/mios.toml", self.tmp / "usr/share/mios/mios.toml")
        shutil.copy(ROOT / REGISTRY, self.tmp / REGISTRY)

    def registry(self):
        return (self.tmp / REGISTRY).read_text(encoding="utf-8")

    def test_registry_lists_omitted_families(self):
        rows = {l.split("  ")[0]: l.split("  ") for l in (ROOT / REGISTRY).read_text().splitlines()}
        for path, alias in [("identity.username", "MIOS_USER"), ("locale.timezone", "MIOS_TIMEZONE"),
                            ("portal.public_host", "MIOS_PUBLIC_HOST")]:
            self.assertIn(alias, rows[path][2].split(",") if len(rows[path]) > 2 else [], path)

    def test_tree_is_in_parity(self):
        r = run_check(ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_negative_stripped_alias_column(self):
        text = self.registry().replace("  MIOS_USER,MIOS_DEFAULT_USER", "", 1)
        (self.tmp / REGISTRY).write_text(text)
        r = run_check(self.tmp)
        self.assertEqual(r.returncode, 1)
        self.assertIn("identity.username", r.stderr)

    def test_negative_wrong_alias(self):
        (self.tmp / REGISTRY).write_text(self.registry().replace("MIOS_USER,MIOS_DEFAULT_USER", "MIOS_USER,MIOS_BOGUS", 1))
        r = run_check(self.tmp)
        self.assertEqual(r.returncode, 1)
        self.assertIn("MIOS_BOGUS", r.stderr)

    def test_negative_missing_path(self):
        lines = [l for l in self.registry().splitlines() if not l.startswith("locale.timezone  ")]
        (self.tmp / REGISTRY).write_text("\n".join(lines) + "\n")
        r = run_check(self.tmp)
        self.assertEqual(r.returncode, 1)
        self.assertIn("locale.timezone", r.stderr)


if __name__ == "__main__":
    unittest.main()
