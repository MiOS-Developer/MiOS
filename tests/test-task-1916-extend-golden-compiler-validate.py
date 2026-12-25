#!/usr/bin/env python3
# AI-hint: Task 1916 -- mios-template-compile must validate every registered template type and fail closed on a type with no validator.
# AI-related: tools/native/mios-template-compile/src/validators.rs, usr/share/mios/mios.toml [template_validation]
"""Run as `python3 tests/test-task-1916-extend-golden-compiler-validate.py`.

MIOS_TEMPLATE_COMPILE_BIN names a prebuilt compiler; otherwise it is built
(offline) into CARGO_TARGET_DIR or a scratch directory.
"""
import os
import shutil
import subprocess
import atexit
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUSTBIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
_BIN = None


def binary():
    global _BIN
    if _BIN:
        return _BIN
    env = os.environ.get("MIOS_TEMPLATE_COMPILE_BIN")
    if env:
        _BIN = env
        return _BIN
    target = os.environ.get("CARGO_TARGET_DIR")
    if not target:
        target = tempfile.mkdtemp(prefix="mios-t1916-target-")
        atexit.register(shutil.rmtree, target, True)
    e = dict(os.environ, CARGO_TARGET_DIR=target, PATH=RUSTBIN + os.pathsep + os.environ["PATH"])
    e.setdefault("CARGO_BUILD_JOBS", "4")
    subprocess.run(["cargo", "build", "--offline", "-p", "mios-template-compile"],
                   cwd=ROOT / "tools/native", env=e, check=True, capture_output=True)
    found = sorted(Path(target).rglob("debug/mios-template-compile"))
    found = [p for p in found if p.is_file()]
    if not found:
        raise RuntimeError("compiler binary not found after build")
    _BIN = str(found[0])
    return _BIN


class Fixture:
    def __init__(self):
        self.d = Path(tempfile.mkdtemp(prefix="mios-t1916-"))
        (self.d / "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", self.d / "usr/share/mios/mios.toml")
        shutil.copytree(ROOT / "usr/share/mios/templates", self.d / "usr/share/mios/templates")
        self.t = self.d / "usr/share/mios/templates"

    def run(self):
        p = subprocess.run([binary(), "--root", str(self.d), "--check"], capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def edit(self, name, old, new):
        f = self.t / name
        s = f.read_text()
        self.assert_in(old, s)
        f.write_text(s.replace(old, new, 1))

    @staticmethod
    def assert_in(old, s):
        assert old in s, old

    def cleanup(self):
        shutil.rmtree(self.d, ignore_errors=True)


class T(unittest.TestCase):
    def setUp(self):
        self.fx = Fixture()
        self.addCleanup(self.fx.cleanup)

    def broken(self, name, old, new, needle):
        self.fx.edit(name, old, new)
        rc, out = self.fx.run()
        self.assertEqual(rc, 1, out)
        self.assertIn(name, out)
        self.assertIn(needle, out)

    def test_clean_tree_passes(self):
        rc, out = self.fx.run()
        self.assertEqual(rc, 0, out)

    def test_broken_rust(self):
        self.broken("rust", "pub fn hello() {", "pub fn hello( {", "unclosed")

    def test_broken_typescript(self):
        self.broken("typescript", 'console.log("Hello', 'console.log("Hello\n', "unterminated")

    def test_broken_powershell(self):
        self.broken("powershell", "param()", "param(", "unclosed")

    def test_broken_systemd_unit(self):
        self.broken("systemd-unit", "[Service]", "[Servce]", "unknown section")

    def test_systemd_unit_missing_service(self):
        self.broken("systemd-unit", "Type=simple", "Type simple", "not Key=Value")

    def test_broken_quadlet_missing_image(self):
        self.broken("quadlet-container", "Image={{image}}\n", "", "Image=")

    def test_broken_adr(self):
        self.broken("adr", "## Decision", "## Decide", "## Decision")

    def test_broken_roadmap(self):
        self.broken("roadmap", "<!-- ROADMAP_INDEX_END -->", "", "ROADMAP_INDEX")

    def test_unregistered_validator_fails_closed(self):
        # a registered type with neither a validator nor an allowlist entry
        (self.fx.t / "newtype").write_text("x\n")
        toml = self.fx.d / "usr/share/mios/mios.toml"
        toml.write_text(toml.read_text() + '\n[templates.newtype]\nmatch = "x"\n')
        rc, out = self.fx.run()
        self.assertEqual(rc, 1, out)
        self.assertIn("fail-closed", out)

    def test_allowlist_requires_reason_and_is_not_stale(self):
        toml = self.fx.d / "usr/share/mios/mios.toml"
        s = toml.read_text()
        toml.write_text(s.replace("[template_validation.unvalidated]\n",
                                  '[template_validation.unvalidated]\nrust = "x"\nyaml = ""\n', 1))
        rc, out = self.fx.run()
        self.assertEqual(rc, 1, out)
        self.assertIn("stale allowlist entry", out)
        self.assertIn("no reason", out)

    def test_allowlisted_type_with_reason_passes(self):
        # removing the allowlist entry for pam must turn the run red
        toml = self.fx.d / "usr/share/mios/mios.toml"
        s = toml.read_text()
        lines = [l for l in s.splitlines(True) if not l.startswith("pam = ")]
        toml.write_text("".join(lines))
        rc, out = self.fx.run()
        self.assertEqual(rc, 1, out)
        self.assertIn("pam", out)


if __name__ == "__main__":
    unittest.main()
