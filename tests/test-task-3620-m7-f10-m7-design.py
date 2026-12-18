#!/usr/bin/env python3
"""task_3620: `mios-gate doc-ssot-citations` checks `[ports].<key>` (value) citations."""
import os, re, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOC = "docs/design/mios-field-hypervisor.md"
RUSTUP = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def gate_bin():
    env = os.environ.get("MIOS_GATE_BIN")
    if env and Path(env).is_file():
        return env
    target = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t3620/target")
    e = dict(os.environ, CARGO_TARGET_DIR=target, CARGO_BUILD_JOBS="4",
             PATH=RUSTUP + os.pathsep + os.environ["PATH"])
    subprocess.run(["cargo", "build", "-q", "-p", "mios-gate"], cwd=ROOT / "src/mios-rs",
                   env=e, check=True)
    return str(Path(target) / "debug/mios-gate")


class DocSsotCitations(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = gate_bin()

    def run_gate(self, root):
        return subprocess.run([self.bin, "doc-ssot-citations", "--root", str(root)],
                              capture_output=True, text=True)

    def scratch(self, edit=None):
        d = Path(tempfile.mkdtemp(prefix="mios-3620-"))
        self.addCleanup(shutil.rmtree, d, True)
        (d / "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", d / "usr/share/mios/mios.toml")
        (d / DOC).parent.mkdir(parents=True)
        text = (ROOT / DOC).read_text()
        (d / DOC).write_text(edit(text) if edit else text)
        return d

    def test_positive_real_doc_passes(self):
        p = self.run_gate(self.scratch())
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertRegex(p.stdout, r"\d+ \[ports\] citation")

    def test_wrong_value_named(self):
        d = self.scratch(lambda t: t.replace("`[ports].headscale` (8085)", "`[ports].headscale` (8086)"))
        p = self.run_gate(d)
        self.assertEqual(p.returncode, 1)
        self.assertRegex(p.stderr, r"mios-field-hypervisor.md:\d+: \[ports\]\.headscale.*8086.*8085")

    def test_unknown_key_named(self):
        d = self.scratch(lambda t: t + "\nSee `[ports].no_such_key_x` (1234).\n")
        p = self.run_gate(d)
        self.assertEqual(p.returncode, 1)
        self.assertIn("no_such_key_x", p.stderr)

    def test_unlisted_doc_cannot_run(self):
        d = self.scratch()
        (d / DOC).unlink()
        self.assertEqual(self.run_gate(d).returncode, 2)

    def test_citation_without_value_ignored(self):
        d = self.scratch(lambda t: t + "\nBare `[ports].nothing_here` mention.\n")
        self.assertEqual(self.run_gate(d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
