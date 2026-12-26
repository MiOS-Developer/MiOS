import io
import runpy
import unittest
import tempfile
import os
import sys
import json
import hashlib
import subprocess
from unittest.mock import patch
from pathlib import Path

PROGRAM = Path(__file__).resolve().parents[1]/"usr/libexec/mios/mios-workspace-peer"
p = runpy.run_path(str(PROGRAM))


class Peer(unittest.TestCase):
    def test_remote_resume_requires_authorization_and_same_head_family(self):
        resolve = p["resolve_remote"]
        cmd, expected = ["/usr/bin/tailscale", "ssh"], "head-test-01234567"
        with patch.object(subprocess, "run") as run:
            run.side_effect = subprocess.CalledProcessError(255, cmd, stderr="private sign-in URL")
            with self.assertRaisesRegex(RuntimeError, "^native workspace peer authorization or head resolution failed$"):
                resolve(cmd, expected, True)
            self.assertEqual(run.call_args.kwargs["stdin"], subprocess.DEVNULL)
            self.assertEqual(run.call_args.kwargs["timeout"], 20)
            run.side_effect = None
            run.return_value.stdout = "head-other-12345678\n"
            with self.assertRaisesRegex(RuntimeError, "unexpected peer identity"):
                resolve(cmd, expected, True)
            run.return_value.stdout = "head-test-12345678\n"
            self.assertEqual(resolve(cmd, expected, True), "head-test-12345678")

    def test_native_tailscale_ssh_uses_exact_peer_with_noninteractive_fixed_options(self):
        command = p["ssh_command"]
        peer = {"DNSName": "mios-node.tailabcd.ts.net.", "Online": True,
                "sshHostKeys": ["ssh-ed25519 test-only"]}
        target = "user@mios-node.tailabcd.ts.net"
        status = {"Peer": {"nodekey:fixture": peer}}
        native = command("/usr/bin/tailscale", 22, target, status=status)
        self.assertEqual(native[:3], ["/usr/bin/tailscale", "ssh", target])
        self.assertIn("-oBatchMode=yes", native)
        self.assertIn("-oStrictHostKeyChecking=yes", native)
        self.assertIn("-oGlobalKnownHostsFile=/dev/null", native)
        self.assertIn("-oIdentityAgent=none", native)
        self.assertNotIn("-oUserKnownHostsFile=/dev/null", native)
        self.assertEqual(native[-3:], p["REMOTE"])
        legacy = command("/usr/bin/ssh", 8100, target)
        self.assertEqual(legacy[:3], ["/usr/bin/ssh", "-T", "-oBatchMode=yes"])
        self.assertEqual(legacy[-6:-3], ["-p", "8100", target])
        windows = command(p["WSL_TAILSCALE"], 22, target, status=status)
        self.assertEqual(windows[:3], [p["WSL_TAILSCALE"], "ssh", target])
        self.assertIn("-oGlobalKnownHostsFile=NUL", windows)
        self.assertNotIn("/dev/null", windows)
        for port, invalid in [(8100, target), (22, "root@" + target.split("@", 1)[1]),
                              (22, "user@mios-node"), (22, "user@mios-node.tailabcd.ts.net.evil"),
                              (22, target + " -oStrictHostKeyChecking=no")]:
            with self.subTest(port=port, invalid=invalid), self.assertRaises(ValueError):
                command("/usr/bin/tailscale", port, invalid, status=status)
        for bad in ({}, {"Peer": {"a": peer, "b": peer}},
                    *({"Peer": {"a": dict(peer, **change)}} for change in (
                       {"Online": False}, {"sshHostKeys": []}, {"sshHostKeys": "malformed"},
                       {"ShareeNode": True}, {"Expired": True}, {"DNSName": "other.tailabcd.ts.net."}))):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                command("/usr/bin/tailscale", 22, target, status=bad)

    def test_routing(self):
        def m(sender, dest, body):
            return {"from":sender,"to":dest,"message":body,"created":42,"message_id":"m"}
        members = {"w":"task", "h":"head"}
        def route(*rows, targets=("dest",)):
            return list(p["outbound"](rows,members,"h","gateway",40,{},targets))
        self.assertFalse(route(m("w","h","ordinary report"),m("stranger","h","@peer dest x"),
                               m("w","gateway","@peer dest x"),m("w","h","@peer dest "+"x"*4097)))
        note, = route(m("w","h","@peer dest status"))
        self.assertEqual(note["body"],"status")
        self.assertEqual(len(route(m("h","gateway","@peer dest note"))),1)
        self.assertIsNone(p["delivery"](note,members,{}))
        self.assertIsNone(p["delivery"](note,{},{"dest":"head"}))
        one = p["delivery"](note,members,{"dest":"head"})
        self.assertEqual(one,p["delivery"](note,members,{"dest":"head"}))
        self.assertEqual(one["to"],"dest")
        self.assertNotIn("@peer",one["message"])
        self.assertFalse(list(p["outbound"]([m("w","h","@peer dest status")],members,"h","gateway",40,{"m":42},("dest",))))
        # A second peer's transport reads the same inbox and must leave this note alone.
        self.assertFalse(route(m("w","h","@peer dest status"), targets=("elsewhere",)))
        self.assertFalse(route(m("w","h","@peer dest status"), targets=()))

    def test_pause_and_expiry(self):
        self.assertFalse(p["alive"]({"expires":10,"paused":True},5))
        self.assertFalse(p["alive"]({"expires":5},5))
        self.assertTrue(p["alive"]({"expires":10},5))


    def test_rotation_requires_one_live_same_node(self):
        select = p["current_head"]
        one = "head-node-11111111"
        two = "head-node-22222222"
        state = {"agents": {one: {"expires": 40}, "head-other-33333333": {"expires": 80}}}
        with patch.dict(select.__globals__, {"live_process": lambda r: True}):
            self.assertEqual(select("head-node-00000000", state, 30), one)
            state["agents"][two] = {"expires": 80}
            with self.assertRaises(RuntimeError):
                select("head-node-00000000", state, 30)
            self.assertEqual(select(one, state, 30), one)
            with self.assertRaises(RuntimeError):
                select(one, state, 100)

    def test_a_missing_head_is_waited_for_and_reported_once(self):
        missing, waits, answers = p["HeadMissing"], [], [None, None, "head-node-11111111"]
        def find():
            head = answers.pop(0)
            if head is None:
                raise missing("none")
            return head
        with patch.object(sys, "stderr", io.StringIO()) as log:
            self.assertEqual(p["wait_for"](find, "node", 30, waits.append), "head-node-11111111")
        self.assertEqual((waits, log.getvalue().count("waiting for")), ([30, 30], 1))
        # Anything other than a missing head still fails at once.
        with self.assertRaises(ValueError):
            p["wait_for"](lambda: int("x"), "node", 30, waits.append)
        self.assertEqual(len(waits), 2)

    def test_only_the_no_head_exit_code_means_the_peer_has_no_head(self):
        resolve, cmd = p["resolve_remote"], ["/usr/bin/ssh"]
        with patch.object(subprocess, "run") as run:
            for native in (True, False):
                run.side_effect = subprocess.CalledProcessError(p["NO_HEAD"], cmd)
                with self.assertRaises(p["HeadMissing"]):
                    resolve(cmd, "head-test-01234567", native)
                for code in (1, 255):
                    run.side_effect = subprocess.CalledProcessError(code, cmd)
                    with self.assertRaises(Exception) as caught:
                        resolve(cmd, "head-test-01234567", native)
                    self.assertNotIsInstance(caught.exception, p["HeadMissing"])

    def test_the_command_line_exits_75_without_a_head(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            run = lambda: subprocess.run([sys.executable, "-B", str(PROGRAM), "--resolve", "head-node-00000000"],
                                         env={**os.environ, "MIOS_AGENT_RELAY_STATE": tmp},
                                         capture_output=True, text=True)
            self.assertEqual(run().returncode, 75)
            (Path(tmp)/"state.json").write_text('{"agents":{},"messages":[]}')
            result = run()
            self.assertEqual((result.returncode, result.stdout), (75, ""))
            self.assertNotIn("Traceback", result.stderr)

    def test_global_inventory_is_fresh_deduplicated_and_read_only(self):
        sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"usr/lib/mios"))
        try:
            from mios_mcp_federation import workspace_inventory
        finally:
            sys.path.pop(0)
        with tempfile.TemporaryDirectory() as tmp:
            head, peer = "head-one-11111111", "head-two-22222222"
            local = {"agents": [{"agent_id": name, "online": True} for name in (head, "first")]}
            gateway = "peer-" + hashlib.sha256(peer.encode()).hexdigest()[:16]
            path = Path(tmp)/(gateway+"-members.json")
            data = dict(head=head, peer=peer, gateway=gateway, sampled=100, node="two",
                        local_members={head:"head", "first":"a"}, members={peer:"head", "second":"b"},
                        turns={"second":"running"}, token="never-export", worktree="/private")
            path.write_text(json.dumps(data))
            os.chmod(path, 0o600)
            result = workspace_inventory(local, tmp, 101)
            self.assertEqual((result["workspace_total"], result["workspace_workers"]), (4, 2))
            self.assertEqual(len(local["agents"]), 2)
            self.assertEqual(len(workspace_inventory(result, tmp, 102)["agents"]), 4)
            self.assertFalse(result["workspace_partial"])
            self.assertEqual(result["workspace_peer_status"], "ready")
            self.assertNotIn("never-export", json.dumps(result))
            self.assertNotIn("/private", json.dumps(result))
            stale = workspace_inventory(result, tmp, 122)
            self.assertTrue(stale["workspace_partial"])
            self.assertEqual(stale["workspace_peer_status"], "partial")
            self.assertEqual(stale["online_total"], 2)
            self.assertFalse(any(a["agent_id"]=="second" for a in stale["agents"]))
            os.chmod(path, 0o644)
            missing = workspace_inventory(local, tmp, 101)
            self.assertEqual(missing["agents"], local["agents"])
            self.assertEqual(missing["workspace_peer_status"], "unverified")
            self.assertTrue(missing["workspace_partial"])
            self.assertEqual(missing["sources"], [{"source": "workspace/peer-link", "kind": "mcp",
                                                   "state": "unavailable"}])
            self.assertEqual(workspace_inventory(missing, tmp, 101), missing)

    def test_stale_local_head_alias_fails_closed_with_family_mismatch_reason(self):
        select = p["current_head"]
        live_head = "head-mios-08249-11111111"
        state = {"agents": {live_head: {"expires": 40}}}
        with patch.dict(select.__globals__, {"live_process": lambda r: True}):
            with self.assertRaises(p["HeadMissing"]) as caught:
                select("head-mios-x570-00000000", state, 30)
            self.assertEqual(caught.exception.reason, "local_head_family_mismatch")
            # Ambiguous same-family heads also fail closed with distinct reason.
            state["agents"]["head-mios-08249-22222222"] = {"expires": 40}
            with self.assertRaises(p["HeadMissing"]) as ambig:
                select("head-mios-08249-00000000", state, 30)
            self.assertEqual(ambig.exception.reason, "local_head_ambiguous")
            # No live head at all reports local_head_missing.
            with self.assertRaises(p["HeadMissing"]) as empty:
                select("head-mios-08249-00000000", {"agents": {}}, 30)
            self.assertEqual(empty.exception.reason, "local_head_missing")

    def test_validate_ssh_target_rejects_relative_client_and_invalid_ports(self):
        validate = p["validate_ssh_target"]
        validate("/usr/bin/ssh", 22, "user@100.118.113.43")
        for ssh, port, dest in [
            ("ssh", 22, "user@100.118.113.43"),
            ("/usr/bin/ssh", 0, "user@100.118.113.43"),
            ("/usr/bin/ssh", 70000, "user@100.118.113.43"),
            ("/usr/bin/ssh", True, "user@100.118.113.43"),
            ("/usr/bin/ssh", 22, "user@bad host"),
        ]:
            with self.subTest(ssh=ssh, port=port, dest=dest), self.assertRaises(ValueError):
                validate(ssh, port, dest)

    def test_wait_for_refreshes_peer_status_heartbeat_on_each_poll(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            os.umask(0o077)
            seen_reasons = []
            answers = [p["HeadMissing"]("none", reason="local_head_missing"),
                       p["HeadMissing"]("mismatch", reason="local_head_family_mismatch"),
                       "head-mios-08249-11111111"]
            def find():
                item = answers.pop(0)
                if isinstance(item, Exception):
                    raise item
                return item
            def on_wait(missing):
                seen_reasons.append(missing.reason)
                p["write_peer_status"](
                    tmp,
                    local_head="head-mios-08249-9c5e8017",
                    peer_head="head-mios-4ae60-5a013d31",
                    state="waiting_local_head",
                    reason=missing.reason,
                    transport="openssh",
                    destination="user@100.118.113.43",
                    port=8100,
                    now=200 + len(seen_reasons),
                )
            with patch.object(sys, "stderr", io.StringIO()):
                got = p["wait_for"](find, "this machine", 5, lambda _: None, on_wait=on_wait)
            self.assertEqual(got, "head-mios-08249-11111111")
            self.assertEqual(seen_reasons, ["local_head_missing", "local_head_family_mismatch"])
            path, _, _ = p["peer_status_path"](tmp, "head-mios-4ae60-5a013d31")
            self.assertEqual(path.stat().st_mode & 0o077, 0)
            payload = json.loads(path.read_text())
            self.assertEqual(payload["reason"], "local_head_family_mismatch")
            self.assertEqual(payload["destination_host"], "100.118.113.43")
            self.assertEqual(payload["port"], 8100)
            self.assertNotIn("user@", path.read_text())

    def test_reproduced_cross_blade_stale_and_recovery_diagnostics(self):
        sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"usr/lib/mios"))
        try:
            from mios_mcp_federation import workspace_inventory
        finally:
            sys.path.pop(0)
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            # Reproduce live X570 -> B550 failure: online_total=0 locally,
            # stale 4-day-old peer-*-members.json from old generation, plus
            # live transport_error on port 8100.
            old_local = "head-mios-08249-1f74a25b"
            old_b550 = "head-mios-4ae60-44dce68a"
            gw_old = "peer-" + hashlib.sha256(old_b550.encode()).hexdigest()[:16]
            stale_path = Path(tmp) / (gw_old + "-members.json")
            stale_path.write_text(json.dumps(dict(
                head=old_local, peer=old_b550, gateway=gw_old, sampled=1000, node="mios-4ae60",
                local_members={old_local: "head"}, members={old_b550: "head"},
            )))
            os.chmod(stale_path, 0o600)
            p["write_peer_status"](
                tmp,
                local_head="head-mios-08249-9c5e8017",
                peer_head="head-mios-4ae60-5a013d31",
                state="transport_error",
                reason="ssh_auth_or_connect_failed",
                transport="openssh",
                destination="user@100.118.113.43",
                port=8100,
                now=409000,
            )
            frame = {"agents": [{"agent_id": old_local, "online": False}], "sources": [], "errors": []}
            broken = workspace_inventory(frame, tmp, now=409010)
            self.assertEqual(broken["online_total"], 0)
            self.assertEqual(broken["workspace_total"], 0)
            self.assertTrue(broken["workspace_partial"])
            self.assertEqual(broken["workspace_peer_status"], "partial")
            src = next(s for s in broken["sources"] if s["source"] == "workspace/" + old_b550)
            self.assertEqual(src["state"], "unavailable")
            self.assertEqual(src["reason"], "local_head_offline")
            self.assertEqual(src["reasons"], ["local_head_offline", "receipt_stale"])
            self.assertFalse(src["local_head_online"])
            self.assertEqual(src["transport_state"], "transport_error")
            self.assertEqual(src["transport_reason"], "ssh_auth_or_connect_failed")
            self.assertEqual(src["destination_host"], "100.118.113.43")
            self.assertEqual(src["port"], 8100)
            err = next(e for e in broken["errors"] if e["source"] == "workspace/" + old_b550)
            self.assertIn("workspace peer stale or disconnected", err["error"])
            self.assertIn("local_head_offline", err["error"])
            self.assertIn("ssh_auth_or_connect_failed on 100.118.113.43:8100", err["error"])
            self.assertNotIn("user@", json.dumps(broken))

            # Recovery: new local head online + fresh verified receipt for live B550 head.
            new_local = "head-mios-08249-aaaaaaaa"
            live_b550 = "head-mios-4ae60-005d8a00"
            gw_new = "peer-" + hashlib.sha256(live_b550.encode()).hexdigest()[:16]
            fresh_path = Path(tmp) / (gw_new + "-members.json")
            fresh_path.write_text(json.dumps(dict(
                head=new_local, peer=live_b550, gateway=gw_new, sampled=409008, node="mios-4ae60",
                local_members={new_local: "head"}, members={live_b550: "head"},
            )))
            os.chmod(fresh_path, 0o600)
            p["write_peer_status"](
                tmp,
                local_head=new_local,
                peer_head=live_b550,
                state="ready",
                reason="connected",
                transport="openssh",
                destination="user@100.118.113.43",
                port=22,
                now=409008,
            )
            recovered = workspace_inventory(
                {"agents": [{"agent_id": new_local, "online": True}], "sources": [], "errors": []},
                tmp, now=409010,
            )
            self.assertFalse(recovered["workspace_partial"])
            self.assertEqual(recovered["workspace_peer_status"], "ready")
            self.assertEqual(recovered["online_total"], 2)
            self.assertTrue(any(a["agent_id"] == live_b550 and a["online"] is True for a in recovered["agents"]))
            rec_src = next(s for s in recovered["sources"] if s["source"] == "workspace/" + live_b550)
            self.assertEqual((rec_src["state"], rec_src["reason"], rec_src["port"]), ("ready", "ready", 22))

    def test_negative_status_only_or_untrusted_peer_status_never_promotes_ready(self):
        sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"usr/lib/mios"))
        try:
            from mios_mcp_federation import workspace_inventory
        finally:
            sys.path.pop(0)
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            local = {"agents": [{"agent_id": "head-mios-08249-aaaaaaaa", "online": True}], "sources": [], "errors": []}
            # A status file claiming ready without a verified members receipt MUST stay unavailable.
            path = p["write_peer_status"](
                tmp,
                local_head="head-mios-08249-aaaaaaaa",
                peer_head="head-mios-4ae60-005d8a00",
                state="ready",
                reason="connected",
                transport="openssh",
                destination="user@100.118.113.43",
                port=22,
                now=500,
            )
            obs = workspace_inventory(local, tmp, now=505)
            self.assertEqual(obs["workspace_peer_status"], "unverified")
            self.assertTrue(obs["workspace_partial"])
            self.assertEqual(obs["workspace_total"], 0)
            self.assertEqual(obs["online_total"], 1)
            self.assertEqual(obs["sources"][0]["state"], "unavailable")
            self.assertEqual(obs["sources"][0]["reason"], "unverified_members_receipt")
            # World-readable (0644) status file is ignored fail-closed.
            os.chmod(path, 0o644)
            ignored = workspace_inventory(local, tmp, now=505)
            self.assertEqual(ignored["sources"], [{"source": "workspace/peer-link", "kind": "mcp",
                                                   "state": "unavailable"}])
            # Symlinked status file is ignored fail-closed.
            os.chmod(path, 0o600)
            target = Path(tmp) / "real.json"
            path.rename(target)
            path.symlink_to(target)
            sym = workspace_inventory(local, tmp, now=505)
            self.assertEqual(sym["sources"], [{"source": "workspace/peer-link", "kind": "mcp",
                                               "state": "unavailable"}])


if __name__ == "__main__":
    unittest.main()
