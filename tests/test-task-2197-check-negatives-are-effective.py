#!/usr/bin/env python3
"""task 2197: check_negatives_are_effective demands a red->green pair per test_ fn."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK = os.path.join(ROOT, "tools", "drift-checks.py")

HARNESS = """#!/usr/bin/env bash
_neg_gate() { bash automation/98-drift-checks.sh "$1"; }
_plant_case() {
    _neg_gate "$1" || die red-before
    if _neg_gate "$1"; then die "passed despite probe"; fi
    _neg_gate "$1" || die "failed after restore"
}
%s
"""
TWO_PHASE = """test_ok() {
    log "x"
    if _neg_gate check_x; then die "passed despite drift"; fi
    _neg_gate check_x || die "failed after restore"
}
"""
ONE_SHOT = """test_stub() {
    log "x"
    if _neg_gate check_x; then die "passed despite drift"; fi
}
"""
VIA_HELPER = """test_help() {
    _plant_case check_x
}
"""


def run(body, toml=""):
    d = tempfile.mkdtemp(prefix="mios-t2197-")
    try:
        os.makedirs(os.path.join(d, "tests"))
        os.makedirs(os.path.join(d, "usr/share/mios"))
        with open(os.path.join(d, "tests/drift-gate-negatives.sh"), "w") as f:
            f.write(HARNESS % body)
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as f:
            f.write(toml)
        env = dict(os.environ, MIOS_DRIFT_ROOT=d)
        p = subprocess.run([sys.executable, CHECK, "negatives-are-effective"],
                           env=env, capture_output=True, text=True)
        return p.returncode, p.stderr
    finally:
        shutil.rmtree(d, ignore_errors=True)


class NegativesEffective(unittest.TestCase):
    def test_two_phase_passes(self):
        self.assertEqual(run(TWO_PHASE)[0], 0)

    def test_helper_call_passes(self):
        self.assertEqual(run(VIA_HELPER)[0], 0)

    def test_single_call_stub_fails(self):
        rc, err = run(ONE_SHOT)
        self.assertEqual(rc, 1)
        self.assertIn("test_stub", err)

    def test_always_pass_stub_fails(self):
        rc, _ = run('test_inert() {\n    log "Testing check_x"\n    die "x"\n}\n')
        self.assertEqual(rc, 1)

    def test_ssot_exemption_is_honoured_and_scoped(self):
        toml = "[drift.negatives_effective]\nsingle_phase = [\"test_stub\"]\n"
        self.assertEqual(run(ONE_SHOT, toml)[0], 0)
        self.assertEqual(run(ONE_SHOT.replace("test_stub", "test_other"), toml)[0], 1)

    def test_real_harness_satisfies_contract(self):
        env = dict(os.environ, MIOS_DRIFT_ROOT=ROOT)
        p = subprocess.run([sys.executable, CHECK, "negatives-are-effective"],
                           env=env, capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stderr)


if __name__ == "__main__":
    unittest.main()
