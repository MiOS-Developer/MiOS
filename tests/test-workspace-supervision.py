#!/usr/bin/env python3
# AI-hint: Tests of the pre-tool workspace guard: its CLI inventory, what it allows and denies, and how it reads observed panes.
# AI-related: usr/libexec/mios/mios-workspace-guard
import importlib.machinery
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
GUARD_PATH = ROOT / "usr/libexec/mios/mios-workspace-guard"


def _load_guard():
    loader = importlib.machinery.SourceFileLoader("mios_workspace_guard", str(GUARD_PATH))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


guard = _load_guard()


class TestHarnessInventory(unittest.TestCase):
    def test_harness_inventory_covers_all_mios_harnesses_and_marks_unsupported_honestly(self):
        inv = guard.HARNESS_CAPABILITIES
        for name in ("agy", "claude", "codex", "gemini", "opencode", "copilot", "vibe"):
            self.assertIn(name, inv)
            self.assertTrue(inv[name]["preserves_builtin_selectors"])
            self.assertTrue(inv[name]["projected_role_asset"])
            self.assertTrue(inv[name]["readonly_mios_mcp_path"])
        # Antigravity built-in subagent pane-only limitation must be explicit, never faked.
        self.assertFalse(inv["agy"]["builtin_subagent_visible_pane_binding"])
        self.assertFalse(inv["agy"]["builtin_subagent_local_endpoint_routing"])
        # Codex / Copilot / Vibe unsupported slash overrides must be explicit.
        self.assertFalse(inv["codex"]["native_custom_slash_agent_override"])
        self.assertFalse(inv["copilot"]["native_custom_slash_agent_override"])
        self.assertFalse(inv["vibe"]["native_custom_slash_agent_override"])
        # Claude native PreToolUse hook is supported.
        self.assertTrue(inv["claude"]["native_pre_tool_hook"])


