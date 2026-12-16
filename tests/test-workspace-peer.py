import runpy
import unittest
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


if __name__ == "__main__":
    unittest.main()
