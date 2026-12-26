#!/usr/bin/env python3
# AI-hint: Pane-tag ownership of `mios-mcp-server --launch-agent` (task_01MA5ZRZWSCDR59WRSKDH6Q5D5): a nested launch from a pane that already carries @mios-agent-role must leave that pane's tags alone; the pane's own agent in an untagged pane still sets and clears them.
# AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py
"""Drive the --launch-agent branch against a private tmux server.

The launcher runs in-process with a cleared environment; a stub executable
stands in for the agent CLI and records the pane tags it sees mid-run.
"""

from __future__ import annotations

import asyncio
import importlib.machinery
import importlib.util
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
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


class PrivateTmuxCase(unittest.TestCase):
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


class LaunchAgentPaneTags(PrivateTmuxCase):
    def launch(self, role_env=None, launch_id=None):
        server = self.server
        row = {"name": AGENT, "kind": "native", "runtime_backend": "cloud"}
        merged = {"keybindings": {"socket_name": "mios-test-not-this-socket",
                                  "terminal_session": "mios-test-not-this-session"},
                  "mcp": {"tmux": {"timeout_s": 3, "workspace": {"head": {"prompt_file": str(Path(__file__).resolve().parents[1] / "usr/share/mios/ai/head-orchestrator.md")}}}}}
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
             mock.patch.object(server.mios_worker_launch, "hold"), \
             mock.patch.object(server.mios_worker_launch, "replace_process", side_effect=subprocess.call), \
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
        # The worker adapter refuses a launch id that is not this pane's.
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
                               side_effect=lambda api, argv, held: subprocess.call(argv)):
            during = self.launch(role_env="worker", launch_id=LAUNCH_ID)
        self.assertEqual(during, AGENT + "|worker|running")
        self.assertEqual(self.tags(), "||")

    # -- the pane's own agent in an untagged pane: unchanged behaviour ----------

    def test_own_agent_sets_and_clears_kind(self):
        self.assertEqual(self.tags(), "||")
        during = self.launch()
        self.assertEqual(during, AGENT + "||")
        self.assertEqual(self.tags(), "||")

    def test_relaunch_in_untagged_designated_head_pane_restores_head_role(self):
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-workspace-head", self.pane)
        during = self.launch()
        self.assertEqual(during, AGENT + "|head|")
        self.assertEqual(self.tags(), "||")

    def test_designated_head_pane_never_promotes_nested_worker_or_foreign_pane(self):
        # Nested launch inside an already-tagged head pane must leave tags untouched.
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-workspace-head", self.pane)
        self.tag_pane("claude", "head", "running")
        self.assertEqual(self.launch(), "claude|head|running")
        self.assertEqual(self.tags(), "claude|head|running")
        # Clear role, then confirm explicit worker role is never promoted to head.
        for tag in TAGS:
            self.tmux("set-option", "-pqu", "-t", self.pane, tag)
        with mock.patch.object(self.server, "_verify_deploy_folder", side_effect=lambda path: path), \
             mock.patch.object(self.server, "_verify_deploy_folder_trust"):
            self.assertEqual(self.launch(role_env="worker"), AGENT + "||")
        # A pane whose @mios-workspace-head points to another pane is not promoted.
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-workspace-head", "%999")
        self.assertEqual(self.launch(), AGENT + "||")

    def test_own_head_sets_and_clears_kind_and_role(self):
        during = self.launch(role_env="head")
        self.assertEqual(during, AGENT + "|head|")
        self.assertEqual(self.tags(), "||")

    def test_own_agent_clears_state_set_during_the_run(self):
        self.tmux("set-option", "-p", "-t", self.pane, "@mios-agent-state", "running")
        self.launch()
        self.assertEqual(self.tags(), "||")


RELAY = next((path for path in (ROOT / "tools/native/target/release/mios-agent-relay",
                                ROOT / "tools/native/target/debug/mios-agent-relay") if path.exists()), None)

# Runs in its own interpreter, because a real handover replaces it.
HANDOVER = """
import importlib.util, json, os, sys
from pathlib import Path
from unittest import mock
spec = importlib.util.spec_from_file_location("pane_tags", sys.argv[1])
case = importlib.util.module_from_spec(spec)
spec.loader.exec_module(case)
server, plan = case.load_server(), json.loads(sys.argv[2])
launch = server.mios_worker_launch
server.mios_toml.load_merged = lambda *a, **k: {"mcp": {"agents": {"binary": plan["relay"]}}}
if "worker" in plan:
    ledger = launch.Ledger(plan["worker"]["root"], 8)
    row = ledger.get(plan["worker"]["launch_id"])
    if len(sys.argv) == 3:
        os.environ["HELD"] = "1"
        plan["worker"]["config"] = {}
        launch.hold(vars(server), {"argv": [sys.executable, "-c", os.environ["HANDOVER"], *sys.argv[1:], "cli"],
                                   "worker": plan["worker"]})
        sys.exit("no handover")
    launch._find_worker = lambda api: (ledger, row)
    launch._native_executable = lambda api, item: Path(plan["argv"][0])
    launch._config = lambda api: {}
    launch.verify_trusted_worktree = lambda *a, **k: ("/", None)
    launch.worker_folder_trust = lambda agent, execution, worktree, argv: (argv, "trusted")
    server._agent_cli_config = lambda: {"tools": [{"name": "agy"}]}
    sys.exit(launch.run_cli(vars(server), plan["argv"], held=True))
sys.exit(server._run_agent_cli(plan["argv"], plan.get("tagged")))
"""


