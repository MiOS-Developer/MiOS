#!/usr/bin/env python3
# AI-hint: Two-sided controls for task_3428 -- mios-mcp.service gets its MCP port from the resolver-rendered install.env, never a unit literal (Law 7).
# AI-related: usr/lib/systemd/system/mios-mcp.service, usr/libexec/mios/mcp-server-runner, usr/lib/mios/mios_toml.py, usr/share/mios/mios.toml
# AI-functions: render_exports, run_preamble, unit_port_literals, TestMcpPort
"""task_3428: WHEN mios-mcp.service starts THE SYSTEM SHALL have its MCP port
defined -- by the resolver-rendered /etc/mios/install.env, not a literal.

* the exports the resolver renders from the vendor mios.toml carry
  MIOS_PORTS_MCP equal to [ports].mcp;
* mcp-server-runner's preamble, run under exactly that environment (ambient
  MIOS_* scrubbed), resolves MIOS_PORTS_MCP to that value;
* when an image has only the port projection, the runner recovers the
  missing endpoint from the canonical local Agent Pipe projection;
* neither the unit nor its [units."mios-mcp.service"] SSOT mirror assigns a
  MIOS_* port literal.

Negative controls: the same environment without the port names must stop
the runner with its named error, and a planted Environment=MIOS_PORTS_MCP=<n>
must be named by the literal check.
"""
from __future__ import annotations

import ast
import os
import re
import shlex
import subprocess
import sys
import tomllib
import unittest
import tempfile
import types
from pathlib import Path
from unittest.mock import Mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, "..", "..", ".."))
_RUNNER = os.path.join(_ROOT, "usr", "libexec", "mios", "mcp-server-runner")
_UNIT = os.path.join(_ROOT, "usr", "lib", "systemd", "system", "mios-mcp.service")
_TOML = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
_PORT_NAMES = ("MIOS_PORTS_MCP",)
_LITERAL = re.compile(r"""^\s*Environment\s*=\s*"?(MIOS_\w*PORT\w*)=(\d+)""", re.MULTILINE)

sys.path.insert(0, os.path.join(_ROOT, "usr", "lib", "mios"))
import mios_toml  # noqa: E402


def load_vendor() -> dict:
    with open(_TOML, "rb") as f:
        return tomllib.load(f)


def render_exports(data: dict) -> dict[str, str]:
    """What the resolver writes to install.env for this vendor layer."""
    return mios_toml.emit_exports(data)


def run_preamble(
    env: dict[str, str],
    projected: dict[str, str] | None = None,
    *,
    resolver_fails: bool = False,
) -> subprocess.CompletedProcess:
    """Run mcp-server-runner up to its export line, then print the port."""
    with open(_RUNNER, "r", encoding="utf-8") as f:
        lines = f.read().splitlines()
    end = next(i for i, line in enumerate(lines) if line.startswith("export MIOS_AI_ENDPOINT"))
    preamble = "\n".join(lines[: end + 1])
    clean = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    clean.update(env)
    script = preamble.replace('"$(dirname "${BASH_SOURCE[0]}")', '"' + os.path.dirname(_RUNNER))
    with tempfile.TemporaryDirectory() as td:
        resolver = Path(td) / "resolver"
        if projected is not None:
            rows = "".join(f"{key}={val}\n" for key, val in projected.items())
            resolver.write_text(
                "#!/bin/sh\n"
                'test "$#" -eq 1 && test "$1" = --emit=install-env || exit 91\n'
                f"printf %s {shlex.quote(rows)}\n"
                f"exit {int(resolver_fails)}\n"
            )
            resolver.chmod(0o700)
        script = script.replace("/usr/libexec/mios/mios-resolver", shlex.quote(str(resolver)))
        script += '\necho "PORT=$MIOS_PORTS_MCP"; echo "ENDPOINT=$MIOS_AI_ENDPOINT"'
        return subprocess.run(["bash", "-c", script],
                              env=clean, capture_output=True, text=True, timeout=30)


def unit_port_literals(unit_text: str, unit_table: dict) -> list[str]:
    """Every MIOS_* port name a unit (or its SSOT mirror) assigns a number."""
    found = [f"{name}={val}" for name, val in _LITERAL.findall(unit_text)]
    env = unit_table.get("Environment", [])
    for entry in [env] if isinstance(env, str) else env:
        m = re.match(r'"?(MIOS_\w*PORT\w*)=(\d+)', entry)
        if m:
            found.append(f"[units] {m.group(1)}={m.group(2)}")
    return found


