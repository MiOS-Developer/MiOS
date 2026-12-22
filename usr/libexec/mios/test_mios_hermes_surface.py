#!/usr/bin/env python3
# AI-hint: Two-sided tests for mios-hermes-surface.py as a program (it writes a Hermes home), the brand patch (frame title, credit, compact banner, status marks), the mcp 2.x compat patch for Hermes' MCP client, and the firstboot transforms that used to switch every Hermes MCP server off.
# AI-related: usr/libexec/mios/mios-hermes-surface.py, src/mios-rs/mios-runtime/src/port/mios_hermes_discord_reactions_patch.rs, tools/lib/miosd.sh, automation/support/hermes-brand-patch.py, automation/support/hermes-mcp-v2-compat-patch.py, usr/libexec/mios/mios-hermes-firstboot, usr/libexec/mios/mios-hermes-soul-sync
# AI-functions: _project, TestHermesConfig, TestBrandPatch, TestMcpV2Compat, TestFirstbootKeepsMcpOn
"""The MiOS face of a Hermes home is projected from mios.toml, never hand-made.

Positive controls run the shipped code against scratch Hermes homes and the
repository's own mios.toml; negative controls plant the pre-fix state (a
disabled mios server, upstream's credit line) and require the code to undo it.
"""
from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_ROOT = _HERE.parents[2]
_PATCH = _ROOT / "automation" / "support" / "hermes-brand-patch.py"
_MCP_PATCH = _ROOT / "automation" / "support" / "hermes-mcp-v2-compat-patch.py"
_SHARE = _ROOT / "usr" / "share" / "mios"


def _project(home: str) -> subprocess.CompletedProcess:
    """Run mios-hermes-surface.py of this checkout on `home` with the vendor settings."""
    env = {**os.environ, "MIOS_VENDOR_TOML": str(_SHARE / "mios.toml"),
           "MIOS_HOST_TOML": os.devnull, "MIOS_USER_TOML": os.devnull}
    return subprocess.run(["bash", str(_ROOT / "tools/lib/miosd.sh"), "mios-hermes-surface.py", "--share", str(_SHARE), home],
                          capture_output=True, text=True, env=env)


class TestHermesConfig(unittest.TestCase):
    def test_the_tool_writes_a_home(self) -> None:
        try:
            import yaml  # noqa: F401
        except ImportError:
            self.skipTest("PyYAML is not installed")
        with tempfile.TemporaryDirectory() as home:
            Path(home, "config.yaml").write_text("mcp_servers:\n  mios:\n    command: x\n    enabled: false\n")
            run = _project(home)
            self.assertEqual(run.returncode, 0, run.stderr)
            skin = json.loads(Path(home, "skins", "mios.yaml").read_text())
            self.assertEqual(skin["name"], "mios")
            import yaml
            config = yaml.safe_load(Path(home, "config.yaml").read_text())
            self.assertNotIn("enabled", config["mcp_servers"]["mios"])
            self.assertEqual(config["display"]["skin"], "mios")


_FIXTURE_BANNER = """VERSION, RELEASE_DATE = "0.19.1", "2026.7.30"


def title():
    base = f"Hermes Agent v{VERSION} ({RELEASE_DATE})"
    return base


def model_line(dim="d"):
    return f"[a]model[/] [dim {dim}]·[/] [dim {dim}]Nous Research[/]"


def logo(console, _logo):
    if True:
        console.print(_logo)
        console.print()
"""
_FIXTURE_CLI = """import hermes_cli.banner


def status(snapshot):
    return f"⚕ {snapshot['model_short']}"


def fragment():
    return ("class:status-bar", " ⚕ ")


def compact(title_color="c", tiny_line="t", dim_color="d"):
    return f"[{title_color}]{tiny_line}[/] [dim {dim_color}]- Nous Research[/]"
"""
_FIXTURE_SKIN = """BRANDING = {}


class _Skin:
    branding = BRANDING


def get_active_skin():
    return _Skin
"""
_PROBE = """import json, sys
sys.path.insert(0, sys.argv[1])
from hermes_cli import skin_engine
skin_engine.BRANDING.update(json.loads(sys.argv[2]))
import cli
from hermes_cli import banner
print(json.dumps([banner.title(), banner.model_line(), cli.status({"model_short": "m"}), cli.fragment()[1], cli.compact()]))
"""


