#!/usr/bin/env python3
# AI-hint: Two-sided real-tmux integration test for MIOS-DURABLE-WAKE proving guarded native systemd timer/subscriber wake behavior: queues at most one wake when owned head is idle, stops at quiescence, and refuses wakes when busy, user has input, task failed/needs auth, target owner changed, work finished, or output-text-only guessing is attempted.
# AI-related: tools/native/mios-agent-relay/src/wake_subscriber.rs, tools/native/mios-agent-relay/src/supervision.rs, usr/lib/systemd/user/mios-workspace-wake.service, usr/lib/systemd/user/mios-workspace-wake.timer, usr/share/mios/mios.toml
"""End-to-end verification for MIOS-DURABLE-WAKE native systemd timer/subscriber adapter."""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import tomllib
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
TOML_PATH = REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"
SERVICE_PATH = REPO_ROOT / "usr" / "lib" / "systemd" / "user" / "mios-workspace-wake.service"
TIMER_PATH = REPO_ROOT / "usr" / "lib" / "systemd" / "user" / "mios-workspace-wake.timer"
RELAY_CANDIDATES = [
    REPO_ROOT / "tools" / "native" / "target" / "x86_64-unknown-linux-musl" / "release" / "mios-agent-relay",
    REPO_ROOT / "tools" / "native" / "target" / "x86_64-unknown-linux-musl" / "debug" / "mios-agent-relay",
    REPO_ROOT / "tools" / "native" / "target" / "debug" / "mios-agent-relay",
    REPO_ROOT / "tools" / "native" / "target" / "release" / "mios-agent-relay",
]


def find_relay_binary() -> pathlib.Path:
    override = os.environ.get("MIOS_RELAY_BIN")
    if override:
        p = pathlib.Path(override)
        if p.is_file() and os.access(p, os.X_OK):
            return p
    for candidate in RELAY_CANDIDATES:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise FileNotFoundError(
        f"mios-agent-relay binary not built yet; checked {[str(p) for p in RELAY_CANDIDATES]}"
    )


def tmux_run(socket: str, *args: str, check: bool = True) -> str:
    env = os.environ.copy()
    env.update({"LC_ALL": "C", "LANG": "C"})
    for key in ("TMUX", "TMUX_PANE", "TMUXOS_HELPER"):
        env.pop(key, None)
    proc = subprocess.run(
        ["tmux", "-S", socket, "-f", "/dev/null", *args],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"tmux {' '.join(args)} failed ({proc.returncode}): {proc.stderr.strip()}"
        )
    return proc.stdout.strip()


def run_supervise(binary: pathlib.Path, state_path: pathlib.Path, req: dict) -> dict:
    proc = subprocess.run(
        [str(binary), "--supervise", str(state_path)],
        input=json.dumps(req),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"--supervise failed: {proc.stderr.strip()}")
    return json.loads(proc.stdout)


def run_wake_tick(
    binary: pathlib.Path, state_path: pathlib.Path, req: dict | None = None, expect_ok: bool = True
) -> tuple[int, dict]:
    cmd = [str(binary), "--wake-tick", str(state_path)]
    stdin_payload = None
    if req is not None:
        cmd.append("--json")
        stdin_payload = json.dumps(req)
    proc = subprocess.run(
        cmd,
        input=stdin_payload,
        capture_output=True,
        text=True,
        check=False,
    )
    if expect_ok and proc.returncode != 0:
        raise RuntimeError(f"--wake-tick failed ({proc.returncode}): {proc.stderr.strip()}")
    text = proc.stdout.strip() or proc.stderr.strip()
    return proc.returncode, json.loads(text)


