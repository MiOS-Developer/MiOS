import runpy
import unittest
import tempfile
import os
import sys
import json
import hashlib
from unittest.mock import patch
from pathlib import Path

p = runpy.run_path(str(Path(__file__).resolve().parents[1]/"usr/libexec/mios/mios-workspace-peer"))


class Peer(unittest.TestCase):
    def test_routing(self):
        def m(sender, dest, body):
            return {"from":sender,"to":dest,"message":body,"created":42,"message_id":"m"}
        members = {"w":"task", "h":"head"}
        def route(*rows):
            return list(p["outbound"](rows,members,"h","gateway",40,{}))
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
        self.assertFalse(list(p["outbound"]([m("w","h","@peer dest status")],members,"h","gateway",40,{"m":42})))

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


if __name__ == "__main__":
    unittest.main()