class TestMcpPort(unittest.TestCase):
    def setUp(self) -> None:
        self.data = load_vendor()
        self.exports = render_exports(self.data)
        ports = self.data["ports"]
        self.want = str(int(ports["mcp"]) + int(ports.get("stack_id", 0)) * 10000)

    def test_install_env_supplies_the_port(self) -> None:
        for name in ("MIOS_PORTS_MCP", "MIOS_PORTS_MCP"):
            self.assertEqual(self.exports.get(name), self.want, name)

    def test_runner_resolves_from_install_env_alone(self) -> None:
        r = run_preamble(self.exports)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"PORT={self.want}", r.stdout)

    def test_unit_carries_no_port_literal(self) -> None:
        with open(_UNIT, "r", encoding="utf-8") as f:
            text = f.read()
        self.assertIn("EnvironmentFile=-/etc/mios/install.env", text)
        table = self.data["units"]["mios-mcp.service"]["Service"]
        self.assertEqual(unit_port_literals(text, table), [])

    def test_negative_runner_names_missing_port(self) -> None:
        env = {k: v for k, v in self.exports.items() if k not in _PORT_NAMES}
        r = run_preamble(env)
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("MIOS_PORTS_MCP is unset", r.stderr)
        self.assertNotIn("PORT=", r.stdout)

    def test_ports_only_image_recovers_the_canonical_local_endpoint(self) -> None:
        r = run_preamble({"MIOS_PORTS_MCP": self.want}, self.exports)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"PORT={self.want}", r.stdout)
        self.assertIn(f"ENDPOINT={self.exports['MIOS_AI_ENDPOINT']}", r.stdout)

    def test_missing_install_env_recovers_both_values(self) -> None:
        r = run_preamble({}, self.exports)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(f"PORT={self.want}", r.stdout)
        self.assertIn(f"ENDPOINT={self.exports['MIOS_AI_ENDPOINT']}", r.stdout)

    def test_canonical_recovery_never_supplies_a_remote_or_wrong_port(self) -> None:
        for endpoint in ("https://example.invalid/v1", "http://localhost:1/v1"):
            with self.subTest(endpoint=endpoint):
                bad = dict(self.exports, MIOS_AI_ENDPOINT=endpoint)
                r = run_preamble({}, bad)
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("MIOS_AI_ENDPOINT is unset", r.stderr)

    def test_invalid_mcp_port_remains_unset(self) -> None:
        for port in ("0", "65536", "not-a-port"):
            with self.subTest(port=port):
                bad = dict(self.exports, MIOS_PORTS_MCP=port)
                r = run_preamble({}, bad)
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("MIOS_PORTS_MCP is unset", r.stderr)

    def test_failed_resolver_cannot_supply_partial_values(self) -> None:
        r = run_preamble({}, self.exports, resolver_fails=True)
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("MIOS_AI_ENDPOINT is unset", r.stderr)

    def test_negative_planted_literal_is_named(self) -> None:
        with open(_UNIT, "r", encoding="utf-8") as f:
            text = f.read()
        planted = text.replace("EnvironmentFile=-/etc/mios/install.env\n",
                               "EnvironmentFile=-/etc/mios/install.env\nEnvironment=MIOS_PORTS_MCP=8770\n", 1)
        self.assertNotEqual(planted, text, "plant did not apply")
        table = dict(self.data["units"]["mios-mcp.service"]["Service"], Environment="MIOS_PORTS_MCP=8770")
        self.assertEqual(unit_port_literals(planted, table),
                         ["MIOS_PORTS_MCP=8770", "[units] MIOS_PORTS_MCP=8770"])


class TestMcpSdkEntrypoint(unittest.TestCase):
    """A venv symlink is a different Python environment even with one ELF target."""
    @staticmethod
    def bootstrap(sdk_python, current_python, sdk_version):
        server = Path(_ROOT) / "usr/libexec/mios/mios-mcp-server"
        tree = ast.parse(server.read_text())
        main = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "main")
        start = next(i for i, node in enumerate(main.body)
                     if isinstance(node, ast.Try) and any(isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == 'version' and call.args and isinstance(call.args[0], ast.Constant) and call.args[0].value == 'mcp' for call in ast.walk(node)))
        end = next(i for i in range(start + 1, len(main.body))
                   if isinstance(main.body[i], ast.If) and any(isinstance(n, ast.Raise) for n in ast.walk(main.body[i])))
        code = compile(ast.Module(body=main.body[start:end + 1], type_ignores=[]), str(server), "exec")
        executed = Mock(side_effect=RuntimeError("selected-sdk-entrypoint"))
        namespace = {"os": types.SimpleNamespace(path=os.path, environ={"MIOS_MCP_PYTHON": str(sdk_python)}, execv=executed),
                     "sys": types.SimpleNamespace(executable=str(current_python), argv=[str(server), "--tmux-only"]),
                     "version": lambda package: sdk_version, "__file__": str(server)}
        return code, namespace, executed

    def test_venv_symlink_reexecutes_even_with_same_real_interpreter(self):
        with tempfile.TemporaryDirectory(prefix="mios-sdk-entrypoint-") as folder:
            venv_python = Path(folder) / "python3"
            venv_python.symlink_to(sys.executable)
            self.assertEqual(os.path.realpath(venv_python), os.path.realpath(sys.executable))
            code, namespace, executed = self.bootstrap(venv_python, sys.executable, "1.0.0")
            with self.assertRaisesRegex(RuntimeError, "selected-sdk-entrypoint"):
                exec(code, namespace)
            self.assertEqual(executed.call_args.args[0], str(venv_python))
            self.assertEqual(executed.call_args.args[1][-1], "--tmux-only")

    def test_selected_environment_with_old_sdk_stops_instead_of_looping(self):
        code, namespace, executed = self.bootstrap(sys.executable, sys.executable, "1.0.0")
        with self.assertRaisesRegex(SystemExit, "SDK 2.x"):
            exec(code, namespace)
        executed.assert_not_called()

    def test_current_sdk_does_not_restart(self):
        code, namespace, executed = self.bootstrap(sys.executable, sys.executable, "2.3.0")
        exec(code, namespace)
        executed.assert_not_called()


if __name__ == "__main__":
    unittest.main()
