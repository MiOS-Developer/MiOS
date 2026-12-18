#!/usr/bin/env python3
"""task_2072: install.env parity + quoting-safety gate (system-sync-env.sh --verify)."""
import os
import stat
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SYNC = os.path.join(ROOT, "usr/libexec/mios/system-sync-env.sh")

RESOLVED = """MIOS_AI_ENDPOINT=http://localhost:8700/v1
MIOS_AI_MODEL=granite4.1:8b
MIOS_PORTS_HERMES=8642
MIOS_AGENT_CLI_SKILLS_ROOTS=/workspaces,~,~/wt/x
MIOS_USER_FULLNAME=Jane Doe
MIOS_GITHUB_TOKEN=abc123
"""


class InstallEnvGate(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.stub = os.path.join(self.tmp.name, "mios-resolver")
        with open(self.stub, "w") as f:
            f.write("#!/bin/sh\ncat <<'EOF2'\n%sEOF2\n" % RESOLVED)
        os.chmod(self.stub, os.stat(self.stub).st_mode | stat.S_IXUSR)

    def verify(self, body):
        path = os.path.join(self.tmp.name, "install.env")
        with open(path, "w") as f:
            f.write(body)
        env = {"PATH": os.environ["PATH"], "HOME": self.tmp.name,
               "MIOS_ROOT": ROOT, "MIOS_RESOLVER_BIN": self.stub}
        return subprocess.run(["bash", SYNC, "--verify", path], env=env,
                              capture_output=True, text=True)

    GOOD = ("MIOS_AI_ENDPOINT=http://localhost:8700/v1\nMIOS_AI_MODEL=granite4.1:8b\n"
            "MIOS_PORTS_HERMES=8642\nMIOS_AGENT_CLI_SKILLS_ROOTS=/workspaces,~,~/wt/x\n")

    def test_lossless_projection_passes(self):
        r = self.verify("# comment\n" + self.GOOD)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_dollar_value_fails(self):
        r = self.verify(self.GOOD.replace("8642", "${PORT}"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_PORTS_HERMES", r.stdout)

    def test_space_value_fails(self):
        r = self.verify(self.GOOD + "MIOS_USER_FULLNAME=Jane Doe\n")
        self.assertNotEqual(r.returncode, 0)

    def test_leading_tilde_fails(self):
        r = self.verify(self.GOOD.replace("/workspaces,~", "~/workspaces"))
        self.assertNotEqual(r.returncode, 0)

    def test_missing_resolved_key_fails(self):
        r = self.verify(self.GOOD.replace("MIOS_AI_MODEL=granite4.1:8b\n", ""))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_AI_MODEL is missing", r.stdout)

    def test_stale_extra_key_fails(self):
        r = self.verify(self.GOOD + "MIOS_RETIRED_KEY=1\n")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("MIOS_RETIRED_KEY", r.stdout)

    def test_changed_value_fails(self):
        r = self.verify(self.GOOD.replace("8642", "9999"))
        self.assertNotEqual(r.returncode, 0)

    def test_secret_key_fails_and_value_not_printed(self):
        r = self.verify(self.GOOD + "MIOS_GITHUB_TOKEN=abc123\n")
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("abc123", r.stdout + r.stderr)

    def test_gate_registered(self):
        src = open(os.path.join(ROOT, "automation/98-drift-checks.sh")).read()
        self.assertIn("check_install_env_parity() {", src)
        self.assertIn("\n    check_install_env_parity\n", src)


if __name__ == "__main__":
    unittest.main()
