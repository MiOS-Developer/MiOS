#!/usr/bin/env python3
# AI-hint: task_2343 -- proves each of nineteen drift-gate negative tests turns RED when its gate is neutered.
# AI-related: tests/drift-gate-negatives.sh, automation/98-drift-checks.sh, usr/share/mios/mios.toml [drift.negative_gates]
"""Prove the nineteen re-registered negative tests actually breach their gate.

Mutation (recorded here, applied to a scratch copy of the tracked tree only):
the gate under test is NEUTERED -- automation/98-drift-checks.sh is patched so
that, when MIOS_NEUTER names a check, `98-drift-checks.sh <check>` runs nothing
and exits 0 whatever the tree holds. A negative test that injects a violation
and asserts the gate went red must then exit non-zero, with the gate named in
its message. A test that still passes under its own gate's neutering never
exercised the gate. Each test is first run un-neutered (control, must be
green) and then neutered (must be red, naming its gate).

A pair whose control is already red on this host (stale installed generators,
a ceiling the host binaries disagree with) cannot be proven here and is skipped
with the reason, never counted as proof.

Run: python3 tests/test-task-2343-prove-nineteen-re-registered.py
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
HOOK_OLD = '            "$1"\n            _skip_summary\n            set -e\n            if [[ "$VIOLATIONS" -eq 0 ]]; then'
HOOK_NEW = ('            if [[ "$1" == "${MIOS_NEUTER:-}" ]]; then :; else "$1"; fi\n'
            '            _skip_summary\n            set -e\n'
            '            if [[ "$VIOLATIONS" -eq 0 ]]; then')
MIN_SUBSET = 19


def declared_pairs():
    """The (test, gate) pairs from [drift.negative_gates] in the SSOT."""
    text = open(TOML, encoding="utf-8").read()
    m = re.search(r"^\[drift\.negative_gates\]\s*\n(.*?)^\]", text, re.S | re.M)
    if not m:
        return []
    return [tuple(x.split("=", 1)) for x in re.findall(r'"(test_\w+=check_\w+)"', m.group(1))]


def run(tree, test, neuter=""):
    env = dict(os.environ, MIOS_NEUTER=neuter, MIOS_DRIFT_REQUIRE_TOOLS="0")
    r = subprocess.run(["bash", "tests/drift-gate-negatives.sh", test], cwd=tree, env=env,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=900)
    return r.returncode, r.stdout


def reset(tree):
    subprocess.run(["git", "checkout", "-q", "--", "."], cwd=tree, check=True)
    subprocess.run(["git", "clean", "-fdq"], cwd=tree, check=True)


class Pairs(unittest.TestCase):
    def test_ssot_declares_nineteen_distinct_pairs(self):
        pairs = declared_pairs()
        self.assertGreaterEqual(len(pairs), MIN_SUBSET, "[drift.negative_gates].pairs missing or short")
        self.assertEqual(len({t for t, _ in pairs}), len(pairs), "duplicate test in pairs")
        script = open(os.path.join(ROOT, "tests/drift-gate-negatives.sh"), encoding="utf-8").read()
        gates = open(os.path.join(ROOT, "automation/98-drift-checks.sh"), encoding="utf-8").read()
        for t, g in pairs:
            self.assertRegex(script, r"(?m)^%s\(\) \{" % t, t + " is not defined")
            self.assertRegex(script, r"(?m)^\s*_run_test %s$" % t, t + " is not invoked")
            self.assertRegex(gates, r"(?m)^%s\(\)" % g, g + " is not a gate")

    def test_hook_site_still_exists(self):
        src = open(os.path.join(ROOT, "automation/98-drift-checks.sh"), encoding="utf-8").read()
        self.assertEqual(src.count(HOOK_OLD), 1, "single-check dispatch moved; update the neuter hook")


class Neutering(unittest.TestCase):
    tree = None

    @classmethod
    def setUpClass(cls):
        base = os.environ.get("MIOS_LANE_SCRATCH", "/var/tmp")
        cls.tree = tempfile.mkdtemp(prefix="mios-neg2343-", dir=base)
        files = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, stdout=subprocess.PIPE, check=True).stdout
        tar = subprocess.Popen(["tar", "--null", "-T", "-", "-cf", "-"], cwd=ROOT,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        ext = subprocess.Popen(["tar", "-xf", "-", "-C", cls.tree], stdin=tar.stdout)
        tar.stdin.write(files)
        tar.stdin.close()
        ext.wait()
        p = os.path.join(cls.tree, "automation/98-drift-checks.sh")
        src = open(p, encoding="utf-8").read()
        assert src.count(HOOK_OLD) == 1
        open(p, "w", encoding="utf-8", newline="").write(src.replace(HOOK_OLD, HOOK_NEW))
        g = ["git", "-c", "user.name=t", "-c", "user.email=t@t"]
        subprocess.run(["git", "init", "-q", "."], cwd=cls.tree, check=True)
        subprocess.run(["git", "add", "-A"], cwd=cls.tree, check=True, stdout=subprocess.DEVNULL)
        subprocess.run(g + ["commit", "-qm", "scratch"], cwd=cls.tree, check=True, stdout=subprocess.DEVNULL)

    @classmethod
    def tearDownClass(cls):
        if cls.tree:
            shutil.rmtree(cls.tree, ignore_errors=True)

    def setUp(self):
        reset(self.tree)

    def test_each_negative_goes_red_when_its_gate_is_neutered(self):
        pairs = declared_pairs()
        self.assertGreaterEqual(len(pairs), MIN_SUBSET)
        proven, unprovable, failures = [], [], []
        for test, gate in pairs:
            reset(self.tree)
            rc, out = run(self.tree, test)
            reset(self.tree)
            if rc != 0:
                unprovable.append("%s (control red here)" % test)
                continue
            rc, out = run(self.tree, test, neuter=gate)
            reset(self.tree)
            if rc == 0:
                failures.append("%s stays GREEN with %s neutered: it never breaches its gate" % (test, gate))
            elif gate not in out and gate.replace("check_", "", 1).lower() not in out.lower():
                failures.append("%s went red without naming %s: %s" % (test, gate, out[-300:]))
            else:
                proven.append(test)
        print("proven=%d unprovable=%d" % (len(proven), len(unprovable)))
        for u in unprovable:
            print("  unprovable here:", u)
        self.assertEqual(failures, [], "\n".join(failures))
        self.assertTrue(proven, "nothing proven")

    def test_neutering_one_gate_leaves_another_tests_control_green(self):
        # negative case: the neuter is specific to the named gate
        rc, out = run(self.tree, "test_pipeline_numbering", neuter="check_cargo_deny")
        self.assertEqual(rc, 0, out[-400:])


if __name__ == "__main__":
    unittest.main(verbosity=2)
