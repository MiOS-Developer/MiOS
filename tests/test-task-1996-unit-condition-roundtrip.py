#!/usr/bin/env python3
"""Task 1996: check_condition_fidelity keeps Condition*/Assert* gating round-tripping."""
import os, subprocess, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCRIPT = os.path.join(ROOT, "automation", "98-drift-checks.sh")
UNIT = "[Unit]\nDescription=x\nConditionVirtualization=wsl\nConditionPathExists=!/etc/no\nConditionPathExistsGlob=/dev/dri/*\n[Service]\nExecStart=/bin/true\n"


def run_check(golden_text, gen_text):
    with tempfile.TemporaryDirectory() as t:
        for d, text in (("g", golden_text), ("r", gen_text)):
            os.makedirs(os.path.join(t, d, "sub.service.d"))
            for n in ("a.service", "sub.service.d/10.conf"):
                with open(os.path.join(t, d, n), "w") as f:
                    f.write(text)
        env = dict(os.environ, MIOS_COND_GOLDEN_DIR=os.path.join(t, "g"),
                   MIOS_COND_GEN_DIR=os.path.join(t, "r"), MIOS_DRIFT_CHECK_ROOT=ROOT)
        return subprocess.run(["bash", SCRIPT, "check_condition_fidelity"], env=env,
                              capture_output=True, text=True, timeout=120)


class ConditionRoundTrip(unittest.TestCase):
    def test_check_exists_and_is_in_main_sweep(self):
        src = open(SCRIPT).read()
        self.assertIn("check_condition_fidelity() {", src)
        self.assertIn("\n    _run_check check_condition_fidelity\n", src)

    def test_identical_passes(self):
        r = run_check(UNIT, UNIT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("2 units checked", r.stdout)

    def test_dropped_virtualization_fails(self):
        r = run_check(UNIT, UNIT.replace("ConditionVirtualization=wsl\n", ""))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("drops ConditionVirtualization=wsl", r.stdout + r.stderr)

    def test_negation_flip_fails(self):
        r = run_check(UNIT, UNIT.replace("=!/etc/no", "=/etc/no"))
        self.assertNotEqual(r.returncode, 0)

    def test_glob_operator_change_fails(self):
        r = run_check(UNIT, UNIT.replace("ConditionPathExistsGlob", "ConditionPathExists"))
        self.assertNotEqual(r.returncode, 0)

    def test_added_assert_fails(self):
        r = run_check(UNIT, UNIT + "AssertPathExists=/x\n")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("adds AssertPathExists=/x", r.stdout + r.stderr)

    def test_shipped_gates_present(self):
        for n, v in (("mios-wsl-early.service", "wsl"), ("mios-hyperv-enhanced.service", "microsoft")):
            text = open(os.path.join(ROOT, "usr/lib/systemd/system", n)).read()
            self.assertIn("ConditionVirtualization=" + v + "\n", text)


if __name__ == "__main__":
    unittest.main()
