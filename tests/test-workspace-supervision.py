#!/usr/bin/env python3
# AI-hint: Positive, negative, live-observation canary, and rollback-gate tests for MiOS workspace and role agent projection (per-CLI schemas), pre-tool workspace-only guard, and native Rust daemon typed supervision.
# AI-related: tools/native/mios-agent-relay/src/supervision.rs, usr/libexec/mios/mios-workspace-guard, tools/render-mios-workspace-agent.py
import importlib.machinery
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
GUARD_PATH = ROOT / "usr/libexec/mios/mios-workspace-guard"
RENDER_PATH = ROOT / "tools/render-mios-workspace-agent.py"
RELAY_MANIFEST = ROOT / "tools/native/mios-agent-relay/Cargo.toml"
RELAY_CANDIDATES = [
    ROOT / "tools/native/target/x86_64-unknown-linux-musl/release/mios-agent-relay",
    ROOT / "tools/native/target/x86_64-unknown-linux-musl/debug/mios-agent-relay",
    ROOT / "tools/native/target/debug/mios-agent-relay",
    ROOT / "tools/native/target/release/mios-agent-relay",
]
RELAY_BIN = next((p for p in RELAY_CANDIDATES if p.exists()), RELAY_CANDIDATES[0])


def _load_guard():
    loader = importlib.machinery.SourceFileLoader("mios_workspace_guard", str(GUARD_PATH))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


guard = _load_guard()


