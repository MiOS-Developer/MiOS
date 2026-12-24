import unittest
import tempfile
import os
import sys
import json
import hashlib
import subprocess
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MIOSD = str(ROOT/"tools/lib/miosd.sh")


class Peer(unittest.TestCase):
    def test_the_command_line_exits_75_without_a_head(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            run = lambda: subprocess.run([MIOSD, "mios-workspace-peer", "--resolve", "head-node-00000000"],
                                         env={**os.environ, "MIOS_AGENT_RELAY_STATE": tmp},
                                         capture_output=True, text=True)
            result = run()
            if result.returncode == 127:
                self.skipTest("no miosd: cd src/mios-rs && cargo build -p miosd")
            self.assertEqual(result.returncode, 75)
            (Path(tmp)/"state.json").write_text('{"agents":{},"messages":[]}')
            result = run()
            self.assertEqual((result.returncode, result.stdout), (75, ""))
            self.assertNotIn("Traceback", result.stderr)

    def test_the_peer_lookup_gets_no_input_and_ends_after_20_seconds(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.chmod(tmp, 0o700)
            head = {"expires": time.time()+600, "runtime_pid": os.getpid(),
                    "runtime_start": int(Path("/proc/self/stat").read_text().rsplit(") ", 1)[1].split()[19])}
            (Path(tmp)/"state.json").write_text(json.dumps({"agents": {"head-node-11111111": head}, "messages": []}))
            env = {**os.environ, "MIOS_AGENT_RELAY_STATE": tmp, "MIOS_ROOT": str(ROOT)}
            for name, reply in (("asks", "cat >/dev/null; echo head-other-12345678"), ("hangs", "exec sleep 60")):
                ssh = Path(tmp)/name
                ssh.write_text("#!/bin/sh\n"+reply+"\n")
                ssh.chmod(0o700)
                began = time.monotonic()
                # The input stays open, so a lookup that shared it would never see its end.
                with subprocess.Popen([MIOSD, "mios-workspace-peer", "head-node-11111111", "head-peer-00000000",
                                       "--connect", "user@node", "--ssh", str(ssh)], env=env, text=True,
                                      stdin=subprocess.PIPE, stderr=subprocess.PIPE) as run:
                    try:
                        code = run.wait(timeout=40)
                    finally:
                        run.kill()
                    error = run.stderr.read()
                if code == 127:
                    self.skipTest("no miosd: cd src/mios-rs && cargo build -p miosd")
                took = time.monotonic()-began
                self.assertEqual(code, 1, error)
                if name == "asks":
                    self.assertIn("unexpected peer identity", error)
                    self.assertLess(took, 15)
                else:
                    self.assertIn("timed out", error)
                    self.assertTrue(19 < took < 30, took)

    def test_global_inventory_is_fresh_deduplicated_and_read_only(self):
        sys.path.insert(0, str(ROOT/"usr/lib/mios"))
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


if __name__ == "__main__":
    unittest.main()
