#!/usr/bin/env python3
"""check_native_workspace_gated: orphaned crate dirs and a missing CI
`cargo test --workspace` step fail the drift gate (task 2186).

Runs the real check from this tree against scratch roots; cargo metadata is
offline and the scratch crates have no dependencies.
"""
import os
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
CHECK = "check_native_workspace_gated"
RUSTUP = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"

WORKFLOW = """jobs:
  rust:
    steps:
      - run: |
          cd ./src/mios-rs
          cargo test --workspace
          cd ../../tools/native
          cargo test --workspace --exclude x
"""


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def crate(root, ws, name):
    write(os.path.join(root, ws, name, "Cargo.toml"),
          '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n' % name)
    write(os.path.join(root, ws, name, "src", "lib.rs"), "")


def workspace(root, ws, members):
    write(os.path.join(root, ws, "Cargo.toml"),
          "[workspace]\nresolver = \"2\"\nmembers = [%s]\n"
          % ", ".join('"%s"' % m for m in members))
    for m in members:
        crate(root, ws, m)


class Scratch:
    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="mios-ws-gate-")
        workspace(self.dir, "tools/native", ["alpha", "beta"])
        workspace(self.dir, "src/mios-rs", ["gamma"])
        write(os.path.join(self.dir, ".github/workflows/mios-ci.yml"), WORKFLOW)

    def run(self):
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=self.dir, MIOS_TOML_ROOT=ROOT,
                   MIOS_DRIFT_REQUIRE_TOOLS="0",
                   PATH=RUSTUP + os.pathsep + os.environ.get("PATH", ""))
        p = subprocess.run(["bash", GATE, CHECK], env=env, capture_output=True,
                           text=True, timeout=300)
        return p.returncode, p.stdout + p.stderr

    def close(self):
        shutil.rmtree(self.dir, ignore_errors=True)


class NativeWorkspaceGated(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)

    def test_covered_tree_passes(self):
        rc, out = self.s.run()
        self.assertEqual(rc, 0, out)
        self.assertIn("fully member-covered", out)

    def test_crate_outside_members_fails(self):
        crate(self.s.dir, "tools/native", "orphan")
        rc, out = self.s.run()
        self.assertNotEqual(rc, 0, out)
        self.assertIn("tools/native/orphan", out)

    def test_orphan_in_second_workspace_fails(self):
        crate(self.s.dir, "src/mios-rs", "stray")
        rc, out = self.s.run()
        self.assertNotEqual(rc, 0, out)
        self.assertIn("src/mios-rs/stray", out)

    def test_missing_ci_test_step_fails(self):
        wf = os.path.join(self.s.dir, ".github/workflows/mios-ci.yml")
        write(wf, WORKFLOW.replace("          cargo test --workspace\n", "", 1))
        rc, out = self.s.run()
        self.assertNotEqual(rc, 0, out)
        self.assertIn("cargo test --workspace", out)

    def test_no_workflow_fails(self):
        os.remove(os.path.join(self.s.dir, ".github/workflows/mios-ci.yml"))
        rc, _ = self.s.run()
        self.assertNotEqual(rc, 0)

    def test_registered_and_indexed(self):
        with open(GATE, encoding="utf-8") as fh:
            src = fh.read()
        self.assertIn("\n    %s\n" % CHECK, src.split("\nmain() {")[1])
        with open(os.path.join(ROOT, "usr/share/mios/reference/drift-gate-index.tsv"),
                  encoding="utf-8") as fh:
            idx = fh.read()
        self.assertIn("\t%s\t" % CHECK, idx)

    def test_real_tree_is_covered(self):
        env = dict(os.environ, MIOS_DRIFT_REQUIRE_TOOLS="0",
                   PATH=RUSTUP + os.pathsep + os.environ.get("PATH", ""))
        p = subprocess.run(["bash", GATE, CHECK], env=env, capture_output=True,
                           text=True, timeout=300)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)


if __name__ == "__main__":
    unittest.main()
