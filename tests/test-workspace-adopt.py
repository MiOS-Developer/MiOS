#!/usr/bin/env python3
"""Adopting externally run lanes into the witnessed workspace as read-only viewer tiles.

Real processes, a real Git worktree and a real launch ledger supply the kernel
evidence (owner, cwd, start time). Only tmux and the native workspace binary
are replaced. Each refusal case plants exactly one violation.
"""
import contextlib
import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
# Sibling modules always come from this checkout. MIOS_LAUNCHER_DIR selects only
# which mios_worker_launch.py is under test, e.g. a pre-change copy.
sys.path.insert(0, str(ROOT / "usr" / "lib" / "mios"))
LAUNCHER = Path(os.environ.get("MIOS_LAUNCHER_DIR") or ROOT / "usr" / "lib" / "mios") / "mios_worker_launch.py"
_spec = importlib.util.spec_from_file_location("mios_worker_launch", LAUNCHER)
launcher = importlib.util.module_from_spec(_spec)
sys.modules["mios_worker_launch"] = launcher
_spec.loader.exec_module(launcher)

# Literal tool names: an unmodified launcher must fail on behaviour, not on a missing constant.
ADOPT = "mios_tmux_worker_adopt"
STOP = "mios_tmux_worker_stop"
STATUS = "mios_tmux_worker_status"
FIELDS = {"lane_id", "worktree", "pid", "log_path", "harness", "model", "caption"}


def git_repo(path):
    path.mkdir(parents=True)
    subprocess.run(["git", "-C", str(path), "init", "-q", "-b", "main"], check=True)
    subprocess.run(["git", "-C", str(path), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                    "commit", "-q", "--allow-empty", "-m", "init"], check=True)
    return str(path.resolve())


def executable(path, body):
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)
    return str(path)


class Toml:
    def __init__(self, data):
        self.data = data

    def load_merged(self):
        return self.data


class AdoptFixture(unittest.TestCase):
    def setUp(self):
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.lane = git_repo(tmp / "lane")
        self.head_repo = git_repo(tmp / "head")
        (tmp / "state").mkdir(mode=0o700)
        self.state = tmp / "state"
        self.log = tmp / "lane.jsonl"
        self.log.write_text('{"type":"start"}\n')
        self.viewer = executable(tmp / "viewer", "exec sleep 30")
        self.tmp = tmp
        self.procs = []
        self.lane_proc = self.spawn(self.lane)
        self.cfg = {"mcp": {"agents": {"enabled": True, "max_receipts": 64},
                            "tmux": {"enabled": True, "max_slots": 4,
                                     "workspace": {"lane_viewer": self.viewer,
                                                   "dispatch": {"poll_s": 0.05}}}}}
        self.calls = []

        def workspace_call(action, ui, **kw):
            self.calls.append((action, kw))
            if action == "launch-worker":
                return {"managed": True, "pane": "%7", "slot": 5, "generation": kw["generation"]}
            return {"managed": True}

        self.api = {"_VERIFIED_WORKSPACE": "workspace_head", "mios_toml": Toml(self.cfg),
                    "_agent_relay_directory": lambda: str(self.state),
                    "_workspace_call": workspace_call, "_WORKSPACE_OBSERVER_COMMAND": "observer"}
        ui = {"socket": "/s", "pane": "%1", "window": "@1", "session": "main"}
        self.ctx = {"ui": ui, "generation": "g1", "head_id": "head-x-g1", "head_pane": "%1",
                    "socket": "/s", "window": "@1", "session": "main", "visible": True,
                    "profile": launcher.profile(), "head_worktree": self.head_repo, "worktree_blocker": None}
        self.worker = None
        self.enterContext(patch.object(launcher, "_head_context",
                                       side_effect=lambda api, require_worktree=True: self.ctx))
        self.enterContext(patch.object(launcher, "_find_worker", side_effect=lambda api: self.worker))

    def tearDown(self):
        for proc in self.procs:
            if proc.poll() is None:
                proc.kill()
            proc.wait()

    def spawn(self, cwd, *argv):
        proc = subprocess.Popen(list(argv) or ["sleep", "300"], cwd=cwd)
        self.procs.append(proc)
        return proc

    def args(self, **change):
        args = dict(lane_id="x570-lane-7", worktree=self.lane, pid=str(self.lane_proc.pid),
                    log_path=str(self.log), harness="codex", model="local-14b", caption="Adopt test lane")
        return {**args, **change}

    def ledger(self):
        return launcher.Ledger(self.state / "worker-launches", 64)

    def splits(self):
        return [kw for action, kw in self.calls if action == "launch-worker"]

    def as_viewing(self, launch):
        """What the tile's bootstrap records once its viewer child runs (this process stands in)."""
        viewer = self.spawn(self.lane)
        me = os.getpid()
        self.ledger().update(launch, {"admitted"}, state="viewing", pane="%7", bootstrap_pid=me,
                             bootstrap_start=launcher.process_identity(me)[1], viewer_pid=viewer.pid,
                             viewer_start=launcher.process_identity(viewer.pid)[1])
        return viewer


