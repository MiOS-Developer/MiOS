#!/usr/bin/env python3
"""Task 2090: Cockpit Link proxy target floats and renders from SSOT."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNIT = "usr/lib/systemd/system/mios-cockpit-link.service"


def executable(candidates):
    return next((p for p in candidates if os.access(p, os.X_OK)), None)


def renderer():
    return executable(("/usr/libexec/mios/mios-render-quadlets",
                       str(ROOT / "tools/native/target/release/mios-render-quadlets"),
                       str(ROOT / "tools/native/target/debug/mios-render-quadlets")))


def hardcode_linter():
    return executable(("/usr/libexec/mios/mios-hardcode-lint",
                       str(ROOT / "tools/native/target/release/mios-hardcode-lint"),
                       str(ROOT / "tools/native/target/debug/mios-hardcode-lint")))


def render_default(source):
    return (source
            .replace(b"${MIOS_NETWORK_LOOPBACK:-127.0.0.1}", b"127.0.0.1")
            .replace(b"${MIOS_PORTS_COCKPIT_INTERNAL:-9090}", b"9090"))


class CockpitLinkService(unittest.TestCase):
    def test_source_uses_loopback_and_cockpit_internal(self):
        source = (ROOT / UNIT).read_bytes()
        self.assertIn(b"${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_COCKPIT_INTERNAL:-9090}", source)
        self.assertNotIn(b"127.0.0.1:9090", source)
        linter = hardcode_linter()
        if not linter:
            self.skipTest("no mios-hardcode-lint binary")
        result = subprocess.run([linter, UNIT], cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS: 1 file(s) scanned", result.stdout)

    def test_render_is_byte_identical_to_expected_loopback_target(self):
        binary = renderer()
        if not binary:
            self.skipTest("no mios-render-quadlets binary")
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "usr/share/mios").mkdir(parents=True)
            shutil.copy(ROOT / "usr/share/mios/mios.toml", root / "usr/share/mios/mios.toml")
            target = root / UNIT
            target.parent.mkdir(parents=True, exist_ok=True)
            source = (ROOT / UNIT).read_bytes()
            target.write_bytes(source)
            env = dict(os.environ, MIOS_NETWORK_LOOPBACK="127.0.0.1",
                       MIOS_PORTS_COCKPIT_INTERNAL="9090")
            result = subprocess.run([binary, "--root", str(root)], env=env,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            rendered = target.read_bytes()
            self.assertEqual(rendered, render_default(source))
            self.assertIn(b"ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:9090\n", rendered)
            self.assertNotIn(b"${", rendered)

    def test_linter_rejects_planted_literal_proxy_target(self):
        linter = hardcode_linter()
        if not linter:
            self.skipTest("no mios-hardcode-lint binary")
        with tempfile.TemporaryDirectory() as td:
            target = Path(td) / "mios-cockpit-link.service"
            target.write_text("[Service]\nExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:9090\n")
            result = subprocess.run([linter, str(target)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("HARDCODED-PORT/IP", result.stderr)
            self.assertIn(":9090", result.stderr)


if __name__ == "__main__":
    unittest.main()
