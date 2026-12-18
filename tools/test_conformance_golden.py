#!/usr/bin/env python3
# AI-hint: Golden CLI fixture and template conformance test runner against committed independent golden.snap without auto-regeneration.
# AI-related: usr/libexec/mios/check-template-conformance, tests/templates/golden.snap, usr/libexec/mios/mios-new
# AI-functions: test_templates_match_independent_golden_snapshot, test_tampered_template_detection, test_conformant_mini_tree, test_missing_ai_hint_header

import hashlib
import importlib.machinery
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK_BIN = os.path.join(ROOT, "usr/libexec/mios/check-template-conformance")
GATE = os.path.join(ROOT, "automation/98-drift-checks.sh")
GOLDEN_SNAPSHOT = os.path.join(ROOT, "tests/templates/golden.snap")
SYS_LIBEXEC = os.path.join(ROOT, "usr/libexec/mios")

# Load extensionless script mios-new
loader = importlib.machinery.SourceFileLoader("mios_new", os.path.join(SYS_LIBEXEC, "mios-new"))
spec = importlib.util.spec_from_loader(loader.name, loader)
mios_new = importlib.util.module_from_spec(spec)
loader.exec_module(mios_new)

TYPES = [
    "adr", "roadmap-ws", "markdown-doc", "roadmap", "automation-step",
    "drift-check", "bash-verb", "bash-tool", "bash", "python-module",
    "python-test", "python-tool", "rust", "typescript", "powershell",
    "toml-config", "yaml", "json-schema", "systemd-unit", "quadlet"
]

def render_for_type(type_name):
    tmpl_path = os.path.join(ROOT, "usr/share/mios/templates", type_name)
    with open(tmpl_path, "r", encoding="utf-8") as f:
        content = f.read()
    name = "0012-sample-test" if type_name == "adr" else "sample-test"
    rendered = mios_new.render_template(content, name, type_name)
    return re.sub(r"\d{4}-\d{2}-\d{2}", "2026-07-17", rendered)

def parse_golden_sections(text):
    parts = re.split(r"^--8<-- (\S+)\n", text, flags=re.M)
    if parts[0]:
        raise ValueError("text before first --8<-- marker")
    return dict(zip(parts[1::2], parts[2::2]))

