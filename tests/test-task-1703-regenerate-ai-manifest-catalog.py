#!/usr/bin/env python3
"""Task 1703: libexec build-cruft drift check + automation/manifest.json truthfulness."""
import json, os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")


def run_check(root):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root)
    return subprocess.run(["bash", GATE, "check_libexec_build_cruft"],
                          env=env, capture_output=True, text=True)


def scratch_repo(tracked):
    d = tempfile.mkdtemp(prefix="mios-t1703-")
    g = lambda *a: subprocess.run(["git", "-C", d, *a], check=True, capture_output=True)
    g("init", "-q")
    os.makedirs(os.path.join(d, "usr/libexec/mios"))
    for rel in tracked:
        p = os.path.join(d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        open(p, "w").write("x\n")
    g("add", "-A")
    return d


class Cruft(unittest.TestCase):
    def check(self, tracked):
        d = scratch_repo(tracked)
        self.addCleanup(shutil.rmtree, d, True)
        return run_check(d)

    def test_clean_tree_passes(self):
        r = self.check(["usr/libexec/mios/mios-tool"])
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_bak_fails(self):
        self.assertNotEqual(self.check(["usr/libexec/mios/mios-metal-vfio-gen.bak"]).returncode, 0)

    def test_retrytest_fails(self):
        self.assertNotEqual(self.check(["usr/libexec/mios/57-x.sh.retrytest.bak"]).returncode, 0)

    def test_pycache_fails(self):
        self.assertNotEqual(self.check(["usr/libexec/mios/__pycache__/a.cpython-312.pyc"]).returncode, 0)

    def test_outside_libexec_ignored(self):
        self.assertEqual(self.check(["usr/libexec/mios/ok", "usr/share/x.bak"]).returncode, 0)

    def test_real_tree_clean(self):
        r = subprocess.run(["git", "-C", ROOT, "ls-files", "usr/libexec/mios"], capture_output=True, text=True)
        bad = [f for f in r.stdout.split() if f.endswith(".bak") or ".retrytest" in f or "__pycache__" in f]
        self.assertEqual(bad, [])


class Manifest(unittest.TestCase):
    def test_entries_match_tree(self):
        m = json.load(open(os.path.join(ROOT, "automation", "manifest.json")))
        stale = [e["path"] for e in m["entries"]
                 if not os.path.exists(os.path.join(ROOT, e["path"]))
                 or open(os.path.join(ROOT, e["path"]), errors="replace").read() != e["full_content"]]
        self.assertEqual(stale, [])


if __name__ == "__main__":
    unittest.main()
