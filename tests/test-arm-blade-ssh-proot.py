#!/usr/bin/env python3
# AI-hint: Unit tests for ARM Blade ServerBox-safe OpenSSH drop-in, PRoot supervisor, 50-mios.sh PRoot guard, and aarch64 c_char portability.
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Verify ARM Blade SSH drop-in, PRoot service helpers, 50-mios.sh PRoot guard, and aarch64 c_char fix."""
from __future__ import annotations

import os
import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
DROPIN = ROOT / "usr/share/mios/arm-blade/01-mios-arm-blade.conf"
SUPERVISOR = ROOT / "usr/share/mios/arm-blade/mios-arm-services"
PROOT_PS = ROOT / "usr/share/mios/arm-blade/mios-proot-ps"
PROFILE_SH = ROOT / "etc/profile.d/50-mios.sh"
REMOTE_LOGIN_RS = ROOT / "src/mios-rs/miosd/src/remote_login.rs"


class ArmBladeSshAndProotTests(unittest.TestCase):
    def test_sshd_dropin_excludes_mlkem_and_sntrup(self) -> None:
        text = DROPIN.read_text(encoding="utf-8")
        kex_lines = [l.strip() for l in text.splitlines() if l.strip().startswith("KexAlgorithms ")]
        self.assertEqual(len(kex_lines), 1)
        kex_val = kex_lines[0].split(None, 1)[1].lower()
        self.assertNotIn("mlkem", kex_val)
        self.assertNotIn("sntrup", kex_val)
        for req in ("curve25519-sha256", "ecdh-sha2-nistp256", "diffie-hellman-group14-sha256"):
            self.assertIn(req, kex_val)

    def test_sshd_dropin_enforces_tailnet_root_and_internal_sftp(self) -> None:
        text = DROPIN.read_text(encoding="utf-8")
        self.assertIn("UsePAM no", text)
        self.assertIn("GSSAPIAuthentication no", text)
        self.assertIn("StrictModes no", text)
        self.assertIn("UseDNS no", text)
        self.assertIn("Subsystem sftp internal-sftp", text)
        # Default PermitRootLogin must NOT be yes outside Match Address
        before_match, sep, after_match = text.partition("Match Address ")
        self.assertTrue(sep, "expected Match Address block")
        self.assertIn("PermitRootLogin prohibit-password", before_match)
        self.assertNotRegex(before_match, r"(?m)^PermitRootLogin\s+yes\b")
        self.assertIn("100.64.0.0/10,fd7a:115c:a1e0::/48,127.0.0.1,::1", after_match)
        self.assertRegex(after_match, r"(?m)^\s+PermitRootLogin\s+yes\b")

    def test_sshd_dropin_does_not_shadow_x86_hardened_vendor_dir(self) -> None:
        self.assertFalse((ROOT / "usr/lib/ssh/sshd_config.d/01-mios-arm-blade.conf").exists())

    def test_scripts_syntax_and_law5_privacy_clean(self) -> None:
        cloud_re = re.compile(r"api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|openrouter\.ai", re.I)
        tailnet_host_re = re.compile(r"\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d+\.\d+\b(?!/(?:10|16|24))")
        for path in (DROPIN, SUPERVISOR, PROOT_PS):
            txt = path.read_text(encoding="utf-8")
            self.assertIsNone(cloud_re.search(txt), f"Law 5 cloud URL in {path}")
            # Ignore 100.64.0.0/10 RFC 6598 CIDR
            stripped = txt.replace("100.64.0.0/10", "")
            self.assertIsNone(tailnet_host_re.search(stripped), f"hardcoded tailnet IP in {path}")
        for script in (SUPERVISOR, PROOT_PS, PROFILE_SH):
            r = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, f"bash -n failed for {script}: {r.stderr}")

    def test_50_mios_sh_enterns_silent_when_ps_fails_under_proot(self) -> None:
        text = PROFILE_SH.read_text(encoding="utf-8")
        self.assertIn("SYSDPID=$(ps -eo cmd,pid 2>/dev/null", text)
        # Negative control: stub ps that prints Android PRoot error to stderr and exits 1
        with tempfile.TemporaryDirectory() as td:
            fake_ps = pathlib.Path(td) / "ps"
            fake_ps.write_text("#!/bin/sh\necho 'ps: Unable to get system boot time' >&2\nexit 1\n", encoding="utf-8")
            fake_ps.chmod(stat.S_IRWXU)
            env = dict(os.environ, PATH=f"{td}:{os.environ.get('PATH', '/usr/bin:/bin')}")
            snippet = "SYSDPID=$(ps -eo cmd,pid 2>/dev/null | grep -m 1 '^/lib/systemd/systemd' | awk '{print $2}' || true); printf 'SYSDPID=%s\n' \"$SYSDPID\""
            r = subprocess.run(["bash", "-c", snippet], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0)
            self.assertEqual(r.stderr, "")
            self.assertEqual(r.stdout.strip(), "SYSDPID=")

    def test_remote_login_uses_c_char_for_aarch64(self) -> None:
        text = REMOTE_LOGIN_RS.read_text(encoding="utf-8")
        self.assertIn("[0 as libc::c_char; 4096]", text)
        self.assertNotIn("[0i8; 4096]", text)


if __name__ == "__main__":
    unittest.main()
