#!/usr/bin/env python3
"""Task 1735: mios-finetune-dataset must not use a predictable /tmp path."""
import importlib.machinery
import importlib.util
import os
import stat
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "usr/libexec/mios/mios-finetune-dataset"


def load():
    loader = importlib.machinery.SourceFileLoader("ftd", str(TOOL))
    spec = importlib.util.spec_from_loader("ftd", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class T(unittest.TestCase):
    def test_no_literal_tmp(self):
        self.assertNotIn("/tmp/", TOOL.read_text())

    def test_smoke_path_unique_private(self):
        m = load()
        with tempfile.TemporaryDirectory() as d:
            os.environ["XDG_RUNTIME_DIR"] = d
            try:
                a, b = m.smoke_dataset_path("micro"), m.smoke_dataset_path("micro")
            finally:
                del os.environ["XDG_RUNTIME_DIR"]
            self.assertNotEqual(a, b)
            self.assertTrue(a.startswith(d + os.sep))
            self.assertEqual(stat.S_IMODE(os.stat(a).st_mode), 0o600)

    def test_symlink_not_followed(self):
        m = load()
        with tempfile.TemporaryDirectory() as d:
            os.symlink(os.path.join(d, "victim"), os.path.join(d, "mios-finetune-micro-smoke-x.jsonl"))
            os.environ["XDG_RUNTIME_DIR"] = d
            try:
                p = m.smoke_dataset_path("micro")
            finally:
                del os.environ["XDG_RUNTIME_DIR"]
            self.assertFalse(os.path.islink(p))
            self.assertFalse(os.path.exists(os.path.join(d, "victim")))

    def test_toml_gate_keys(self):
        lint = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["drift"]["lint"]
        self.assertIs(lint.get("python_forbid_tmp_literal"), True)
        self.assertIn("test_*.py", lint.get("python_tmp_literal_allow", []))
        self.assertNotIn("mios-finetune-dataset", lint.get("python_tmp_literal_allow", []))

    def test_no_tmp_literal_in_libexec_python(self):
        import re
        bad = []
        for f in (ROOT / "usr/libexec/mios").rglob("*.py"):
            if re.match(r"test[_-]", f.name):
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
