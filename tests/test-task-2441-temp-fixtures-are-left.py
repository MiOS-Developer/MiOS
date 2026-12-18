#!/usr/bin/env python3
"""Task 2441: a suite that leaks a temp fixture only when failing is caught.
Static: `check-testhygiene.py failure-path-cleanup`. Dynamic: each fixture
suite is run with an induced failure and its scratch TMPDIR checked."""
import os, subprocess, sys, tempfile, textwrap, unittest, importlib.util

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-testhygiene.py")

SUITES = {
    "finally": '''
        import tempfile, shutil, unittest
        class T(unittest.TestCase):
            def test_x(self):
                d = tempfile.mkdtemp()
                try:
                    self.fail("induced")
                finally:
                    shutil.rmtree(d)
        unittest.main()
    ''',
    "addcleanup": '''
        import tempfile, shutil, unittest
        class T(unittest.TestCase):
            def test_x(self):
                d = tempfile.mkdtemp()
                self.addCleanup(shutil.rmtree, d)
                self.fail("induced")
        unittest.main()
    ''',
    "happy-path-only": '''
        import tempfile, shutil, unittest
        class T(unittest.TestCase):
            def test_x(self):
                d = tempfile.mkdtemp()
                self.fail("induced")
                shutil.rmtree(d)
        unittest.main()
    ''',
}


def load():
    spec = importlib.util.spec_from_file_location("hyg", GATE)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def run_failing(src):
    """Run the suite with an induced failure; return (rc, leftover entries)."""
    with tempfile.TemporaryDirectory() as scratch:
        f = os.path.join(scratch, "suite.py")
        tmp = os.path.join(scratch, "tmp")
        os.mkdir(tmp)
        with open(f, "w") as fh:
            fh.write(textwrap.dedent(src))
        env = dict(os.environ, TMPDIR=tmp)
        rc = subprocess.run([sys.executable, f], env=env, capture_output=True).returncode
        return rc, os.listdir(tmp)


class FailurePath(unittest.TestCase):
    def test_gate_agrees_with_leftovers(self):
        h = load()
        for name, src in SUITES.items():
            rc, left = run_failing(src)
            self.assertNotEqual(rc, 0, name + " must fail (induced)")
            flagged = bool(h.tfc_uncleaned(textwrap.dedent(src), True))
            self.assertEqual(flagged, bool(left), "%s: gate=%s leftovers=%s" % (name, flagged, left))

    def test_only_happy_path_flagged(self):
        h = load()
        self.assertEqual(h.tfc_uncleaned(textwrap.dedent(SUITES["finally"]), True), [])
        self.assertEqual(h.tfc_uncleaned(textwrap.dedent(SUITES["addcleanup"]), True), [])
        self.assertTrue(h.tfc_uncleaned(textwrap.dedent(SUITES["happy-path-only"]), True))
        # the plain mode still accepts it: that was the gap
        self.assertEqual(h.tfc_uncleaned(textwrap.dedent(SUITES["happy-path-only"])), [])

    def test_gate_runs_clean_on_tree(self):
        r = subprocess.run([sys.executable, GATE, "failure-path-cleanup"], cwd=ROOT,
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_missing_ceiling_fails(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "usr/share/mios"))
            open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write("[tests]\n")
            subprocess.run(["git", "init", "-q", d], check=True)
            r = subprocess.run([sys.executable, GATE, "failure-path-cleanup"], cwd=d,
                               env=dict(os.environ, MIOS_DRIFT_ROOT=d), capture_output=True, text=True)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)

    def test_unknown_gate_fails(self):
        r = subprocess.run([sys.executable, GATE, "nope"], capture_output=True)
        self.assertEqual(r.returncode, 2)


if __name__ == "__main__":
    unittest.main()
