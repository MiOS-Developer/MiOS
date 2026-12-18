#!/usr/bin/env python3
"""task_1638: one [laws]-driven dispatch for Law checks (drift runner --law)."""
import os, shutil, subprocess, tempfile, unittest, stat
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "tools/native/mios-drift-runner/src/main.rs"
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
TOML = '''[laws]
laws = [
  { id = 6, slug = "UNPRIVILEGED-QUADLETS", applies_to = "bootc", enforced_by = "98-drift-checks.sh:check_quadlet_privilege" },
  { id = 12, slug = "BAKE-NOT-FETCH", applies_to = "both", enforced_by = "98-drift-checks.sh:check_a,check_b" },
  { id = 3, slug = "BOUND-IMAGES", applies_to = "bootc", enforced_by = "99-postcheck.sh:BOUND-IMAGES" },
]
'''


class LawDispatch(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-laws-"))
        env = dict(os.environ, PATH=TOOLCHAIN + ":" + os.environ["PATH"])
        cls.bin = cls.tmp / "runner"
        r = subprocess.run(["rustc", "--edition", "2021", "-o", str(cls.bin), str(SRC)],
                           env=env, capture_output=True, text=True)
        cls.built = r.returncode == 0
        cls.err = r.stderr
        (cls.tmp / "usr/share/mios").mkdir(parents=True)
        (cls.tmp / "usr/share/mios/mios.toml").write_text(TOML)
        cls.log = cls.tmp / "calls.log"
        stub = cls.tmp / "miosd"
        stub.write_text('#!/bin/sh\necho "$@" >> "%s"\n[ "$FAIL_CHECK" = "$5" ] && exit 1\nexit 0\n' % cls.log)
        stub.chmod(stub.stat().st_mode | stat.S_IXUSR)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def run_rn(self, *a, **env):
        self.assertTrue(self.built, self.err)
        e = dict(os.environ, MIOS_ROOT=str(self.tmp), MIOSD_BIN=str(self.tmp / "miosd"), **env)
        self.log.unlink(missing_ok=True)
        return subprocess.run([str(self.bin), *a], env=e, capture_output=True, text=True)

    def calls(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_law_map(self):
        r = self.run_rn("--law-map")
        self.assertEqual(r.returncode, 0)
        self.assertIn("6\tUNPRIVILEGED-QUADLETS\tcheck_quadlet_privilege", r.stdout)
        self.assertIn("3\tBOUND-IMAGES\t\n", r.stdout)

    def test_law_dispatches_every_check_by_id_or_slug(self):
        for sel in ("12", "bake-not-fetch"):
            r = self.run_rn("--law", sel)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual([c.split()[-1] for c in self.calls()], ["check_a", "check_b"])

    def test_failing_check_fails_law(self):
        r = self.run_rn("--law", "12", FAIL_CHECK="check_a")
        self.assertEqual(r.returncode, 1)

    def test_unknown_law_and_postcheck_only_law(self):
        self.assertEqual(self.run_rn("--law", "99").returncode, 2)
        self.assertEqual(self.run_rn("--law").returncode, 2)
        self.assertEqual(self.run_rn("--law", "3").returncode, 3)
        self.assertEqual(self.calls(), [])

    def test_drift_bash_delegates_law6(self):
        body = (ROOT / "automation/98-drift-checks.sh").read_text()
        fn = body.split("check_quadlet_privilege() {", 1)[1][:900]
        self.assertIn("--law 6", fn)


class PostcheckDelegation(unittest.TestCase):
    def test_postcheck_has_no_bash_copy_of_laws_3_and_6(self):
        body = (ROOT / "automation/99-postcheck.sh").read_text()
        self.assertNotIn("User=(.*)$", body)          # python Law 6 heredoc gone
        self.assertNotIn("_law3_missing", body)       # bash Law 3 loop gone
        self.assertIn('--law "$_law_id"', body)

    def test_ssot_maps_law3_to_native_check_and_module_registered(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertIn('enforced_by = "99-postcheck.sh:check_bound_images"', toml)
        d = ROOT / "src/mios-rs/miosd/src/drift"
        self.assertIn("BoundImagesCheck", (d / "mod.rs").read_text())
        self.assertIn('"check_bound_images"', (d / "postcheck_laws.rs").read_text())


if __name__ == "__main__":
    unittest.main()
