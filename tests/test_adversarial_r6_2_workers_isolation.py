#!/usr/bin/env python3
# AI-hint: Adversarial empirical challenge suite for R6.2: Worker Allocation, Recovery, and Multi-Session Isolation.
"""
Empirical adversarial verification suite for:
1. Fibonacci Worker Slots (pre-allocation, claiming, killing, self-healing, resource liveness).
2. The visible workers of a head's MCP server, and workspaces under a plain C locale.
3. mios-terminal --new vs --bare flags and workspace adoption gating.
"""
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _workspace_relay import RELAY, ROOT, SERVER, workspace_call  # noqa: E402


class HeadServer:
    """The MiOS MCP server of the head in PANE, on stdio, with the vendored terminal server."""

    def __init__(self, socket, pane, pid):
        self.folder = tempfile.TemporaryDirectory(prefix="adv-head-")
        root = Path(self.folder.name)
        for name in ("run", "home", "state"):
            (root / name).mkdir(mode=0o700)
        arch = {"x86_64": "amd64", "aarch64": "arm64"}[os.uname().machine]
        with tarfile.open(ROOT / "usr/share/mios/vendored/bin.tar") as bundle:
            packed = bundle.extractfile(f"tmux-mcp/tmux-mcp_linux_{arch}.tar.gz")
            with tarfile.open(fileobj=packed) as inner:
                inner.extract("tmux-mcp", root, filter="data")
        for name, body in (("relay", shlex.join(RELAY) + ' "$@"'),
                           ("mios-gen", 'for d; do :; done; : > "$d/tmux.conf"')):
            (root / name).write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
            (root / name).chmod(0o755)
        (root / "host.toml").write_text(f'[mcp.agents]\nbinary = "{root}/relay"\n', encoding="utf-8")
        env = {key: value for key, value in os.environ.items() if not key.startswith(("MIOS_", "TMUX"))}
        if "MIOS_NATIVE_BIN_DIR" in os.environ:
            env["MIOS_NATIVE_BIN_DIR"] = os.environ["MIOS_NATIVE_BIN_DIR"]
        env |= {
            "HOME": str(root / "home"), "TMUX": f"{socket},{pid},0", "TMUX_PANE": pane,
            "MIOS_TMUX_UI_SOCKET": str(socket), "MIOS_TMUX_UI_PANE": pane,
            "MIOS_TMUX_RUNTIME_DIR": str(root / "run"), "MIOS_AGENT_RELAY_STATE": str(root / "state"),
            "MIOS_TMUX_MCP_BINARY": str(root / "tmux-mcp"), "MIOS_GEN": str(root / "mios-gen"),
            "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
            "MIOS_HOST_TOML": str(root / "host.toml"), "MIOS_USER_TOML": str(root / "none.toml"),
            "MIOS_AI_ENDPOINT": "http://127.0.0.1:1/v1", "MIOS_AI_MODEL": "m",
        }
        self.errors = open(root / "errors", "w+", encoding="utf-8")
        self.server = subprocess.Popen(SERVER, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                       stderr=self.errors, text=True)
        self.count = 0
        self.request("initialize", protocolVersion="2025-06-18", capabilities={},
                     clientInfo={"name": "test", "version": "1"})
        self.send(method="notifications/initialized")

    def send(self, **message):
        self.server.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.server.stdin.flush()

    def request(self, method, **params):
        self.count += 1
        self.send(id=self.count, method=method, params=params)
        for line in self.server.stdout:
            answer = json.loads(line)
            if answer.get("id") == self.count and "method" not in answer:
                return answer["result"]
        self.errors.seek(0)
        raise AssertionError(f"the server ended: {self.errors.read()}")

    def call(self, name, **arguments):
        return self.request("tools/call", name=name, arguments=arguments)

    def data(self, name, **arguments):
        result = self.call(name, **arguments)
        if result.get("isError"):
            raise AssertionError(result)
        return result["structuredContent"]

    def slots(self):
        return self.data("mios_workspace_slots")["slots"]

    def close(self):
        self.server.stdin.close()
        self.server.wait(timeout=20)
        self.server.stdout.close()
        self.errors.close()
        self.folder.cleanup()