class TestBrandPatch(unittest.TestCase):
    def _tree(self, tree: str) -> None:
        Path(tree, "hermes_cli").mkdir()
        Path(tree, "hermes_cli", "__init__.py").write_text("")
        Path(tree, "hermes_cli", "banner.py").write_text(_FIXTURE_BANNER, encoding="utf-8")
        Path(tree, "hermes_cli", "skin_engine.py").write_text(_FIXTURE_SKIN)
        Path(tree, "cli.py").write_text(_FIXTURE_CLI, encoding="utf-8")

    def _probe(self, tree: str, branding: dict) -> list:
        run = subprocess.run([sys.executable, "-c", _PROBE, tree, json.dumps(branding)],
                             capture_output=True, text=True, encoding="utf-8")
        self.assertEqual(run.returncode, 0, run.stderr)
        return json.loads(run.stdout)

    def test_the_mios_skin_replaces_every_upstream_mark(self) -> None:
        with tempfile.TemporaryDirectory() as tree:
            self._tree(tree)
            for _ in range(2):
                run = subprocess.run([sys.executable, str(_PATCH), tree], capture_output=True, text=True)
                self.assertEqual(run.returncode, 0, run.stdout)
            self.assertEqual(Path(tree, "hermes_cli", "banner.py").read_text(encoding="utf-8").count("def _mios_brand"), 1)
            with tempfile.TemporaryDirectory() as home:
                run = _project(home)
                self.assertEqual(run.returncode, 0, run.stderr)
                skin = json.loads(Path(home, "skins", "mios.yaml").read_text())["branding"]
            title, model, status, fragment, compact = self._probe(tree, skin)
            self.assertEqual(title, skin["title"])
            self.assertEqual(model, "[a]model[/]")
            self.assertEqual((status, fragment), ("m", " "))
            self.assertNotIn("Nous", compact)

    def test_a_skin_without_the_keys_keeps_upstream(self) -> None:
        with tempfile.TemporaryDirectory() as tree:
            self._tree(tree)
            subprocess.run([sys.executable, str(_PATCH), tree], capture_output=True, text=True, check=True)
            title, model, status, fragment, compact = self._probe(tree, {})
            self.assertEqual(title, "Hermes Agent v0.19.1 (2026.7.30)")
            self.assertTrue(model.endswith("[dim d]Nous Research[/]"))
            self.assertEqual((status, fragment), ("⚕ m", " ⚕ "))
            self.assertTrue(compact.endswith("- Nous Research[/]"))

    def test_every_anchor_exists_in_the_installed_hermes(self) -> None:
        import shutil
        installed = Path("/usr/lib/mios/agents/hermes-agent")
        if not (installed / "cli.py").is_file():
            self.skipTest("no Hermes installed here")
        if "MIOS-PATCH: brand" in (installed / "hermes_cli" / "banner.py").read_text(encoding="utf-8"):
            self.skipTest("the installed Hermes is already patched")
        with tempfile.TemporaryDirectory() as tree:
            Path(tree, "hermes_cli").mkdir()
            for rel in ("hermes_cli/banner.py", "cli.py"):
                shutil.copyfile(installed / rel, Path(tree, rel))
            run = subprocess.run([sys.executable, str(_PATCH), tree], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stdout)
            self.assertNotIn("SKIPPED", run.stdout)
            for rel in ("hermes_cli/banner.py", "cli.py"):
                compile(Path(tree, rel).read_text(encoding="utf-8"), rel, "exec")

    def test_upstream_drift_changes_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as tree:
            Path(tree, "hermes_cli").mkdir()
            for rel in ("hermes_cli/banner.py", "cli.py"):
                Path(tree, rel).write_text("nothing to anchor on\n")
            run = subprocess.run([sys.executable, str(_PATCH), tree], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0)
            self.assertIn("SKIPPED", run.stdout)
            self.assertEqual(Path(tree, "cli.py").read_text(), "nothing to anchor on\n")


class TestMcpV2Compat(unittest.TestCase):
    def _patched(self, tree: str) -> Path:
        Path(tree, "tools").mkdir()
        module = Path(tree, "tools", "mcp_tool.py")
        module.write_text("VALUE = 1\n")
        for _ in range(2):
            run = subprocess.run([sys.executable, str(_MCP_PATCH), tree], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stdout)
        return module

    def test_the_patch_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tree:
            self.assertEqual(self._patched(tree).read_text().count("def _mios_mcp_camel_aliases"), 1)

    def test_camel_case_reads_work_on_mcp_2(self) -> None:
        try:
            import mcp.types as types
        except ImportError:
            self.skipTest("the mcp library is not installed")
        if "is_error" not in types.CallToolResult.model_fields:
            self.skipTest("mcp 1.x already uses the camelCase names")
        failed = types.CallToolResult(content=[], is_error=True)
        self.assertFalse(hasattr(failed, "isError"), "negative control: mcp 2.x has no isError")
        with tempfile.TemporaryDirectory() as tree:
            spec = importlib.util.spec_from_file_location("mios_mcp_tool_probe", self._patched(tree))
            spec.loader.exec_module(importlib.util.module_from_spec(spec))
        self.assertTrue(failed.isError)
        tool = types.Tool(name="t", input_schema={"type": "object", "properties": {"path": {"type": "string"}}})
        self.assertEqual(tool.inputSchema["properties"]["path"]["type"], "string")


class TestFirstbootKeepsMcpOn(unittest.TestCase):
    def test_no_transform_switches_mcp_servers_off(self) -> None:
        src = (_HERE / "mios-hermes-firstboot").read_text()
        self.assertNotIn('v["enabled"] = False', src)
        self.assertEqual(src.count('v.pop("enabled", None)'), 2)
        sync = (_HERE / "mios-hermes-soul-sync").read_text()
        self.assertIn("mios-hermes-surface.py", sync)


if __name__ == "__main__":
    unittest.main()
