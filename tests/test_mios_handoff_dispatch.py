"""Focused tests of post-bind dispatch evidence from the native relay ledger."""
import contextlib
import importlib.util
from types import SimpleNamespace
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "mios_worker_launch",
    Path(__file__).resolve().parents[1] / "usr/lib/mios/mios_worker_launch.py",
)
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class HandoffDispatchTests(unittest.TestCase):
    def setUp(self):
        self.row = {
            "head_id": "head", "worker_id": "worker", "launch_id": "launch",
            "generation": "generation", "task_id": "original", "current_task_id": "next",
            "handoff_at": 100, "handoff_digest": "fingerprint",
        }
        self.message_id = worker._handoff_message_id(self.row)
        self.row["handoff_message_id"] = self.message_id

    def message(self, **changes):
        return {"message_id": self.message_id, "from": "head", "to": "worker",
                "status": "queued", "created": 100, **changes}

    def delivery(self, *messages):
        return worker._handoff_delivery(self.row, messages)

    def test_stable_identity_is_assignment_specific(self):
        self.assertEqual(worker._handoff_message_id(self.row), self.message_id)
        for field in ("generation", "head_id", "worker_id", "launch_id",
                      "current_task_id", "handoff_digest"):
            with self.subTest(field=field):
                self.assertNotEqual(worker._handoff_message_id(
                    dict(self.row, **{field: "changed"})), self.message_id)

    def test_bound_with_no_witness_is_not_dispatched_or_safe_to_replay(self):
        self.assertEqual(self.delivery(), {
            "message_id": self.message_id, "state": "unconfirmed",
        })

    def test_only_exact_fresh_head_and_worker_receipt_counts(self):
        self.assertEqual(self.delivery(
            self.message(message_id="unrelated"), self.message(to="other"),
            self.message(**{"from": "other"}), self.message(created=99),
        )["state"], "unconfirmed")

    def test_queued_and_received_are_delivery_only(self):
        self.assertEqual(self.delivery(self.message())["state"], "queued")
        self.assertEqual(self.delivery(self.message(status="received"))["state"], "received")

    def test_conflicting_or_invalid_evidence_fails_closed(self):
        self.assertEqual(self.delivery(self.message(), self.message(status="received"))["state"],
                         "unconfirmed")
        self.row["handoff_message_id"] = "stale-id"
        self.assertIsNone(self.delivery(self.message()))


