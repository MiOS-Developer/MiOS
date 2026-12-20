#!/usr/bin/env python3
# AI-hint: Unit tests for mios_subagent_sandbox.py including path/symlink escapes, cap-drop, FD_CLOEXEC vs pass_fds credential handoff, and env/log scrubbing (task_3418).
import hashlib
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(__file__))
from mios_pipe.access import sandbox as sb_access
from mios_subagent_sandbox import SubagentSandbox, validate_workspace_path


class TestSubagentSandbox(unittest.TestCase):
    def test_validate_workspace_path(self):
        valid, msg = validate_workspace_path("/tmp/ws/sub", "/tmp/ws")
        self.assertTrue(valid)

        invalid, msg = validate_workspace_path("/etc/shadow", "/tmp/ws")
        self.assertFalse(invalid)

    def test_validate_workspace_path_blocks_symlink_escape_and_system_root(self):
        with tempfile.TemporaryDirectory(prefix="mios-ws-escape-") as td:
            ws = os.path.join(td, "ws")
            os.makedirs(ws)
            escape_link = os.path.join(ws, "shadow-link")
            os.symlink("/etc/shadow", escape_link)
            valid, msg = validate_workspace_path(escape_link, ws)
            self.assertFalse(valid)
            self.assertIn("escape detected", msg)

            sys_ok, sys_msg = validate_workspace_path("/etc/passwd", "/etc")
            self.assertFalse(sys_ok)
            self.assertIn("forbidden", sys_msg.lower())

    def test_sandbox_cmd_generation(self):
        sandbox = SubagentSandbox(workspace_dir="/tmp/ws")
        cmd = sandbox.build_bwrap_args(["ls", "-la"])
        self.assertIn("bwrap", cmd[0])
        self.assertIn("--unshare-all", cmd)
        self.assertIn("--cap-drop", cmd)
        self.assertIn("ALL", cmd)

    def test_execute_denies_forbidden_workspace_without_running(self):
        sandbox = SubagentSandbox(workspace_dir="/etc")
        res = sandbox.execute(["echo", "should-not-run"], force_direct=True)
        self.assertFalse(res["success"])
        self.assertEqual(res["status"], "path_denied")
        self.assertEqual(res["exit_code"], 126)

    def test_execute_denies_credential_on_argv_without_leaking_secret(self):
        sentinel = "subagent-argv-secret-" + "a1b2c3d4"
        with tempfile.TemporaryDirectory(prefix="mios-ws-argv-") as ws:
            sandbox = SubagentSandbox(workspace_dir=ws)
            res = sandbox.execute(
                [sys.executable, "-c", "print('nope')", "--token", sentinel],
                credential_payload=sentinel,
                force_direct=True,
            )
            self.assertFalse(res["success"])
            self.assertEqual(res["status"], "credential_argv_denied")
            self.assertNotIn(sentinel, res["stderr"])
            self.assertNotIn(sentinel, res["stdout"])

    def test_execute_credential_fd_handoff_env_scrub_and_log_redaction(self):
        sentinel_cred = "subagent-cred-fd-" + "deadbeef1234"
        sentinel_env = "subagent-ambient-env-" + "cafebabe5678"
        want_sha = hashlib.sha256(sentinel_cred.encode("utf-8")).hexdigest()

        r_unpassed, w_unpassed = os.pipe()
        try:
            sb_access.set_cloexec(r_unpassed, False)
            with tempfile.TemporaryDirectory(prefix="mios-ws-handoff-") as ws:
                sandbox = SubagentSandbox(workspace_dir=ws)
                probe = (
                    "import hashlib, json, os, sys\n"
                    "cfd = int(os.environ['MIOS_CREDENTIAL_FD'])\n"
                    f"ufd = {r_unpassed}\n"
                    "secret = os.fdopen(cfd, 'rb').read().decode('utf-8')\n"
                    "unpassed_denied = False\n"
                    "try:\n"
                    "    os.fstat(ufd)\n"
                    "except OSError:\n"
                    "    unpassed_denied = True\n"
                    "cmdline = open('/proc/self/cmdline', 'rb').read().decode('utf-8', 'replace')\n"
                    "sys.stderr.write('err-echo:' + secret + '\\n')\n"
                    "print(json.dumps({\n"
                    "    'sha_match': hashlib.sha256(secret.encode()).hexdigest() == sys.argv[1],\n"
                    "    'unpassed_denied': unpassed_denied,\n"
                    "    'in_cmdline': secret in cmdline,\n"
                    "    'in_env': any(secret in v for v in os.environ.values()),\n"
                    "    'ambient_pw': 'MIOS_PORTAL_PASSWORD' in os.environ,\n"
                    "    'ambient_gh': 'GH_TOKEN' in os.environ,\n"
                    "    'extra_secret_blocked': 'INJECTED_API_KEY' not in os.environ,\n"
                    "    'safe_extra': os.environ.get('SAFE_SUBAGENT_FLAG'),\n"
                    "}))\n"
                )
                with patch.dict(
                    os.environ,
                    {"MIOS_PORTAL_PASSWORD": sentinel_env, "GH_TOKEN": sentinel_env},
                    clear=False,
                ):
                    res = sandbox.execute(
                        [sys.executable, "-c", probe, want_sha],
                        env_vars={
                            "SAFE_SUBAGENT_FLAG": "allowed",
                            "INJECTED_API_KEY": sentinel_env,
                        },
                        credential_payload=sentinel_cred,
                        force_direct=True,
                    )
                self.assertTrue(res["success"], res)
                self.assertTrue(sb_access.is_cloexec(r_unpassed))
                payload = json.loads(res["stdout"])
                self.assertTrue(payload["sha_match"])
                self.assertTrue(payload["unpassed_denied"])
                self.assertFalse(payload["in_cmdline"])
                self.assertFalse(payload["in_env"])
                self.assertFalse(payload["ambient_pw"])
                self.assertFalse(payload["ambient_gh"])
                self.assertTrue(payload["extra_secret_blocked"])
                self.assertEqual(payload["safe_extra"], "allowed")
                # Even when child writes the secret to stderr, returned stderr is scrubbed
                self.assertNotIn(sentinel_cred, res["stderr"])
                self.assertNotIn(sentinel_env, res["stderr"])
                self.assertIn("[REDACTED]", res["stderr"])
        finally:
            for fd in (r_unpassed, w_unpassed):
                try:
                    os.close(fd)
                except OSError:
                    pass


if __name__ == "__main__":
    unittest.main()