class TestConformanceGolden(unittest.TestCase):
    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios_conform_test_")
        # Copy mios.toml for templates matching config
        os.makedirs(os.path.join(self.tmpdir, "usr/share/mios"), exist_ok=True)
        shutil.copy(
            os.path.join(ROOT, "usr/share/mios/mios.toml"),
            os.path.join(self.tmpdir, "usr/share/mios/mios.toml")
        )
        self.install_tagger_fixture()

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def run_check(self, root_dir, max_unconforming=0, env_overrides=None,
                  clear_env=()):
        env = os.environ.copy()
        for key in clear_env:
            env.pop(key, None)
        env["MIOS_THEME_ROOT"] = ROOT
        env["MIOS_TOML_ROOT"] = root_dir
        env.update(env_overrides or {})
        cmd = [sys.executable, CHECK_BIN, "--root", root_dir, "--max-unconforming", str(max_unconforming)]
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
        return res.returncode, res.stdout, res.stderr

    def run_python_checker(self, **kwargs):
        # This suite covers the Python fallback even when a native binary is
        # installed in the developer or CI environment.
        env_overrides = {
            "MIOS_CONFORM_BIN": os.path.join(self.tmpdir, "no-native-checker")
        }
        env_overrides.update(kwargs.pop("env_overrides", {}))
        return self.run_check(
            self.tmpdir,
            env_overrides=env_overrides,
            **kwargs,
        )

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
        return subprocess.run(
            [bash, GATE, check_name],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )

    def prepare_gate_fixture(self):
        self.install_tagger_fixture()
        lib_dir = os.path.join(self.tmpdir, "usr/lib/mios")
        os.makedirs(lib_dir, exist_ok=True)
        shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_toml.py"),
                     os.path.join(lib_dir, "mios_toml.py"))
        shutil.copy2(CHECK_BIN,
                     os.path.join(self.tmpdir, "usr/libexec/mios/check-template-conformance"))
        tool = os.path.join(self.tmpdir, "usr/libexec/mios/mios-test-tool.py")
        with open(tool, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n# AI-hint: Test tool\n# AI-related: none\n# AI-functions: main\ndef main(): pass\n")

    def install_tagger_fixture(self):
        tagger_dir = os.path.join(self.tmpdir, "usr/lib/mios/mios_tools")
        os.makedirs(tagger_dir, exist_ok=True)
        os.makedirs(os.path.join(self.tmpdir, "usr/libexec/mios"), exist_ok=True)
        for name in ("__init__.py", "ai_tag.py"):
            shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_tools", name),
                         os.path.join(tagger_dir, name))

    def remove_tagger_fixture(self):
        os.unlink(os.path.join(self.tmpdir, "usr/lib/mios/mios_tools/ai_tag.py"))

    def test_templates_match_independent_golden_snapshot(self):
        self.assertTrue(os.path.isfile(GOLDEN_SNAPSHOT), "Independent golden snapshot missing: tests/templates/golden.snap")
        with open(GOLDEN_SNAPSHOT, "rb") as f:
            sha_before = hashlib.sha256(f.read()).hexdigest()

        with open(GOLDEN_SNAPSHOT, "r", encoding="utf-8", newline="") as f:
            sections = parse_golden_sections(f.read())

        self.assertEqual(sorted(sections), sorted(TYPES), "Snapshot sections differ from TYPES")
        for t in TYPES:
            expected = render_for_type(t)
            actual = sections.get(t)
            self.assertEqual(actual, expected, f"Mismatch in golden snapshot for template '{t}'")

        with open(GOLDEN_SNAPSHOT, "rb") as f:
            sha_after = hashlib.sha256(f.read()).hexdigest()
        self.assertEqual(sha_before, sha_after, "Golden snapshot was modified during test run! Auto-regeneration is strictly forbidden.")

    def test_tampered_template_detection(self):
        # Two-sided negative control: perturbing rendered output triggers mismatch assertion
        rendered = render_for_type("rust")
        tampered = rendered + " "
        with open(GOLDEN_SNAPSHOT, "r", encoding="utf-8", newline="") as f:
            sections = parse_golden_sections(f.read())
        with self.assertRaises(AssertionError):
            self.assertEqual(sections.get("rust"), tampered)

    def test_conformant_mini_tree(self):
        # Create a conformant python tool
        bin_dir = os.path.join(self.tmpdir, "usr/libexec/mios")
        os.makedirs(bin_dir, exist_ok=True)
        fpath = os.path.join(bin_dir, "mios-test-tool.py")
        with open(fpath, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n# AI-hint: Test tool\n# AI-related: none\n# AI-functions: main\n\ndef main():\n    pass\n")

        code, stdout, stderr = self.run_check(self.tmpdir)
        self.assertEqual(code, 0)
        self.assertIn("[conformance] checked=", stdout)
        self.assertIn("unconforming=0", stdout)

    def test_missing_ai_hint_header(self):
        bin_dir = os.path.join(self.tmpdir, "usr/libexec/mios")
        os.makedirs(bin_dir, exist_ok=True)
        fpath = os.path.join(bin_dir, "mios-no-hint.py")
        with open(fpath, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n\ndef main():\n    pass\n")

        code, stdout, stderr = self.run_check(self.tmpdir)
        self.assertEqual(code, 1)
        self.assertIn("Missing AI-hint header", stderr)

    def test_python_checker_accepts_conforming_fixture(self):
        self.install_tagger_fixture()
        bin_dir = os.path.join(self.tmpdir, "usr/libexec/mios")
        tool = os.path.join(bin_dir, "mios-test-tool.py")
        with open(tool, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n# AI-hint: Test tool\n# AI-related: none\n# AI-functions: main\ndef main(): pass\n")

        code, stdout, stderr = self.run_python_checker()
        self.assertEqual(code, 0, stderr)
        self.assertIn("[conformance] checked=", stdout)
        self.assertIn("unconforming=0", stdout)

    def test_missing_tagger_fails_closed_when_ci_is_set(self):
        self.remove_tagger_fixture()
        code, _stdout, stderr = self.run_python_checker(
            env_overrides={"CI": "true", "MIOS_STRICT": "0"},
        )
        self.assertEqual(code, 1)
        self.assertIn("FAIL: mios-ai-tag was not found", stderr)
        self.assertIn("strict run", stderr)

    def test_missing_tagger_degrades_open_interactively(self):
        self.remove_tagger_fixture()
        code, _stdout, stderr = self.run_python_checker(
            clear_env=("CI", "MIOS_STRICT", "MIOS_DRIFT_REQUIRE_TOOLS"),
        )
        self.assertEqual(code, 0, stderr)
        self.assertIn("Warning: mios-ai-tag was not found", stderr)
        self.assertIn("interactive run", stderr)

    def test_missing_tagger_fails_before_native_checker_dispatch(self):
        self.remove_tagger_fixture()
        native = os.path.join(self.tmpdir, "native-checker")
        with open(native, "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\nprintf 'NATIVE-CHECKER-WAS-RUN\\n'\nexit 0\n")
        os.chmod(native, 0o755)

        code, stdout, stderr = self.run_check(
            self.tmpdir,
            env_overrides={"CI": "true", "MIOS_CONFORM_BIN": native},
        )
        self.assertEqual(code, 1)
        self.assertIn("mios-ai-tag was not found", stderr)
        self.assertNotIn("NATIVE-CHECKER-WAS-RUN", stdout + stderr)

    def test_unimportable_tagger_fails_with_clear_strict_diagnostic(self):
        tagger_dir = os.path.join(self.tmpdir, "usr/lib/mios/mios_tools")
        os.makedirs(tagger_dir, exist_ok=True)
        with open(os.path.join(tagger_dir, "__init__.py"), "w", encoding="utf-8"):
            pass
        with open(os.path.join(tagger_dir, "ai_tag.py"), "w", encoding="utf-8") as f:
            f.write("raise RuntimeError('fixture import failure')\n")

        # The checker imports mios_tools from MIOS_THEME_ROOT/usr/lib/mios, so
        # point it at the scratch tree that carries the broken module.
        shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_toml.py"),
                     os.path.join(self.tmpdir, "usr/lib/mios/mios_toml.py"))
        code, _stdout, stderr = self.run_python_checker(
            env_overrides={"CI": "true", "MIOS_THEME_ROOT": self.tmpdir},
        )
        self.assertEqual(code, 1)
        self.assertIn("mios-ai-tag at", stderr)
        self.assertIn("fixture import failure", stderr)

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

    def test_gate_fails_closed_for_missing_tagger_in_ci(self):
        self.prepare_gate_fixture()
        self.remove_tagger_fixture()
        result = self.run_gate_check(self.tmpdir, strict=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("mios-ai-tag was not found", result.stderr)

    def test_gate_skips_missing_tagger_interactively_without_claiming_pass(self):
        self.prepare_gate_fixture()
        self.remove_tagger_fixture()
        result = self.run_gate_check(self.tmpdir, strict=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("SKIP: template conformance unavailable", result.stdout)
        self.assertNotIn("all new files conform", result.stdout)

if __name__ == "__main__":
    unittest.main()