class NativeGoalTests(unittest.TestCase):
    def setUp(self):
        self.pane = worker.PaneServer.__new__(worker.PaneServer)
        self.pane.thread = "thread"
        self.pane.child = SimpleNamespace(pid=123)
        self.row = {"head_id": "head", "worker_id": "worker", "launch_id": "launch",
                    "generation": "generation", "task_id": "original", "current_task_id": "next",
                    "handoff_at": 100, "handoff_digest": "fingerprint", "state": "cli_started",
                    "cli_pid": 123, "resume_chat": "thread"}
        self.row["handoff_message_id"] = self.mid = worker._handoff_message_id(self.row)
        self.pane.row = dict(self.row)
        self.mail = [{"message_id": self.mid, "from": "head", "to": "worker",
                      "message": "/goal next Do the work", "status": "queued", "created": 100}]
        self.ledger = SimpleNamespace(locked=contextlib.nullcontext, _read=lambda _: dict(self.row),
                                      _write=lambda row: self.row.update(row))

    def test_late_turn_event_does_not_end_active_native_goal(self):
        self.pane.busy, self.pane.active_turn_id, self.pane.terminal_turn_ids = False, None, {}
        def emit(method, turn, status):
            self.pane.event({"method": method, "params": {
                "threadId": "thread", "turn": {"id": turn, "status": status}}})
        emit("turn/started", "current", "inProgress")
        emit("turn/completed", "old", "failed")
        self.assertTrue(self.pane.busy)
        self.assertEqual(self.pane.active_turn_id, "current")
        emit("turn/completed", "current", "completed")
        emit("turn/started", "current", "inProgress")
        self.assertFalse(self.pane.busy)

    def test_only_witnessed_new_adapter_gets_exact_id(self):
        row = dict(self.row)
        self.assertEqual(worker._bind_dispatch_mode(row), "legacy")
        self.assertNotIn("handoff_message_id", row)
        row.update(goal_dispatch_protocol=worker.GOAL_DISPATCH_PROTOCOL,
                   goal_dispatch_pid=123, cli_pid=456)
        self.assertEqual(worker._bind_dispatch_mode(row), "legacy")
        self.assertNotIn("handoff_message_id", row)
        row["cli_pid"] = 123
        self.assertEqual(worker._bind_dispatch_mode(row), "exact")
        self.assertEqual(row["handoff_message_id"], self.mid)
        row["goal_dispatch_protocol"] = "an-incompatible-protocol"
        with self.assertRaisesRegex(worker.Blocked, "handoff_goal_protocol_unsupported"):
            worker._bind_dispatch_mode(row)

    def test_readiness_does_not_count_queued_or_blocked_as_idle(self):
        wr = {**self.row, "mcp_verified": True, "headless_status": "waiting",
              "handoff_capable_pid": 123, "cli_pid": 123}
        agent = {"parent_agent_id": "head", "expires": 200}
        queued = {"status": "queued", "message_id": "old", "message": "secret body"}
        self.assertEqual(worker._worker_refill_blocker(wr, agent, {}, [queued], 100), "unread_mail")
        self.assertEqual(worker._worker_refill_blocker(dict(wr, native_goal="blocked"), agent, {}, [], 100),
                         "native_goal_blocked")
        self.assertIsNone(worker._worker_refill_blocker(wr, agent, {}, [], 100))
        self.assertEqual(worker._worker_refill_blocker(wr, dict(agent, expires=99), {}, [], 100),
                         "lease_unavailable")

    def test_legacy_paused_goal_never_claims_new_task_installed(self):
        self.row.pop("handoff_message_id")
        self.row.update(goal_task_id="old", goal_message_id="old-message")
        ledger = SimpleNamespace(get=lambda _: dict(self.row))
        self.pane.record_status = lambda _, **fields: self.row.update(fields)
        calls = []
        def rpc(method, **kwargs):
            calls.append(method)
            return {"goal": {"threadId": "thread", "objective": "existing task A", "status": "paused"}}
        self.pane.rpc = rpc
        self.pane.apply_assignment(ledger, self.mail)
        self.assertEqual(calls, ["thread/goal/get"])
        self.assertEqual(self.row["goal_task_id"], "old")
        self.assertEqual(self.row["goal_message_id"], "old-message")
        self.assertEqual(self.row["native_goal"], "goal_dispatch_deferred_paused")

    def test_exact_goal_wins_over_newer_unrelated_note(self):
        later = {**self.mail[0], "message_id": "other", "message": "/goal next wrong objective"}
        self.assertEqual(worker.head_goal(self.row, self.mail + [later]),
                         (self.mid, "next", "Do the work"))
        self.assertIsNone(worker.head_goal(self.row, [later]))

    def test_lost_native_reply_reconciles_without_replaying_set(self):
        current = {}
        calls = []
        def rpc(method, **kwargs):
            calls.append(method)
            if method == "thread/goal/set":
                self.assertEqual(self.row["goal_dispatch"]["state"], "unconfirmed")
                current.update(threadId="thread", objective=kwargs["objective"], status="active")
                raise worker.Blocked("headless_server_timeout")
            return {"goal": dict(current)}
        self.pane.rpc = rpc
        self.pane.tool = lambda name, **kwargs: (calls.append(name) or
                            {"status": "received", "message_id": kwargs["message_id"]})
        with self.assertRaisesRegex(worker.Blocked, "headless_server_timeout"):
            self.pane.apply_bound_goal(self.ledger, self.mail)
        self.assertNotIn("mios_agent_ack", calls)
        self.pane.apply_bound_goal(self.ledger, self.mail)
        self.assertEqual(calls.count("thread/goal/set"), 1)
        self.assertEqual(self.row["goal_task_id"], "next")
        self.assertTrue(worker._handoff_goal_verified(
            self.row, {"state": "received", "message_id": self.mid}))

    def test_ack_does_not_prove_goal_and_paused_binding_does_not_write(self):
        self.assertFalse(worker._handoff_goal_verified(
            self.row, {"state": "received", "message_id": self.mid}))
        self.row["paused"] = True
        self.pane.rpc = lambda *a, **k: self.fail("unexpected goal write")
        with self.assertRaisesRegex(worker.Blocked, "worker_goal_binding_changed"):
            self.pane.apply_bound_goal(self.ledger, self.mail)

    def test_unconfirmed_intent_never_overwrites_a_different_goal(self):
        self.pane.ensure_goal = lambda *a, **k: (_ for _ in ()).throw(worker.Blocked("headless_server_timeout"))
        with self.assertRaisesRegex(worker.Blocked, "headless_server_timeout"):
            self.pane.apply_bound_goal(self.ledger, self.mail)
        self.pane.ensure_goal = lambda *a, **k: self.fail("must not call set twice")
        self.pane.rpc = lambda *a, **k: {"goal": {"threadId": "thread", "status": "active",
                                                 "objective": "some other active objective"}}
        with self.assertRaisesRegex(worker.Blocked, "worker_goal_reconciliation_required"):
            self.pane.apply_bound_goal(self.ledger, self.mail)


if __name__ == "__main__":
    unittest.main()
