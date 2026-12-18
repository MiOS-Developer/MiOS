#!/usr/bin/env python3
"""task_1981: units are generated in the build and enforced by check_units_generated."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = next((b for b in (os.path.join(ROOT, "tools/native/target/release/mios-unit-gen"),
                        "/usr/libexec/mios/mios-unit-gen", "/usr/bin/mios-unit-gen")
            if os.access(b, os.X_OK)), None)
CLEAN = {"PATH": "/usr/bin:/bin"}


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


def scratch_root():
    d = tempfile.mkdtemp(prefix="mios-unit-gen-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    os.makedirs(os.path.join(d, "usr/lib/systemd"))
    shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"), os.path.join(d, "usr/share/mios/"))
    shutil.copytree(os.path.join(ROOT, "usr/lib/systemd/system"), os.path.join(d, "usr/lib/systemd/system"))
    return d


class Wiring(unittest.TestCase):
    def test_build_script_exists_and_runs_generator(self):
        p = os.path.join(ROOT, "automation/33b-generate-units.sh")
        self.assertTrue(os.access(p, os.X_OK), "33b-generate-units.sh missing or not executable")
        s = read("automation/33b-generate-units.sh")
        self.assertIn("--write", s)
        self.assertIn("env -i", s)

    def test_phase_registered_in_ssot(self):
        self.assertRegex(read("usr/share/mios/mios.toml"),
                         r'ordinal = "33b", name = "generate-units", script = "33b-generate-units\.sh"')

    def test_gate_defined_once_and_in_main_once(self):
        s = read("automation/98-drift-checks.sh")
        self.assertEqual(len(re.findall(r"^check_units_generated\(\) \{", s, re.M)), 1)
        main = s[s.index("\nmain() {"):]
        main = main[:main.index("\n}\n")]
        self.assertEqual(len(re.findall(r"^\s*check_units_generated\s*$", main, re.M)), 1)
        body = s[s.index("check_units_generated() {"):]
        body = body[:body.index("\n}\n")]
        self.assertIn("env -i", body)
        self.assertIn("--check", body)

    def test_gate_index_lists_it(self):
        self.assertRegex(read("usr/share/mios/reference/drift-gate-index.tsv"),
                         r"(?m)^\d+\tcheck_units_generated\t")

    def test_negative_gate_not_registered_twice_in_index(self):
        n = len(re.findall(r"\tcheck_units_generated\t", read("usr/share/mios/reference/drift-gate-index.tsv")))
        self.assertEqual(n, 1)


@unittest.skipUnless(BIN, "mios-unit-gen binary not built on this host")
class Behaviour(unittest.TestCase):
    def check(self, root):
        return subprocess.run([BIN, "--check", "--root", root], env=CLEAN,
                              capture_output=True, text=True)

    def test_tree_is_in_sync_and_hand_edit_turns_red(self):
        d = scratch_root()
        self.addCleanup(shutil.rmtree, d, True)
        r = self.check(d)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        unit = os.path.join(d, "usr/lib/systemd/system/mios-podman-gc.timer")
        self.assertTrue(os.path.isfile(unit))
        with open(unit, "a") as f:
            f.write("\n# hand edit\n[Timer]\nOnCalendar=hourly\n")
        r = self.check(d)
        self.assertNotEqual(r.returncode, 0, "hand-edited unit did not turn the check red")
        self.assertIn("DRIFTED", r.stdout + r.stderr)

    def test_build_script_regenerates_a_hand_edit(self):
        d = scratch_root()
        self.addCleanup(shutil.rmtree, d, True)
        unit = os.path.join(d, "usr/lib/systemd/system/mios-podman-gc.timer")
        with open(unit, "a") as f:
            f.write("\n# hand edit\n")
        env = dict(CLEAN, MIOS_UNIT_GEN_ROOT=d, MIOS_UNIT_GEN_BIN=BIN)
        r = subprocess.run(["bash", os.path.join(ROOT, "automation/33b-generate-units.sh")],
                           env=env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("hand edit", open(unit).read())
        self.assertEqual(self.check(d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
