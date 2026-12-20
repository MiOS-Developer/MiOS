import importlib.util
import json
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "worker", Path(__file__).resolve().parents[1] / "usr/lib/mios/mios_worker_launch.py")
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class ReviewContract(unittest.TestCase):
    def setUp(self):
        self.row = dict(launch_id="a"*64, generation="g1", worker_id="agy-w",
                        head_id="head", task_id="task-1", current_task_id=None,
                        created=10_000_000_000, execution="interactive", state="cli_started")
        self.agent = dict(parent_agent_id="head", expires=200)
        self.fields = dict(event="worker_review_request", launch_id=self.row["launch_id"],
                           task_id="task-1", revision="b"*40)

    def deliver(self, row=None, **fields):
        return worker.relay_args(row or self.row, "mios_agent_send", {
            "to": "head", "message": json.dumps(self.fields | fields)}, "hidden-test-lease")

    def item(self, row=None, **overrides):
        request = self.deliver(row=row)
        return dict({"from": "agy-w", "to": "head", "status": "queued", "created": 30,
                     "message": request["message"], "message_id": request["message_id"]}, **overrides)

    def test_interactive_worker_can_request_and_receive_native_review_visibility(self):
        head_item, = worker._review_requests(self.row, self.agent, [self.item()], 100)
        self.assertEqual(head_item["outcome"], "review_not_recorded")
        self.assertEqual(head_item["delivery"], "queued")
        self.assertNotIn("lease", json.dumps(head_item))
        self.assertNotIn("message", head_item)

    def test_no_prose_or_forged_source_is_a_review_receipt(self):
        for patch in ({"message": "waiting for review"},
                      {"from": "other-worker"}, {"to": "other-head"},
                      {"created": 9}, {"created": 101}, {"message_id": "free-form"}):
            with self.subTest(patch=patch):
                self.assertEqual(worker._review_requests(self.row, self.agent, [self.item(**patch)], 100), [])

    def test_dedup_survives_restart_and_ack_is_not_approval(self):
        a, b = self.deliver(), self.deliver()
        self.assertEqual(a["message_id"], b["message_id"])
        queued = self.item()
        received = queued | {"status": "received"}
        result, = worker._review_requests(self.row.copy(), self.agent.copy(), [received, queued], 100)
        self.assertEqual(result["delivery"], "received")
        self.assertEqual(result["outcome"], "review_not_recorded")
        self.assertEqual(worker._review_requests(self.row | {"generation": "g2"}, self.agent, [received], 100), [])
        self.assertEqual(worker._review_requests(self.row | {"current_task_id": "task-2"}, self.agent, [received], 100), [])

    def test_wrong_permissions_or_inactive_worker_do_not_advertise(self):
        for change in ({"parent_agent_id":"different"}, {"expires": 99}, {"paused": True}, {"closed": True}):
            self.assertEqual(worker._review_requests(self.row, self.agent | change, [self.item()], 100), [])
        for edit in ({"task_id":"different"}, {"launch_id":"different"}, {"revision":"bogus"}, {"approve": True}):
            with self.assertRaisesRegex(worker.Blocked, "review_request_binding_mismatch"):
                self.deliver(**edit)


if __name__ == "__main__":
    unittest.main()
