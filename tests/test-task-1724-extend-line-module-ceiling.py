#!/usr/bin/env python3
"""Task 1724: tree-wide Python module ceiling with an SSOT grandfather table."""
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-testhygiene.py")


def run_gate(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, "-I", GATE, "module-length"], cwd=root,
                          env=env, capture_output=True, text=True)


def mkroot(grand="", files=None):
    d = tempfile.mkdtemp(prefix="mios-t1724-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
        fh.write('[refactor]\nmax_lines = 800\nsubmodule_roots = ["mios_pipe/"]\noversize = []\n'
                 "[debt.module_ceiling_grandfathered]\n" + grand)
    for rel, text in (files or {}).items():
        p = os.path.join(d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as fh:
            fh.write(text)
    return d


def lines(n, head="#!/usr/bin/env python3\n"):
    return head + "x = 1\n" * (n - 1)


class TreeCeiling(unittest.TestCase):
    def go(self, **kw):
        d = mkroot(**kw)
        self.addCleanup(shutil.rmtree, d, True)
        return run_gate(d)

    def test_new_801_line_py_fails(self):
        r = self.go(files={"tools/big.py": lines(801)})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("tools/big.py", r.stdout)

    def test_new_801_line_shebang_tool_fails(self):
        r = self.go(files={"usr/libexec/mios/mios-big": lines(801)})
        self.assertNotEqual(r.returncode, 0)

    def test_800_line_passes_and_non_python_ignored(self):
        r = self.go(files={"tools/ok.py": lines(800),
                           "usr/libexec/mios/sh-tool": lines(900, "#!/bin/bash\n")})
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_grandfathered_passes_but_growth_fails(self):
        g = '"tools/big.py" = 900\n'
        self.assertEqual(self.go(grand=g, files={"tools/big.py": lines(900)}).returncode, 0)
        self.assertNotEqual(self.go(grand=g, files={"tools/big.py": lines(901)}).returncode, 0)

    def test_stale_entries_fail(self):
        g = '"tools/big.py" = 900\n'
        self.assertNotEqual(self.go(grand=g, files={"tools/big.py": lines(700)}).returncode, 0)
        self.assertNotEqual(self.go(grand=g, files={"tools/big.py": lines(850)}).returncode, 0)
        self.assertNotEqual(self.go(grand=g).returncode, 0)

    def test_real_ssot_is_clean(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("cth", GATE)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        bad, checked = mod.ml_tree_scan(ROOT)
        self.assertEqual(bad, [])
        self.assertGreater(checked, 100)


if __name__ == "__main__":
    unittest.main()
