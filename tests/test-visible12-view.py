#!/usr/bin/env python3
# AI-hint: Real-tmux integration test for MIOS-VISIBLE12-SPEC proving expanded 12-worker all-visible view at 192x51, default auto layout preservation, native view controls, and bidirectional resize without restarting processes or miscounting parked panes.
# AI-related: tools/native/mios-agent-relay/src/main.rs, tools/native/mios-agent-relay/src/workspace_hook.rs, usr/share/mios/mios.toml
"""End-to-end real-tmux test for MIOS-VISIBLE12-SPEC."""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
TOML_PATH = REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"
RELAY_CANDIDATES = [
    pathlib.Path(os.environ.get("MIOS_TEST_CONFIGURED_RELAY", "/nonexistent")),
    REPO_ROOT / "tools" / "native" / "target" / "debug" / "mios-agent-relay",
    REPO_ROOT / "tools" / "native" / "target" / "release" / "mios-agent-relay",
]


def find_relay_binary() -> pathlib.Path:
    for candidate in RELAY_CANDIDATES:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise FileNotFoundError(
        f"mios-agent-relay binary not built yet; checked {[str(p) for p in RELAY_CANDIDATES]}"
    )


def load_workspace_ssot() -> dict:
    with TOML_PATH.open("rb") as fh:
        doc = tomllib.load(fh)
    return doc["mcp"]["tmux"]["workspace"]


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


def relay_workspace(binary: pathlib.Path, request: dict) -> dict:
    env = os.environ.copy()
    for key in ("TMUX", "TMUX_PANE", "TMUXOS_HELPER"):
        env.pop(key, None)
    proc = subprocess.run(
        [str(binary), "--workspace"],
        input=json.dumps(request),
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"mios-agent-relay --workspace failed ({proc.returncode}): "
            f"stdout={proc.stdout.strip()} stderr={proc.stderr.strip()}"
        )
    data = json.loads(proc.stdout)
    if not data.get("ok", True):
        raise RuntimeError(f"mios-agent-relay --workspace error: {data}")
    return data.get("result", data)


