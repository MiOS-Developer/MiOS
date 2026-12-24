#!/usr/bin/env python3
# AI-hint: Verifies `just template-gate` wiring and the guard that refuses deleting a template producer before its replacement's byte-parity command is green.
# AI-related: tools/template-gate.sh, Justfile, usr/share/mios/mios.toml
# AI-functions: Guard, Wiring
import os
import stat
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
GATE = os.path.join(ROOT, "tools", "template-gate.sh")


def make_root(tmp, producers, present=()):
    """Scratch tree: a mios.toml with [template_gate] and the chosen producer files."""
    rows = ",\n".join('  { path = "%s", parity = "%s" }' % p for p in producers)
    os.makedirs(os.path.join(tmp, "usr/share/mios"))
    with open(os.path.join(tmp, "usr/share/mios/mios.toml"), "w") as f:
        f.write('[template_gate]\nstages = ["compile"]\nproducers = [\n%s\n]\n' % rows)
    for rel in present:
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").close()
    return tmp


def fake_bin(directory, name, rc):
    path = os.path.join(directory, name)
    with open(path, "w") as f:
        f.write("#!/bin/sh\nexit %d\n" % rc)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)


def guard(root, bindir=None):
    env = dict(os.environ)
    env.pop("MIOS_NATIVE_BIN_DIR", None)
    if bindir:
        env["MIOS_NATIVE_BIN_DIR"] = bindir
    return subprocess.run(["bash", GATE, "--root", root, "--guard-only"],
                          capture_output=True, text=True, env=env)


class Guard(unittest.TestCase):
    def setUp(self):
        self._t = tempfile.TemporaryDirectory(prefix="mios-gate-test-")
        self.tmp = self._t.name
        self.addCleanup(self._t.cleanup)

    def test_present_producer_passes(self):
        root = make_root(self.tmp, [("tools/a.py", "")], present=["tools/a.py"])
        self.assertEqual(guard(root).returncode, 0)

    def test_deleted_without_parity_command_fails(self):
        root = make_root(self.tmp, [("tools/a.py", "")])
        r = guard(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("no golden byte-parity command", r.stderr)

    def test_a_link_to_miosd_is_a_retired_producer(self):
        root = make_root(self.tmp, [("tools/a", "")])
        os.makedirs(os.path.join(root, "tools"))
        os.symlink("../bin/miosd", os.path.join(root, "tools/a"))
        for built in (False, True):
            if built:
                os.makedirs(os.path.join(root, "bin"))
                open(os.path.join(root, "bin/miosd"), "w").close()
            r = guard(root)
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("no golden byte-parity command", r.stderr)

    def test_deleted_with_replacement_not_built_fails(self):
        root = make_root(self.tmp, [("tools/a.py", "mios-no-such-replacement-1922 {root}")])
        r = guard(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("not built", r.stderr)

    def test_deleted_with_red_parity_fails(self):
        bindir = os.path.join(self.tmp, "bin"); os.makedirs(bindir)
        fake_bin(bindir, "mios-fake-port", 1)
        root = make_root(self.tmp, [("tools/a.py", "mios-fake-port {root}")])
        r = guard(root, bindir)
        self.assertEqual(r.returncode, 1)
        self.assertIn("not green", r.stderr)

    def test_deleted_with_green_parity_passes(self):
        bindir = os.path.join(self.tmp, "bin"); os.makedirs(bindir)
        fake_bin(bindir, "mios-fake-port", 0)
        root = make_root(self.tmp, [("tools/a.py", "mios-fake-port {root}")])
        self.assertEqual(guard(root, bindir).returncode, 0)

    def parity_script(self, body):
        with open(os.path.join(self.tmp, "parity.py"), "w") as f:
            f.write("import unittest\nclass T(unittest.TestCase):\n" + body + "unittest.main()\n")
        return make_root(self.tmp, [("tools/a.py", "python3 {root}/parity.py")])

    def test_deleted_with_skipped_parity_test_fails(self):
        r = guard(self.parity_script(
            "    def test_a(self): pass\n"
            "    def test_b(self): self.skipTest('no build')\n"))
        self.assertEqual(r.returncode, 1)
        self.assertIn("parity command skipped", r.stderr)

    def test_deleted_with_passing_parity_test_passes(self):
        r = guard(self.parity_script("    def test_skipped_files(self): pass\n"))
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_parity_command_cannot_swallow_later_producers(self):
        bindir = os.path.join(self.tmp, "bin"); os.makedirs(bindir)
        fake_bin(bindir, "mios-fake-port", 0)
        with open(os.path.join(bindir, "mios-fake-port"), "w") as f:
            f.write("#!/bin/sh\ncat >/dev/null\n")
        root = make_root(self.tmp, [("tools/a.py", "mios-fake-port {root}"), ("tools/b.py", "")])
        r = guard(root, bindir)
        self.assertEqual(r.returncode, 1)
        self.assertIn("tools/b.py is deleted", r.stderr)

    def test_one_unproven_deletion_fails_the_whole_guard(self):
        bindir = os.path.join(self.tmp, "bin"); os.makedirs(bindir)
        fake_bin(bindir, "mios-fake-port", 0)
        root = make_root(self.tmp, [("tools/a.py", "mios-fake-port {root}"), ("tools/b.py", "")])
        self.assertEqual(guard(root, bindir).returncode, 1)


class Wiring(unittest.TestCase):
    def test_ssot_stage_order_and_producers(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            cfg = tomllib.load(f)["template_gate"]
        self.assertEqual(cfg["stages"], ["compile", "scaffold", "conform", "parity"])
        paths = {p["path"] for p in cfg["producers"]}
        for want in ("tools/compile-templates.py", "usr/libexec/mios/mios-new",
                     "usr/libexec/mios/check-template-conformance"):
            self.assertIn(want, paths)

    def test_justfile_recipe_runs_the_script(self):
        text = open(os.path.join(ROOT, "Justfile")).read()
        self.assertRegex(text, r"(?m)^template-gate:\n    bash \./tools/template-gate\.sh$")

    def test_real_tree_guard_is_green(self):
        self.assertEqual(guard(ROOT).returncode, 0)

    def test_unknown_argument_is_rejected(self):
        r = subprocess.run(["bash", GATE, "--bogus"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 2)


if __name__ == "__main__":
    unittest.main()