class TestFibonacciWorkerSlots(unittest.TestCase):
    def setUp(self):
        if shutil.which("tmux") is None:
            raise unittest.SkipTest("native tmux not found")
        self.tmpdir = tempfile.TemporaryDirectory(prefix="adv-r6-workers-")
        os.chmod(self.tmpdir.name, 0o700)
        self.socket = Path(self.tmpdir.name) / "default"
        self.session_base = f"adv-base-{secrets.token_hex(4)}"
        # Start base session with large geometry (200x60) so high-DPI desktop layout is active
        subprocess.check_call(
            ["tmux", "-S", str(self.socket), "-f", os.devnull,
             "new-session", "-d", "-s", self.session_base, "-x", "200", "-y", "60",
             "-P", "-F", "#{pane_id}", "sleep 3600"],
            timeout=5
        )

    def tearDown(self):
        try:
            subprocess.run(
                ["tmux", "-S", str(self.socket), "-f", os.devnull, "kill-server"],
                timeout=5, capture_output=True
            )
        except Exception:
            pass
        self.tmpdir.cleanup()

    def tmux(self, *args):
        return subprocess.check_output(
            ["tmux", "-S", str(self.socket), "-f", os.devnull, *args],
            text=True, timeout=5
        ).strip()

    def _pane_cells(self, target):
        layout = self.tmux("display-message", "-p", "-t", target, "#{window_layout}")
        return {
            f"%{m.group(5)}": (int(m.group(3)), int(m.group(4)), int(m.group(1)), int(m.group(2)))
            for m in re.finditer(r"(\d+)x(\d+),(\d+),(\d+),(\d+)(?=[,\]\}]|$)", layout)
        }

    def _spawn_dynamic_worker(self, head, slot, owner="test-agent"):
        wp = self.tmux("split-window", "-d", "-v", "-P", "-F", "#{pane_id}", "-t", head, "sleep 3600")
        for k, v in (
            ("@mios-workspace-worker", head),
            ("@mios-workspace-slot", str(slot)),
            ("@mios-workspace-dynamic", "1"),
            ("@mios-mcp-owner", owner),
        ):
            self.tmux("set-option", "-p", "-t", wp, k, v)
        self.tmux("select-pane", "-t", wp, "-T", f"MiOS worker {slot}")
        self.tmux("select-layout", "-t", head, "tiled")
        return wp

    def test_1a_worker_panes_not_prespawned_on_open_or_ensure(self):
        """Verify open and ensure do NOT pre-spawn empty sleep infinity worker panes (only 3 core panes + storage anchor)."""
        target_session = f"adv-ws-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        self.assertIn("head", result)
        head = result["head"]
        self.assertEqual(result.get("worker_panes"), 0, f"Expected 0 pre-spawned worker panes, got {result}")

        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        res_desktop = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        self.assertEqual(res_desktop.get("layout"), "desktop")
        self.assertEqual(res_desktop.get("workers"), [])

        win_panes = self.tmux(
            "list-panes", "-t", head, "-F",
            "#{pane_id}\t#{@mios-workspace-worker}\t#{pane_title}"
        ).splitlines()
        self.assertEqual(len(win_panes), 3, f"Expected 3 core panes (head, observer, resource), got: {win_panes}")
        for line in win_panes:
            parts = line.split("\t")
            self.assertEqual(parts[1], "", f"Unexpected worker tag on open: {line}")
            self.assertNotIn("Worker", parts[2], f"Unexpected empty worker title on open: {line}")

        all_panes = self.tmux(
            "list-panes", "-a", "-F",
            "#{pane_id}\t#{@mios-workspace-worker}\t#{@mios-workspace-reserved}\t#{@mios-workspace-anchor-for}\t#{pane_start_command}"
        ).splitlines()
        worker_panes = [p for p in all_panes if len(p.split("\t")) >= 2 and p.split("\t")[1] == head]
        self.assertEqual(len(worker_panes), 0, f"Expected 0 worker panes across server, found: {worker_panes}")
        sleep_inf = [p for p in all_panes if "sleep infinity" in p]
        self.assertEqual(len(sleep_inf), 1, f"Expected only storage anchor to run sleep infinity, found: {sleep_inf}")
        self.assertEqual(sleep_inf[0].split("\t")[3], head)

    def test_1b_dynamic_worker_spawn_spiral_and_retire(self):
        """Verify dynamic worker allocation places workers under the observer in the Fibonacci spiral and retiring restores 3-pane layout."""
        target_session = f"adv-claim-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        head = result["head"]
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        res0 = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        obs = res0["observer"]
        cells0 = self._pane_cells(head)
        self.assertEqual(cells0[obs][3], 60, "Observer should fill 100% height before workers spawn")

        workers = []
        for slot in (1, 2, 3):
            wp = self._spawn_dynamic_worker(head, slot, owner=f"test-agent-worker-{slot}")
            workers.append(wp)
            res = workspace_call(
                "resize",
                socket=str(self.socket),
                session=target_session,
                head=head,
                observer_command="sleep 3600"
            )
            self.assertEqual(res.get("layout"), "desktop")
            self.assertEqual(res.get("workers"), workers)
            cells = self._pane_cells(head)
            head_cell = cells[head]
            obs_cell = cells[obs]
            self.assertEqual(obs_cell[0], head_cell[2] + 1)
            self.assertEqual(obs_cell[1], 0)
            self.assertLess(obs_cell[3], 20, "Observer should slim down when workers are active")
            for wid in workers:
                w_cell = cells[wid]
                self.assertGreaterEqual(w_cell[0], head_cell[2] + 1, f"Worker {wid} must be in right column")
                self.assertGreaterEqual(w_cell[1], obs_cell[3] + 1, f"Worker {wid} must be underneath observer")

        for wid in workers:
            self.tmux("kill-pane", "-t", wid)
        res_retired = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        self.assertEqual(res_retired.get("workers"), [])
        cells_after = self._pane_cells(head)
        self.assertEqual(len(cells_after), 3)
        self.assertEqual(cells_after[obs][3], 60, "Observer must regain 100% height after workers retire")

    def test_1c_all_workers_killed_self_healing_via_resize(self):
        """When all dynamic worker panes are killed, --workspace-resize self-heals back to the 3-pane desktop layout with 0 dead/empty workers."""
        target_session = f"adv-killall-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        head = result["head"]
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")

        worker_panes = [self._spawn_dynamic_worker(head, slot) for slot in range(1, 5)]
        res_with_workers = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        self.assertEqual(len(res_with_workers.get("workers", [])), 4)

        # Kill all 4 dynamic worker panes
        for wp in worker_panes:
            self.tmux("kill-pane", "-t", wp)

        # Trigger resize
        resize_result = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        self.assertTrue(resize_result.get("managed"))
        self.assertEqual(resize_result.get("layout"), "desktop")
        self.assertEqual(resize_result.get("workers"), [], "Resize must heal to 0 workers rather than re-spawning sleep reservations")

        panes_healed = self.tmux(
            "list-panes", "-a", "-F",
            "#{pane_id}\t#{@mios-workspace-worker}\t#{@mios-workspace-slot}"
        ).splitlines()
        new_workers = [p.split("\t") for p in panes_healed if len(p.split("\t")) >= 2 and p.split("\t")[1] == head]
        self.assertEqual(len(new_workers), 0, f"Expected 0 orphan/respawned workers, got: {new_workers}")
        win_panes = self.tmux("list-panes", "-t", head, "-F", "#{pane_id}").splitlines()
        self.assertEqual(len(win_panes), 3, f"Expected 3 healed core panes in desktop layout, got: {win_panes}")

    def test_1d_claim_and_kill_worker_preserves_remaining_and_workspace_integrity(self):
        """Spawn 4 dynamic workers, kill slot 2, and trigger resize: verifies active workers 1, 3, 4 survive uncorrupted."""
        target_session = f"adv-claim-kill-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        head = result["head"]

        # Resize window to High-DPI Desktop (200x60)
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        workspace_call("resize", socket=str(self.socket), session=target_session, head=head)

        w1 = self._spawn_dynamic_worker(head, 1, owner="active-agent-1")
        w2 = self._spawn_dynamic_worker(head, 2, owner="active-agent-2")
        w3 = self._spawn_dynamic_worker(head, 3, owner="active-agent-3")
        w4 = self._spawn_dynamic_worker(head, 4, owner="active-agent-4")
        workspace_call("resize", socket=str(self.socket), session=target_session, head=head)

        # Kill slot 2
        self.tmux("kill-pane", "-t", w2)

        # Trigger resize
        res_after_kill = workspace_call("resize", socket=str(self.socket), session=target_session, head=head)
        self.assertTrue(res_after_kill.get("managed"))
        self.assertEqual(res_after_kill.get("layout"), "desktop")
        # Workers list should now contain the remaining 3 workers: slot 1, slot 3, slot 4
        self.assertEqual(res_after_kill.get("workers", []), [w1, w3, w4])

        # Verify slot 1 metadata is untouched
        owner = self.tmux("display-message", "-p", "-t", w1, "#{@mios-mcp-owner}")
        self.assertEqual(owner, "active-agent-1", "Active worker pane owner must survive resize and sibling kill")

    def test_1e_resource_pane_kill_and_liveness_regeneration(self):
        """Test killing resource pane (btop/sleep); verify liveness probe detects dead pane and regenerates cleanly without ownership errors."""
        target_session = f"adv-reskill-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        head = result["head"]

        # Resize to Desktop High-DPI (200x60) so desktop layout with resource pane is generated
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        res_desktop = workspace_call("resize", socket=str(self.socket), session=target_session, head=head)
        self.assertEqual(res_desktop.get("layout"), "desktop")

        window_id = self.tmux("display-message", "-p", "-t", head, "#{window_id}")
        resource_pane = self.tmux("display-message", "-p", "-t", window_id, "#{@mios-workspace-resource}")
        self.assertTrue(resource_pane.startswith("%"), f"Expected resource pane id, got {resource_pane}")

        # Check resource pane owner
        owner = self.tmux("display-message", "-p", "-t", resource_pane, "#{@mios-workspace-resource-for}")
        self.assertEqual(owner, head)

        # Kill the resource pane!
        self.tmux("kill-pane", "-t", resource_pane)

        # Verify resource pane is dead (display-message -t resource_pane #{pane_id} does not return resource_pane)
        try:
            current_id = self.tmux("display-message", "-p", "-t", resource_pane, "#{pane_id}")
        except Exception:
            current_id = ""
        self.assertNotEqual(current_id, resource_pane, "Resource pane should no longer resolve to itself once killed")

        # Trigger workspace resize: must NOT throw "workspace resource ownership changed"!
        resize_result = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        self.assertTrue(resize_result.get("managed"))
        self.assertEqual(resize_result.get("layout"), "desktop")

        # Verify a new resource pane was spawned and tagged
        new_resource = self.tmux("display-message", "-p", "-t", window_id, "#{@mios-workspace-resource}")
        self.assertTrue(new_resource.startswith("%"), f"Expected new resource pane id, got {new_resource}")
        self.assertNotEqual(new_resource, resource_pane, "New resource pane must have different id")

        # Verify new resource pane is alive and tagged for head
        new_owner = self.tmux("display-message", "-p", "-t", new_resource, "#{@mios-workspace-resource-for}")
        self.assertEqual(new_owner, head)

    def test_1f_negative_control_prespawned_or_misplaced_worker_detected(self):
        """Negative control: verify planted sleep-infinity worker reservation or non-spiral placement triggers assertion failure."""
        target_session = f"adv-neg-{secrets.token_hex(4)}"
        result = workspace_call(
            "open",
            socket=str(self.socket),
            session=target_session,
            directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}",
            command="sleep 3600",
            observer_command="sleep 3600"
        )
        head = result["head"]
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        res0 = workspace_call(
            "resize",
            socket=str(self.socket),
            session=target_session,
            head=head,
            observer_command="sleep 3600"
        )
        obs = res0["observer"]

        def assert_no_prespawn():
            all_panes = self.tmux(
                "list-panes", "-a", "-F",
                "#{pane_id}\t#{@mios-workspace-worker}\t#{@mios-workspace-reserved}\t#{pane_title}"
            ).splitlines()
            leaked = [p for p in all_panes if len(p.split("\t")) >= 2 and p.split("\t")[1] == head]
            self.assertEqual(len(leaked), 0, f"Pre-spawned worker detected: {leaked}")

        # Positive baseline passes
        assert_no_prespawn()

        # Negative control 1: plant a pre-spawned sleep infinity reservation and verify assert_no_prespawn fails
        planted = self.tmux("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", head, "exec /usr/bin/sleep infinity")
        pid = self.tmux("display-message", "-p", "-t", planted, "#{pane_pid}")
        self.tmux("set-option", "-p", "-t", planted, "@mios-workspace-worker", head)
        self.tmux("set-option", "-p", "-t", planted, "@mios-workspace-slot", "1")
        self.tmux("set-option", "-p", "-t", planted, "@mios-workspace-reserved", pid)
        self.tmux("select-pane", "-t", planted, "-T", "Worker 1 (empty)")
        with self.assertRaises(AssertionError):
            assert_no_prespawn()

        # Negative control 2: corrupt layout to tiled (breaking Fibonacci spiral placement under observer) and verify spiral check fails
        self.tmux("select-layout", "-t", head, "tiled")
        cells_corrupted = self._pane_cells(head)

        def assert_spiral_under_observer(cells, worker_id):
            head_cell = cells[head]
            obs_cell = cells[obs]
            w_cell = cells[worker_id]
            self.assertEqual(obs_cell[0], head_cell[2] + 1)
            self.assertEqual(obs_cell[1], 0)
            self.assertGreaterEqual(w_cell[0], head_cell[2] + 1)
            self.assertGreaterEqual(w_cell[1], obs_cell[3] + 1)

        with self.assertRaises(AssertionError):
            assert_spiral_under_observer(cells_corrupted, planted)

        # Clean up planted pane and verify resize restores valid state
        self.tmux("kill-pane", "-t", planted)
        workspace_call("resize", socket=str(self.socket), session=target_session, head=head)
        assert_no_prespawn()

    def _desktop(self, prefix):
        """A desktop-size workspace: its head, observer and session."""
        session = f"{prefix}-{secrets.token_hex(4)}"
        head = workspace_call(
            "open", socket=str(self.socket), session=session, directory="/tmp",
            latch=f"mios-latch-{secrets.token_hex(4)}", command="sleep 3600", observer_command="sleep 3600",
        )["head"]
        self.tmux("resize-window", "-t", head, "-x", "200", "-y", "60")
        sized = workspace_call(
            "resize", socket=str(self.socket), session=session, head=head, observer_command="sleep 3600")
        return head, sized["observer"], session

    def _head_server(self, head):
        server = HeadServer(self.socket, head, self.tmux("display-message", "-p", "-t", head, "#{pid}"))
        self.addCleanup(server.close)
        return server

    def test_1g_tmux_bridge_visible_allocate_and_retire(self):
        """A head's MCP server opens visible workers under the observer and retires them one by one or all at once."""
        head, obs, _ = self._desktop("adv-bridge")
        server = self._head_server(head)
        panes = {}
        for slot in (1, 2, 3):
            self.assertEqual(server.data("mios_tmux_open_pane", slot=slot)["slot"], slot)
        for row in server.slots():
            panes[row["slot"]] = row["paneId"]
            self.assertTrue(row["dynamic"])
            tag = self.tmux("display-message", "-p", "-t", row["paneId"], "#{@mios-workspace-dynamic}")
            self.assertEqual(tag, "1")
        self.assertEqual(sorted(panes), [1, 2, 3])
        self.assertLess(self._pane_cells(head)[obs][3], 20, "Observer should slim down when workers are opened")

        server.data("mios_workspace_release_slot", slot=2)
        self.assertEqual([row["slot"] for row in server.slots()], [1, 3])
        server.data("mios_workspace_release_slot", slot="all")
        self.assertEqual(server.slots(), [])
        cells = self._pane_cells(head)
        self.assertEqual(len(cells), 3)
        self.assertEqual(cells[obs][3], 60)

    def test_1h_slots_need_the_owner_record_of_this_server(self):
        """A slot is listed only while its pane still carries every mark that this server recorded."""
        head, _, _ = self._desktop("adv-owner")
        server = self._head_server(head)
        server.data("mios_tmux_open_pane", slot=2)
        row, = server.slots()
        self.assertEqual(row["slot"], 2)
        # A list has no structured content: MCP allows only an object there.
        listed = server.call("mios_tmux_list_slots")
        self.assertNotIn("structuredContent", listed)
        self.assertEqual(json.loads(listed["content"][0]["text"]), [
            {"slot": 2, "paneId": row["paneId"], "isolated": False, "origin": "created", "isAlive": True}])
        for option, wrong in (("@mios-workspace-worker", "%8"), ("@mios-workspace-slot", "9"),
                              ("@mios-mcp-owner", "different-owner")):
            with self.subTest(option=option):
                right = self.tmux("display-message", "-p", "-t", row["paneId"], f"#{{{option}}}")
                self.tmux("set-option", "-p", "-t", row["paneId"], option, wrong)
                self.assertEqual(server.slots(), [])
                self.tmux("set-option", "-p", "-t", row["paneId"], option, right)
                self.assertEqual([r["slot"] for r in server.slots()], [2])
        # Another server of the same head has no record of it, whatever the pane's marks say.
        self.assertEqual(self._head_server(head).slots(), [])
        # A dead pane that still names its process, then another process in the pane.
        self.tmux("set-option", "-p", "-t", row["paneId"], "remain-on-exit", "on")
        os.kill(int(row["pid"]), signal.SIGKILL)
        state = f"1 {row['pid']}"
        for _ in range(100):
            if (seen := self.tmux("display-message", "-p", "-t", row["paneId"], "#{pane_dead} #{pane_pid}")) == state:
                break
            time.sleep(0.05)
        self.assertEqual(seen, state)
        self.assertEqual(server.slots(), [])
        self.tmux("respawn-pane", "-k", "-t", row["paneId"], "sleep 3600")
        self.assertEqual(server.slots(), [])

    def test_1j_a_parked_fleet_worker_needs_its_own_storage_and_receipt(self):
        """A fleet worker outside the head's window is listed only from this head's storage and with a live receipt."""
        head, _, session = self._desktop("adv-parked")
        window = self.tmux("display-message", "-p", "-t", head, "#{window_id}")
        ui = {"socket": str(self.socket), "pane": head, "window": window, "session": session}
        self.tmux("set-option", "-p", "-t", head, "@mios-agent-role", "head")
        context = workspace_call("launch-context", ui)
        server = self._head_server(head)
        launch, storage = "a" * 64, "mios-workspace-" + head.lstrip("%")
        # The storage session may already hold the workspace's own parked windows.
        command = "sh -c 'sleep 3600 & wait'"
        if subprocess.run(["tmux", "-S", str(self.socket), "has-session", "-t", f"={storage}"],
                          capture_output=True, timeout=5).returncode:
            pane = self.tmux("new-session", "-d", "-s", storage, "-P", "-F", "#{pane_id}", command)
        else:
            pane = self.tmux("new-window", "-d", "-t", f"={storage}:", "-P", "-F", "#{pane_id}", command)
        marks = {"@mios-mcp-owner": launch, "@mios-worker-launch-id": launch, "@mios-workspace-worker": head,
                 "@mios-workspace-slot": "3", "@mios-workspace-storage-for": head}
        for option, value in marks.items():
            self.tmux("set-option", "-p", "-t", pane, option, value)
        pid = int(self.tmux("display-message", "-p", "-t", pane, "#{pane_pid}"))
        children = Path(f"/proc/{pid}/task/{pid}/children")
        for _ in range(100):
            if child := children.read_text().split():
                break
            time.sleep(0.05)
        receipt = {
            "launch_id": launch, "generation": context["generation"], "state": "cli_started", "pane": pane,
            "head_pane": head, **{key: ui[key] for key in ("socket", "session", "window")}, "bootstrap_pid": pid,
            "bootstrap_start": int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19]),
            "cli_pid": int(child[0]), "agent": "tool", "task_id": "task", "worker_id": "worker",
        }
        ledger = Path(server.folder.name) / "state/worker-launches"
        ledger.mkdir(mode=0o700, exist_ok=True)
        path = ledger / f"{launch}.json"

        def record(**change):
            path.write_text(json.dumps(receipt | change), encoding="utf-8")
            path.chmod(0o600)

        def listed():
            return [(row["paneId"], row["slot"], row["parked"]) for row in server.slots()]

        self.assertEqual(listed(), [])
        record()
        self.assertEqual(listed(), [(pane, 3, True)])
        for change in ({"generation": "old"}, {"state": "exited"}, {"cli_pid": 1}):
            with self.subTest(change=change):
                record(**change)
                self.assertEqual(listed(), [])
        record()
        for option in ("@mios-workspace-worker", "@mios-workspace-storage-for", "@mios-worker-launch-id"):
            with self.subTest(option=option):
                self.tmux("set-option", "-p", "-t", pane, option, "%999")
                self.assertEqual(listed(), [])
                self.tmux("set-option", "-p", "-t", pane, option, marks[option])
                self.assertEqual(listed(), [(pane, 3, True)])
        # A second pane in its window, then a session that is not this head's storage.
        extra = self.tmux("split-window", "-d", "-t", pane, "-P", "-F", "#{pane_id}", "sleep 3600")
        self.assertEqual(listed(), [])
        self.tmux("kill-pane", "-t", extra)
        self.assertEqual(listed(), [(pane, 3, True)])
        self.tmux("rename-session", "-t", f"={storage}", "mios-workspace-999")
        self.assertEqual(listed(), [])

    def test_1i_legacy_claim_and_release_of_a_reserved_slot(self):
        """A pre-reserved slot can still be claimed and released."""
        head, _, target_session = self._desktop("adv-legacy")
        win_id = self.tmux("display-message", "-p", "-t", head, "#{window_id}")
        legacy = self.tmux("split-window", "-d", "-v", "-P", "-F", "#{pane_id}", "-t", head, "exec /usr/bin/sleep infinity")
        legacy_pid = self.tmux("display-message", "-p", "-t", legacy, "#{pane_pid}")
        for k, v in (
            ("@mios-workspace-worker", head),
            ("@mios-workspace-slot", "1"),
            ("@mios-workspace-reserved", legacy_pid),
        ):
            self.tmux("set-option", "-p", "-t", legacy, k, v)
        claimed = workspace_call(
            "claim",
            {"socket": str(self.socket), "pane": head, "window": win_id, "session": target_session},
            slot=1,
            owner="legacy-owner",
            command="sleep 3600"
        )
        self.assertTrue(claimed.get("managed"))
        self.assertEqual(claimed.get("pane"), legacy)
        released = workspace_call(
            "release",
            {"socket": str(self.socket), "pane": head, "window": win_id, "session": target_session},
            slot=1,
            owner="legacy-owner",
            pane=legacy
        )
        self.assertTrue(released.get("managed"))
        self.tmux("kill-pane", "-t", legacy)
        workspace_call("resize", socket=str(self.socket), session=target_session, head=head)