class TestPreToolWorkspaceOnlyGuard(unittest.TestCase):
    def test_positive_owned_visible_pane_and_readonly_routes_allowed(self):
        ok_exec = guard.evaluate_tool_call(
            "mios_tmux_execute_command",
            {"slot": 6, "command": "git status --short"},
            owned_slots=[2, 6],
        )
        self.assertTrue(ok_exec["allow"], ok_exec)
        ok_obs = guard.evaluate_tool_call("mios_agent_observe", {}, owned_slots=[6])
        self.assertTrue(ok_obs["allow"], ok_obs)
        ok_close = guard.evaluate_tool_call("mios_tmux_close_pane", {"slot": 6}, owned_slots=[6])
        self.assertTrue(ok_close["allow"], ok_close)
        url = "https://accounts.google.com/o/oauth2/v2/auth?client_id=test"
        ok_auth = guard.evaluate_tool_call(
            "open_url", {"url": url}, observed_auth_urls=[url]
        )
        self.assertTrue(ok_auth["allow"], ok_auth)

    def test_mios_task_tools_and_head_controls(self):
        for prefix in ("mios-control:", "mcp__mios_control__", "mcp__mios-control__"):
            for tool in ("file_edit", "run_in_shell", "skill_lookup", "mios_agent_worker_context",
                         "mios_tmux_worker_context", "mios_tmux_fleet_start", "mios_tmux_fleet_stop"):
                self.assertTrue(guard.evaluate_tool_call(prefix + tool, {})["allow"])
        for name in ("run_in_shell", "untrusted:run_in_shell", "mcp__other__file_edit"):
            self.assertFalse(guard.evaluate_tool_call(name, {})["allow"])
        self.assertFalse(guard.evaluate_tool_call("mcp__mios_control__mios_tmux_send_keys",
                                                  {"slot": 3}, owned_slots=[4])["allow"])

    def test_negative_hidden_shells_headless_subagents_and_destructive_ops_denied(self):
        cases = [
            ("run_command", {"CommandLine": "ls"}, "hidden_shell_denied"),
            ("Bash", {"command": "ls"}, "hidden_shell_denied"),
            ("run_in_shell", {"command": "ls"}, "hidden_shell_denied"),
            ("mios_recipe__run_bash", {"script": "ls"}, "hidden_shell_denied"),
            ("invoke_subagent", {"TypeName": "teamwork", "Prompt": "x"}, "headless_subagent_denied"),
            ("mios_tmux_open_pane", {"slot": 6, "isolated": True}, "isolated_headless_pane_denied"),
            ("mios_tmux_execute_command", {"slot": 99, "command": "ls"}, "unowned_slot_denied"),
            ("mios_tmux_close_pane", {"slot": "all"}, "bulk_close_denied"),
            ("mios_tmux_execute_command", {"slot": 6, "command": "tmux kill-session -t mios"}, "destructive_workspace_op_denied"),
            ("mios_tmux_execute_command", {"slot": 6, "command": "git worktree remove /home/user/wt/x"}, "destructive_workspace_op_denied"),
            ("launch_windows_app", {"app": "wt.exe"}, "separate_terminal_denied"),
            ("open_url", {"url": "https://accounts.google.com/o/oauth2/v2/auth?speculative=1"}, "speculative_url_denied"),
        ]
        for tool_name, args, expected_code in cases:
            with self.subTest(tool=tool_name, code=expected_code):
                res = guard.evaluate_tool_call(tool_name, args, owned_slots=[6])
                self.assertFalse(res["allow"], f"expected deny for {tool_name}: {res}")
                self.assertEqual(res["code"], expected_code)

    def test_cli_claude_pre_tool_hook_fail_closed_exit_code(self):
        proc = subprocess.run(
            [sys.executable, str(GUARD_PATH), "--claude-pre-tool-hook", "--owned-slots", "6"],
            input=json.dumps({"tool_name": "Bash", "tool_input": {"command": "whoami"}}),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 2)
        payload = json.loads(proc.stdout)
        self.assertFalse(payload["allow"])
        self.assertEqual(payload["code"], "hidden_shell_denied")


class TestObservedPanes(unittest.TestCase):
    def test_readonly_classifier_separates_auth_running_and_idle_placeholder(self):
        sample_obs = {
            "panes": [
                {"socket": "/tmp/tmux-1000/mios-human", "parent_pane": "%1", "role": "W2", "pane": "%40", "slot": "2", "command": "node", "agent_kind": "gemini", "dead": False},
                {"socket": "/tmp/tmux-1000/mios-human", "parent_pane": "%1", "role": "W3", "pane": "%24", "slot": "3", "command": "python3", "agent_kind": "codex", "dead": False},
                {"socket": "/tmp/tmux-1000/mios-human", "parent_pane": "%1", "role": "W1", "pane": "%9", "slot": "1", "command": "sleep", "agent_kind": "", "dead": False},
                {"socket": "/tmp/other.sock", "parent_pane": "%1", "role": "W9", "pane": "%99", "slot": "9", "command": "codex", "agent_kind": "codex", "dead": False},
            ]
        }
        classified = guard.classify_observation_panes(
            sample_obs,
            head_id="mios-teamwork-head-p1",
            head_pane="%1",
            socket="/tmp/tmux-1000/mios-human",
            pane_transcripts={"%40": "Sign in with Google\nhttps://accounts.google.com/o/oauth2/v2/auth?x=1"},
        )
        by_pane = {c["pane_id"]: c for c in classified}
        self.assertEqual(set(by_pane.keys()), {"%40", "%24", "%9"})
        self.assertEqual(by_pane["%40"]["state"], "auth_needed")
        self.assertTrue(by_pane["%40"]["auth_challenge_id"])
        self.assertEqual(by_pane["%24"]["state"], "running")
        self.assertEqual(by_pane["%9"]["state"], "idle")


if __name__ == "__main__":
    unittest.main(verbosity=2)
