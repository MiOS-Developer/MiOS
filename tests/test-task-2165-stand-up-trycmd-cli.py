#!/usr/bin/env python3
"""task_2165: trycmd golden-master harness pins mios-ssot-lint (and its 97 wrapper) to committed goldens."""
import os, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-ssot-lint"
CMD = CRATE / "tests/cmd"
BINS = [Path(p) for p in (os.environ.get("MIOS_NATIVE_BIN_DIR", ""),) if p] + [
    ROOT / "tools/native/target/release", ROOT / "tools/native/target/debug",
    Path("/var/tmp/mios-lane-x570-t2165/bin")]


def cases():
    return sorted(CMD.glob("*.toml"))


def run97(fixture, bindir):
    env = dict(os.environ, MIOS_NATIVE_BIN_DIR=str(bindir), MIOS_SSOT_LINT_ROOT=".")
    env.pop("MIOS_SSOT_LINT_SOFT", None)
    return subprocess.run(["bash", str(ROOT / "automation/97-ssot-lint.sh")], cwd=fixture,
                          env=env, capture_output=True, text=True)


class Harness(unittest.TestCase):
    def test_dev_dependency_and_runner(self):
        self.assertIn("trycmd", (CRATE / "Cargo.toml").read_text())
        src = (CRATE / "tests/cli.rs").read_text()
        self.assertIn("TestCases::new()", src)
        self.assertIn("tests/cmd/*.toml", src)

    def test_goldens_cover_pass_fail_and_fatal(self):
        codes = set()
        for c in cases():
            g = tomllib.loads(c.read_text())
            self.assertEqual(g["bin"]["name"], "mios-ssot-lint")
            self.assertIn("stdout", g); self.assertIn("stderr", g)
            self.assertTrue(c.with_suffix(".in").is_dir(), c)
            codes.add(g["status"]["code"])
        self.assertEqual(codes, {0, 1, 2})

    def test_wrapper_reproduces_goldens(self):
        bindir = next((b for b in BINS if (b / "mios-ssot-lint").is_file()), None)
        if bindir is None:
            self.skipTest("no built mios-ssot-lint; run cargo build -p mios-ssot-lint")
        self.assertTrue(cases())
        for c in cases():
            g = tomllib.loads(c.read_text())
            r = run97(c.with_suffix(".in"), bindir)
            self.assertEqual((r.returncode, r.stdout, r.stderr),
                             (g["status"]["code"], g["stdout"], g["stderr"]), c.name)

    def test_negative_changed_output_is_detected(self):
        bindir = next((b for b in BINS if (b / "mios-ssot-lint").is_file()), None)
        if bindir is None:
            self.skipTest("no built mios-ssot-lint")
        g = tomllib.loads((CMD / "pass.toml").read_text())
        with tempfile.TemporaryDirectory() as t:
            fx = Path(t)
            subprocess.run(["cp", "-r", str(CMD / "orphan.in") + "/.", t], check=True)
            r = run97(fx, bindir)  # orphan fixture must NOT equal the pass golden
            self.assertNotEqual((r.returncode, r.stdout), (g["status"]["code"], g["stdout"]))

    def test_negative_missing_binary_fails_closed(self):
        with tempfile.TemporaryDirectory() as t:
            r = run97(CMD / "pass.in", t)
            self.assertEqual(r.returncode, 2)
            self.assertIn("unavailable", r.stderr)


if __name__ == "__main__":
    unittest.main()
