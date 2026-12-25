# AI-hint: Offline package-install contracts and portable Open Terminal image wiring.
# AI-related: automation/59-tools.sh, usr/share/mios/mios.toml, tools/native/mios-open-terminal-shell.rs
# AI-functions: OpenTerminalImageTests
# Scaffolded with mios new python-test; no downloads, installs or service operations.
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
import unittest
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402

ROOT = Path(os.environ.get("MIOS_TEST_ROOT", Path(__file__).resolve().parents[1]))
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
VENV = "/usr/lib/mios/open-terminal/.venv"


class OpenTerminalImageTests(unittest.TestCase):
    def install(self, *, enabled="true", arch="x86_64", missing=False,
                bad_hash=False, fail_runtime=False):
        source = (ROOT / "automation/59-tools.sh").read_text()
        body = source.split("# BEGIN MIOS OPEN TERMINAL INSTALL\n")[1]
        body = body.split("\nmios_install_open_terminal\n")[0]
        # All destination commands are shell stubs; no venv is ever created.
        with tempfile.TemporaryDirectory(prefix="mios-terminal-test-") as tmp:
            base = Path(tmp)
            lock = base / "runtime.lock"
            if not missing:
                lock.write_text("reviewed fixture\n")
            tools = json.loads((ROOT / "usr/share/mios/open-terminal/build-tools.json").read_text())
            if bad_hash:
                tools[0]["sha256"] = "invalid"
            (base / "build.json").write_text(json.dumps(tools))
            log = base / "calls"
            stub_venv = "/usr/lib/mios/mios-terminal-test-absent/.venv"
            body = body.replace(VENV, stub_venv)
            settings = {
                "open_terminal.install.enable": enabled,
                "open_terminal.install.architecture": arch,
                "open_terminal.install.python": "mock_python",
                "open_terminal.install.artifact_lock": "/runtime.lock",
                "open_terminal.install.build_tools": "/build.json",
                "open_terminal.version": "0.17.21",
            }
            cases = "\n".join(f"{shlex.quote(k)}) printf '%s\\n' {shlex.quote(v)} ;;" for k, v in settings.items())
            script = f"""set -euo pipefail
_src={shlex.quote(tmp)}
_toml_get() {{ case "$1.$2" in
{cases}
*) return 9;; esac; }}
mios_log() {{ :; }}
mios_warn() {{ :; }}
mios_ok() {{ :; }}
mios_err() {{ printf '%s\\n' "$*" >&2; }}
mios-unit-gen() {{ printf '%s\\n' '[Unit]' 'Description=fixture'; }}
install() {{ :; }}
uname() {{ printf '%s\\n' x86_64; }}
record() {{ printf '%s\\t' "$@" >>{shlex.quote(str(log))}; printf '\\n' >>{shlex.quote(str(log))}; }}
mock_python() {{ record BASE "$@"; }}
native_getter() {{ {shlex.quote(str(ROOT / "tools/lib/native.sh"))} mios-toml-get "$@"; }}
MIOS_TOML_GET=native_getter
function {stub_venv}/bin/python() {{
    record VENV "$@"
    if [[ {str(fail_runtime).lower()} == true && " $* " == *" --no-build-isolation "* ]]; then return 17; fi
}}
{body}
mios_install_open_terminal
"""
            result = subprocess.run(["bash", "--noprofile", "--norc"], input=script,
                                    text=True, capture_output=True, timeout=5)
            calls = [line.split("\t")[:-1] for line in log.read_text().splitlines()] if log.exists() else []
            self.assertFalse(Path(stub_venv).exists(), "fixture must never create an installed venv")
            return result, calls

    def test_optional_install_uses_only_hash_locked_isolated_dependencies(self):
        result, calls = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        installs = [c for c in calls if "install" in c]
        self.assertEqual(len(installs), 2)
        for call in installs:
            for flag in ["--isolated", "--require-hashes", "--no-deps", "--no-cache-dir", "--no-compile"]:
                self.assertIn(flag, call)
        self.assertIn("--no-build-isolation", installs[1])
        self.assertTrue(any("check" in call for call in calls))
        self.assertEqual(calls[-1][-1], SSOT["open_terminal"]["version"])

    def test_disabled_and_unsupported_architectures_do_no_package_work(self):
        for options in [{"enabled": "false"}, {"arch": "aarch64"}]:
            result, calls = self.install(**options)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(calls, [])

    def test_invalid_enable_and_missing_locks_fail_before_package_work(self):
        for options in [{"enabled": "maybe"}, {"missing": True}]:
            result, calls = self.install(**options)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(calls, [])

    def test_bad_build_tool_hash_fails_before_venv_creation(self):
        result, calls = self.install(bad_hash=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any("venv" in call or call[0] == "VENV" for call in calls))

    def test_runtime_install_failure_is_not_swallowed(self):
        result, calls = self.install(fail_runtime=True)
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertFalse(any("check" in call for call in calls))

    def test_host_identity_is_not_baked_as_an_etc_override(self):
        self.assertFalse((ROOT / "etc/systemd/system/mios-open-terminal.service").exists())
        self.assertFalse((ROOT / "etc/mios/mios.d/58-open-terminal.toml").exists())
        unit = SSOT["units"]["mios-open-terminal.service"]
        self.assertEqual(unit["Service"]["User"], "${MIOS_IDENTITY_USERNAME}")
        self.assertEqual(unit["Service"]["Restart"], "no")
        self.assertEqual(unit["Unit"]["ConditionPathExists"], "/etc/mios/open-terminal/api.key")
        self.assertIn(VENV + "/bin/open-terminal", unit["Unit"]["ConditionFileIsExecutable"])
        self.assertIn("--host ${MIOS_NETWORK_LOOPBACK:-required}", unit["Service"]["ExecStart"])

    def test_native_adapter_is_a_catalogued_cargo_target(self):
        catalog = SSOT["build"]["native"]["categories"]["services"]
        self.assertIn("mios-open-terminal-shell", catalog["binaries"])
        self.assertEqual(catalog["install_dir"], "/usr/libexec/mios")
        member = tomllib.loads((ROOT / "tools/native/mios-gen/Cargo.toml").read_text())
        binary = next(row for row in member["bin"] if row["name"] == "mios-open-terminal-shell")
        self.assertTrue((ROOT / "tools/native/mios-gen" / binary["path"]).is_file())

    def test_runtime_artifact_closure_has_hashes_and_matches_reviewed_pins(self):
        directory = ROOT / "usr/share/mios/open-terminal"
        lines = [line for line in (directory / "requirements-artifacts.lock").read_text().splitlines() if line.strip() and not line.startswith("#")]
        names = set()
        for line in lines:
            match = re.fullmatch(r"([a-zA-Z0-9_.-]+) @ https://files\.pythonhosted\.org/\S+ --hash=sha256:[a-f0-9]{64}", line)
            self.assertIsNotNone(match, line)
            names.add(match[1].lower().replace("_", "-"))
        pins = {line.split("==")[0].lower().replace("_", "-") for line in (directory / "requirements-pinned.txt").read_text().splitlines() if "==" in line}
        self.assertEqual(names, pins)
        self.assertEqual(len(lines), 48)

    def test_configurator_declares_install_shell_and_port_controls(self):
        keys = {f"open_terminal.{section}.{key}" for section in ["install", "shell"] for key in SSOT["open_terminal"][section]} | {"ports.open_terminal"}
        got = fields(*keys)
        self.assertEqual(set(got), keys)
        self.assertEqual(got["open_terminal.shell.environment"]["kind"], "list")


if __name__ == "__main__":
    unittest.main()
