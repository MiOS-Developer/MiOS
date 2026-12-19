#!/usr/bin/env python3
# AI-hint: Pane-tag ownership of `mios-mcp-server --launch-agent` (task_01MA5ZRZWSCDR59WRSKDH6Q5D5): a nested launch from a pane that already carries @mios-agent-role must leave that pane's tags alone; the pane's own agent in an untagged pane still sets and clears them.
# AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py
"""Drive the --launch-agent branch against a PRIVATE tmux server.

Every tmux call goes to a socket created in a fresh 0700 temporary directory and
killed in teardown. The launcher runs in-process with a cleared environment, so
the caller's own $TMUX / $TMUX_PANE are never consulted. A stub executable stands
in for the agent CLI and records the pane tags it sees while it runs.
"""

from __future__ import annotations

import importlib.machinery
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(ROOT))
sys.path.insert(0, str(ROOT / "usr/lib/mios"))

TAGS = ("@mios-agent-kind", "@mios-agent-role", "@mios-agent-state")
TAG_FORMAT = "|".join("#{" + tag + "}" for tag in TAGS)
AGENT = "stub-agent"
LAUNCH_ID = "a" * 64
OTHER_LAUNCH_ID = "b" * 64
LIVE_SOCKET = os.environ.get("TMUX", "").rsplit(",", 2)[0]


