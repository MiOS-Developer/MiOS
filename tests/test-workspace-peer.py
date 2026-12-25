import unittest
import tempfile
import os
import sys
import json
import hashlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class Peer(unittest.TestCase):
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