@unittest.skipUnless(RELAY, "mios-agent-relay is not built")
class NativeHandover(PrivateTmuxCase):
    """No interpreter may stay behind to wait on the agent CLI."""

    def setUp(self):
        super().setUp()
        self.report = self.tmp / "report"
        self.stub.write_text(
            "#!/bin/sh\n"
            'echo "$$ $PPID" > "$REPORT"\n'
            'tr "\\0\\n" "  " < /proc/$PPID/cmdline >> "$REPORT"; echo >> "$REPORT"\n'
            'ls -l /proc/$$/fd | grep -c memfd >> "$REPORT"\n'
            "exit 7\n")

    def handover(self, plan, relay=None):
        env = {**self.base_env, "REPORT": str(self.report), "HANDOVER": HANDOVER, "MIOS_TOML_ROOT": str(ROOT)}
        process = subprocess.Popen([sys.executable, "-c", HANDOVER, str(Path(__file__).resolve()),
                                    json.dumps({"argv": [str(self.stub)], "relay": str(relay or RELAY), **plan})],
                                   env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        out, err = process.communicate(timeout=30)
        self.assertEqual(process.returncode, 7, out + err)
        pids, parent, leaked = self.report.read_text().splitlines()
        self.assertEqual(leaked, "0", "the CLI must not inherit the plan")
        return process.pid, *map(int, pids.split()), parent

    def test_untagged_launch_becomes_the_cli(self):
        launcher, cli, _, _ = self.handover({})
        self.assertEqual(cli, launcher)

    def test_tagged_launch_waits_natively_and_clears_the_tags(self):
        self.tag_pane("agy", "head", "running")
        launcher, _, waiter, command = self.handover({"tagged": {"socket": self.socket, "pane": self.pane}})
        self.assertEqual(waiter, launcher, "the waiter keeps the launcher's PID")
        self.assertIn("mios-agent-relay --hold", command)
        self.assertEqual(self.tags(), "||")

    def test_a_relay_without_the_waiter_leaves_the_old_path_working(self):
        old = self.tmp / "old-relay"
        old.write_text("#!/bin/sh\necho '{\"ok\":false}'\nexit 2\n")
        old.chmod(0o755)
        self.tag_pane("agy", "head", "running")
        launcher, _, waiter, command = self.handover({"tagged": {"socket": self.socket, "pane": self.pane}}, old)
        self.assertEqual(waiter, launcher)
        self.assertNotIn("--hold", command)

    def test_worker_receipt_names_the_cli_under_its_waiter(self):
        launch = self.server.mios_worker_launch
        ledger = launch.Ledger(self.tmp / "worker-launches", 8)
        ledger._write({"launch_id": LAUNCH_ID, "state": "bootstrap_registered", "agent": "agy",
                       "execution": "interactive", "worker_id": "w1"})
        ledger.write_lease(LAUNCH_ID, "t" * 64)
        launcher, cli, waiter, _ = self.handover({"worker": {
            "root": str(ledger.root), "launch_id": LAUNCH_ID, "agent_id": "w1", "token": "t" * 64,
            "relay_state": str(self.tmp / "relay")}})
        row = ledger.get(LAUNCH_ID)
        self.assertEqual((row["state"], row["exit_code"], row["cli_pid"]), ("exited", 7, cli))
        # _stop_worker requires the bootstrap PID to be the CLI's direct parent.
        self.assertEqual(waiter, launcher)
        self.assertIsInstance(row["cli_start"], int)
        self.assertFalse((ledger.root / (LAUNCH_ID + ".lease")).exists())


class _Captured(BaseException):
    """Stops nested_workflow once the pane command it built is in hand."""


DRIVER = r'''
import importlib.machinery, importlib.util, os, sys
from unittest import mock
root, stub, agent = sys.argv[1:4]
os.environ.setdefault("MIOS_TOML_ROOT", root)
sys.path.insert(0, root + "/usr/lib/mios")
loader = importlib.machinery.SourceFileLoader("mios_mcp_server_wrapped", root + "/usr/libexec/mios/mios-mcp-server")
server = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(server)
row = {"name": agent, "kind": "native", "runtime_backend": "cloud"}
merged = {"keybindings": {"socket_name": "mios-test-not-this-socket", "terminal_session": "mios-test-not-this-session"},
          "mcp": {"tmux": {"timeout_s": 3, "workspace": {"head": {"prompt_file": root + "/usr/share/mios/ai/head-orchestrator.md"}}}}}
with mock.patch.object(server, "_agent_cli_config", return_value={"tools": [row], "linux_prefix": os.path.dirname(stub)}), \
     mock.patch.object(server.mios_toml, "emit_exports", return_value={"MIOS_AI_ENDPOINT": "http://localhost:1/v1", "MIOS_AI_AGENT_MODEL": "brain"}), \
     mock.patch.object(server.mios_toml, "load_merged", return_value=merged), \
     mock.patch.object(server, "_project_agent_clients"), \
     mock.patch.object(server, "_resolve_native_agent_executable", return_value=stub), \
     mock.patch.object(server, "_verify_deploy_folder", side_effect=lambda p: p), \
     mock.patch.object(server, "_verify_deploy_folder_trust"), \
     mock.patch.object(sys, "argv", ["server", "--launch-agent", agent]):
    sys.exit(server.main())
'''


class WrapperLaunchPaneTags(PrivateTmuxCase):
    """The shell wrapper nested_workflow builds tags its own pane, then launches."""

    def wrapper_command(self, task_id=None):
        server = self.server
        driver = self.tmp / "driver.py"
        driver.write_text(DRIVER)
        dispatcher = self.tmp / "mios"
        # Stands in for /usr/bin/mios: `mios agent NAME TASK` -> the launcher under test.
        dispatcher.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable) + " " + shlex.quote(str(driver))
                              + " " + shlex.quote(str(ROOT)) + " " + shlex.quote(str(self.stub)) + ' "$2"\n')
        dispatcher.chmod(0o755)
        bridge = object.__new__(server._TmuxBridge)
        bridge.config = {"timeout_s": 30}
        bridge.env = {"PATH": str(self.tmp)}
        bridge.visible, bridge.visible_slots = {}, {}
        bridge.slot_locks = {1: mock.Mock()}
        bridge.start = mock.AsyncMock()
        bridge._reserve_nested_slot = mock.AsyncMock(return_value=1)

        def capture(_tool, arguments):
            raise _Captured(arguments["command"])
        bridge.arguments = capture
        arguments = {"agent": AGENT, "task": "work"}
        if task_id:
            arguments["task_id"] = task_id
        row = {"name": AGENT, "kind": "native", "runtime_backend": "cloud"}
        with mock.patch.object(server, "_agent_cli_config", return_value={"tools": [row], "linux_prefix": str(self.tmp)}), \
             mock.patch.dict(os.environ, self.base_env, clear=True):
            with self.assertRaises(_Captured) as caught:
                asyncio.run(bridge.nested_workflow(arguments))
        return caught.exception.args[0]

    def run_wrapper(self, task_id=None):
        command = self.wrapper_command(task_id)
        done = self.tmp / "done"
        self.pane = self.tmux(
            "new-window", "-d", "-P", "-F", "#{pane_id}", "-e", "STUB_SEEN=" + str(self.seen),
            "sh -c " + shlex.quote(command + "; echo $? > " + shlex.quote(str(done)) + "; sleep 600"))
        deadline = time.monotonic() + 30
        while not done.exists() or not done.read_text().strip():
            self.assertLess(time.monotonic(), deadline, "wrapper did not finish")
            time.sleep(0.05)
        self.assertEqual(done.read_text().strip(), "7", "the stub agent CLI must have run")
        return self.seen.read_text().strip(), self.tags()

    def test_wrapper_mark_does_not_reach_the_agent(self):
        self.stub.write_text(self.stub.read_text().replace(
            "exit 7", 'env | grep -c "^MIOS_AGENT_LAUNCH_PANE=" > "$STUB_SEEN.env"\nexit 7'))
        self.run_wrapper(task_id="task-1")
        self.assertEqual(Path(str(self.seen) + ".env").read_text().strip(), "0")

    def test_wrapper_without_task_ends_untagged(self):
        during, after = self.run_wrapper()
        self.assertEqual(during, AGENT + "|worker|running")
        self.assertEqual(after, "||")

    def test_wrapper_with_task_ends_waiting_only(self):
        during, after = self.run_wrapper(task_id="task-1")
        self.assertEqual(during, AGENT + "|worker|running")
        self.assertEqual(after, "||waiting")


if __name__ == "__main__":
    unittest.main()
