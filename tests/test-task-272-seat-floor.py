#!/usr/bin/env python3
# AI-hint: task_272 gate: the seat-floor opt-in and the any_of OR gate of the blade activation axis.
# AI-related: usr/share/mios/mios.toml, tools/native/mios-unit-gen/src/lib.rs, automation/48-mios-dropin-fanout.sh, usr/lib/mios/blade.sh, tools/check-ssot.py
"""Run as `python3 tests/test-task-272-seat-floor.py`."""
import copy
import importlib.util
import os
import subprocess
import sys
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DROPINS = os.path.join(ROOT, "usr/share/mios/dropins")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")

spec = importlib.util.spec_from_file_location("check_ssot", os.path.join(ROOT, "tools/check-ssot.py"))
cs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cs)


def data():
    with open(TOML, "rb") as fh:
        return tomllib.load(fh)


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class SeatFloor(unittest.TestCase):
    def test_ssot_shape(self):
        b = data()["blade"]
        self.assertEqual(b["opt_in_caps"], ["seat-floor"])
        self.assertEqual(b["any_of"]["mios-llm-light"], ["service-plane", "seat-floor"])
        self.assertNotIn("mios-llm-light", b["requires"])
        self.assertNotIn("seat-floor", cs.bc_archetype_caps(data()))

    def test_any_of_dropin_has_exactly_two_or_lines(self):
        lines = [l for l in read(os.path.join(DROPINS, "blade-any-mios-llm-light.conf")).splitlines()
                 if l and not l.startswith("#")]
        self.assertEqual(lines, ["[Unit]",
                                 "ConditionPathExists=|/etc/mios/blade.d/service-plane",
                                 "ConditionPathExists=|/etc/mios/blade.d/seat-floor"])

    def test_no_capability_file_for_the_opt_in(self):
        self.assertFalse(os.path.exists(os.path.join(DROPINS, "blade-seat-floor.conf")))

    def test_every_other_dropin_is_unchanged_from_head(self):
        listing = subprocess.run(["git", "-C", ROOT, "ls-tree", "--name-only", "HEAD", "usr/share/mios/dropins/"],
                                 capture_output=True, text=True, check=True).stdout.split()
        self.assertTrue(listing)
        for rel in listing:
            head = subprocess.run(["git", "-C", ROOT, "show", "HEAD:" + rel], capture_output=True, check=True).stdout
            with open(os.path.join(ROOT, rel), "rb") as fh:
                self.assertEqual(fh.read(), head, rel + " changed")

    def test_fanout_installs_the_any_of_dropin(self):
        self.assertIn("50-blade-any.conf", read(os.path.join(ROOT, "automation/48-mios-dropin-fanout.sh")))

    def _blade(self, cap):
        env = dict(os.environ, MIOS_USR_DIR=os.path.join(ROOT, "usr/lib/mios"), MIOS_VENDOR_TOML=TOML,
                   MIOS_HOST_TOML="/nonexistent", MIOS_USER_TOML="/nonexistent")
        script = '. "$1"; eval "$(_ssot_query)"; _is_legal_cap "$2"'
        return subprocess.run(["bash", "-c", script, "_", os.path.join(ROOT, "usr/lib/mios/blade.sh"), cap],
                              env=env, capture_output=True).returncode

    def test_blade_sh_accepts_opt_in_and_refuses_unknown(self):
        self.assertEqual(self._blade("seat-floor"), 0)
        self.assertEqual(self._blade("service-plane"), 0)
        self.assertNotEqual(self._blade("no-such-capability"), 0)

    def _relevant(self, d):
        # Violations about this mechanism. mios-compositor is unclassified on main
        # already (unrelated to task_272), so it is not ours to fail on.
        return [v for v in cs.bc_classify(d, ROOT) if "'mios-compositor'" not in v]

    def test_coverage_clean_on_tree(self):
        self.assertEqual(self._relevant(data()), [])

    def test_coverage_fails_on_unnamed_opt_in(self):
        d = data()
        d["blade"]["opt_in_caps"] = ["seat-floor", "ghost-cap"]
        v = self._relevant(d)
        self.assertTrue(any("ghost-cap" in x and "dead weight" in x for x in v), v)

    def test_coverage_fails_when_any_of_cap_is_nowhere_granted(self):
        d = data()
        d["blade"]["opt_in_caps"] = []
        self.assertTrue(any("seat-floor" in x and "NO archetype" in x for x in self._relevant(d)))

    def test_coverage_fails_when_unit_is_classified_twice(self):
        d = copy.deepcopy(data())
        d["blade"]["requires"]["mios-llm-light"] = ["service-plane"]
        self.assertTrue(any("more than once" in x for x in self._relevant(d)))


if __name__ == "__main__":
    unittest.main()
