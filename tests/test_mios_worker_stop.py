"""Stop only validated live launch identities; all signals in these tests are mocked."""
import copy
import contextlib
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "usr/lib/mios"))
import mios_worker_launch as worker


class StopTests(unittest.TestCase):
    def setUp(self):
        self.launch = "a" * 64
        self.ctx = {"head_id": "head", "generation": "current", "head_pane": "%1",
                    "socket": "socket", "session": "work", "window": "@1", "visible": True}
        self.row = {**self.ctx, "launch_id": self.launch, "pane": "%2",
                    "state": "cli_started", "cli_pid": 101, "cli_start": 500,
                    "bootstrap_pid": 100, "bootstrap_start": 400}
        self.args = {"launch_id": self.launch, "generation": "current",
                     "head_token": "t" * 32, "request_id": "stop-once"}
        self.commits = []
        self.events = []
        stack = self.enterContext(contextlib.ExitStack())
        ledger = stack.enter_context(patch.object(worker, "_ledger")).return_value
        ledger.locked.side_effect = contextlib.nullcontext
        ledger._read.side_effect = lambda _: copy.deepcopy(self.row)

        def persist(row):
            self.row = copy.deepcopy(row)
            self.commits.append(self.row["stop"]["state"])
            self.events.append(self.commits[-1])

        ledger._write.side_effect = persist
        self.lease = stack.enter_context(patch.object(worker, "_fleet_lease"))
        stack.enter_context(patch.object(worker, "_head_context", return_value=self.ctx))
        self.pane = stack.enter_context(patch.object(worker, "_stop_pane_witness"))
        self.identity = stack.enter_context(patch.object(worker, "process_identity",
            side_effect=lambda pid: (100, 500) if pid == 101 else (1, 400)))
        self.pidfd = stack.enter_context(patch.object(worker.os, "pidfd_open", return_value=999, create=True))
        self.signal = stack.enter_context(patch.object(worker.signal, "pidfd_send_signal", create=True))
        self.signal.side_effect = lambda *_: self.events.append("signal")
        self.close = stack.enter_context(patch.object(worker.os, "close"))

    def stop(self, **kwargs):
        return worker._stop_worker({"_VERIFIED_WORKSPACE": "workspace_head"}, self.ctx,
                                   {**self.args, **kwargs})

    def test_persist_before_signal_and_dedup(self):
        self.assertEqual(self.stop()["state"], "signal_requested")
        self.assertEqual(self.events, ["stop_outcome_unknown", "signal", "signal_requested"])
        self.assertTrue(self.stop()["duplicate"])
        self.signal.assert_called_once_with(999, worker.signal.SIGTERM)
        self.close.assert_called_once_with(999)

    def test_rejects_reused_pid_after_open(self):
        self.identity.side_effect = [(100, 500), (1, 400), (100, 999)]
        with self.assertRaisesRegex(worker.Blocked, "worker_stop_identity_unverified"):
            self.stop()
        self.signal.assert_not_called()
        self.close.assert_called_once_with(999)

    def test_rejects_stale_generation_or_unauthenticated_head(self):
        with self.assertRaisesRegex(worker.Blocked, "stale_generation"):
            self.stop(generation="old")
        self.lease.side_effect = worker.Blocked("head_relay_auth_required")
        with self.assertRaisesRegex(worker.Blocked, "head_relay_auth_required"):
            self.stop()
        self.pidfd.assert_not_called()

    def test_pending_intent_is_not_replayed(self):
        self.row["stop"] = {"request_id": "stop-once", "state": "stop_outcome_unknown"}
        self.assertEqual(self.stop()["state"], "stop_outcome_unknown")
        with self.assertRaisesRegex(worker.Blocked, "stop_already_recorded"):
            self.stop(request_id="new")
        self.signal.assert_not_called()

    def test_process_exited_before_signal_is_not_delivery(self):
        self.signal.side_effect = ProcessLookupError()
        self.assertEqual(self.stop()["state"], "target_exited_before_signal")

    def test_legacy_receipt_and_wrong_pane_refuse(self):
        saved = self.row.pop("cli_start")
        with self.assertRaisesRegex(worker.Blocked, "worker_stop_identity_unverified"):
            self.stop()
        self.row["cli_start"] = saved
        self.pane.side_effect = worker.Blocked("worker_binding_unverified")
        with self.assertRaisesRegex(worker.Blocked, "worker_binding_unverified"):
            self.stop()
        self.pidfd.assert_not_called()


if __name__ == "__main__":
    unittest.main()