def _load_render():
    spec = importlib.util.spec_from_file_location("render_mios_workspace_agent", RENDER_PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


render = _load_render()
ROLE_NAMES = sorted(p.stem for p in (ROOT / ".agents/agents").glob("*.md"))
ROLE_SAMPLE = (
    "---\nname: probe\naliases:\n  - probe-alias\nrole: Probe Role\n"
    "description: Probe description.\nmodel: inherit\ntools:\n  - view_file\n  - write_to_file\n"
    "---\n\n# probe\n\n" + render.ROUTING_POINTER + "\n\nBody.\n"
)


class TestWorkspaceProfilesAndInventory(unittest.TestCase):
    def test_projected_assets_match_sources_and_antigravity_agents_discoverable(self):
        # The per-CLI shims are untracked; a fresh checkout renders them (just dev-setup).
        subprocess.run([sys.executable, str(RENDER_PATH), "--root", str(ROOT)], check=True, capture_output=True)
        proc = subprocess.run(
            [sys.executable, str(RENDER_PATH), "--root", str(ROOT), "--check"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr or proc.stdout)
        # 9 mios-workspace assets + subagents.json + one Claude agent per role.
        self.assertIn(f"{10 + len(ROLE_NAMES)} MiOS agent assets verified", proc.stdout)
        self.assertEqual(len(ROLE_NAMES), 8, ROLE_NAMES)

        agy_role = ROOT / ".agents/agents/mios-workspace/agent.md"
        text = agy_role.read_text(encoding="utf-8")
        self.assertIn('name: "mios-workspace"', text)
        self.assertIn("subagent: true", text)
        self.assertIn("mainAgent: true", text)
        self.assertIn("## Worker role", text)
        self.assertIn("## Head role (only when explicitly assigned)", text)
        self.assertIn("# MiOS Workspace agent", text)
        self.assertIn("## MiOS workspace routing", text)

        codex = tomllib.loads((ROOT / ".codex/agents/mios-workspace.toml").read_text(encoding="utf-8"))
        self.assertEqual(codex["name"], "mios-workspace")
        vibe = tomllib.loads((ROOT / ".vibe/agents/mios-workspace.toml").read_text(encoding="utf-8"))
        self.assertNotIn("name", vibe)
        self.assertEqual(vibe["display_name"], "MiOS Workspace")

    def test_check_fails_on_a_drifted_or_stale_projection(self):
        with tempfile.TemporaryDirectory(prefix="mios-render-") as directory:
            root = Path(directory)
            for rel in (render.ROLE, render.SYSTEM):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text((ROOT / rel).read_text(encoding="utf-8"), encoding="utf-8")
            (root / render.ROLE_DIR).mkdir(parents=True, exist_ok=True)
            (root / render.ROLE_DIR / "probe.md").write_text(ROLE_SAMPLE, encoding="utf-8")

            def run(*extra):
                return subprocess.run([sys.executable, str(RENDER_PATH), "--root", str(root), *extra],
                                      capture_output=True, text=True, check=False)
            self.assertNotEqual(run("--check").returncode, 0)  # nothing projected yet
            self.assertEqual(run().returncode, 0)
            self.assertEqual(run("--check").returncode, 0)
            claude = root / ".claude/agents/probe.md"
            claude.write_text(claude.read_text(encoding="utf-8") + "drift\n", encoding="utf-8")
            self.assertIn("outdated asset: .claude/agents/probe.md", run("--check").stderr)
            self.assertEqual(run().returncode, 0)
            # Removing the source role leaves a stale projection that --check names and a write removes.
            (root / render.ROLE_DIR / "probe.md").unlink()
            self.assertIn("stale projection", run("--check").stderr)
            self.assertEqual(run().returncode, 0)
            self.assertFalse(claude.exists())
            # A hand-written file at a projected path is never overwritten.
            (root / render.SUBAGENTS).write_text("{}\n", encoding="utf-8")
            self.assertIn("refusing to overwrite", run().stderr)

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


class TestNativeRustDaemonSupervisionAndCanary(unittest.TestCase):
    def _call_supervise(self, state_file: Path, req: dict) -> subprocess.CompletedProcess:
        self.assertTrue(RELAY_BIN.exists(), f"missing compiled relay binary at {RELAY_BIN}")
        return subprocess.run(
            [str(RELAY_BIN), "--supervise", str(state_file)],
            input=json.dumps(req),
            capture_output=True,
            text=True,
            check=False,
        )

    def test_typed_transitions_dedup_bounded_wake_busy_head_and_quiescence(self):
        with tempfile.TemporaryDirectory(prefix="mios-supervise-test-") as td:
            st = Path(td) / "supervision.json"
            r = self._call_supervise(st, {
                "action": "register_head",
                "head_id": "mios-teamwork-head-p1",
                "head_pane": "%1",
                "socket": "/tmp/tmux-1000/mios-human",
                "busy": False,
            })
            self.assertEqual(r.returncode, 0, r.stderr)

            # 1. Idle shell does NOT wake head.
            r1 = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": False,
                "observations": [{
                    "job_id": "slot-1-idle",
                    "head_id": "mios-teamwork-head-p1",
                    "pane_id": "%9",
                    "harness": "bash",
                    "state": "idle",
                    "summary": "idle shell",
                }],
            }).stdout)
            self.assertIsNone(r1["wake_issued"])

            # 2. Live-style monitored pane transition (Gemini auth_needed) while head is BUSY -> deferred, never interrupts!
            r2 = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": True,
                "observations": [{
                    "job_id": "slot-2-gemini",
                    "head_id": "mios-teamwork-head-p1",
                    "pane_id": "%40",
                    "harness": "gemini",
                    "state": "auth_needed",
                    "summary": "Gemini CLI waiting for Google OAuth sign-in",
                    "auth_challenge_id": "google-oauth-live-40",
                }],
            }).stdout)
            self.assertIsNone(r2["wake_issued"])
            self.assertEqual(r2["wake_suppressed_reason"], "head_busy")
            self.assertEqual(r2["deferred_count"], 1)

            # 3. Duplicate observation produces 0 new transitions.
            r2_dup = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": True,
                "observations": [{
                    "job_id": "slot-2-gemini",
                    "head_id": "mios-teamwork-head-p1",
                    "pane_id": "%40",
                    "harness": "gemini",
                    "state": "auth_needed",
                    "summary": "Gemini CLI waiting for Google OAuth sign-in",
                    "auth_challenge_id": "google-oauth-live-40",
                }],
            }).stdout)
            self.assertEqual(r2_dup["new_transitions"], 0)

            # 4. Head becomes idle -> issues at most 1 wake; second failure coalesces onto same wake.
            r3 = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": False,
                "observations": [],
            }).stdout)
            wake_id = r3["wake_issued"]["wake_id"]
            r4 = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": False,
                "observations": [{
                    "job_id": "slot-5-local",
                    "head_id": "mios-teamwork-head-p1",
                    "pane_id": "%26",
                    "harness": "opencode",
                    "state": "blocked_backend",
                    "summary": "local backend unavailable; retries paused",
                }],
            }).stdout)
            self.assertIsNone(r4["wake_issued"])
            self.assertEqual(r4["wake_suppressed_reason"], "outstanding_wake_active")
            self.assertEqual(len(r4["outstanding_wake"]["receipt_ids"]), 2)

            # 5. Transport ACK alone cannot mark Done; unauthenticated ACK fails.
            bad_done = self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": False,
                "observations": [{
                    "job_id": "slot-2-gemini",
                    "head_id": "mios-teamwork-head-p1",
                    "pane_id": "%40",
                    "harness": "gemini",
                    "state": "done",
                    "evidence_digest": "sha256:abc",
                    "transport_ack_only": True,
                }],
            })
            self.assertNotEqual(bad_done.returncode, 0)

            bad_ack = self._call_supervise(st, {
                "action": "ack_wake",
                "head_id": "mios-teamwork-head-p1",
                "wake_id": wake_id,
                "authenticated_head": False,
            })
            self.assertNotEqual(bad_ack.returncode, 0)

            # 6. Authenticated ACK + terminal completion -> quiescent=True (stop polling!).
            ok_ack = json.loads(self._call_supervise(st, {
                "action": "ack_wake",
                "head_id": "mios-teamwork-head-p1",
                "wake_id": wake_id,
                "authenticated_head": True,
            }).stdout)
            self.assertEqual(ok_ack["receipt_state"], "recipient_ack")

            r_done = json.loads(self._call_supervise(st, {
                "action": "reconcile",
                "head_id": "mios-teamwork-head-p1",
                "head_busy": False,
                "observations": [
                    {"job_id": "slot-1-idle", "head_id": "mios-teamwork-head-p1", "pane_id": "%9", "harness": "bash", "state": "exited", "summary": "retired"},
                    {"job_id": "slot-2-gemini", "head_id": "mios-teamwork-head-p1", "pane_id": "%40", "harness": "gemini", "state": "done", "evidence_digest": "sha256:1234", "summary": "verified"},
                    {"job_id": "slot-5-local", "head_id": "mios-teamwork-head-p1", "pane_id": "%26", "harness": "opencode", "state": "failed", "summary": "parked"},
                ],
            }).stdout)
            wake_final = r_done["wake_issued"]["wake_id"]
            ack_final = json.loads(self._call_supervise(st, {
                "action": "ack_wake",
                "head_id": "mios-teamwork-head-p1",
                "wake_id": wake_final,
                "authenticated_head": True,
            }).stdout)
            self.assertTrue(ack_final["quiescent"])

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