class TestMultiSessionContextResolution(unittest.TestCase):
    def setUp(self):
        if shutil.which("tmux") is None:
            raise unittest.SkipTest("native tmux not found")
        self.tmpdir = tempfile.TemporaryDirectory(prefix="adv-r6-human-")
        os.chmod(self.tmpdir.name, 0o700)
        self.human_socket = Path(self.tmpdir.name) / "mios-human"
        subprocess.check_call(
            ["tmux", "-S", str(self.human_socket), "-f", os.devnull,
             "new-session", "-d", "-s", "tmux-os", "-x", "80", "-y", "24",
             "-P", "-F", "#{pane_id}", "sleep 3600"],
            timeout=5
        )

    def tearDown(self):
        try:
            subprocess.run(
                ["tmux", "-S", str(self.human_socket), "-f", os.devnull, "kill-server"],
                timeout=5, capture_output=True
            )
        except Exception:
            pass
        self.tmpdir.cleanup()

    def test_2e_non_utf8_locale_and_format_directory_safe(self):
        """Verify workspace open/resize succeed under LC_ALL=C and do not format-expand directory names."""
        fmt_dir = Path(self.tmpdir.name) / "dir#{session_name}"
        fmt_dir.mkdir(exist_ok=True)
        orig_lc = os.environ.get("LC_ALL")
        orig_lang = os.environ.get("LANG")
        os.environ["LC_ALL"] = "C"
        os.environ["LANG"] = "C"
        try:
            ws_res = workspace_call(
                "open",
                socket=str(self.human_socket),
                session="c-locale-ws",
                directory=str(fmt_dir),
                latch=f"mios-latch-{secrets.token_hex(4)}",
                command="sleep 3600",
                observer_command="sleep 3600"
            )
            ws_head = ws_res["head"]
            subprocess.check_call(["tmux", "-u", "-S", str(self.human_socket), "-f", os.devnull, "resize-window", "-t", ws_head, "-x", "200", "-y", "60"])
            rsz = workspace_call(
                "resize",
                socket=str(self.human_socket),
                session="c-locale-ws",
                head=ws_head,
                directory=str(fmt_dir),
                observer_command="sleep 3600"
            )
            self.assertTrue(rsz.get("managed"))
            self.assertEqual(rsz.get("layout"), "desktop")
            head_cwd = subprocess.check_output(
                ["tmux", "-u", "-S", str(self.human_socket), "-f", os.devnull, "display-message", "-p", "-t", ws_head, "#{pane_current_path}"],
                text=True
            ).strip()
            self.assertEqual(head_cwd, str(fmt_dir))
        finally:
            if orig_lc is None:
                os.environ.pop("LC_ALL", None)
            else:
                os.environ["LC_ALL"] = orig_lc
            if orig_lang is None:
                os.environ.pop("LANG", None)
            else:
                os.environ["LANG"] = orig_lang


