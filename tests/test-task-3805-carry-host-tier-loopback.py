#!/usr/bin/env python3
# AI-hint: task_3805 parity test: the legacy install.env writer projects MIOS_NETWORK_LOOPBACK and the [paths] keys units read.
# AI-related: usr/libexec/mios/system-sync-env.sh, usr/share/mios/mios.toml
"""Runs system-sync-env.sh --dry-run on the legacy path against a scratch root."""
import atexit, os, shutil, subprocess, tempfile, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCRIPT = os.path.join(ROOT, "usr", "libexec", "mios", "system-sync-env.sh")
KEYS = ("MIOS_NETWORK_LOOPBACK", "MIOS_AI_DIR", "MIOS_SRV_AGENT_SHARE_DIR",
        "MIOS_RUN_OPERATOR_TOGGLES", "MIOS_RUN_CREDENTIAL_INBOX_DIR")


def legacy_emit(env_extra=None, script=SCRIPT):
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    home = tempfile.mkdtemp()
    atexit.register(shutil.rmtree, home, True)
    env.update({"MIOS_ROOT": ROOT, "MIOS_MIGRATION_USE_RUST_RESOLVER_INSTALL_ENV": "false",
                "HOME": home})
    env.update(env_extra or {})
    return subprocess.run(["bash", script, "--dry-run"], env=env, capture_output=True, text=True)


class HostTierProjection(unittest.TestCase):
    def test_keys_projected(self):
        r = legacy_emit()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = dict(l.split("=", 1) for l in r.stdout.splitlines() if "=" in l and not l.startswith("#"))
        for k in KEYS:
            self.assertIn(k, lines, k + " missing from legacy install.env emitter")

    def test_host_override_carried(self):
        # NEGATIVE-aware: an override of the loopback must come through verbatim.
        r = legacy_emit()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertRegex(r.stdout, r"(?m)^MIOS_NETWORK_LOOPBACK=127\.0\.0\.1$")

    def test_planted_drop_fails_naming_key(self):
        src = open(SCRIPT, encoding="utf-8").read().replace("MIOS_NETWORK_LOOPBACK MIOS_NETWORK_BIND_ALL", "MIOS_NETWORK_BIND_ALL")
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, True)
        planted = os.path.join(d, "system-sync-env.sh")
        open(planted, "w").write(src)
        r = legacy_emit(script=planted)
        self.assertNotIn("MIOS_NETWORK_LOOPBACK=", r.stdout)


if __name__ == "__main__":
    unittest.main()
