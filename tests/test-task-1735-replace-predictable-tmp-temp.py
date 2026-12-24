#!/usr/bin/env python3
"""Task 1735: no Python tool uses a predictable /tmp path (mios-finetune-dataset is Rust; its own tests cover it)."""
import os
import stat
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class T(unittest.TestCase):
    def test_toml_gate_keys(self):
        lint = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["drift"]["lint"]
        self.assertIs(lint.get("python_forbid_tmp_literal"), True)
        self.assertIn("test_*.py", lint.get("python_tmp_literal_allow", []))
        self.assertNotIn("mios-finetune-dataset", lint.get("python_tmp_literal_allow", []))

    def test_no_tmp_literal_in_libexec_python(self):
        import re
        bad = []
        for f in (ROOT / "usr/libexec/mios").rglob("*.py"):
            if f.is_symlink() or re.match(r"test[_-]", f.name):  # a link is a ported program
                continue
            for i, line in enumerate(f.read_text(errors="replace").splitlines(), 1):
                if re.search(r"/tmp(/|\b)", line) and "tmpfiles" not in line:
                    bad.append(f"{f.relative_to(ROOT)}:{i}")
        self.assertEqual(bad, [])

    def test_negative_detector_flags_literal(self):
        import re
        self.assertTrue(re.search(r"/tmp(/|\b)", 'x = "/tmp/foo.log"'))
        self.assertFalse(re.search(r"/tmp(/|\b)", "tempfile.mkstemp()"))

    def test_ruff_s108_selected_with_test_ignores(self):
        cfg = tomllib.loads((ROOT / "pyproject.toml").read_text())["tool"]["ruff"]["lint"]
        self.assertIn("S108", cfg["select"])
        ign = cfg["per-file-ignores"]
        self.assertTrue(any("test" in k and "S108" in v for k, v in ign.items()))
        self.assertFalse(any(k.startswith("usr/libexec") for k in ign))

    def test_defaults_are_fresh_private_dirs(self):
        sys_path = str(ROOT / "usr/libexec/mios")
        import sys
        sys.path.insert(0, sys_path)
        try:
            from git.lfs_pull import LFSSparseCacheManager as M
        finally:
            sys.path.remove(sys_path)
        a, b = M(dry_run=True), M(dry_run=True)
        try:
            self.assertNotEqual(a.cache_root, b.cache_root)
            self.assertEqual(stat.S_IMODE(os.stat(a.cache_root).st_mode), 0o700)
        finally:
            os.rmdir(a.cache_root); os.rmdir(b.cache_root)


if __name__ == "__main__":
    unittest.main()
