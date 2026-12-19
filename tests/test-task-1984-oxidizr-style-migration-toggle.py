#!/usr/bin/env python3
# AI-hint: task 1984 -- [migration].use_rust_unit_gen and [migration.unit_families] choose, per unit family, the compiled mios-unit-gen or the Python reference renderer in automation/33-generate-quadlets.sh.
"""Run: python3 tests/test-task-1984-oxidizr-style-migration-toggle.py

Every scratch command works in a temp root and refuses the real system root.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

REPO = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SSOT = os.path.join(REPO, "usr/share/mios/mios.toml")
REF = os.path.join(REPO, "tools/mios-unit-ref.py")
GEN = os.path.join(REPO, "automation/33-generate-quadlets.sh")
REAL_BIN = next((p for p in ("/usr/bin/mios-unit-gen",) if os.access(p, os.X_OK)), None)

STUB = """#!/bin/sh
# stub mios-unit-gen: refuses the real root, logs, writes a marker per declared unit
[ -n "$MIOS_ROOT" ] && [ "$MIOS_ROOT" != / ] || { echo "stub: refusing real root" >&2; exit 64; }
echo called >> "$STUB_LOG"
[ -n "$STUB_FAIL" ] && exit 1
for n in $(python3 "$REF" list --root "$MIOS_ROOT"); do
  mkdir -p "$MIOS_ROOT/usr/lib/systemd/system/$(dirname "$n")"
  echo RUST-STUB > "$MIOS_ROOT/usr/lib/systemd/system/$n"
