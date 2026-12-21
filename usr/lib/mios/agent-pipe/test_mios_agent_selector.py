# AI-hint: Selector routing checks using stand-in executables; no agent is started.
# AI-related: usr/lib/mios/agent-pipe/, usr/share/mios/mios.toml
"""Exercise selector routing with stand-in vendor executables; no agent is started."""
import importlib.machinery
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
loader = importlib.machinery.SourceFileLoader(
    "selector_under_test", str(ROOT / "usr/libexec/mios/mios-mcp-server")
)
relay = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(relay)


class SelectorTests(unittest.TestCase):
    def launch(self, name, args, provider=None, use_local=False, cloud_compat=False):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            relative = {"agy": "native/agy", "codex": "npm/bin/codex",
                        "codex-cloud": "npm/bin/codex"}[name]
            vendor = root / relative
            vendor.parent.mkdir(parents=True)
            vendor.touch(mode=0o700)
            expected = vendor
            if cloud_compat:
                compat = root / "compat/codex-cloud/bin/codex.js"
                compat.parent.mkdir(parents=True)
                compat.touch(mode=0o700)
                if name == "codex-cloud":
                    expected = compat
            if provider is not None:
                (root / "config.toml").write_text(f'model_provider = "{provider}"\n')
            catalog = {"agy": "native", "codex": "npm", "codex-cloud": "cloud"}
            row = {"name": name, "kind": catalog[name], "launch_template": "codex"}
            endpoint = "http://127.0.0.1:8700/v1"
            env = {"CODEX_HOME": str(root), "OPENAI_BASE_URL": endpoint,
                   "OPENAI_API_BASE": "https://operator.example/v1", "MIOS_AGENT_ROLE": "head"}
            with patch.dict(os.environ, env, clear=True), \
                    patch.object(sys, "argv", ["mios-mcp-server", "--launch-agent", name, *args]), \
                    patch.object(relay, "_agent_cli_config", return_value={"linux_prefix": str(root), "tools": [row]}), \
                    patch.object(relay.mios_toml, "emit_exports", return_value={
                        "MIOS_AI_ENDPOINT": endpoint, "MIOS_AI_AGENT_MODEL": "mios-ai"}), \
                    patch.object(relay.mios_toml, "load_merged", return_value={
                        "mcp": {"tmux": {"workspace": {}, "timeout_s": 2}}}), \
                    patch.object(relay, "_agent_tmux_context", return_value=None), \
                    patch.object(relay.mios_worker_launch, "ensure_head_worktree", return_value=(os.getcwd(), "test", False)), \
                    patch.object(relay, "_project_agent_clients"), \
                    patch.object(relay, "_head_brief_args", return_value=(["miOS-head-brief"], {})), \
                    patch.object(subprocess, "run") as probe, \
                    patch.object(subprocess, "call", return_value=0) as invoke, \
                    patch.object(relay.mios_worker_launch, "replace_process", side_effect=lambda argv: subprocess.call(argv)), \
                    patch.object(relay.shutil, "which", return_value="/usr/bin/miOS-wrapper"):
                probe.return_value.returncode = 0
                self.assertEqual(relay.main(), 0)
                self.assertEqual(probe.called, use_local)
                self.assertEqual(os.environ.get("OPENAI_BASE_URL"), endpoint if use_local else None)
                self.assertEqual(os.environ["OPENAI_API_BASE"], env["OPENAI_API_BASE"])
                invoke.assert_called_once()
                argv = invoke.call_args.args[0]
                self.assertEqual(argv[0], str(expected))
                args = argv[1:]
                if name == "codex":
                    for tool in sorted(relay.mios_worker_launch.WORKSPACE_AUTO_TOOLS):
                        self.assertEqual(args[:2], ["-c", f'mcp_servers.mios-control.tools.{tool}.approval_mode="approve"'])
                        args = args[2:]
                return args

    def test_cloud_menu(self):
        self.assertEqual(self.launch("codex-cloud", []), ["cloud"])

    def test_pinned_cloud_compat_never_changes_normal_codex(self):
        self.assertEqual(self.launch("codex-cloud", [], cloud_compat=True), ["cloud"])
        self.assertEqual(self.launch("codex", [], cloud_compat=True), ["miOS-head-brief"])

    def test_cloud_explicit_command_is_not_rewritten(self):
        args = ["cloud", "exec", "--env", "environment"]
        self.assertEqual(self.launch("codex-cloud", args), args)

    def test_cloud_help_and_version(self):
        self.assertEqual(self.launch("codex-cloud", ["--help"]), ["cloud", "--help"])
        self.assertEqual(self.launch("codex-cloud", ["--version"]), ["--version"])

    def test_codex_head_stays_hosted(self):
        self.assertEqual(self.launch("codex", [], provider="openai"), ["miOS-head-brief"])

    def test_codex_can_explicitly_select_mios(self):
        self.assertEqual(self.launch("codex", ["-m", "mios-ai"], use_local=True),
                         ["-c", 'model_provider="mios"', "-m", "mios-ai", "miOS-head-brief"])

    def test_antigravity_head_uses_vendor_binary_without_local_probe(self):
        self.assertEqual(self.launch("agy", []), ["miOS-head-brief"])


if __name__ == "__main__":
    unittest.main()