class Visible12WorkspaceTest(unittest.TestCase):
    def setUp(self) -> None:
        self.binary = find_relay_binary()
        self.ws_cfg = load_workspace_ssot()
        # Use a short private directory so socket path stays well under 104 bytes.
        self.tmpdir = pathlib.Path(tempfile.mkdtemp(prefix="mios-v12-", dir="/tmp"))
        os.chmod(self.tmpdir, 0o700)
        self.socket = str(self.tmpdir / "mios-test-v12")
        self.workdir = str(self.tmpdir / "work")
        os.makedirs(self.workdir, mode=0o700)
        # Start detached tmux server at exact 192x51 Windows Terminal dimensions.
        tmux_run(
            self.socket,
            "new-session",
            "-d",
            "-s",
            "base",
            "-x",
            "192",
            "-y",
            "51",
            "exec /usr/bin/sleep 3600",
        )

    def tearDown(self) -> None:
        tmux_run(self.socket, "kill-server", check=False)
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def _base_req(self, head: str | None = None) -> dict:
        cfg = json.loads(json.dumps(self.ws_cfg))
        cfg["resource_command"] = "exec /usr/bin/sleep 3600"
        req = {
            "socket": self.socket,
            "human_socket": "mios-test-v12",
            "session": "mios-ai-test",
            "directory": self.workdir,
            "latch": "mios-v12-latch",
            "command": "/usr/bin/sleep 3600",
            "observer_command": "/usr/bin/sleep 3600",
            "adapter": "/usr/libexec/mios/mios-mcp-server",
            "adapter_python": "/usr/bin/python3",
            "workspace": cfg,
        }
        if head is not None:
            req["head"] = head
        return req

    def _pane_snapshot(self, target: str | None = None) -> dict[str, dict]:
        args = ["list-panes"]
        if target is None:
            args.append("-a")
        else:
            args.extend(["-t", target])
        args.extend(
            [
                "-F",
                "#{pane_id}|#{window_id}|#{session_name}|#{pane_pid}|#{pane_tty}|"
                "#{pane_width}|#{pane_height}|#{@mios-mcp-owner}|"
                "#{@mios-workspace-worker}|#{@mios-workspace-slot}|#{@mios-task-id}",
            ]
        )
        out = tmux_run(self.socket, *args)
        result: dict[str, dict] = {}
        for line in out.splitlines():
            if not line:
                continue
            parts = line.split("|")
            self.assertEqual(len(parts), 11, f"unexpected list-panes row: {line}")
            result[parts[0]] = {
                "pane_id": parts[0],
                "window_id": parts[1],
                "session": parts[2],
                "pid": int(parts[3]),
                "tty": parts[4],
                "width": int(parts[5]),
                "height": int(parts[6]),
                "owner": parts[7],
                "worker_head": parts[8],
                "slot": parts[9],
                "task_id": parts[10],
            }
        return result

    def test_visible12_expanded_view_controls_and_bidirectional_resize(self) -> None:
        # 1. Verify SSOT layout carries expanded all-workers knobs and leaves golden defaults intact.
        layout_cfg = self.ws_cfg["layout"]
        self.assertEqual(layout_cfg["all_workers_min_columns"], 20)
        self.assertEqual(layout_cfg["all_workers_min_rows"], 8)
        self.assertEqual(layout_cfg["all_workers_head_columns"], 34)
        self.assertAlmostEqual(layout_cfg["column_share"], 0.3819660112501051, places=6)
        self.assertAlmostEqual(layout_cfg["chat_share"], 0.6180339887498949, places=6)
        self.assertNotIn("spiral_depth", layout_cfg)

        # 2. Open native MiOS AI workspace and size to exact 192x51 Windows viewport.
        open_req = self._base_req()
        open_req["action"] = "open"
        opened = relay_workspace(self.binary, open_req)
        head = opened["head"]
        self.assertTrue(head.startswith("%"))
        window_id = tmux_run(self.socket, "display-message", "-p", "-t", head, "#{window_id}")
        anchor = tmux_run(
            self.socket, "display-message", "-p", "-t", window_id, "#{@mios-workspace-anchor}"
        )
        self.assertTrue(anchor.startswith("%"))
        tmux_run(self.socket, "resize-window", "-t", window_id, "-x", "192", "-y", "51")

        # 3. Spawn 12 real running worker processes (distinct task loops + handoff receipts)
        #    attached to the head's workspace storage anchor, tagged with authenticated ownership.
        receipt_dir = self.tmpdir / "receipts"
        receipt_dir.mkdir(mode=0o700)
        worker_panes: list[str] = []
        expected_identity: dict[str, dict] = {}
        anchor_win = tmux_run(self.socket, "display-message", "-p", "-t", anchor, "#{window_id}")
        worker_py = (
            "import json,os,sys,time; "
            "p,s,t=sys.argv[1],int(sys.argv[2]),sys.argv[3]; "
            "open(p,'w').write(json.dumps({'slot':s,'task':t,'pid':os.getpid()})); "
            "time.sleep(3600)"
        )
        for slot in range(1, 13):
            task_id = f"MIOS-TASK-{slot:02d}"
            receipt_file = receipt_dir / f"slot-{slot:02d}.json"
            pane = tmux_run(
                self.socket,
                "split-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                anchor,
                "/usr/bin/python3",
                "-c",
                worker_py,
                str(receipt_file),
                str(slot),
                task_id,
            )
            tmux_run(self.socket, "select-layout", "-t", anchor_win, "tiled")
            tmux_run(self.socket, "set-option", "-p", "-t", pane, "@mios-workspace-worker", head)
            tmux_run(self.socket, "set-option", "-p", "-t", pane, "@mios-workspace-slot", str(slot))
            tmux_run(
                self.socket,
                "set-option",
                "-p",
                "-t",
                pane,
                "@mios-mcp-owner",
                "mios-teamwork-head-p1",
            )
            tmux_run(self.socket, "set-option", "-p", "-t", pane, "@mios-task-id", task_id)
            worker_panes.append(pane)

        # Wait briefly for all 12 real worker processes to write their task receipts.
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if len(list(receipt_dir.glob("slot-*.json"))) == 12:
                break
            time.sleep(0.1)
        self.assertEqual(len(list(receipt_dir.glob("slot-*.json"))), 12)

        all_before = self._pane_snapshot()
        for slot, pane in enumerate(worker_panes, start=1):
            snap = all_before[pane]
            expected_identity[pane] = {
                "pid": snap["pid"],
                "tty": snap["tty"],
                "owner": "mios-teamwork-head-p1",
                "worker_head": head,
                "slot": str(slot),
                "task_id": f"MIOS-TASK-{slot:02d}",
            }
            receipt = json.loads((receipt_dir / f"slot-{slot:02d}.json").read_text())
            self.assertEqual(receipt["pid"], snap["pid"])
            self.assertEqual(receipt["task"], f"MIOS-TASK-{slot:02d}")

        operator_windows_before = tmux_run(
            self.socket, "list-windows", "-t", "=mios-ai-test", "-F", "#{window_id}"
        ).splitlines()

        # 4. Default "auto" desktop view stays completely intact (4 spiral tiles + head/observer/resource).
        resize_req = self._base_req(head)
        resize_req["action"] = "resize"
        auto_res = relay_workspace(self.binary, resize_req)
        self.assertEqual(auto_res["layout"], "desktop")
        self.assertEqual(auto_res["view"], "auto")
        self.assertEqual(auto_res["visible_workers"], 12)
        self.assertEqual(auto_res["parked_workers"], 12 - auto_res["visible_workers"])
        self.assertTrue(auto_res["all_workers_visible"])
        win_auto = self._pane_snapshot(window_id)
        self.assertIn(head, win_auto)
        self.assertIn(auto_res["observer"], win_auto)
        self.assertIn(auto_res["resource"], win_auto)
        # Head width respects default ~38.2% left column ratio (~73 cols on 192).
        self.assertGreaterEqual(win_auto[head]["width"], 70)
        self.assertLessEqual(win_auto[head]["width"], 76)

        # 5. Native expanded Agents view ("workers") shows ALL 12 real workers + head in the SAME 192x51 window.
        view_req = self._base_req(head)
        view_req["action"] = "view"
        view_req["view"] = "workers"
        exp_res = relay_workspace(self.binary, view_req)
        self.assertEqual(exp_res["layout"], "workers_expanded")
        self.assertEqual(exp_res["view"], "workers")
        self.assertEqual(exp_res["visible_workers"], 12)
        self.assertEqual(exp_res["parked_workers"], 0)
        self.assertTrue(exp_res["all_workers_visible"])
        self.assertTrue(exp_res["include_head"])
        self.assertEqual(exp_res["grid"], {"cols": 4, "rows": 3})

        # Verify ZERO extra operator windows/sessions were spawned.
        operator_windows_after = tmux_run(
            self.socket, "list-windows", "-t", "=mios-ai-test", "-F", "#{window_id}"
        ).splitlines()
        self.assertEqual(operator_windows_after, operator_windows_before)

        # Verify every single one of the 12 worker panes + head is physically in window_id with readable geometry
        # and exact preserved PID, PTY, owner, slot, and task identity.
        win_exp = self._pane_snapshot(window_id)
        self.assertEqual(len(win_exp), 13, f"expected head + 12 workers in {window_id}: {win_exp}")
        self.assertIn(head, win_exp)
        self.assertEqual(win_exp[head]["width"], 34)
        for pane in worker_panes:
            self.assertIn(pane, win_exp, f"worker {pane} missing from {window_id}")
            snap = win_exp[pane]
            self.assertEqual(snap["window_id"], window_id)
            self.assertGreaterEqual(snap["width"], 20)
            self.assertGreaterEqual(snap["height"], 8)
            for field, expected in expected_identity[pane].items():
                self.assertEqual(snap[field], expected, f"{pane} field {field} drifted")

        # 6. Bidirectional resize step A: shrink to narrow 72x22 -> honest scroll fallback, NEVER claims all-visible.
        tmux_run(self.socket, "resize-window", "-t", window_id, "-x", "72", "-y", "22")
        narrow_res = relay_workspace(self.binary, resize_req)
        self.assertEqual(narrow_res["layout"], "workers_scroll")
        self.assertEqual(narrow_res["view"], "workers")
        self.assertFalse(narrow_res["all_workers_visible"])
        self.assertEqual(narrow_res["visible_workers"], 6)
        self.assertEqual(narrow_res["parked_workers"], 6)
        self.assertEqual(
            narrow_res["visible_workers"] + narrow_res["parked_workers"],
            12,
        )
        win_narrow = self._pane_snapshot(window_id)
        actual_visible_workers = [p for p in worker_panes if p in win_narrow]
        self.assertEqual(len(actual_visible_workers), narrow_res["visible_workers"])
        # All 12 processes + PTYs remain alive across parking.
        all_narrow = self._pane_snapshot()
        for pane in worker_panes:
            for field, expected in expected_identity[pane].items():
                self.assertEqual(all_narrow[pane][field], expected)

        # 7. Bidirectional resize step B: expand back to 192x51 -> all 12 real workers + head return seamlessly.
        tmux_run(self.socket, "resize-window", "-t", window_id, "-x", "192", "-y", "51")
        restored_res = relay_workspace(self.binary, resize_req)
        self.assertEqual(restored_res["layout"], "workers_expanded")
        self.assertEqual(restored_res["visible_workers"], 12)
        self.assertEqual(restored_res["parked_workers"], 0)
        self.assertTrue(restored_res["all_workers_visible"])
        win_restored = self._pane_snapshot(window_id)
        self.assertEqual(len(win_restored), 13)
        for pane in worker_panes:
            self.assertIn(pane, win_restored)
            for field, expected in expected_identity[pane].items():
                self.assertEqual(win_restored[pane][field], expected)

        # 8. Native toggle control ("toggle-workers") switches cleanly back to "auto" and back to "workers".
        toggle_req = self._base_req(head)
        toggle_req["action"] = "view"
        toggle_req["view"] = "toggle-workers"
        back_auto = relay_workspace(self.binary, toggle_req)
        self.assertEqual(back_auto["view"], "auto")
        self.assertEqual(back_auto["layout"], "desktop")
        self.assertEqual(back_auto["visible_workers"], auto_res["visible_workers"])
        self.assertEqual(back_auto["parked_workers"], auto_res["parked_workers"])
        win_back = self._pane_snapshot(window_id)
        self.assertIn(head, win_back)
        self.assertIn(back_auto["observer"], win_back)
        self.assertIn(back_auto["resource"], win_back)

        back_workers = relay_workspace(self.binary, toggle_req)
        self.assertEqual(back_workers["view"], "workers")
        self.assertEqual(back_workers["layout"], "workers_expanded")
        self.assertEqual(back_workers["visible_workers"], 12)
        self.assertTrue(back_workers["all_workers_visible"])

        # Final identity verification: all 12 real worker processes + PTYs + receipts survived every transition.
        all_final = self._pane_snapshot()
        for pane in worker_panes:
            for field, expected in expected_identity[pane].items():
                self.assertEqual(all_final[pane][field], expected)

    def test_native_controls_ssot_binding_alias_and_invalid_view_rejection(self) -> None:
        with TOML_PATH.open("rb") as fh:
            doc = tomllib.load(fh)
        bindings = {b["key"]: b for b in doc["keybindings"]["tmux"]["bindings"]}
        self.assertIn("f", bindings)
        self.assertIn("--workspace-view toggle", bindings["f"]["command"])
        self.assertIn("W", bindings)
        self.assertIn("--workspace-view toggle-workers", bindings["W"]["command"])

        # Open a workspace and verify "all-workers" alias and invalid view rejection.
        open_req = self._base_req()
        open_req["action"] = "open"
        head = relay_workspace(self.binary, open_req)["head"]
        window_id = tmux_run(self.socket, "display-message", "-p", "-t", head, "#{window_id}")
        tmux_run(self.socket, "resize-window", "-t", window_id, "-x", "192", "-y", "51")

        alias_req = self._base_req(head)
        alias_req["action"] = "view"
        alias_req["view"] = "all-workers"
        res = relay_workspace(self.binary, alias_req)
        self.assertEqual(res["view"], "workers")

        bad_req = self._base_req(head)
        bad_req["action"] = "view"
        bad_req["view"] = "not-a-view"
        with self.assertRaises(RuntimeError):
            relay_workspace(self.binary, bad_req)


if __name__ == "__main__":
    unittest.main(verbosity=2)