done
"""


def _slurp(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def scratch_root(tmp, edits=(), append=""):
    root = os.path.join(tmp, "root")
    assert os.path.realpath(root) != "/"
    os.makedirs(os.path.join(root, "usr/share/mios"))
    text = _slurp(SSOT)
    for old, new in edits:
        head, sep, tail = text.partition("[migration]")
        assert sep and old in tail, old
        text = head + sep + tail.replace(old, new, 1)
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
        fh.write(text + append)
    return root


def run_gen(tmp, root, fail=False, bin_path=None):
    assert os.path.realpath(root) != "/"
    dest = os.path.join(tmp, "dest")
    stub = os.path.join(tmp, "mios-unit-gen")
    log = os.path.join(tmp, "stub.log")
    # Phase 33 runs the binary under `env -i`, so the stub cannot read STUB_LOG/STUB_FAIL/REF
    # from its environment: bake them into the stub text instead.
    head = "#!/bin/sh\nSTUB_LOG='%s'\nREF='%s'\n" % (log, REF)
    if fail:
        head += "STUB_FAIL=1\n"
    with open(stub, "w") as fh:
        fh.write(head + STUB.split("\n", 1)[1])
    os.chmod(stub, 0o755)
    env = dict(os.environ, MIOS_ROOT=root, MIOS_UNIT_DEST=dest, MIOS_UNIT_REF=REF,
               MIOS_UNIT_GEN_BIN=bin_path or stub, STUB_LOG=log, REF=REF)
    if fail:
        env["STUB_FAIL"] = "1"
    p = subprocess.run(["bash", GEN, "--units-only"], env=env, capture_output=True, text=True)
    return p, dest, os.path.exists(log)


def read(dest, name):
    with open(os.path.join(dest, name), encoding="utf-8", newline="") as fh:
        return fh.read()


class MigrationToggle(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-t1984-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_ssot_declares_toggle_and_every_family(self):
        mig = tomllib.loads(_slurp(SSOT))["migration"]
        self.assertIs(mig["use_rust_unit_gen"], True)
        fams = mig["unit_families"]
        for k in ("services", "timers", "sockets", "paths", "mounts", "slices", "targets", "others"):
            self.assertIs(fams[k], True, k)

    def test_default_runs_rust_for_every_family(self):
        root = scratch_root(self.tmp)
        p, dest, called = run_gen(self.tmp, root)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertTrue(called)
        self.assertEqual(read(dest, "mios-agent-share.service").strip(), "RUST-STUB")

    def test_false_regenerates_via_python_without_rust_binary(self):
        root = scratch_root(self.tmp, [("use_rust_unit_gen = true", "use_rust_unit_gen = false")])
        p, dest, called = run_gen(self.tmp, root)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertFalse(called, "compiled generator must not run when the master toggle is false")
        files = [f for _, _, fs in os.walk(dest) for f in fs]
        self.assertGreater(len(files), 250)
        self.assertNotIn("RUST-STUB", read(dest, "mios-agent-share.service"))

    @unittest.skipUnless(REAL_BIN, "compiled mios-unit-gen not installed")
    def test_python_output_is_byte_identical_to_compiled(self):
        rs = os.path.join(self.tmp, "rs")
        os.makedirs(os.path.join(rs, "usr/share/mios"))
        shutil.copy(SSOT, os.path.join(rs, "usr/share/mios/mios.toml"))
        subprocess.run([REAL_BIN, "--write"], env=dict(os.environ, MIOS_ROOT=rs), check=True, capture_output=True)
        py = os.path.join(self.tmp, "py")
        subprocess.run([sys.executable, REF, "render", "--root", REPO, "--out", py], check=True)
        d = subprocess.run(["diff", "-r", os.path.join(rs, "usr/lib/systemd/system"), py], capture_output=True, text=True)
        self.assertEqual(d.returncode, 0, d.stdout[:2000])

    def test_one_family_flips_independently(self):
        root = scratch_root(self.tmp, [("timers = true", "timers = false")])
        p, dest, called = run_gen(self.tmp, root)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertTrue(called)
        timers = [f for f in os.listdir(dest) if f.endswith(".timer")]
        services = [f for f in os.listdir(dest) if f.endswith(".service")]
        self.assertTrue(timers and services)
        for f in timers:
            self.assertNotEqual(read(dest, f).strip(), "RUST-STUB", f)
        for f in services:
            self.assertEqual(read(dest, f).strip(), "RUST-STUB", f)

    def test_rust_failure_is_fatal_not_silently_python(self):
        root = scratch_root(self.tmp)
        p, dest, _ = run_gen(self.tmp, root, fail=True)
        self.assertNotEqual(p.returncode, 0)
        self.assertFalse(os.path.isdir(dest) and os.listdir(dest))

    def test_missing_binary_names_the_rollback_switch(self):
        root = scratch_root(self.tmp)
        env = dict(os.environ, MIOS_ROOT=root, MIOS_UNIT_DEST=os.path.join(self.tmp, "d"),
                   MIOS_UNIT_REF=REF, MIOS_UNIT_GEN_BIN=os.path.join(self.tmp, "absent"))
        if REAL_BIN:
            self.skipTest("a compiled binary is installed; the lookup cannot be made to miss")
        p = subprocess.run(["bash", GEN, "--units-only"], env=env, capture_output=True, text=True)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("use_rust_unit_gen", p.stderr + p.stdout)

    def test_reference_refuses_what_it_cannot_resolve(self):
        bad = '\n[units."mios-t1984-probe.timer".Unit]\nDescription = "x ${MIOS_NOT_A_REAL_NAME_1984}"\n'
        root = scratch_root(self.tmp, [("timers = true", "timers = false")], bad)
        p, dest, _ = run_gen(self.tmp, root)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("refus", p.stderr.lower())
        self.assertFalse(os.path.exists(os.path.join(dest, "mios-t1984-probe.timer")))

    def test_reference_refuses_the_real_root_layout_via_missing_ssot(self):
        p = subprocess.run([sys.executable, REF, "plan", "--root", os.path.join(self.tmp, "nowhere")],
                           capture_output=True, text=True)
        self.assertNotEqual(p.returncode, 0)


if __name__ == "__main__":
    unittest.main()
