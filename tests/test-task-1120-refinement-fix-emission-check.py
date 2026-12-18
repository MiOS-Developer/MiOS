#!/usr/bin/env python3
# AI-hint: task_1120 -- var-closure counts only real orphans (cats A-D excluded, cat E flagged until emitted).
"""Run: python3 tests/test-task-1120-refinement-fix-emission-check.py"""
import os
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TOOL = os.path.join(REPO, "automation", "lib", "mios_var_closure.py")


def write(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def scan(root):
    env = dict(os.environ, MIOS_ROOT=root)
    r = subprocess.run([sys.executable, TOOL], env=env, capture_output=True, text=True)
    flagged = {ln.split()[0] for ln in r.stderr.splitlines() if ln.startswith("  MIOS_")}
    return r.returncode, flagged, r.stderr


class EmissionCheck(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="mios-t1120-")
        self.root = self._td.name
        write(self.root, "usr/share/mios/mios.toml", "[aci]\nhead_frac = 0.5\n")

    def tearDown(self):
        self._td.cleanup()

    def test_cat_a_cfg_reader_with_default_not_flagged(self):
        write(self.root, "usr/lib/mios/srv.py",
              'X = _cfg_num(T, "MIOS_ACI_HEAD_FRAC_OVR", "head_frac", 0.5)\n'
              'Y = os.environ.get("MIOS_OPT_KNOB", "3")\n'
              'Z = os.environ.get("MIOS_OPT_NODEFAULT")\n')
        rc, flagged, err = scan(self.root)
        self.assertEqual(flagged, set(), err)

    def test_cat_b_test_sentinels_not_flagged(self):
        write(self.root, "usr/lib/mios/test_x.py", 'os.environ["MIOS_NONEXISTENT_ENV"]\n')
        write(self.root, "automation/tests/t.sh", 'echo "$MIOS_FIXTURE_DEAD"\n')
        write(self.root, "tests/drift-gate-negatives.sh", 'echo "$MIOS_NEG_SENTINEL"\n')
        self.assertEqual(scan(self.root)[1], set())

    def test_cat_c_interpolation_stem_not_flagged(self):
        write(self.root, "usr/libexec/mios/p.sh", 'echo "${MIOS_PORT_}$n" "$MIOS_DRIVE__x"\n')
        self.assertNotIn("MIOS_PORT", scan(self.root)[1])
        self.assertNotIn("MIOS_DRIVE", scan(self.root)[1])

    def test_cat_d_ps1_not_flagged(self):
        write(self.root, "Get-MiOS.ps1", 'Write-Host "$env:X $MIOS_WINONLY"\n')
        self.assertEqual(scan(self.root)[1], set())

    def test_cat_e_real_orphan_flagged_until_emitted(self):
        write(self.root, "usr/libexec/mios/o.sh", 'echo "$MIOS_REAL_ORPHAN"\n')
        write(self.root, "usr/lib/mios/o.py", 'v = os.environ["MIOS_PY_ORPHAN"]\n')
        rc, flagged, err = scan(self.root)
        self.assertEqual(rc, 1, err)
        self.assertEqual(flagged, {"MIOS_REAL_ORPHAN", "MIOS_PY_ORPHAN"})
        write(self.root, "usr/share/mios/mios.toml",
              "[aci]\nhead_frac = 0.5\n[real]\nx = 1\n[py]\nx = 1\n")
        rc, flagged, err = scan(self.root)
        self.assertEqual(flagged, set(), err)
        self.assertEqual(rc, 0, err)

    def test_guarded_or_self_defined_shell_read_not_flagged(self):
        write(self.root, "usr/libexec/mios/g.sh",
              'if [ -n "${MIOS_GUARDED:-}" ]; then echo "$MIOS_GUARDED"; fi\n'
              ': "${MIOS_SELF:=/x}"\necho "$MIOS_SELF"\n')
        self.assertEqual(scan(self.root)[1], set())

    def test_real_tree_has_no_genuine_orphans(self):
        rc, flagged, err = scan(REPO)
        self.assertEqual((rc, flagged), (0, set()), err)

    def test_ledger_ceiling_matches_zero(self):
        with open(os.path.join(REPO, "usr/share/mios/reference/var-closure-baseline.tsv"), encoding="utf-8") as fh:
            lines = fh.read().splitlines()
        self.assertIn("#!ceiling 0", lines)
        self.assertFalse([ln for ln in lines if ln.startswith("MIOS_")])


if __name__ == "__main__":
    unittest.main()
