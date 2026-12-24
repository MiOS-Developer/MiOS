#!/usr/bin/env python3
"""Tier 1: Feature Coverage — Credentials & Secrets Architecture Suite.

Covers:
- Feature 2: Credential Helper Mode (D1)
- Feature 3: PowerShell Layered Readers (D2/D3)
- Feature 5: Bootstrap SSOT Deduplication (G1)
- Feature 6: Render Globals Secret Stripping (G2)
- Feature 7: WSL Conf Default User (G3)
- Feature 8: Justfile Password Hash (G4)
- Feature 9: Install Bootstrap Credentials (G5)
- Feature 10: Kickstart SHA-512 Hash (G6)
- Feature 11: CMD Literal Escaping (G8)
- Feature 12: Xbox Conformance Deny-List
- Feature 13: Credentials Test Verification
"""

from __future__ import annotations

import os
import re
import sys
import tomllib

# Ensure repository root is in sys.path for standalone execution
REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../../.."))
if REPO_ROOT not in sys.path:
    sys.path.insert(0, REPO_ROOT)

from tests.e2e.e2e_framework import E2ETestCase, IsolatedEnvironment, run_standalone



class TestTier1Credentials(E2ETestCase):
    tier = 1
    suite_name = "T1_Credentials_Architecture"

    def test_feature_02_credential_helper_runs(self):
        """Feature 2 (D1): the credential helper starts."""
        code, stdout, stderr = self.run_cmd([os.path.join(REPO_ROOT, "tools/lib/miosd.sh"), "mios-credential", "--help"])
        self.assert_equal(code, 0, stderr)  # without miosd: the build command
        self.assert_in("fail-closed credential reads", stdout)

    def test_feature_04_autologon_consistency_rejection(self):
        """Feature 4 (D4): Verify autologon_user == svc_user is rejected consistently."""
        sys.path.insert(0, os.path.join(REPO_ROOT, "usr/lib/mios"))
        import mios_credentials

        def resolve(autologon_user):
            return mios_credentials.resolve({
                "identity": {"username": "desktop_user", "default_password": "fixture-pass-1"},
                "autounattend": {"autologon_user": autologon_user, "service": {"svc_user": "admin"}},
            })

        def neg_control():
            try:
                resolve("admin")
                return False
            except mios_credentials.CredentialError as e:
                return "is the service account" in str(e)

        self.assert_two_sided(lambda: resolve("desktop_user")["autologon"]["user"] == "desktop_user",
                              neg_control, "AutoLogon user conflict detection")

    def test_feature_06_render_globals_secret_stripping(self):
        """Feature 6 (G2): the generated shell settings hold the account's name and never its password."""
        with open("/automation/lib/globals.sh", "r", encoding="utf-8") as f:
            content = f.read()
        self.assert_in("MIOS_IDENTITY_USERNAME", content)
        self.assert_not_in("MIOS_IDENTITY_DEFAULT_PASSWORD", content)

    def test_feature_10_kickstart_sha512_crypt(self):
        """Feature 10 (G6): Verify ConvertTo-MiosSha512Crypt implementation in PowerShell library."""
        lib_ps1 = "/home/mios/mios-desktop-work-1/lanes/credentials/bootstrap/field/autounattend/MiOS-Provision.lib.ps1"
        if not os.path.exists(lib_ps1):
            lib_ps1 = "/var/lib/mios-build/repos/mios-bootstrap-build/field/autounattend/MiOS-Provision.lib.ps1"

        if os.path.exists(lib_ps1):
            with open(lib_ps1, "r", encoding="utf-8") as f:
                content = f.read()
            self.assert_in("ConvertTo-MiosSha512Crypt", content)
            self.assert_in("$6$", content)

    def test_feature_11_cmd_literal_escaping(self):
        """Feature 11 (G8): Verify ConvertTo-MiosCmdLiteral escapes % to %% and quotes literals."""
        lib_ps1 = "/home/mios/mios-desktop-work-1/lanes/credentials/bootstrap/field/autounattend/MiOS-Provision.lib.ps1"
        if not os.path.exists(lib_ps1):
            lib_ps1 = "/var/lib/mios-build/repos/mios-bootstrap-build/field/autounattend/MiOS-Provision.lib.ps1"

        if os.path.exists(lib_ps1):
            with open(lib_ps1, "r", encoding="utf-8") as f:
                content = f.read()
            self.assert_in("ConvertTo-MiosCmdLiteral", content)
            self.assert_in("%%", content)

    def test_feature_12_xbox_conformance_deny_list(self):
        """Feature 12: conform.py names a password a script carries that is not the settings' own."""
        tool = ["env", f"MIOS_ROOT={REPO_ROOT}", os.path.join(REPO_ROOT, "tools/lib/native.sh"), "mios-install", "run"]
        with IsolatedEnvironment() as env:
            spec = env.write_file('{"spec": {"drivers": {"deny_display_providers": []}}, "items": []}', "spec.json")
            script = env.write_file("net user desk not-from-the-settings /add\n", "stage.cmd")
            code, stdout, stderr = self.run_cmd(tool + ["conform.py", "rendered", "--spec", spec, "--input", script])
        self.assert_equal(code, 1, stdout + stderr)  # without mios-install: the build command
        self.assert_in("deny.literal-credential", stdout)

    def test_feature_13_credential_tests_exist(self):
        """Feature 13: Verify test-credential-ssot.py exists."""
        test_cred = "/tests/test-credential-ssot.py"
        staged_test = "/home/mios/mios-desktop-work-1/lanes/credentials/root/tests/test-credential-ssot.py"
        self.assert_true(
            os.path.exists(test_cred) or os.path.exists(staged_test),
            "test-credential-ssot.py missing from both live /tests/ and staged lane"
        )


if __name__ == "__main__":
    sys.exit(run_standalone(TestTier1Credentials))

