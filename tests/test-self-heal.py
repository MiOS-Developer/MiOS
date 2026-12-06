# AI-hint: Offline regressions for stale systemd failure recovery and bounded attempt accounting.
# AI-related: usr/libexec/mios/ai/self_heal.py
# AI-functions: TestMiosSelfHealGuard, TestCircuitBreaker

import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

source = Path(os.environ.get("MIOS_SELF_HEAL_TEST_SOURCE", str(
    Path(__file__).resolve().parents[1] / "usr/libexec/mios/ai/self_heal.py")))
spec = importlib.util.spec_from_file_location("mios_self_heal_tested", source)
heal = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = heal
spec.loader.exec_module(heal)


def state(active="failed", generation="100", invocation="old", job="", transient="no"):
    return dict(LoadState="loaded", Transient=transient, ActiveState=active, SubState="failed" if active == "failed" else "running",
                StateChangeTimestampMonotonic=generation, InvocationID=invocation, Job=job)


class TestMiosSelfHealGuard(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-self-heal-test-")
        self.addCleanup(self.tmp.cleanup)
        self.breaker = heal.CircuitBreaker()
        self.harvester = Mock()
        self.harvester.harvest.return_value = []
        self.healer = heal.SelfHealer(circuit_breaker=self.breaker, harvester=self.harvester,
                                      log_file=str(Path(self.tmp.name) / "rca.jsonl"))
        self.states = [state()]
        self.commands = []
        self.command_error = None
        self.read_error = None
        self.mock_run = patch.object(heal.subprocess, "run", side_effect=self.run_command).start()
        self.addCleanup(patch.stopall)
        self.diagnosis = dict(unit_name="mios-test.service", recommended_action="restart", target_files=[])

    def run_command(self, argv, **kwargs):
        # Every subprocess is intercepted. Unexpected operations fail the test.
        if argv[0] != "systemctl":
            raise AssertionError(f"Unexpected subprocess: {argv}")
        if "show" in argv:
            if self.read_error:
                raise self.read_error
            snapshot = self.states.pop(0) if len(self.states) > 1 else self.states[0]
            return subprocess.CompletedProcess(argv, 0, "\n".join(f"{k}={v}" for k, v in snapshot.items()))
        self.commands.append(argv)
        if self.command_error:
            raise self.command_error
        return subprocess.CompletedProcess(argv, 0, "")

    def apply(self):
        return self.healer.apply_remediation(self.diagnosis)

    def test_stale_active_event_never_touches_unit(self):
        self.states = [state("active")]
        result = self.healer.process_unit("mios-test.service")
        self.assertTrue(result.get("skipped"))
        self.assertEqual([], self.commands)
        self.harvester.harvest.assert_not_called()
        self.assertEqual({}, self.breaker.attempts)

    def test_starting_stopping_and_inactive_units_are_untouched(self):
        for active in ("activating", "deactivating", "inactive", "reloading"):
            with self.subTest(active=active):
                self.states = [state(active)]
                self.assertTrue(self.apply().get("skipped"))
                self.assertEqual([], self.commands)

    def test_queued_systemd_job_is_not_replaced(self):
        self.states = [state(job="42 /org/freedesktop/systemd1/job/42")]
        self.assertTrue(self.apply().get("skipped"))
        self.assertEqual([], self.commands)

    def test_failed_transient_diagnostic_is_not_replayed(self):
        self.states = [state(transient="yes")]
        result = self.healer.process_unit("mios-test.service")
        self.assertTrue(result.get("skipped"))
        self.assertEqual([], self.commands)
        self.harvester.harvest.assert_not_called()
        self.assertEqual({}, self.breaker.attempts)

    def test_unknown_persistence_fails_closed(self):
        snapshot = state()
        snapshot.pop("Transient")
        self.states = [snapshot]
        self.assertTrue(self.apply().get("skipped"))
        self.assertEqual([], self.commands)

    def test_recovery_during_journal_read_is_skipped(self):
        self.states = [state(), state("active", "200", "new")]
        result = self.healer.process_unit("mios-test.service")
        self.assertTrue(result.get("skipped"))
        self.assertEqual([], self.commands)

    def test_new_failure_generation_is_not_repaired_from_old_diagnosis(self):
        for newer in (state(generation="200"), state(invocation="new")):
            with self.subTest(newer=newer):
                self.states = [state(), newer]
                result = self.healer.process_unit("mios-test.service")
                self.assertTrue(result.get("skipped"))
                self.assertEqual([], self.commands)

    def test_final_revalidation_covers_each_restart_action(self):
        for action in ("restart", "restart_with_backoff", "create_var_dir", "patch_config"):
            with self.subTest(action=action):
                self.diagnosis["recommended_action"] = action
                self.states = [state(), state("active", "200", "new")]
                self.assertTrue(self.apply().get("skipped"))
                self.assertEqual([], self.commands)
                self.assertEqual({}, self.breaker.attempts)

    def test_patched_config_revalidates_before_recovery(self):
        self.diagnosis.update(recommended_action="patch_config", remediation_patch={"file": "/etc/mios-test.conf", "content": "ok"})
        self.healer.editor = Mock()
        self.states = [state(), state("active", "200", "new")]
        self.assertTrue(self.apply().get("skipped"))
        self.assertEqual([["systemctl", "daemon-reload"]], self.commands)

    def test_current_failed_unit_recovers_with_idempotent_nonreplacing_start(self):
        result = self.healer.process_unit("mios-test.service")
        self.assertTrue(result["success"])
        self.assertEqual([["systemctl", "--job-mode=fail", "start", "--", "mios-test.service"]], self.commands)
        self.assertEqual(1, len(self.breaker.attempts["mios-test.service"]))

    def test_command_failures_are_not_reported_as_success(self):
        for error in (subprocess.CalledProcessError(1, "systemctl"),
                      subprocess.TimeoutExpired("systemctl", 15), FileNotFoundError("systemctl")):
            with self.subTest(error=error):
                self.breaker.reset()
                self.command_error = error
                self.assertFalse(self.apply()["success"])
                self.assertEqual(1, len(self.breaker.attempts["mios-test.service"]))

    def test_repeated_start_gate_failures_stop_at_three(self):
        self.command_error = subprocess.CalledProcessError(1, "systemctl")
        for _ in range(6):
            self.assertFalse(self.apply()["success"])
        self.assertEqual(3, len(self.commands))
        self.assertTrue(self.breaker.is_quarantined("mios-test.service"))

    def test_success_then_repeated_failure_does_not_reset_budget(self):
        for _ in range(3):
            self.assertTrue(self.apply()["success"])
        self.assertTrue(self.apply()["quarantined"])
        self.assertEqual(3, len(self.commands))

    def test_cannot_read_state_fails_closed_without_using_budget(self):
        self.read_error = subprocess.TimeoutExpired("systemctl", 10)
        self.assertFalse(self.apply()["success"])
        self.assertEqual([], self.commands)
        self.assertEqual({}, self.breaker.attempts)

    def test_missing_state_generation_fails_closed(self):
        self.states = [dict(ActiveState="failed", LoadState="loaded")]
        self.assertTrue(self.apply().get("skipped"))
        self.assertEqual([], self.commands)

    def test_daemon_reload_failure_does_not_start_service(self):
        self.diagnosis.update(recommended_action="patch_config", remediation_patch={"file": "/etc/mios-test.conf", "content": "ok"})
        self.healer.editor = Mock()
        self.command_error = subprocess.CalledProcessError(1, "systemctl")
        self.assertFalse(self.apply()["success"])
        self.assertEqual([["systemctl", "daemon-reload"]], self.commands)

    def test_valid_configuration_repair_still_recovers_failed_unit(self):
        self.diagnosis.update(recommended_action="patch_config", remediation_patch={"file": "/etc/mios-test.conf", "content": "ok"})
        self.healer.editor = Mock()
        self.assertTrue(self.apply()["success"])
        self.healer.editor.patch_file.assert_called_once_with("/etc/mios-test.conf", "ok", create_backup=True)
        self.assertEqual("daemon-reload", self.commands[0][1])
        self.assertIn("start", self.commands[1])

    def test_valid_directory_repair_still_recovers_failed_unit(self):
        target = str(Path(self.tmp.name) / "state")
        self.diagnosis.update(recommended_action="create_var_dir", target_files=[target])
        self.assertTrue(self.apply()["success"])
        self.assertTrue(Path(target).is_dir())
        self.assertEqual(1, len(self.commands))

    def test_immutable_path_remains_protected(self):
        self.diagnosis.update(recommended_action="create_var_dir", target_files=["/usr/mios-forbidden"])
        with self.assertRaises(heal.PathViolationError):
            self.apply()
        self.assertEqual([], self.commands)

    def test_polling_does_not_extend_quarantine(self):
        with patch.object(heal.time, "time", return_value=100):
            self.breaker.quarantine_unit("mios-test.service")
        with patch.object(heal.time, "time", return_value=200):
            self.assertTrue(self.apply()["quarantined"])
        self.assertEqual(100, self.breaker.quarantined["mios-test.service"])

    def test_socket_activated_template_instance_is_skipped(self):
        for unit, extra in (
            ("mios-rdp-priv@0-127.0.0.1:3389-127.0.0.1:50000.service", {"TriggeredBy": "mios-rdp-priv.socket"}),
            ("mios-sign-in-helper@1-0.service", {}),
        ):
            with self.subTest(unit=unit):
                self.commands.clear()
                self.breaker.attempts.clear()
                self.breaker.quarantined.clear()
                snap = state()
                snap.update(extra)
                self.states = [snap]
                diag = dict(unit_name=unit, recommended_action="restart", target_files=[])
                result = self.healer.apply_remediation(diag)
                self.assertTrue(result.get("skipped"))
                self.assertEqual([], self.commands)


class TestCircuitBreaker(unittest.TestCase):
    def test_successes_count_until_window_expiry(self):
        breaker = heal.CircuitBreaker()
        for now in (100, 200, 300):
            self.assertTrue(breaker.can_attempt("mios-test.service", now=now))
            breaker.record_attempt("mios-test.service", success=True, now=now)
        self.assertFalse(breaker.can_attempt("mios-test.service", now=301))
        self.assertTrue(breaker.can_attempt("mios-test.service", now=1001))

    def test_restart_budget_survives_daemon_reload(self):
        with tempfile.TemporaryDirectory(prefix="mios-self-heal-test-") as tmp:
            path = str(Path(tmp) / "circuit.json")
            breaker = heal.CircuitBreaker(state_file=path)
            for now in (100, 200, 300):
                breaker.record_attempt("mios-test.service", success=True, now=now)
            restored = heal.CircuitBreaker(state_file=path)
            self.assertFalse(restored.can_attempt("mios-test.service", now=301))
            restored.reset("mios-test.service")
            self.assertTrue(restored.can_attempt("mios-test.service", now=301))

if __name__ == "__main__":
    unittest.main()