class AdoptTests(AdoptFixture):
    def test_adopt_records_one_viewer_tile_outside_worker_capacity(self):
        result = launcher.call(self.api, ADOPT, self.args())
        self.assertEqual(result.get("state"), "admitted", result)
        self.assertEqual((result.get("adopted"), result.get("viewer"), result.get("counted")), (True, True, False))
        self.assertEqual((result.get("lane_state"), result.get("lane_pid")), ("running", self.lane_proc.pid))
        self.assertFalse(result["duplicate"])
        # One tile, through the native allocator, from the lane worktree, never the worker budget.
        self.assertEqual([action for action, _ in self.calls], ["resize", "launch-worker"])
        split = self.splits()[0]
        self.assertEqual((split["directory"], split["ledger"], split["max_slots"]),
                         (self.lane, str(self.state / "worker-launches"), 64))
        record = self.ledger().get(result["launch_id"])
        self.assertEqual(record["viewer_command"], [self.viewer, self.lane])
        self.assertEqual((record["worker_id"], record["agent"], record["log_path"]),
                         ("x570-lane-7", "codex", str(self.log)))
        # Same lane id again: the existing record, no second tile.
        again = launcher.call(self.api, ADOPT, self.args(caption="Renamed"))
        self.assertEqual((again["launch_id"], again["duplicate"]), (result["launch_id"], True))
        self.assertEqual(len(self.splits()), 1)
        # Same lane id, different process: refused, not silently merged.
        other = self.spawn(self.lane)
        self.assertEqual(launcher.call(self.api, ADOPT, self.args(pid=str(other.pid))),
                         {"state": "blocked", "blocker": "lane_id_conflict"})
        # Viewer tiles widen the worker budget instead of consuming it; unrelated panes do not.
        panes = f"%1|{result['launch_id']}\n%1|{'b' * 64}\n%9|{result['launch_id']}\n%1|"
        with patch.object(launcher, "_tmux", return_value=panes):
            self.assertEqual(launcher._worker_slot_budget(self.ledger(), self.ctx, 4), 5)
        with patch.object(launcher, "_tmux", side_effect=subprocess.CalledProcessError(1, "tmux")):
            self.assertEqual(launcher._worker_slot_budget(self.ledger(), self.ctx, 4), 4)
        # Slot inspection shows the open tile as an uncounted adopted viewer.
        self.as_viewing(result["launch_id"])
        info = dict(owner=result["launch_id"], isAlive=True, workerHead="%1", slot="5",
                    pid=str(os.getpid()), size="40x10")
        slot = launcher.native_slot(self.ledger(), self.ctx["ui"], "%7", info, result["launch_id"], "g1")
        self.assertEqual((slot["source"], slot["counted"], slot["laneState"], slot["workerId"]),
                         ("adopted", False, "running", "x570-lane-7"))

    def test_each_refusal_is_named_and_opens_nothing(self):
        moved = self.spawn(self.head_repo)
        sub = Path(self.lane) / "sub"
        sub.mkdir()
        in_sub = self.spawn(str(sub))
        in_head = self.spawn(self.head_repo)
        gone = subprocess.Popen(["true"])
        gone.wait()
        (self.tmp / "dir.log").mkdir()
        (self.tmp / "link.log").symlink_to(self.log)
        cases = [
            ("worker pane", {}, "not_workspace_head"),
            ("unwitnessed session", {}, "verified_head_required"),
            ("malformed pid", {"pid": "12x"}, "invalid_adopt_arguments"),
            ("control character caption", {"caption": "a\x1b[2Jb"}, "invalid_adopt_arguments"),
            ("exited pid", {"pid": str(gone.pid)}, "adopt_pid_not_running"),
            ("another account's pid", {"pid": "1"}, "adopt_pid_not_owned"),
            ("the head itself", {"pid": str(os.getpid())}, "adopt_pid_is_head"),
            ("cwd elsewhere", {"pid": str(moved.pid)}, "adopt_cwd_mismatch"),
            ("worktree not a root", {"pid": str(in_sub.pid), "worktree": str(sub)}, "worktree_root_required"),
            ("head worktree", {"pid": str(in_head.pid), "worktree": self.head_repo}, "adopt_worktree_is_head"),
            ("missing log", {"log_path": str(self.tmp / "none.log")}, "adopt_log_missing"),
            ("directory log", {"log_path": str(self.tmp / "dir.log")}, "adopt_log_not_regular"),
            ("symlinked log", {"log_path": str(self.tmp / "link.log")}, "adopt_log_not_regular"),
            ("log of another account", {"log_path": "/etc/passwd"}, "adopt_log_not_owned"),
            ("viewer not installed", {}, "lane_viewer_not_installed"),
        ]
        for n, (name, change, blocker) in enumerate(cases):
            with self.subTest(name):
                self.worker = object() if name == "worker pane" else None
                api = dict(self.api, _VERIFIED_WORKSPACE=None) if name == "unwitnessed session" else self.api
                viewer = "/nonexistent/mios-lane-view" if name == "viewer not installed" else self.viewer
                with patch.dict(self.cfg["mcp"]["tmux"]["workspace"], lane_viewer=viewer):
                    result = launcher.call(api, ADOPT, self.args(lane_id=f"lane-{n}", **change))
                self.assertEqual(result, {"state": "blocked", "blocker": blocker})
        self.assertEqual(self.calls, [])
        self.assertEqual(list((self.state / "worker-launches").glob("*.json")), [])

    def test_status_reports_finished_and_release_signals_only_the_viewer(self):
        launch = launcher.call(self.api, ADOPT, self.args())["launch_id"]
        viewer = self.as_viewing(launch)
        key = (self.ctx["head_id"], "g1", "/s", "%1")
        opened = []
        real_open = os.pidfd_open
        stop = {"request_id": "release-1", "launch_id": launch, "generation": "g1"}
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.object(launcher, "_HEAD_LEASES", {key: "t" * 64}))
            stack.enter_context(patch.object(launcher, "_fleet_lease"))
            stack.enter_context(patch.object(launcher, "_stop_pane_witness"))
            stack.enter_context(patch.object(launcher.os, "pidfd_open",
                                             side_effect=lambda pid, *a: opened.append(pid) or real_open(pid, *a)))
            stack.enter_context(patch.object(launcher, "_tmux", side_effect=subprocess.CalledProcessError(1, "tmux")))
            status = launcher.call(self.api, STATUS, {"launch_id": launch})
            self.assertEqual((status.get("state"), status.get("lane_state")), ("viewing", "running"))
            # The lane still runs: the tile stays and nothing is signalled.
            self.assertEqual(launcher.call(self.api, STOP, stop), {"state": "blocked", "blocker": "adopted_lane_running"})
            self.assertEqual(opened, [])
            self.assertIsNone(self.lane_proc.poll())
            self.lane_proc.terminate()
            self.lane_proc.wait()
            self.assertEqual(launcher.call(self.api, STATUS, {"launch_id": launch}).get("lane_state"), "finished")
            released = launcher.call(self.api, STOP, stop)
            self.assertEqual((released.get("state"), released.get("lane_state"), released.get("layout_status")),
                             ("signal_requested", "finished", "managed"), released)
            self.assertEqual(opened, [viewer.pid])
            del opened[:]  # Popen.wait may itself open a pidfd for the viewer it reaps
            self.assertEqual(viewer.wait(timeout=5), -signal.SIGTERM)
            del opened[:]
            self.assertTrue(launcher.call(self.api, STOP, stop)["duplicate"])
            self.assertEqual(opened, [])
            self.assertEqual(self.calls[-1][0], "resize")
        # The release-slot hook routes only this head's adopted tiles.
        other = self.spawn(self.lane)
        with patch.object(launcher, "_release_viewer", return_value={"state": "signal_requested"}) as release, \
                patch.object(launcher, "_tmux", return_value=f"%1|5|{launch}\n%1|6|{'c' * 64}\n%2|5|{'d' * 64}"):
            self.assertEqual(launcher.release_adopted_slot(self.api, 5), {"state": "signal_requested"})
            self.assertEqual(release.call_args.args[3], launch)
            self.assertIsNone(launcher.release_adopted_slot(self.api, 6))
            self.assertIsNone(launcher.release_adopted_slot(dict(self.api, _VERIFIED_WORKSPACE=None), 5))
            self.assertEqual(release.call_count, 1)
        self.assertIsNone(other.poll())

    def test_tile_bootstrap_runs_the_viewer_and_watches_the_lane(self):
        launch = launcher.call(self.api, ADOPT, self.args())["launch_id"]
        self.cfg["mcp"]["tmux"]["workspace"]["lane_viewer"] = executable(self.tmp / "short-viewer", "sleep 0.6")
        ledger = self.ledger()
        ledger.update(launch, {"admitted"}, viewer_command=[self.cfg["mcp"]["tmux"]["workspace"]["lane_viewer"],
                                                           self.lane])
        self.lane_proc.terminate()
        self.lane_proc.wait()
        ui = {"socket": "/s", "pane": "%7", "window": "@1", "session": "main"}
        tmux = Mock(return_value="")
        cwd = os.getcwd()
        os.chdir(self.lane)
        try:
            with patch.object(launcher, "_startup_witness", return_value=(ui, self.ctx["ui"])), \
                    patch.object(launcher, "_tmux", tmux):
                code = launcher.bootstrap(self.api, [launch, str(ledger.root)])
        finally:
            os.chdir(cwd)
        row = ledger.get(launch)
        self.assertEqual(code, 0)
        self.assertEqual((row["state"], row["exit_code"], row["lane_state"], row["pane"]),
                         ("exited", 0, "finished", "%7"))
        self.assertNotEqual(row["viewer_pid"], row["lane_pid"])
        tmux.assert_any_call(ui, "set-option", "-p", "-t", "%7", "@mios-workspace-viewer", "1")
        titles = [c.args[-1] for c in tmux.call_args_list if c.args[1] == "select-pane"]
        self.assertTrue(titles and all(t.startswith("x570-lane-7 · local-14b") for t in titles), titles)
        # One worktree is one lane: another lane id cannot claim it again.
        second =launcher.call(self.api, ADOPT, self.args(lane_id="lane-b", pid=str(self.spawn(self.lane).pid)))
        self.assertEqual(second.get("blocker"), "worker_or_worktree_already_reserved")

    def test_adopt_is_listed_for_a_witnessed_head_only(self):
        rows = launcher.tool_rows()
        adopt = next((r for r in rows if r["name"] == ADOPT), None)
        self.assertIsNotNone(adopt)
        self.assertEqual(set(adopt["inputSchema"]["required"]), FIELDS)
        self.assertIn("viewing", adopt["outputSchema"]["properties"]["state"]["enum"])
        self.assertIn(ADOPT, launcher.TOOL_NAMES)
        names = lambda listed: {r["name"] for r in listed}
        head = launcher.project_relay_rows(self.api, rows)
        self.assertIn(ADOPT, names(head))
        stop = next(r for r in head if r["name"] == STOP)["inputSchema"]
        self.assertNotIn("head_token", stop["properties"])
        self.assertNotIn(ADOPT, names(launcher.project_relay_rows({}, rows)))
        self.worker = object()
        self.assertNotIn(ADOPT, names(launcher.project_relay_rows(self.api, rows)))


if __name__ == "__main__":
    unittest.main()
