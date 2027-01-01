# AI-hint: Tests of mios_agy_handoff: the lock survives a restart, a wrong owner or worktree is refused, and only the exact load counts as witnessed.
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "handoff", Path(__file__).resolve().parents[1] / "usr/lib/mios/mios_agy_handoff.py")
handoff = importlib.util.module_from_spec(spec)
spec.loader.exec_module(handoff)


class AgyHandoffTests(unittest.TestCase):
    def setUp(self):
        self.addCleanup((tmp := tempfile.TemporaryDirectory()).cleanup)
        self.root = Path(tmp.name)
        self.work = self.root / "work"
        self.work.mkdir()
        self.journal = self.root / "control"
        self.journal.mkdir(mode=0o700)
        self.sid = "ef820ed1-f865-4fda-856d-a0e85744a56f"
        self.binding = dict(conversation_id=self.sid, harness="agy", role="worker", launch_id="a"*64,
                            generation="b"*64, worktree=str(self.work), uid=os.getuid(),
                            pid=251, start_ticks=42, exit_witnessed=True)
        self.provider = dict(conversation_id=self.sid, worktree=str(self.work), uid=os.getuid(),
                             state="idle", root_session=True, writer_absent=True)

    def reserve(self, *, binding=None, provider=None, live=False):
        return handoff.reserve_handoff(self.journal, binding or self.binding, provider or self.provider,
                                       same_live_process=lambda *args: live)

    def test_lock_and_unknown_persist_across_restart_or_other_generation(self):
        path = self.reserve()
        self.assertEqual(json.loads(path.read_text())["event"], "load_intent")
        self.assertNotIn(self.sid, path.read_text())
        with self.assertRaisesRegex(handoff.HandoffBlocked, "handoff_outcome_requires_reconciliation"):
            self.reserve(binding=self.binding | {"generation": "e"*64})

    def test_wrong_role_live_owner_wrong_worktree_or_untrusted_directory_fail_closed(self):
        for details in ({"provider": self.provider | {"worktree": "/tmp"}},
                        {"binding": self.binding | {"exit_witnessed": False}},
                        {"binding": self.binding | {"role": "head"}},
                        {"provider": self.provider | {"writer_absent": False}},
                        {"live": True}):
            with self.subTest(details=details), self.assertRaises(handoff.HandoffBlocked):
                self.reserve(**details)
        self.assertFalse(list(self.journal.iterdir()))

    def test_only_exact_correlated_load_is_witnessed(self):
        path = self.reserve()
        response = {"jsonrpc": "2.0", "id": 2, "result": {}}
        with self.assertRaisesRegex(handoff.HandoffBlocked, "provider_load_unverified"):
            handoff.witness_load(path, response=response, request_id=2,
                                 history_ids=["different"], expected_id=self.sid)
        other = "455d68f4-2b3f-4533-821a-efcb4df3a4b9"
        with self.assertRaisesRegex(handoff.HandoffBlocked, "provider_load_unverified"):
            handoff.witness_load(path, response=response, request_id=2,
                                 history_ids=[other], expected_id=other)
        handoff.witness_load(path, response=response, request_id=2,
                             history_ids=[self.sid], expected_id=self.sid)
        events = [json.loads(line) for line in path.read_text().splitlines()]
        self.assertEqual(events[-1], {"event": "load_confirmed", "replay_frames": 1})
        with self.assertRaises(handoff.HandoffBlocked):
            handoff.witness_load(path, response=response, request_id=2,
                                 history_ids=[self.sid], expected_id=self.sid)


if __name__ == "__main__":
    unittest.main()
