"""Focused tests of post-bind dispatch evidence from the native relay ledger."""
import importlib.util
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


if __name__ == "__main__":
    unittest.main()