class TestMiosTerminalFlags(unittest.TestCase):
    def test_3a_cli_help_documents_new_and_bare(self):
        """Verify mios-terminal --help documents both --new and --bare."""
        proc = subprocess.run(
            [str(ROOT / "usr/libexec/mios/mios-terminal"), "--help"],
            capture_output=True, text=True, check=True
        )
        self.assertIn("--new", proc.stdout)
        self.assertIn("--bare", proc.stdout)
        self.assertIn("--session", proc.stdout)

    def test_3b_bare_sets_session_bare_env_and_new_does_not(self):
        """Verify mios-terminal --bare sets TMUXOS_SESSION_BARE=1 while --new creates a standard session without it."""
        script = (ROOT / "usr/libexec/mios/mios-terminal").read_text()
        self.assertIn("_mios_bare_opt=0", script)
        self.assertIn("--bare) _mios_new=1; _mios_bare_opt=1;", script)
        self.assertIn("--new) _mios_new=1;", script)
        self.assertIn("(( _mios_bare_opt )) && _mios_bare=(-e TMUXOS_SESSION_BARE=1)", script)

    def test_explicit_workspace_retiles_inside_a_bare_session(self):
        """Simulate the latest SSH client shrinking and then a wide client taking over."""
        with tempfile.TemporaryDirectory(prefix="mios-reflow-") as folder:
            sock = str(Path(folder) / "mios-test")
            def tm(*args):
                return subprocess.check_output(["tmux", "-S", sock, *args], text=True, timeout=10).strip()
            def read(pane, fmt):
                return tm("display-message", "-pt", pane, fmt)
            bare = tm("-f", "/dev/null", "new-session", "-d", "-s", "tmux-os",
                      "-e", "TMUXOS_SESSION_BARE=1", "-x", "240", "-y", "60",
                      "-P", "-F", "#{pane_id}", "sleep 300")
            try:
                env = dict(os.environ, TMUX=read(bare, "#{socket_path},#{pid},#{session_id}"),
                           XDG_RUNTIME_DIR=folder, SSH_TTY="/dev/pts/test")
                env.pop("TMUXOS_HELPER", None)
                def hook(pane, event):
                    subprocess.run([*RELAY, "--workspace-hook", event], check=True,
                                   env=dict(env, TMUX_PANE=pane), timeout=15)
                hook(bare, "ensure")
                self.assertEqual(read(bare, "#{@mios-workspace-head}"), "")
                head = tm("new-window", "-P", "-F", "#{pane_id}", "sleep 300")
                window = read(head, "#{window_id}")
                observer = tm("split-window", "-dP", "-t", head, "-F", "#{pane_id}", "sleep 300")
                worker = tm("split-window", "-dP", "-t", head, "-F", "#{pane_id}", "sleep 300")
                pid = read(worker, "#{pane_pid}")
                for target, key, value in ((head,"head",head), (head,"window",window),
                                            (observer,"observer-for",head), (worker,"worker",head),
                                            (worker,"slot","1")):
                    tm("set-option", "-p", "-t", target, "@mios-workspace-"+key, value)
                for key, value in (("head",head), ("observer",observer), ("view","auto")):
                    tm("set-option", "-w", "-t", window, "@mios-workspace-"+key, value)
                for w,h,visible in [(59,33,False),(274,62,True),(152,46,True),(85,36,False),(180,110,True)]:
                    # Keep the test in control of the event sequence.
                    tm("set-hook", "-wu", "-t", window, "window-resized[100]")
                    tm("resize-window", "-t", window, "-x", str(w), "-y", str(h))
                    hook(head, "resize")
                    self.assertEqual(read(head, "#{@mios-workspace-viewport}"), read(head, "#{window_width}x#{window_height}"))
                    self.assertEqual(read(worker, "#{window_id}") == window, visible)
                    self.assertEqual(read(worker, "#{pane_pid}"), pid)
                    self.assertEqual(read(head, "#{@mios-workspace-view}"), "auto")
                    if (w, h) == (152, 46):
                        self.assertEqual(read(head, "#{@mios-workspace-layout}"), "workers_expanded")
                        self.assertEqual(read(head, "#{window_id}"), window)
                hook(bare, "ensure")
                self.assertEqual(read(bare, "#{window_panes}"), "1")
                self.assertEqual(read(bare, "#{@mios-workspace-head}"), "")
            finally:
                subprocess.run(["tmux", "-S", sock, "kill-server"], capture_output=True)

    def test_3c_workspace_ensure_skips_bare_session(self):
        """Verify --workspace-ensure checks TMUXOS_SESSION_BARE=1 and exits 0 without adopting."""
        tmpdir = tempfile.TemporaryDirectory(prefix="adv-bare-ensure-")
        os.chmod(tmpdir.name, 0o700)
        sock = Path(tmpdir.name) / "default"
        try:
            # Create session with TMUXOS_SESSION_BARE=1
            pane = subprocess.check_output(
                ["tmux", "-S", str(sock), "-f", os.devnull, "new-session", "-d", "-s", "bare-test",
                 "-e", "TMUXOS_SESSION_BARE=1", "-P", "-F", "#{pane_id}", "sleep 3600"],
                text=True
            ).strip()

            # Run --workspace-ensure with TMUX set to this pane
            env = dict(os.environ, TMUX=f"{sock},1234,0", TMUX_PANE=pane)
            proc = subprocess.run(
                [*SERVER, "--workspace-ensure"],
                env=env, capture_output=True, text=True
            )
            self.assertEqual(proc.returncode, 0)

            # Verify no observer or workspace tags were added
            window_head = subprocess.check_output(
                ["tmux", "-S", str(sock), "-f", os.devnull, "display-message", "-p", "-t", pane, "#{@mios-workspace-head}"],
                text=True
            ).strip()
            self.assertEqual(window_head, "", "Bare session should not have @mios-workspace-head set")
        finally:
            subprocess.run(["tmux", "-S", str(sock), "-f", os.devnull, "kill-server"], capture_output=True)
            tmpdir.cleanup()



if __name__ == "__main__":
    unittest.main(verbosity=2)
