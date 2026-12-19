#!/usr/bin/env python3
# AI-hint: Two-sided tests for mios-hermes-surface.py (the Hermes skin rendered from mios.toml and the mios MCP server kept on), the banner credit patch, the mcp 2.x compat patch for Hermes' MCP client, and the firstboot transforms that used to switch every Hermes MCP server off.
# AI-related: usr/libexec/mios/mios-hermes-surface.py, automation/support/hermes-banner-credit-patch.py, automation/support/hermes-mcp-v2-compat-patch.py, usr/libexec/mios/mios-hermes-firstboot, usr/libexec/mios/mios-hermes-soul-sync, usr/share/mios/branding/mios.txt
# AI-functions: _load, TestHermesSkin, TestHermesConfig, TestBannerCredit, TestMcpV2Compat, TestFirstbootKeepsMcpOn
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
import tomllib
import unittest
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_ROOT = _HERE.parents[2]
_TOOL = _HERE / "mios-hermes-surface.py"
_PATCH = _ROOT / "automation" / "support" / "hermes-banner-credit-patch.py"
_MCP_PATCH = _ROOT / "automation" / "support" / "hermes-mcp-v2-compat-patch.py"
_SHARE = _ROOT / "usr" / "share" / "mios"


def _load(path: Path, name: str):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class TestHermesSkin(unittest.TestCase):
    def setUp(self) -> None:
        self.surface = _load(_TOOL, "mios_hermes_surface")
        with open(_SHARE / "mios.toml", "rb") as fh:
            self.ssot = tomllib.load(fh)
        self.skin = self.surface.render_skin(self.ssot, _SHARE)

    def test_the_hero_is_the_canonical_logo(self) -> None:
        art = [line.rstrip() for line in (_SHARE / self.ssot["branding"]["logo_ascii"]).read_text().splitlines()
               if line.strip() and not line.startswith("#")]
        self.assertTrue(art, "[branding].logo_ascii names a file with art in it")
        for line in art:
            self.assertIn(line.strip(), self.skin["banner_hero"])
        self.assertIn(self.ssot["mios"]["name"], self.skin["banner_hero"])
        self.assertNotIn("Nous", json.dumps(self.skin))

    def test_every_colour_comes_from_the_palette(self) -> None:
        palette = set(self.ssot["colors"].values())
        self.assertEqual(set(self.skin["colors"]), set(self.surface.ROLES))
        for role, value in self.skin["colors"].items():
            self.assertIn(value, palette, role)

    def test_branding_and_credit_come_from_mios(self) -> None:
        brand = self.skin["branding"]
        self.assertEqual(brand["agent_name"], self.ssot["mios"]["name"])
        self.assertEqual(brand["credit"], self.ssot["mios"]["developer"])

    def test_a_missing_logo_fails_loudly(self) -> None:
        broken = json.loads(json.dumps(self.ssot))
        broken["branding"]["logo_ascii"] = "branding/no-such-logo.txt"
        with self.assertRaises(OSError):
            self.surface.render_skin(broken, _SHARE)


class TestHermesConfig(unittest.TestCase):
    def setUp(self) -> None:
        self.surface = _load(_TOOL, "mios_hermes_surface_cfg")

    def test_a_disabled_mios_server_comes_back_on(self) -> None:
        config = {"mcp_servers": {"mios": {"command": "/usr/libexec/mios/mios-mcp-server", "enabled": False}}}
        out = self.surface.apply_config(config)
        self.assertNotIn("enabled", out["mcp_servers"]["mios"])
        self.assertEqual(out["display"]["skin"], "mios")

    def test_a_chosen_skin_and_other_servers_are_left_alone(self) -> None:
        config = {"display": {"skin": "ares"}, "mcp_servers": {"other": {"enabled": False}}}
        out = self.surface.apply_config(config)
        self.assertEqual(out["display"]["skin"], "ares")
        self.assertFalse(out["mcp_servers"]["other"]["enabled"])

    def test_the_tool_writes_a_home(self) -> None:
        try:
            import yaml  # noqa: F401
        except ImportError:
            self.skipTest("PyYAML is not installed")
        with tempfile.TemporaryDirectory() as home:
            Path(home, "config.yaml").write_text("mcp_servers:\n  mios:\n    command: x\n    enabled: false\n")
            env = {**os.environ, "MIOS_VENDOR_TOML": str(_SHARE / "mios.toml"),
                   "MIOS_HOST_TOML": os.devnull, "MIOS_USER_TOML": os.devnull}
            run = subprocess.run([sys.executable, str(_TOOL), "--share", str(_SHARE), home],
                                 capture_output=True, text=True, env=env)
            self.assertEqual(run.returncode, 0, run.stderr)
            skin = json.loads(Path(home, "skins", "mios.yaml").read_text())
            self.assertEqual(skin["name"], "mios")
            import yaml
            config = yaml.safe_load(Path(home, "config.yaml").read_text())
            self.assertNotIn("enabled", config["mcp_servers"]["mios"])
            self.assertEqual(config["display"]["skin"], "mios")


class TestBannerCredit(unittest.TestCase):
    def test_the_credit_follows_the_skin_and_the_patch_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tree:
            Path(tree, "hermes_cli").mkdir()
            banner = Path(tree, "hermes_cli", "banner.py")
            cli = Path(tree, "cli.py")
            banner.write_text('dim = "x"\nline = f"[dim {dim}]Nous Research[/]"\n')
            cli.write_text('dim_color = "x"\nline = f"[dim {dim_color}]- Nous Research[/]"\n')
            for _ in range(2):
                run = subprocess.run([sys.executable, str(_PATCH), tree], capture_output=True, text=True)
                self.assertEqual(run.returncode, 0, run.stdout)
            for path in (banner, cli):
                self.assertNotIn("Nous Research[/]", path.read_text())
            self.assertEqual(banner.read_text().count("def _mios_credit"), 1)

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
