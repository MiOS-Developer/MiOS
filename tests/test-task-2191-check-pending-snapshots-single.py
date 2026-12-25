# AI-hint: Task 2191 -- check_no_pending_snapshots trips on a pending-accept golden artifact; test-accept is the one refresh recipe.
# AI-related: automation/98-drift-checks.sh, tests/drift-gate-negatives.sh, Justfile, usr/share/mios/mios.toml
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK = os.path.join(ROOT, "automation", "98-drift-checks.sh")


def run_check(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root, MIOS_DRIFT_CHECK_ROOT=root)
    return subprocess.run(["bash", CHECK, "check_no_pending_snapshots"], env=env,
                          capture_output=True, text=True)


class PendingSnapshots(unittest.TestCase):
    def scratch(self):
        d = tempfile.mkdtemp(prefix="mios-t2191-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"), os.path.join(d, "usr/share/mios/mios.toml"))
        subprocess.run(["git", "init", "-q", d], check=True)
        return d

    def test_check_registered(self):
        src = open(CHECK, encoding="utf-8").read()
        self.assertRegex(src, r"(?m)^\s+_run_check check_no_pending_snapshots$")

    def test_clean_tree_passes(self):
        r = run_check(self.scratch())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_pending_artifacts_trip(self):
        for name in ("a/tests/snapshots/x.snap.new", "y.pending-snap", "t/case.stdout.new"):
            d = self.scratch()
            p = os.path.join(d, name)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").close()
            r = run_check(d)
            self.assertNotEqual(r.returncode, 0, name)
            self.assertIn(os.path.basename(name), r.stdout + r.stderr)

    def test_accepted_snapshot_is_not_pending(self):
        d = self.scratch()
        os.makedirs(os.path.join(d, "t"))
        open(os.path.join(d, "t/x.snap"), "w").close()
        self.assertEqual(run_check(d).returncode, 0)

    def test_single_refresh_recipe_and_negative(self):
        jf = open(os.path.join(ROOT, "Justfile"), encoding="utf-8").read()
        m = re.search(r"(?ms)^test-accept:\n(.*?)^\S", jf)
        self.assertIsNotNone(m)
        for tok in ("insta", "TRYCMD=overwrite", "UPDATE_GOLDENFILES"):
            self.assertIn(tok, m.group(1))
        neg = open(os.path.join(ROOT, "tests/drift-gate-negatives.sh"), encoding="utf-8").read()
        self.assertIn("_run_test test_no_pending_snapshots", neg)


if __name__ == "__main__":
    unittest.main()
