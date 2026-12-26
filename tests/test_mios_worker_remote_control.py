"""Remote-control intent does not change worker admission or provider permissions."""
import importlib.util
import os
import tempfile
from pathlib import Path
import subprocess
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "worker_launch", Path(__file__).resolve().parents[1] / "usr/lib/mios/mios_worker_launch.py")
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class WorkerRemoteControlTests(unittest.TestCase):
    def setUp(self):
        self.argv = ["/usr/lib/mios/agent-cli/native/agy", "-i", "test fixture"]
        self.opt_in = {"remote_control_owner_opt_in": True}

    def test_owner_policy_ignores_worker_environment_and_rejects_writable_policy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "mios.toml").write_text(
                "[mcp.tmux.workspace.dispatch]\nremote_control_owner_opt_in = true\n",
                encoding="utf-8")
            native_open = os.open

            def redirect_host(path, *args, **kwargs):
                if path == "/etc/mios":
                    return native_open(root, *args, **kwargs)
                self.assertEqual(path, "mios.toml")
                self.assertTrue(args[0] & os.O_NOFOLLOW)
                self.assertIsNotNone(kwargs.get("dir_fd"))
                return native_open(path, *args, **kwargs)

            with patch.dict(worker.os.environ, {"MIOS_HOST_TOML": "/attacker-override",
                                                "XDG_CONFIG_HOME": "/attacker-config"}), \
                 patch.object(worker.os, "open", side_effect=redirect_host), \
                 patch.object(worker.os, "fstat", side_effect=[
                     SimpleNamespace(st_uid=0, st_mode=0o040755),
                     SimpleNamespace(st_uid=0, st_mode=0o100644, st_size=80)]):
                self.assertTrue(worker._owner_remote_control_authorized())

            with patch.object(worker.os, "open", side_effect=redirect_host), \
                 patch.object(worker.os, "fstat", side_effect=[
                     SimpleNamespace(st_uid=0, st_mode=0o040755),
                     SimpleNamespace(st_uid=0, st_mode=0o100664, st_size=80)]):
                self.assertFalse(worker._owner_remote_control_authorized())

    def test_only_literal_owner_consent_qualifies_and_does_not_probe_otherwise(self):
        probe = Mock(return_value=True)
        for policy in ({}, {"remote_control_owner_opt_in": False},
                       {"remote_control_owner_opt_in": 1},
                       {"remote_control_owner_opt_in": "true"}):
            self.assertEqual(worker.worker_remote_control("agy", "interactive", policy, self.argv, probe=probe),
                             (self.argv, "owner_opt_in_required"))
        probe.assert_not_called()

    def test_only_signed_in_interactive_agy_gets_single_process_flag(self):
        probe = Mock(return_value=True)
        plan, status = worker.worker_remote_control("agy", "interactive", self.opt_in, self.argv, probe=probe)
        probe.assert_called_once_with(self.argv[0])
        self.assertEqual(plan, [self.argv[0], "--remote-control", *self.argv[1:]])
        self.assertEqual(status, "requested_unverified")
        self.assertEqual(self.argv[1:], ["-i", "test fixture"])

    def test_other_providers_and_approve_required_modes_do_not_probe_or_fallback(self):
        probe = Mock(return_value=True)
        for agent, mode in (("agy", "headless"), ("codex", "headless"),
                            ("claude", "interactive"), ("vibe", "interactive")):
            self.assertEqual(worker.worker_remote_control(agent, mode, self.opt_in, self.argv, probe=probe),
                             (self.argv, "unsupported"))
        probe.assert_not_called()

    def test_signed_out_stays_local(self):
        self.assertEqual(worker.worker_remote_control("agy", "interactive", self.opt_in, self.argv,
                                                      probe=lambda _: False),
                         (self.argv, "signed_in_supported_provider_unverified"))

    def test_account_check_never_logs_or_launches_login_or_remote_daemon(self):
        with patch.object(worker.Path, "resolve", return_value=Path(self.argv[0])), \
             patch.object(worker.Path, "stat", return_value=SimpleNamespace(st_mode=0o100755, st_uid=0)), \
             patch.object(worker.subprocess, "run", side_effect=[
                 SimpleNamespace(returncode=0, stdout=b"1.5.30\n"), SimpleNamespace(returncode=0)]) as run:
            self.assertTrue(worker._verified_agy_remote_account(self.argv[0]))
            self.assertEqual([x.args[0][1:] for x in run.call_args_list], [["--version"], ["login", "--status"]])
            self.assertEqual(run.call_args.kwargs["stdout"], subprocess.DEVNULL)
            self.assertEqual(run.call_args.kwargs["stderr"], subprocess.DEVNULL)

    def test_wrong_build_and_non_root_binary_cannot_use_the_account_check(self):
        with patch.object(worker.Path, "resolve", return_value=Path(self.argv[0])), \
             patch.object(worker.Path, "stat", return_value=SimpleNamespace(st_mode=0o100755, st_uid=0)), \
             patch.object(worker.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=b"1.5.31\n")) as run:
            self.assertFalse(worker._verified_agy_remote_account(self.argv[0]))
            run.assert_called_once()
        with patch.object(worker.Path, "resolve", return_value=Path(self.argv[0])), \
             patch.object(worker.Path, "stat", return_value=SimpleNamespace(st_mode=0o100755, st_uid=1000)), \
             patch.object(worker.subprocess, "run") as run:
            self.assertFalse(worker._verified_agy_remote_account(self.argv[0]))
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
