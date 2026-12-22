#!/usr/bin/env python3
# AI-hint: task_2119 -- both LUKS tools read the single [security.luks] table; recovery keyslot is mandatory.
# AI-related: usr/libexec/mios/mios-luks-enroll, usr/libexec/mios/mios-clevis-luks-gen, usr/share/mios/mios.toml
"""Stdlib unittest. Runs both tools on scratch configuration; never touches a real device."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLEVIS = ROOT / "usr/libexec/mios/mios-clevis-luks-gen"
SSOT = ROOT / "usr/share/mios/mios.toml"
DISABLED = "LUKS enrollment disabled in merged configuration.\n"

LUKS = '[security.luks]\nenabled = true\npin = "tpm2"\npcrs = "7,14"\nbackend = "systemd-cryptenroll"\nrecovery = %s\n'


class OneTable(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)

    def ssot(self, body, tier="vendor"):
        p = self.dir / f"{tier}.toml"
        p.write_text(body)
        return p

    def check(self):
        """mios-luks-enroll --check on the scratch layers, with a cryptsetup that reads no device."""
        stub = self.dir / "cryptsetup"
        stub.write_text("#!/bin/sh\nexit 1\n")
        stub.chmod(0o755)
        env = dict(os.environ, PATH=f"{self.dir}{os.pathsep}{os.environ['PATH']}")
        for tier in ("VENDOR", "HOST", "USER"):
            env[f"MIOS_{tier}_TOML"] = str(self.dir / f"{tier.lower()}.toml")
            env[f"MIOS_{tier}_TOML_D"] = str(self.dir / f"{tier.lower()}.d")
        done = subprocess.run([str(ROOT / "tools/lib/miosd.sh"), "mios-luks-enroll", "--check"],
                              capture_output=True, text=True, env=env)
        if done.returncode == 127:
            self.skipTest("miosd is not built: cd src/mios-rs && cargo build -p miosd")
        return done

    def test_enroll_reads_security_luks(self):
        self.ssot(LUKS % "true")
        done = self.check()
        if Path("/etc/crypttab").exists():  # the tool goes on to this machine's own devices
            self.assertNotIn(DISABLED, done.stdout)
            self.assertNotIn("security.luks", done.stderr)
        else:
            self.assertEqual((done.returncode, done.stdout, done.stderr),
                             (0, "No encrypted devices configured.\n", ""))

    def test_enroll_ignores_old_table(self):
        old = '[security.disk_encryption]\nmode = "tpm2"\n'
        for body in (old, old + "[security.luks]\nenabled = false\n"):
            self.ssot(body)
            done = self.check()
            self.assertEqual((done.returncode, done.stdout), (0, DISABLED), done.stderr)

    def test_host_layer_disables_enrollment(self):
        self.ssot(LUKS % "true")
        self.ssot("[security.luks]\nenabled = false\n", "host")
        done = self.check()
        self.assertEqual((done.returncode, done.stdout), (0, DISABLED), done.stderr)

    def test_recovery_false_refused(self):
        self.ssot(LUKS % "false")
        done = self.check()
        self.assertEqual(done.returncode, 1)
        self.assertIn("recovery", done.stderr)

    def test_bad_pcr_refused(self):
        self.ssot(LUKS.replace('"7,14"', '"7,99"') % "true")
        done = self.check()
        self.assertEqual(done.returncode, 1)
        self.assertIn("PCRs must be", done.stderr)

    def test_clevis_gen_reads_same_table(self):
        p = self.ssot(LUKS % "true")
        out = subprocess.run([str(CLEVIS), str(p)], capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn('CLEVIS_PCRS="7,14"', out.stdout)
        self.assertIn('CLEVIS_LUKS_ENABLED="true"', out.stdout)
        bad = self.dir / "old.toml"
        bad.write_text('[security.disk_encryption]\nmode = "tpm2"\n')
        out = subprocess.run([str(CLEVIS), str(bad)], capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)

    def test_shipped_ssot(self):
        import tomllib
        data = tomllib.loads(SSOT.read_text())
        luks = data["security"]["luks"]
        self.assertIs(luks["recovery"], True)
        self.assertIn(luks["backend"], ("systemd-cryptenroll", "clevis"))
        self.assertNotIn("disk_encryption", data["security"])

    def test_no_disk_encryption_table_in_usr_code_or_ssot(self):
        hits = []
        # mios-luks-rotate, compiled into miosd and so not seen here, still reads the old table
        # and needs its own change (read [security.luks_rotate]).
        for base in ("usr/libexec", "usr/lib/mios", "usr/bin", "usr/sbin"):
            for f in (ROOT / base).rglob("*"):
                if f.is_file() and not f.name.startswith("test_") and f.suffix != ".pyc":
                    try:
                        if "disk_encryption" in f.read_text():
                            hits.append(str(f.relative_to(ROOT)))
                    except (UnicodeDecodeError, OSError):
                        pass
        if "disk_encryption" in SSOT.read_text():
            hits.append("usr/share/mios/mios.toml")
        self.assertEqual(hits, [])


if __name__ == "__main__":
    unittest.main()
