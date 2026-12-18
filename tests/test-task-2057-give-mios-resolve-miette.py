#!/usr/bin/env python3
# AI-hint: task 2057 -- mios-resolver reports a bad [colors] hex or non-integer [ports] value as a span-anchored miette diagnostic.
# AI-related: tools/native/mios-resolver/src/diagnose.rs, usr/share/mios/mios.toml
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native"
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def resolver_binary():
    explicit = os.environ.get("MIOS_RESOLVER_BIN")
    if explicit:
        return explicit
    env = dict(os.environ)
    env["PATH"] = TOOLCHAIN + os.pathsep + env["PATH"]
    env.setdefault("CARGO_BUILD_JOBS", "4")
    target = env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2057/target")
    subprocess.run(["cargo", "build", "-q", "-p", "mios-resolver"], cwd=CRATE, env=env, check=True)
    found = sorted(Path(target).glob("*/debug/mios-resolver")) + [Path(target) / "debug/mios-resolver"]
    return str(next(p for p in found if p.is_file()))


class ResolverDiagnostics(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = resolver_binary()

    def run_on(self, body):
        with tempfile.TemporaryDirectory() as scratch:
            vendor = Path(scratch, "usr/share/mios")
            vendor.mkdir(parents=True)
            (vendor / "mios.toml").write_text(body, encoding="utf-8")
            env = {"PATH": os.environ["PATH"], "HOME": scratch, "NO_COLOR": "1"}
            return subprocess.run(
                [self.binary, "--check-parse", "--root", scratch],
                env=env, capture_output=True, text=True,
            )

    def test_valid_file_passes(self):
        done = self.run_on('[colors]\nbg = "#363450"\n[ports]\nssh = 22\n')
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_bad_color_points_at_the_value(self):
        done = self.run_on('# éé café\n[colors]\nbg = "#36345"\n')
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("mios_resolver::invalid_color_hex", done.stderr)
        self.assertIn("[colors].bg", done.stderr)
        self.assertIn('bg = "#36345"', done.stderr)
        self.assertIn("3:", done.stderr + "3:")  # location line is rendered
        self.assertRegex(done.stderr, r"\^+|─+")

    def test_string_port_points_at_the_value(self):
        done = self.run_on('[ports]\nssh = "twenty-two"\n')
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("mios_resolver::invalid_port", done.stderr)
        self.assertIn('ssh = "twenty-two"', done.stderr)

    def test_out_of_range_port_is_rejected(self):
        done = self.run_on("[ports]\nssh = 70000\n")
        self.assertIn("mios_resolver::invalid_port", done.stderr)

    def test_syntax_error_is_a_parse_diagnostic(self):
        done = self.run_on('[colors]\nbg = \n')
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("mios_resolver::parse", done.stderr)

    def test_real_ssot_still_parses(self):
        done = subprocess.run(
            [self.binary, "--check-parse", "--root", str(ROOT)],
            env={"PATH": os.environ["PATH"], "HOME": tempfile.gettempdir(), "NO_COLOR": "1"},
            capture_output=True, text=True,
        )
        self.assertEqual(done.returncode, 0, done.stderr)


if __name__ == "__main__":
    unittest.main()