class DurableWakeSubscriberTest(unittest.TestCase):
    def setUp(self) -> None:
        self.binary = find_relay_binary()
        self.tmpdir = pathlib.Path(tempfile.mkdtemp(prefix="mios-wake-", dir="/tmp"))
        os.chmod(self.tmpdir, 0o700)
        self.socket = str(self.tmpdir / "mios-wake-test")
        self.state_path = self.tmpdir / "supervision-state.json"
        self.queue_path = self.tmpdir / "wake-queue.json"
        self.head_pane = tmux_run(
            self.socket,
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            "mios-wake",
            "-x",
            "192",
            "-y",
            "51",
            "exec /usr/bin/sleep 3600",
        )
        self.window_id = tmux_run(self.socket, "display-message", "-p", "-t", self.head_pane, "#{window_id}")
        # Mark as a live native workspace (@mios-workspace-viewport set) which legacy agents-watch skipped!
        tmux_run(self.socket, "set-option", "-w", "-t", self.window_id, "@mios-workspace-head", self.head_pane)
        tmux_run(self.socket, "set-option", "-w", "-t", self.window_id, "@mios-workspace-viewport", "192x51")
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-mcp-owner", "mios-head-canary")
        run_supervise(
            self.binary,
            self.state_path,
            {
                "action": "register_head",
                "head_id": "mios-head-canary",
                "head_pane": self.head_pane,
                "socket": self.socket,
                "busy": False,
                "now": 1000,
            },
        )

    def tearDown(self) -> None:
        tmux_run(self.socket, "kill-server", check=False)
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def test_ssot_and_systemd_user_units_conform(self) -> None:
        with TOML_PATH.open("rb") as fh:
            doc = tomllib.load(fh)
        wake_cfg = doc["mcp"]["agents"]["wake"]
        self.assertFalse(wake_cfg["enabled"])  # opt-in until Dot canary review
        self.assertEqual(wake_cfg["max_outstanding_wakes"], 1)
        self.assertTrue(wake_cfg["quiescence_stops_wake"])

        self.assertIn("mios-workspace-wake.service", doc["user_units"])
        self.assertIn("mios-workspace-wake.timer", doc["user_units"])

        svc = SERVICE_PATH.read_text()
        tmr = TIMER_PATH.read_text()
        self.assertIn("Type=oneshot", svc)
        self.assertIn("NoNewPrivileges=yes", svc)
        self.assertIn("ConditionPathExists=%t/mios/supervision-state.json", svc)
        self.assertIn("/usr/libexec/mios/mios-agent-relay --wake-tick", svc)
        self.assertIn("Unit=mios-workspace-wake.service", tmr)
        self.assertIn("ConditionPathExists=%t/mios/supervision-state.json", tmr)

    def test_live_tmux_all_six_negative_controls_and_positive_quiescence_lifecycle(self) -> None:
        done_obs = [
            {
                "head_id": "mios-head-canary",
                "job_id": "task_3587",
                "pane_id": "%9",
                "harness": "vibe",
                "state": "done",
                "evidence_digest": "sha256:1111aaaa",
                "signal_source": "typed_receipt",
            }
        ]

        # Negative 1: Head busy -> NO wake queued, handoff stays deferred.
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-head-busy", "1")
        _, r_busy = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": done_obs,
                "wake_queue_path": str(self.queue_path),
                "tag_tmux": True,
                "now": 1001,
            },
        )
        self.assertEqual(r_busy["decision"], "skip")
        self.assertEqual(r_busy["reason"], "head_busy")
        self.assertFalse(r_busy["wake_queued"])
        self.assertTrue(r_busy["native_workspace_supported"])
        self.assertFalse(self.queue_path.exists())

        # Negative 2: User has pending input -> NO wake queued.
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-head-busy", "0")
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-user-input-pending", "1")
        _, r_input = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [],
                "wake_queue_path": str(self.queue_path),
                "tag_tmux": True,
                "now": 1002,
            },
        )
        self.assertEqual(r_input["decision"], "skip")
        self.assertEqual(r_input["reason"], "user_has_input")
        self.assertFalse(r_input["wake_queued"])
        self.assertFalse(self.queue_path.exists())

        # Negative 3: Target owner changed -> FAIL CLOSED, NO wake queued.
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-user-input-pending", "0")
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-mcp-owner", "foreign-head-x")
        _, r_owner = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [],
                "wake_queue_path": str(self.queue_path),
                "tag_tmux": True,
                "now": 1003,
            },
        )
        self.assertEqual(r_owner["decision"], "skip")
        self.assertEqual(r_owner["reason"], "target_owner_changed")
        self.assertFalse(r_owner["wake_queued"])
        self.assertFalse(self.queue_path.exists())

        # Restore genuine owner -> Positive control: owned head idle + verified handoff -> queues EXACTLY 1 wake!
        tmux_run(self.socket, "set-option", "-p", "-t", self.head_pane, "@mios-mcp-owner", "mios-head-canary")
        _, r_wake = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [],
                "wake_queue_path": str(self.queue_path),
                "tag_tmux": True,
                "now": 1004,
            },
        )
        self.assertEqual(r_wake["decision"], "wake_queued")
        self.assertTrue(r_wake["wake_queued"])
        self.assertTrue(self.queue_path.exists())
        wake_id = r_wake["wake"]["wake_id"]
        self.assertEqual(
            tmux_run(self.socket, "display-message", "-p", "-t", self.window_id, "#{@mios-wake-pending}"),
            wake_id,
        )

        # Max-1 wake invariant: subsequent timer tick while wake is unacked queues ZERO additional wakes.
        _, r_dup = run_wake_tick(self.binary, self.state_path)
        self.assertEqual(r_dup["results"][0]["decision"], "skip")
        self.assertEqual(r_dup["results"][0]["reason"], "outstanding_wake_active")
        self.assertFalse(r_dup["results"][0]["wake_queued"])

        # Acknowledge wake -> Negative 4 (Work finished / Quiescence): stops cleanly and clears @mios-wake-pending!
        run_supervise(
            self.binary,
            self.state_path,
            {
                "action": "ack_wake",
                "head_id": "mios-head-canary",
                "wake_id": wake_id,
                "authenticated_head": True,
            },
        )
        _, r_quiet = run_wake_tick(self.binary, self.state_path)
        self.assertTrue(r_quiet["quiescent"])
        self.assertTrue(r_quiet["should_stop"])
        self.assertEqual(r_quiet["results"][0]["decision"], "quiescent")
        self.assertEqual(r_quiet["results"][0]["reason"], "work_finished")
        self.assertEqual(
            tmux_run(self.socket, "display-message", "-p", "-t", self.window_id, "#{@mios-wake-pending}"),
            "",
        )

        # Monotonic terminal Done lock: late pane-close Exited on already-Done job does NOT re-wake!
        _, r_late = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [
                    {
                        "head_id": "mios-head-canary",
                        "job_id": "task_3587",
                        "pane_id": "%9",
                        "harness": "vibe",
                        "state": "exited",
                        "signal_source": "typed_receipt",
                    }
                ],
                "now": 1005,
            },
        )
        self.assertEqual(r_late["decision"], "quiescent")
        self.assertFalse(r_late["wake_queued"])

        # Negative 5: Task failed -> NO auto-wake.
        _, r_fail = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [
                    {
                        "head_id": "mios-head-canary",
                        "job_id": "task_3591",
                        "pane_id": "%10",
                        "harness": "vibe",
                        "state": "failed",
                        "summary": "exit 1",
                        "signal_source": "typed_receipt",
                    }
                ],
                "now": 1006,
            },
        )
        self.assertEqual(r_fail["decision"], "skip")
        self.assertEqual(r_fail["reason"], "task_failed")
        self.assertFalse(r_fail["wake_queued"])

        # Negative 6: Task needs auth -> NO auto-wake.
        _, r_auth = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [
                    {
                        "head_id": "mios-head-canary",
                        "job_id": "task_3558",
                        "pane_id": "%11",
                        "harness": "gemini",
                        "state": "auth_needed",
                        "auth_challenge_id": "oauth-01",
                        "signal_source": "typed_receipt",
                    }
                ],
                "now": 1007,
            },
        )
        self.assertEqual(r_auth["decision"], "skip")
        self.assertEqual(r_auth["reason"], "task_needs_auth")
        self.assertFalse(r_auth["wake_queued"])

        # Negative 7: Output-text-only guessing rejected with non-zero exit.
        rc, r_txt = run_wake_tick(
            self.binary,
            self.state_path,
            {
                "head_id": "mios-head-canary",
                "observations": [
                    {
                        "head_id": "mios-head-canary",
                        "job_id": "task_1709",
                        "pane_id": "%12",
                        "harness": "vibe",
                        "state": "done",
                        "evidence_digest": "sha256:bad",
                        "signal_source": "output_text",
                    }
                ],
                "now": 1008,
            },
            expect_ok=False,
        )
        self.assertNotEqual(rc, 0)
        self.assertIn("output-text-only", r_txt.get("error", ""))


if __name__ == "__main__":
    unittest.main(verbosity=2)
