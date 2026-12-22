#!/usr/bin/env python3
# AI-hint: Runs the template conformance drift checks on scratch trees: pass, fail, skip and missing-tool verdicts, and the hand-over to a native checker.
# AI-related: automation/98-drift-checks.sh, tools/lib/miosd.sh, usr/libexec/mios/check-template-conformance, src/mios-rs/mios-runtime/src/port/check_template_conformance.rs
# AI-functions: TestConformanceGolden, run_gate_check, prepare_gate_fixture

import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MIOSD = os.path.join(ROOT, "tools/lib/miosd.sh")
GATE = os.path.join(ROOT, "automation/98-drift-checks.sh")

class TestConformanceGolden(unittest.TestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_conform_test_")
        # Copy mios.toml for templates matching config
        os.makedirs(os.path.join(self.tmpdir, "usr/share/mios"), exist_ok=True)
        shutil.copy(
            os.path.join(ROOT, "usr/share/mios/mios.toml"),
            os.path.join(self.tmpdir, "usr/share/mios/mios.toml")
        )

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def run_gate_check(self, root_dir, *, strict, hide_python=False,
                       env_overrides=None, check_name="check_template_conformance"):
        env = os.environ.copy()
        env["MIOS_DRIFT_CHECK_ROOT"] = root_dir
        env.pop("MIOS_DRIFT_CHECK_SOFT", None)
        if strict:
            env["CI"] = "true"
        else:
            for key in ("CI", "MIOS_STRICT", "MIOS_DRIFT_REQUIRE_TOOLS"):
                env.pop(key, None)
        env.update(env_overrides or {})

        if hide_python:
            tool_dir = os.path.join(self.tmpdir, "path-without-python")
            os.makedirs(tool_dir, exist_ok=True)
            for name in ("cp", "dirname", "git", "mktemp", "rm"):
                source = shutil.which(name)
                self.assertIsNotNone(source, f"test requires {name}")
                os.symlink(source, os.path.join(tool_dir, name))
            env["PATH"] = tool_dir

        bash = shutil.which("bash") or "/bin/bash"
        result = subprocess.run(
            [bash, GATE, check_name],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        if "needs miosd: " in result.stderr:
            self.skipTest(result.stderr.strip())
        return result

    def prepare_gate_fixture(self):
        os.makedirs(os.path.join(self.tmpdir, "usr/libexec/mios"))
        os.symlink("../../bin/miosd",
                   os.path.join(self.tmpdir, "usr/libexec/mios/check-template-conformance"))
        tool = os.path.join(self.tmpdir, "usr/libexec/mios/mios-test-tool.py")
        with open(tool, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n# AI-hint: Test tool\n# AI-related: none\n# AI-functions: main\ndef main(): pass\n")
        os.chmod(tool, 0o755)

    def track_nothing(self):
        subprocess.run(["git", "init", "-q", self.tmpdir], check=True)

    def test_native_checker_gets_the_arguments_and_decides(self):
        native = os.path.join(self.tmpdir, "native-checker")
        with open(native, "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 3\n")
        os.chmod(native, 0o755)

        result = subprocess.run(
            [MIOSD, "check-template-conformance", "--root", self.tmpdir, "--max-unconforming", "7"],
            capture_output=True, text=True,
            env={**os.environ, "CI": "true", "MIOS_THEME_ROOT": ROOT,
                 "MIOS_TOML_ROOT": self.tmpdir, "MIOS_CONFORM_BIN": native},
        )
        if result.returncode == 127:
            self.skipTest(result.stderr.strip())
        self.assertEqual(result.returncode, 3)
        self.assertEqual(result.stdout.splitlines(),
                         ["--root", self.tmpdir, "--max-unconforming", "7"])

    def test_gate_fails_clearly_when_checker_file_is_missing_in_ci(self):
        result = self.run_gate_check(self.tmpdir, strict=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("check-template-conformance not found", result.stderr)

    def test_gate_fails_clearly_when_python_is_missing_in_ci(self):
        result = self.run_gate_check(self.tmpdir, strict=True, hide_python=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("check_template_conformance requires python3", result.stderr)

    def test_gate_fails_clearly_when_python_is_missing_in_mios_strict_mode(self):
        result = self.run_gate_check(
            self.tmpdir,
            strict=False,
            hide_python=True,
            env_overrides={"MIOS_STRICT": "1"},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("check_template_conformance requires python3", result.stderr)

    def test_gate_skips_when_python_is_missing_interactively(self):
        result = self.run_gate_check(self.tmpdir, strict=False, hide_python=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("SKIP: template conformance requires python3", result.stderr)

    def test_template_self_conformance_fails_closed_without_python_in_ci(self):
        result = self.run_gate_check(
            self.tmpdir,
            strict=True,
            hide_python=True,
            check_name="check_template_self_conformance",
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("check_template_self_conformance requires python3", result.stderr)

    def test_template_self_conformance_skips_without_python_interactively(self):
        result = self.run_gate_check(
            self.tmpdir,
            strict=False,
            hide_python=True,
            check_name="check_template_self_conformance",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("SKIP: template self-conformance requires python3", result.stderr)

    def test_gate_passes_a_valid_offline_fixture(self):
        self.prepare_gate_fixture()
        result = self.run_gate_check(
            self.tmpdir,
            strict=True,
            env_overrides={
                "MIOS_CONFORM_BIN": os.path.join(self.tmpdir, "no-native-checker")
            },
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("template conformance: all new files conform", result.stdout)

    def test_gate_fails_on_a_nonconforming_file(self):
        self.prepare_gate_fixture()
        os.chmod(os.path.join(self.tmpdir, "usr/libexec/mios/mios-test-tool.py"), 0o644)
        result = self.run_gate_check(
            self.tmpdir, strict=False,
            env_overrides={"MIOS_CONFORM_BIN": os.path.join(self.tmpdir, "no-native-checker")},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("mios-test-tool.py: Missing executable bit", result.stderr)

    def test_gate_fails_closed_with_nothing_to_check_in_ci(self):
        self.prepare_gate_fixture()
        self.track_nothing()
        result = self.run_gate_check(
            self.tmpdir, strict=True,
            env_overrides={"MIOS_CONFORM_BIN": os.path.join(self.tmpdir, "no-native-checker")},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no files to check", result.stderr)

    def test_gate_skips_with_nothing_to_check_interactively_without_claiming_pass(self):
        self.prepare_gate_fixture()
        self.track_nothing()
        result = self.run_gate_check(
            self.tmpdir, strict=False,
            env_overrides={"MIOS_CONFORM_BIN": os.path.join(self.tmpdir, "no-native-checker")},
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("SKIP: template conformance unavailable", result.stdout)
        self.assertNotIn("all new files conform", result.stdout)

if __name__ == "__main__":
    result = unittest.main(exit=False).result
    # A skipped case is exit 77, never a pass.
    sys.exit(1 if not result.wasSuccessful() else 77 if result.skipped else 0)