def load_server():
    loader = importlib.machinery.SourceFileLoader(
        "mios_mcp_server_pane_tags", str(ROOT / "usr/libexec/mios/mios-mcp-server"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class LaunchAgentPaneTags(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = load_server()

    def setUp(self):
        self.tmux_bin = shutil.which("tmux")
        self.assertTrue(self.tmux_bin, "tmux is required for this test")
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-pane-tags-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.socket = str(self.tmp / "tmux.sock")
        self.assertNotEqual(self.socket, LIVE_SOCKET)
        self.base_env = {"PATH": os.environ["PATH"], "HOME": str(self.tmp)}
        self.tmux("-f", "/dev/null", "new-session", "-d", "-s", "launcher-pane-tags",
                  "-x", "80", "-y", "24", "sleep 600")
        self.addCleanup(subprocess.run, [self.tmux_bin, "-S", self.socket, "kill-server"],
                        env=self.base_env, capture_output=True, timeout=5)
        self.pane, self.server_pid = self.tmux(
            "display-message", "-p", "#{pane_id}|#{pid}").split("|")
        self.seen = self.tmp / "seen"
        self.stub = self.tmp / AGENT
        # Stands in for the agent CLI: record the tags of the bound pane mid-run.
        self.stub.write_text(
            "#!/bin/sh\n"
            'tmux -S "$MIOS_TMUX_UI_SOCKET" display-message -p -t "$MIOS_TMUX_UI_PANE" '
            "'" + TAG_FORMAT + "' > \"$STUB_SEEN\"\n"
            "exit 7\n")
        self.stub.chmod(0o755)

    def tmux(self, *args):
        return subprocess.run([self.tmux_bin, "-S", self.socket, *args], env=self.base_env,
                              capture_output=True, text=True, check=True, timeout=5).stdout.strip()

    def tags(self):
        return self.tmux("display-message", "-p", "-t", self.pane, TAG_FORMAT)

    def tag_pane(self, kind, role, state):
        for tag, value in zip(TAGS, (kind, role, state)):
            self.tmux("set-option", "-p", "-t", self.pane, tag, value)

    def launch(self, role_env=None, launch_id=None):
        server = self.server
        row = {"name": AGENT, "kind": "native", "runtime_backend": "cloud"}
        merged = {"keybindings": {"socket_name": "mios-test-not-this-socket",
                                  "terminal_session": "mios-test-not-this-session"},
                  "mcp": {"tmux": {"timeout_s": 3, "workspace": {"head": {}}}}}
        env = {**self.base_env, "TMUX": f"{self.socket},{self.server_pid},0",
               "TMUX_PANE": self.pane, "STUB_SEEN": str(self.seen)}
        if role_env:
            env["MIOS_AGENT_ROLE"] = role_env
        if launch_id:
            env["MIOS_WORKER_LAUNCH_ID"] = launch_id
        with mock.patch.object(server, "_agent_cli_config",
                               return_value={"tools": [row], "linux_prefix": str(self.tmp)}), \
             mock.patch.object(server.mios_toml, "emit_exports", return_value={
                 "MIOS_AI_ENDPOINT": "http://localhost:1/v1", "MIOS_AI_AGENT_MODEL": "brain"}), \
             mock.patch.object(server.mios_toml, "load_merged", return_value=merged), \
             mock.patch.object(server, "_project_agent_clients"), \
             mock.patch.object(server, "_head_brief_args", return_value=([], {})), \
             mock.patch.object(server.mios_worker_launch, "ensure_head_worktree",
                               side_effect=RuntimeError("no head worktree in this test")), \
             mock.patch.object(server, "_resolve_native_agent_executable", return_value=str(self.stub)), \
             mock.patch.object(sys, "argv", ["server", "--launch-agent", AGENT]), \
             mock.patch.object(sys, "stderr"), \
             mock.patch.dict(os.environ, env, clear=True):
            code = server.main()
        self.assertEqual(code, 7, "the stub agent CLI must have run")
        return self.seen.read_text().strip()

    # -- nested launch: the pane already belongs to another agent ---------------

    def test_nested_launch_keeps_head_pane_tags(self):
        self.tag_pane("claude", "head", "running")
        during = self.launch()
        self.assertEqual(during, "claude|head|running")
        self.assertEqual(self.tags(), "claude|head|running")

    def test_nested_launch_with_inherited_head_role_keeps_tags(self):
        self.tag_pane("claude", "head", "running")
        during = self.launch(role_env="head")
        self.assertEqual(during, "claude|head|running")
        self.assertEqual(self.tags(), "claude|head|running")

    def test_nested_launch_keeps_worker_pane_tags(self):
        self.tag_pane("codex", "worker", "waiting")
        during = self.launch()
        self.assertEqual(during, "codex|worker|waiting")
        self.assertEqual(self.tags(), "codex|worker|waiting")

    def test_nested_launch_in_designated_worker_pane_keeps_tags(self):
        self.tag_pane("codex", "worker", "running")
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-worker-launch-id", LAUNCH_ID)
        during = self.launch()
        self.assertEqual(during, "codex|worker|running")
        self.assertEqual(self.tags(), "codex|worker|running")

    def test_foreign_launch_id_in_worker_pane_keeps_tags(self):
        self.tag_pane("codex", "worker", "running")
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-worker-launch-id", LAUNCH_ID)
        # The worker adapter refuses a launch id that is not this pane's; the
        # refusal must not cost the pane its tags either.
        with self.assertRaises(self.server.mios_worker_launch.Blocked):
            self.launch(launch_id=OTHER_LAUNCH_ID)
        self.assertFalse(self.seen.exists(), "the stub must not run under a foreign launch id")
        self.assertEqual(self.tags(), "codex|worker|running")

    # -- the worker's own designated launch: tagged by the controller, still ours --

    def test_worker_own_launch_sets_kind_and_clears_tags(self):
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-agent-role", "worker")
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-agent-state", "running")
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-worker-launch-id", LAUNCH_ID)
        with mock.patch.object(self.server.mios_worker_launch, "run_cli",
                               side_effect=lambda api, argv: subprocess.call(argv)):
            during = self.launch(role_env="worker", launch_id=LAUNCH_ID)
        self.assertEqual(during, AGENT + "|worker|running")
        self.assertEqual(self.tags(), "||")

    # -- the pane's own agent in an untagged pane: unchanged behaviour ----------

    def test_own_agent_sets_and_clears_kind(self):
        self.assertEqual(self.tags(), "||")
        during = self.launch()
        self.assertEqual(during, AGENT + "||")
        self.assertEqual(self.tags(), "||")

    def test_own_head_sets_and_clears_kind_and_role(self):
        during = self.launch(role_env="head")
        self.assertEqual(during, AGENT + "|head|")
        self.assertEqual(self.tags(), "||")

    def test_own_agent_clears_state_set_during_the_run(self):
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-agent-state", "running")
        self.launch()
        self.assertEqual(self.tags(), "||")


if __name__ == "__main__":
    unittest.main()
