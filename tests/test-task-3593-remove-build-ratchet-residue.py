#!/usr/bin/env python3
"""task 3593: [build.ratchet].max_phase_scripts is gone; the one phase-count
ceiling is [legibility].max_automation_phases, a literal equal to the number of
automation/NN-*.sh scripts, and every reader names that key."""
import os
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
OLD = "max_phase_scripts"
EXEMPT = (":!tasks.jsonl", ":!TASKS.md", ":!.devloop", ":!*manifest.json",
          ":!tests/test-task-3593-remove-build-ratchet-residue.py")


def load_ssot(root=ROOT):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)


def residue(ssot):
    """Return the stale [build.ratchet] declarations in a parsed SSOT."""
    return [k for k in (ssot.get("build", {}).get("ratchet") or {}) if k == OLD]


class Residue(unittest.TestCase):
    def test_tree_has_no_old_key(self):
        out = subprocess.run(["git", "grep", "-n", OLD, "--", ".", *EXEMPT],
                             cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(1, out.returncode, out.stdout[:500])

    def test_ssot_has_literal_ceiling_equal_to_phase_count(self):
        ssot = load_ssot()
        self.assertNotIn("ratchet", ssot.get("build", {}))
        cap = ssot["legibility"]["max_automation_phases"]
        self.assertIs(int, type(cap))
        count = len([f for f in os.listdir(os.path.join(ROOT, "automation"))
                     if re.match(r"^\d{2}-.+\.sh$", f)])
        self.assertEqual(count, cap)

    def test_adr_names_the_new_key(self):
        adr = open(os.path.join(ROOT, "usr/share/doc/mios/adr/0025-core-image-profile.md"),
                   encoding="utf-8").read()
        self.assertIn("max_automation_phases", adr)

    def test_gate_and_config_read_the_new_key(self):
        for rel in ("src/mios-rs/mios-gate/src/phases.rs", "src/mios-rs/mios-config/src/lib.rs",
                    "tools/drift-checks.py"):
            self.assertIn("max_automation_phases",
                          open(os.path.join(ROOT, rel), encoding="utf-8").read(), rel)
        self.assertNotIn("BuildRatchet", open(os.path.join(
            ROOT, "src/mios-rs/mios-config/src/lib.rs"), encoding="utf-8").read())


class Negatives(unittest.TestCase):
    def test_a_replanted_key_is_detected(self):
        ssot = tomllib.loads("[build.ratchet]\n%s = 80\n" % OLD)
        self.assertEqual([OLD], residue(ssot))
        self.assertEqual([], residue(load_ssot()))

    def test_drift_check_refuses_a_scratch_ssot_without_the_key(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "usr/share/mios"))
            with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
                fh.write("[legibility]\nmax_tracked_files = 1\n[build.ratchet]\n%s = 80\n" % OLD)
            r = subprocess.run([sys.executable, os.path.join(ROOT, "tools/drift-checks.py"),
                                "legibility-ratchet"], capture_output=True, text=True,
                               env=dict(os.environ, MIOS_DRIFT_ROOT=d))
        self.assertEqual(1, r.returncode, r.stdout + r.stderr)
        self.assertIn("[legibility].max_automation_phases must be a nonnegative integer", r.stdout)


if __name__ == "__main__":
    unittest.main()
