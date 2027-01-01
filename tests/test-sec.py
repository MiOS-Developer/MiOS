#!/usr/bin/env python3
# AI-hint: Consolidated security test suite: grype scan, FIDO2, LUKS rotation, kernel livepatch, Looking Glass, secret memory, Quadlet secret rotation, the web sign-in database and the Cockpit SELinux policy.
"""Consolidated MiOS security tests (former tests/test-*.py sec suites folded into one module)."""
from __future__ import annotations


# ==== from tests/test-sec.py (prefix ar_) ====
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ar__HERE = os.path.dirname(os.path.abspath(__file__))
ar__ROOT = os.path.normpath(os.path.join(ar__HERE, ".."))


def run_tool(case, folder, config, tool, *args, **env):
    """Run a tool that is compiled into miosd, with `config` as its only mios.toml and no database."""
    vendor = os.path.join(folder, "mios.toml")
    with open(vendor, "w", encoding="utf-8") as f:
        f.write(config)
    env = os.environ | {"MIOS_TOML_ROOT": folder, "MIOS_VENDOR_TOML": vendor, "HOME": folder,
                        "MIOS_PGVECTOR_HOST": "127.0.0.1", "MIOS_PORTS_PGVECTOR": "1"} | env
    done = subprocess.run([os.path.join(ar__ROOT, "tools/lib/miosd.sh"), tool, *args], env=env,
                          capture_output=True, text=True, encoding="utf-8", timeout=60)
    if done.returncode == 127:
        case.skipTest(done.stderr.strip())
    return done


# ==== from tests/test-sec.py (prefix ec1_) ====
import os
import sys
import unittest
import tempfile
import stat
import secrets
import json
import tomllib
import subprocess
import math
import importlib.util
import importlib.machinery

ec1__HERE = os.path.abspath(os.path.dirname(__file__)) if "__file__" in globals() else os.path.abspath(".")
ec1__ROOT = os.path.normpath(os.path.join(ec1__HERE, "..")) if os.path.basename(ec1__HERE) == "tests" else ec1__HERE

sys.path.insert(0, os.path.join(ec1__ROOT, "usr", "lib", "mios"))
sys.path.insert(0, os.path.join(ec1__ROOT, "lib", "mios"))

class ec1_TestAdversarialLookingGlass(unittest.TestCase):
    """Stress tests on Looking Glass IVSHMEM sizing, XML generation, and verification."""

    def looking_glass(self, *args, config=""):
        with tempfile.TemporaryDirectory() as folder:
            return run_tool(self, folder, config, "setup-looking-glass.py", *args)

    def test_xml_generation_standard_and_extreme_sizes(self):
        for sz in [16, 32, 64, 128, 256, 512, 1024, 0, -64, 33]:
            done = self.looking_glass("--generate", config=f"[vm.looking_glass]\nshm_size_mb = {sz}\n")
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertIn('<shmem name="looking-glass">', done.stdout)
            self.assertIn('<model type="ivshmem-plain"/>', done.stdout)
            self.assertIn(f'<size unit="M">{sz}</size>', done.stdout)

    def test_mock_and_real_verification(self):
        verify = ["--verify", "--json", "--shm-path", "/nonexistent/shm/file", "--device-node", "/nonexistent/kvmfr"]
        mock = self.looking_glass(*verify, "--mock")
        self.assertEqual((mock.returncode, json.loads(mock.stdout)["status"]), (0, "pass"))

        real = self.looking_glass(*verify)
        found = json.loads(real.stdout)
        self.assertEqual((real.returncode, found["status"]), (1, "fail"))
        self.assertEqual(found["checks"], {"shm_allocation": "fail", "kvmfr_device": "fail"})

# ==== from tests/test-sec.py (prefix fe_) ====
"""Unit and integration test suite for Fido2EnrollEngine and fido2_enroll CLI."""


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch

fe__HERE = os.path.dirname(os.path.abspath(__file__))
fe__ROOT = os.path.normpath(os.path.join(fe__HERE, ".."))
fe__TARGET_PATH = os.path.join(fe__ROOT, "usr", "libexec", "mios", "sec", "fido2_enroll.py")

fe_spec = importlib.util.spec_from_file_location("fido2_enroll", fe__TARGET_PATH)
if fe_spec and fe_spec.loader:
    fido2_enroll = importlib.util.module_from_spec(fe_spec)
    sys.modules[fe_spec.name] = fido2_enroll
    fe_spec.loader.exec_module(fido2_enroll)
else:
    raise ImportError(f"Could not load module from {fe__TARGET_PATH}")

class fe_TestFido2Enroll(unittest.TestCase):
    """Test suite for FIDO2 token discovery, LUKS2 verification, and keyslot enrollment."""

    def test_discover_tokens_mock(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        tokens = engine.discover_tokens()
        self.assertGreaterEqual(len(tokens), 1)
        self.assertTrue(any("YubiKey" in t.product_name for t in tokens))
        self.assertTrue(any(t.has_up for t in tokens))

    def test_inspect_device_luks2(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.inspect_device("/dev/sdb2")
        self.assertEqual(res.status, "ok")
        self.assertTrue(res.is_luks2)
        self.assertEqual(res.label, "MiOS-Field-Storage")
        self.assertIn("uuid", res.to_dict())
        self.assertFalse(res.fido2_enrolled)

    def test_legacy_cat_storage_label_still_enrolls(self):
        # A drive formatted before the MiOS-Cat -> MiOS-Field rename keeps the
        # LUKS2 label MiOS-Cat-Storage; it must inspect and enroll unchanged.
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.inspect_device("/dev/sde2")
        self.assertEqual(res.status, "ok")
        self.assertEqual(res.label, "MiOS-Cat-Storage")
        enrolled = engine.enroll_fido2(device_path="/dev/sde2", fido2_device="/dev/hidraw0")
        self.assertEqual(enrolled.status, "success")
        self.assertTrue(engine.inspect_device("/dev/sde2").fido2_enrolled)

        # The real (cryptsetup) path reports either label and gates on neither.
        dump = "LUKS header information\nVersion:       2\nUUID:          {u}\nLabel:         {l}\n"
        for label in ("MiOS-Cat-Storage", "MiOS-Field-Storage"):
            def fake_run(cmd, _label=label, **_kw):
                out = dump.format(u="0c1d2e3f-4a5b-6c7d-8e9f-a0b1c2d3e4f5", l=_label) if "luksDump" in cmd else ""
                return fido2_enroll.subprocess.CompletedProcess(cmd, 0, stdout=out, stderr="")
            real = fido2_enroll.Fido2EnrollEngine(mock=False)
            with patch.object(fido2_enroll.shutil, "which", return_value="/usr/sbin/cryptsetup"), \
                 patch.object(fido2_enroll.os.path, "exists", return_value=True), \
                 patch.object(fido2_enroll.subprocess, "run", side_effect=fake_run), \
                 patch.object(real, "discover_tokens", return_value=[]):
                got = real.inspect_device("/dev/sdz9")
            self.assertEqual((got.status, got.is_luks2, got.label), ("ok", True, label))

    def test_inspect_device_already_enrolled(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.inspect_device("/dev/sdc1")
        self.assertEqual(res.status, "ok")
        self.assertTrue(res.is_luks2)
        self.assertTrue(res.fido2_enrolled)
        self.assertGreaterEqual(len(res.keyslots), 2)

    def test_inspect_device_non_luks2(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.inspect_device("/dev/sdd1")
        self.assertEqual(res.status, "not_luks2")
        self.assertFalse(res.is_luks2)

    def test_inspect_device_missing_raises_or_errors(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.inspect_device("/dev/nonexistent")
        self.assertEqual(res.status, "error")

    def test_enroll_fido2_token_success(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.enroll_fido2(
            device_path="/dev/sdb2",
            fido2_device="/dev/hidraw0",
            require_pin=True,
            require_touch=True,
            require_user_verification=False,
            recovery_key=True,
        )
        self.assertEqual(res.status, "success")
        self.assertEqual(res.device, "/dev/sdb2")
        self.assertIsNotNone(res.keyslot)
        self.assertIsNotNone(res.recovery_key)
        self.assertIn("systemd-cryptenroll", res.command_executed)
        self.assertIn("--fido2-with-client-pin=yes", res.command_executed)
        self.assertIn("--recovery-key", res.command_executed)

        # Inspect to verify keyslot state
        post_status = engine.inspect_device("/dev/sdb2")
        self.assertTrue(post_status.fido2_enrolled)
        self.assertTrue(post_status.recovery_enrolled)

    def test_enroll_fido2_non_luks2_fails(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        res = engine.enroll_fido2(device_path="/dev/sdd1")
        self.assertEqual(res.status, "error")
        self.assertIn("not a valid LUKS2 volume", res.message)

    def test_wipe_keyslot_fido2(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        # sdc1 has FIDO2 keyslot 1
        wipe_res = engine.wipe_keyslot("/dev/sdc1", wipe_spec="fido2")
        self.assertEqual(wipe_res["status"], "success")
        self.assertIn(1, wipe_res["wiped_slots"])

        post_status = engine.inspect_device("/dev/sdc1")
        self.assertFalse(post_status.fido2_enrolled)

    def test_wipe_keyslot_by_id(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        wipe_res = engine.wipe_keyslot("/dev/sdc1", wipe_spec="0")
        self.assertEqual(wipe_res["status"], "success")
        self.assertIn(0, wipe_res["wiped_slots"])

    def test_test_unlock_mock_success_and_failure(self):
        engine = fido2_enroll.Fido2EnrollEngine(mock=True)
        # sdc1 has FIDO2 enrolled
        unlock_ok = engine.test_unlock("/dev/sdc1")
        self.assertEqual(unlock_ok["status"], "success")
        self.assertTrue(unlock_ok["unlocked"])

        # sdb2 does not have FIDO2 initially
        unlock_fail = engine.test_unlock("/dev/sdb2")
        self.assertEqual(unlock_fail["status"], "error")
        self.assertFalse(unlock_fail["unlocked"])

    def test_cli_list_tokens(self):
        test_args = ["fido2_enroll.py", "--list-tokens", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_enroll.main()
            self.assertEqual(exit_code, 0)

    def test_cli_status(self):
        test_args = ["fido2_enroll.py", "--device", "/dev/sdb2", "--status", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_enroll.main()
            self.assertEqual(exit_code, 0)

    def test_cli_enroll(self):
        test_args = [
            "fido2_enroll.py",
            "--device", "/dev/sdb2",
            "--fido2-device", "auto",
            "--require-pin",
            "--recovery-key",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_enroll.main()
            self.assertEqual(exit_code, 0)

    def test_cli_wipe_slot(self):
        test_args = [
            "fido2_enroll.py",
            "--device", "/dev/sdc1",
            "--wipe-slot", "fido2",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_enroll.main()
            self.assertEqual(exit_code, 0)

    def test_cli_test_unlock(self):
        test_args = [
            "fido2_enroll.py",
            "--device", "/dev/sdc1",
            "--test-unlock",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_enroll.main()
            self.assertEqual(exit_code, 0)

def fe_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(fe_TestFido2Enroll)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix fhs_) ====
"""Unit and integration tests for FIDO2SecurityManager."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

fhs__HERE = os.path.dirname(os.path.abspath(__file__))
fhs__ROOT = os.path.normpath(os.path.join(fhs__HERE, ".."))
fhs__TARGET_PATH = os.path.join(fhs__ROOT, "usr", "libexec", "mios", "sec", "fido2_manager.py")

fhs_spec = importlib.util.spec_from_file_location("fido2_manager", fhs__TARGET_PATH)
if fhs_spec and fhs_spec.loader:
    fido2_manager = importlib.util.module_from_spec(fhs_spec)
    sys.modules[fhs_spec.name] = fido2_manager
    fhs_spec.loader.exec_module(fido2_manager)
else:
    raise ImportError(f"Could not load module from {fhs__TARGET_PATH}")

class fhs_TestFIDO2SecurityManager(unittest.TestCase):
    """Test suite for FIDO2 device discovery, PAM U2F enrollment, and SSH SK key synthesis."""

    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory(prefix="mios-test-fido2-")
        self.root = Path(self.temp_dir.name)

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_discover_devices_mock(self):
        mgr = fido2_manager.FIDO2SecurityManager(mock=True)
        devs = mgr.discover_devices()
        self.assertEqual(len(devs), 2)
        self.assertEqual(devs[0].manufacturer, "Yubico")
        self.assertTrue(devs[0].pin_required)
        self.assertEqual(devs[1].manufacturer, "SoloKeys")

    def test_enroll_pam_u2f_mock(self):
        u2f_out = self.root / "u2f_keys"
        mgr = fido2_manager.FIDO2SecurityManager(mock=True)

        ok, details = mgr.enroll_pam_u2f(username="operator", pin_enforced=True, output_file=str(u2f_out))
        self.assertTrue(ok)
        self.assertEqual(details["username"], "operator")
        self.assertTrue(details["pin_enforced"])
        self.assertTrue(u2f_out.exists())

        content = u2f_out.read_text(encoding="utf-8")
        self.assertIn("operator:mock_key_handle", content)
        self.assertIn("+pin", content)

    def test_generate_ssh_sk_mock(self):
        ssh_out = self.root / ".ssh"
        mgr = fido2_manager.FIDO2SecurityManager(mock=True)

        ok, details = mgr.generate_ssh_sk(output_dir=str(ssh_out))
        self.assertTrue(ok)
        self.assertTrue(details["resident"])
        self.assertTrue(os.path.exists(details["private_key_path"]))
        self.assertTrue(os.path.exists(details["public_key_path"]))

    def test_cli_execution_discover_mock(self):
        test_args = ["fido2_manager.py", "--discover", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_manager.main()
            self.assertEqual(exit_code, 0)

    def test_cli_execution_enroll_pam_mock(self):
        out_path = str(self.root / "cli_u2f_keys")
        test_args = ["fido2_manager.py", "--enroll-pam", "--username", "testuser", "--output", out_path, "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_manager.main()
            self.assertEqual(exit_code, 0)
            self.assertTrue(os.path.exists(out_path))

    def test_cli_execution_generate_ssh_sk_mock(self):
        out_dir = str(self.root / "cli_ssh")
        test_args = ["fido2_manager.py", "--generate-ssh-sk", "--output", out_dir, "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = fido2_manager.main()
            self.assertEqual(exit_code, 0)

def fhs_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(fhs_TestFIDO2SecurityManager)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix gs_) ====
"""Unit and integration test suite for GrypeScanner and CLI."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

gs__HERE = os.path.dirname(os.path.abspath(__file__))
gs__ROOT = os.path.normpath(os.path.join(gs__HERE, ".."))
gs__TARGET_PATH = os.path.join(gs__ROOT, "usr", "libexec", "mios", "sec", "grype_scan.py")

gs_spec = importlib.util.spec_from_file_location("grype_scan", gs__TARGET_PATH)
if gs_spec and gs_spec.loader:
    grype_scan = importlib.util.module_from_spec(gs_spec)
    sys.modules[gs_spec.name] = grype_scan
    gs_spec.loader.exec_module(grype_scan)
else:
    raise ImportError(f"Could not load module from {gs__TARGET_PATH}")

class gs_TestGrypeScan(unittest.TestCase):
    """Test suite for Grype vulnerability report parsing, policy evaluation, exemptions, and SARIF export."""

    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory(prefix="mios-test-grype-")

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_run_scan_mock(self):
        scanner = grype_scan.GrypeScanner(mock=True)
        raw_res = scanner.run_scan("/")
        self.assertIn("matches", raw_res)
        self.assertGreaterEqual(len(raw_res["matches"]), 1)

    def test_parse_vulnerabilities_normalization(self):
        scanner = grype_scan.GrypeScanner(mock=True)
        sample_output = {
            "matches": [
                {
                    "vulnerability": {
                        "id": "CVE-2026-9999",
                        "severity": "Critical",
                        "description": "Critical remote code execution vulnerability",
                        "fix": {"versions": ["2.0.1"], "state": "fixed"},
                    },
                    "artifact": {
                        "name": "core-daemon",
                        "version": "2.0.0",
                        "type": "rpm",
                    },
                }
            ]
        }
        vulns = scanner.parse_vulnerabilities(sample_output)
        self.assertEqual(len(vulns), 1)
        self.assertEqual(vulns[0]["id"], "CVE-2026-9999")
        self.assertEqual(vulns[0]["severity"], "CRITICAL")
        self.assertEqual(vulns[0]["package"], "core-daemon")
        self.assertEqual(vulns[0]["fix_state"], "fixed")

    def test_evaluate_policy_blocked_on_unexempted_high(self):
        scanner = grype_scan.GrypeScanner(mock=True)
        vulns = [
            {
                "id": "CVE-2026-1001",
                "severity": "HIGH",
                "package": "libssl",
                "version": "3.0.0",
                "fix_state": "fixed",
                "fix_versions": ["3.0.1"],
            }
        ]
        # Without exemption -> blocked
        res_blocked = scanner.evaluate_policy(vulns, max_severity="HIGH", fail_on_fixable=True, exemptions=[])
        self.assertEqual(res_blocked["status"], "fail")
        self.assertTrue(res_blocked["blocked"])
        self.assertEqual(len(res_blocked["actionable_cves"]), 1)

        # With exemption -> passes
        res_exempt = scanner.evaluate_policy(vulns, max_severity="HIGH", fail_on_fixable=True, exemptions=["CVE-2026-1001"])
        self.assertEqual(res_exempt["status"], "pass")
        self.assertFalse(res_exempt["blocked"])
        self.assertIn("CVE-2026-1001", res_exempt["exempted_cves"])

    def test_format_sarif_schema(self):
        scanner = grype_scan.GrypeScanner(mock=True)
        vulns = [
            {
                "id": "CVE-2026-1001",
                "severity": "HIGH",
                "package": "libcrypto",
                "version": "1.0",
                "description": "Buffer overflow",
            }
        ]
        sarif = scanner.format_sarif(vulns)
        self.assertEqual(sarif["version"], "2.1.0")
        self.assertIn("runs", sarif)
        self.assertEqual(len(sarif["runs"][0]["results"]), 1)
        self.assertEqual(sarif["runs"][0]["results"][0]["ruleId"], "CVE-2026-1001")

    def test_cli_execution_with_exemptions(self):
        test_args = [
            "grype_scan.py",
            "--target", "/",
            "--severity", "HIGH",
            "--exemptions", "CVE-2026-1001",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = grype_scan.main()
            self.assertEqual(exit_code, 0)

    def test_cli_execution_sarif_export(self):
        sarif_file = os.path.join(self.temp_dir.name, "report.sarif")
        test_args = [
            "grype_scan.py",
            "--target", "/",
            "--exemptions", "CVE-2026-1001",
            "--sarif-out", sarif_file,
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = grype_scan.main()
            self.assertEqual(exit_code, 0)
            self.assertTrue(os.path.exists(sarif_file))

def gs_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(gs_TestGrypeScan)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix kl_) ====
"""Unit and integration test suite for LivepatchManager and livepatch_mgr CLI (task_490)."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

kl__HERE = os.path.dirname(os.path.abspath(__file__))
kl__ROOT = os.path.normpath(os.path.join(kl__HERE, ".."))
kl__TARGET_PATH = os.path.join(kl__ROOT, "usr", "libexec", "mios", "sec", "livepatch_mgr.py")

kl_spec = importlib.util.spec_from_file_location("livepatch_mgr", kl__TARGET_PATH)
if kl_spec and kl_spec.loader:
    livepatch_mgr = importlib.util.module_from_spec(kl_spec)
    sys.modules[kl_spec.name] = livepatch_mgr
    kl_spec.loader.exec_module(livepatch_mgr)
else:
    raise ImportError(f"Could not load module from {kl__TARGET_PATH}")

class kl_TestKernelLivepatch(unittest.TestCase):
    """Test suite for LivepatchManager operations, MOK signature checks, and UKI staging."""

    def setUp(self):
        self.tmpdir = tempfile.TemporaryDirectory(prefix="mios-test-livepatch-")
        self.state_file = os.path.join(self.tmpdir.name, "livepatch-state.json")
        self.staging_dir = os.path.join(self.tmpdir.name, "uki-staging")
        self.sys_dir = os.path.join(self.tmpdir.name, "sys-livepatch")
        os.makedirs(self.sys_dir, exist_ok=True)
        os.makedirs(self.staging_dir, exist_ok=True)

    def tearDown(self):
        self.tmpdir.cleanup()

    def test_verify_mok_signature_mock_valid(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        sig = mgr.verify_mok_signature("/lib/modules/kpatch-cve-2026-1001.ko")
        self.assertTrue(sig["valid"])
        self.assertEqual(sig["signer"], "MiOS-MOK-CA-2026")
        self.assertIn("key_id", sig)

    def test_verify_mok_signature_mock_unsigned(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        sig = mgr.verify_mok_signature("/tmp/unsigned_hack_exploit.ko")
        self.assertFalse(sig["valid"])
        self.assertIn("Missing or untrusted", sig["reason"])

    def test_load_patch_success_mock(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        res = mgr.load_patch("/lib/modules/kpatch-cve-2026-1001.ko", "cve_2026_1001")
        self.assertTrue(res["success"])
        self.assertEqual(res["status"], "loaded")
        self.assertEqual(res["patch_name"], "cve_2026_1001")

        patches = mgr.list_patches()
        self.assertEqual(len(patches), 1)
        self.assertEqual(patches[0]["patch_name"], "cve_2026_1001")

    def test_load_patch_rejected_unsigned(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        res = mgr.load_patch("/tmp/unsigned_patch.ko")
        self.assertFalse(res["success"])
        self.assertEqual(res["status"], "signature_rejected")

    def test_unload_patch_mock(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        mgr.load_patch("/lib/modules/kpatch-fix.ko", "kpatch_fix")
        self.assertEqual(len(mgr.list_patches()), 1)

        res = mgr.unload_patch("kpatch_fix")
        self.assertTrue(res["success"])
        self.assertEqual(res["status"], "unloaded")
        self.assertEqual(len(mgr.list_patches()), 0)

    def test_reload_microcode_mock(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        res = mgr.reload_microcode()
        self.assertTrue(res["success"])
        self.assertEqual(res["status"], "microcode_reloaded")
        self.assertEqual(res["new_version"], "0x000000a2")
        self.assertIsNotNone(res["timestamp"])

    def test_stage_uki_update_mock(self):
        mgr = livepatch_mgr.LivepatchManager(
            state_path=self.state_file,
            staging_dir=self.staging_dir,
            mock=True,
        )
        res = mgr.stage_uki_update("/boot/efi/EFI/Linux/mios-6.10.uki")
        self.assertTrue(res["success"])
        self.assertEqual(res["status"], "uki_staged")
        self.assertIn("sha256", res["staged_uki"])

    def test_status_overview(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=True)
        mgr.load_patch("/lib/modules/kpatch-sec.ko", "sec_patch")
        status = mgr.get_status()
        self.assertEqual(status["active_patches_count"], 1)
        self.assertEqual(status["mok_enforcement"], "strict")
        self.assertEqual(status["uki_model"], "shim -> systemd-boot -> signed UKI")

    def test_file_signature_detection_real_bytes(self):
        mgr = livepatch_mgr.LivepatchManager(state_path=self.state_file, mock=False)
        test_ko = os.path.join(self.tmpdir.name, "signed_test.ko")
        with open(test_ko, "wb") as f:
            f.write(b"\x7fELF" + b"\x00" * 200 + b"~Module signature appended~" + b"\x00" * 40)

        sig = mgr.verify_mok_signature(test_ko)
        self.assertTrue(sig["valid"])
        self.assertIn("Module signature", sig["reason"])

    def test_main_cli_execution_mock(self):
        with patch.object(sys, "argv", ["livepatch_mgr.py", "--mock", "--status", "--json"]):
            code = livepatch_mgr.main()
            self.assertEqual(code, 0)

        with patch.object(sys, "argv", ["livepatch_mgr.py", "--mock", "--reload-microcode", "--json"]):
            code = livepatch_mgr.main()
            self.assertEqual(code, 0)


# ==== from tests/test-sec.py (prefix lr_) ====
"""Automated tests for LUKS2 metadata parsing, header backup, atomic key rotation, and safety rollback."""


import json
import os
import shutil
import tempfile
import unittest

lr__HERE = os.path.dirname(os.path.abspath(__file__))
lr__ROOT = os.path.normpath(os.path.join(lr__HERE, ".."))

class lr_TestLUKSRotate(unittest.TestCase):
    """The shipped units. The rotation itself is tested in src/mios-rs/mios-runtime/src/port/mios_luks_rotate.rs."""

    def test_service_and_timer_files_exist(self):
        svc_path = os.path.join(lr__ROOT, "usr", "lib", "systemd", "system", "mios-luks-rotate.service")
        timer_path = os.path.join(lr__ROOT, "usr", "lib", "systemd", "system", "mios-luks-rotate.timer")

        self.assertTrue(os.path.exists(svc_path), f"Service unit missing at {svc_path}")
        self.assertTrue(os.path.exists(timer_path), f"Timer unit missing at {timer_path}")

        with open(svc_path, "r", encoding="utf-8") as f:
            s_content = f.read()
        self.assertIn("mios-luks-rotate", s_content)

        with open(timer_path, "r", encoding="utf-8") as f:
            t_content = f.read()
        self.assertIn("OnCalendar=monthly", t_content)

def lr_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(lr_TestLUKSRotate)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix qsr_) ====
"""Automated tests for WS-SEC Quadlet secret file permissions audit and token rotation."""


import importlib.util
import os
import stat
import sys
import tempfile
import unittest

qsr__HERE = os.path.dirname(os.path.abspath(__file__))
qsr__ROOT = os.path.normpath(os.path.join(qsr__HERE, ".."))


class qsr_TestQuadletSecretsRotation(unittest.TestCase):
    """Where the generated keys go. How they are made and stored is tested in src/mios-rs/mios-runtime/src/port/lockdown_probe.rs."""

    def service_keys(self):
        """{service file: its line} of a fresh rotate-quadlet-secrets.py --init, and the keys file's text."""
        with tempfile.TemporaryDirectory(prefix="mios-sec-svc-") as folder:
            keys, private = os.path.join(folder, "secrets.env"), os.path.join(folder, "secrets")
            done = run_tool(self, folder, "", "rotate-quadlet-secrets.py", "--init", "--secrets-file", keys, "--secrets-dir", private)
            self.assertEqual(done.returncode, 0, done.stderr)
            lines = {}
            for name in os.listdir(private):
                with open(os.path.join(private, name), encoding="utf-8") as f:
                    lines[name] = f.read()
            with open(keys, encoding="utf-8") as f:
                return lines, f.read()

    def test_no_unit_puts_a_password_on_a_command_line(self):
        """Every account on the machine can read a command line. A new finding here is a new leak."""
        import re
        import tomllib
        with open(os.path.join(qsr__ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            data = tomllib.load(f)
        secret = re.compile(r"--(?:password|passwd|token|secret|api-?key)[ =]|\$\{?[A-Z_]*(?:PASSWORD|_PASS\b|TOKEN|SECRET|API_KEY)", re.I)
        found = {name for kind in ("units", "user_units", "containers", "pods") for name, unit in data.get(kind, {}).items()
                 for part in (unit.values() if isinstance(unit, dict) else ()) if isinstance(part, dict)
                 for key, value in part.items() if re.match("Exec|PodmanArgs|HealthCmd", key)
                 for line in (value if isinstance(value, list) else [value]) if secret.search(str(line))}
        self.assertEqual(found, {"mios-ha-bootstrap.service"}, "a unit puts a secret on its command line")   # never runs: disabled

    def test_ha_bootstrap_reads_its_password_from_secrets_env(self):
        """The hacluster password is generated per host into /etc/mios/secrets.env (0600);
        no literal HA_PASSWORD ships in the world-readable unit, in SSOT or on disk."""
        import re
        import tomllib
        with open(os.path.join(qsr__ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            data = tomllib.load(f)
        unit = data["units"]["mios-ha-bootstrap.service"]
        svc = unit["Service"]
        envs = svc.get("Environment", [])
        for line in envs if isinstance(envs, list) else [envs]:
            self.assertNotRegex(str(line), r"(^|\s)HA_PASSWORD=", "a literal HA_PASSWORD is baked into the SSOT unit")
        self.assertEqual(svc.get("EnvironmentFile"), "/etc/mios/secrets.env")
        self.assertIn("mios-secret-init.service", unit["Unit"].get("Requires", "").split())
        self.assertIn("mios-secret-init.service", unit["Unit"].get("After", "").split())
        with open(os.path.join(qsr__ROOT, "usr/lib/systemd/system/mios-ha-bootstrap.service"), encoding="utf-8") as f:
            rendered = f.read()
        self.assertIsNone(re.search(r"^\s*Environment=.*\bHA_PASSWORD=", rendered, re.M),
                          "a literal HA_PASSWORD is baked into the rendered mios-ha-bootstrap.service")
        self.assertRegex(rendered, r"(?m)^EnvironmentFile=/etc/mios/secrets\.env$")
        # The producer: mios-secret-init generates HA_PASSWORD into that file.
        self.assertRegex(self.service_keys()[1], r"(?m)^HA_PASSWORD=[0-9a-f]{64}$")

    def test_no_published_key_signs_anything(self):
        """The same key on every machine lets anyone who reads the source forge a sign-in."""
        import tomllib
        with open(os.path.join(qsr__ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            containers = tomllib.load(f)["containers"]
        # The sign-in header's secret name belongs to Open WebUI too (mios-owui-signin knows it as a credential).
        owner = {"open-webui-signin.env": "mios-open-webui", "open-webui-rag.env": "mios-open-webui"}
        services = self.service_keys()[0]
        self.assertEqual(sorted(services), ["k3s.env", "open-webui-rag.env", "open-webui-signin.env", "open-webui.env", "searxng.env"])
        for name, line in services.items():
            key = line.split("=")[0]
            body = containers[owner.get(name, "mios-" + name.removesuffix(".env"))]["Container"]
            self.assertIn(f"/etc/mios/secrets/{name}", body["EnvironmentFile"])
            self.assertEqual([e for e in body.get("Environment", []) if e.strip('"').startswith(key)], [])
        for path, pattern in (("usr/share/containers/systemd/mios-open-webui.container", "WEBUI_SECRET_KEY="),
                              ("usr/share/containers/systemd/mios-open-webui.container", "WEBUI_AUTH_TRUSTED_EMAIL_HEADER="),
                              ("usr/share/containers/systemd/mios-open-webui.container", "RAG_OPENAI_API_KEY="),
                              ("usr/share/mios/searxng/settings.yml", "\n  secret_key:")):
            with open(os.path.join(qsr__ROOT, path), encoding="utf-8") as f:
                self.assertNotIn(pattern, f.read(), f"{path} publishes a key")

    def test_service_unit_file(self):
        svc_path = os.path.join(qsr__ROOT, "usr", "lib", "systemd", "system", "mios-secret-init.service")
        self.assertTrue(os.path.exists(svc_path), f"Service file missing at {svc_path}")
        with open(svc_path, "r", encoding="utf-8") as f:
            content = f.read()
        self.assertIn("rotate-quadlet-secrets.py --init", content)
        self.assertIn("[Install]", content)

def qsr_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(qsr_TestQuadletSecretsRotation)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix sm_) ====
"""Automated unit test suite for MiOS Secure In-Memory Secret Enclave."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "sec"))

from secret_mem import SecretBuffer, SecretEnclave

class sm_TestSecretMem(unittest.TestCase):
    def test_context_manager_lifecycle(self):
        """Test that SecretBuffer holds secret within context and wipes on exit."""
        secret_text = "sk_live_super_secret_token_123456789"
        buf_ref = None

        with SecretEnclave.hold(secret_text) as buf:
            buf_ref = buf
            self.assertFalse(buf.is_wiped)
            self.assertEqual(buf.get_bytes().decode("utf-8"), secret_text)

        # After exiting context, buffer must be wiped
        self.assertTrue(buf_ref.is_wiped)
        with self.assertRaises(ValueError):
            buf_ref.get_bytes()

    def test_direct_memory_zeroization(self):
        """Test that underlying memory bytes are strictly overwritten with 0x00."""
        secret_bytes = b"deterministic_zeroization_test_bytes"
        buf = SecretBuffer(secret_bytes)
        self.assertEqual(buf.get_bytes(), secret_bytes)

        # Trigger manual wipe
        buf.wipe()
        self.assertTrue(buf.is_wiped)

        # Inspect internal C buffer directly
        raw_bytes = bytes(buf._c_buf)
        self.assertEqual(raw_bytes, b"\x00" * len(secret_bytes))

    def test_repr_and_str_redaction(self):
        """Test that secret plaintext never leaks into __str__ or __repr__."""
        sensitive_key = "PRIVATE_KEY_DO_NOT_LEAK_IN_LOGS"
        buf = SecretBuffer(sensitive_key)

        str_rep = str(buf)
        repr_rep = repr(buf)

        self.assertNotIn(sensitive_key, str_rep)
        self.assertNotIn(sensitive_key, repr_rep)
        self.assertIn("REDACTED", str_rep)
        buf.wipe()

    def test_core_dump_leak_verification(self):
        """Test simulation of core dump memory search asserting 0 plaintext occurrences."""
        secret_token = "enclave_isolated_api_bearer_9999"
        buf = SecretBuffer(secret_token)

        # Simulate process memory containing buffer contents
        active_memory = b"process_header_data..." + buf.get_bytes() + b"...process_footer"
        self.assertFalse(SecretEnclave.verify_no_core_leak(secret_token, active_memory))

        # Wipe buffer
        buf.wipe()
        wiped_memory = b"process_header_data..." + bytes(buf._c_buf) + b"...process_footer"
        self.assertTrue(SecretEnclave.verify_no_core_leak(secret_token, wiped_memory))

    def test_enclave_status_flags(self):
        """Test reporting of enclave capabilities and kernel security flags."""
        status = SecretEnclave.get_enclave_status()
        self.assertTrue(status["enclave_ready"])
        self.assertIn("madv_dontdump_flag", status)
        self.assertIn("madv_wipeonfork_flag", status)


# ==== from tests/test-sec.py (prefix slp_) ====
"""Unit and integration test suite for SlsaProvenanceEngine and CLI."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

slp__HERE = os.path.dirname(os.path.abspath(__file__))
slp__ROOT = os.path.normpath(os.path.join(slp__HERE, ".."))
slp__TARGET_PATH = os.path.join(slp__ROOT, "usr", "libexec", "mios", "sec", "slsa_provenance.py")

slp_spec = importlib.util.spec_from_file_location("slsa_provenance", slp__TARGET_PATH)
if slp_spec and slp_spec.loader:
    slsa_provenance = importlib.util.module_from_spec(slp_spec)
    sys.modules[slp_spec.name] = slsa_provenance
    slp_spec.loader.exec_module(slsa_provenance)
else:
    raise ImportError(f"Could not load module from {slp__TARGET_PATH}")

class slp_TestSlsaProvenance(unittest.TestCase):
    """Test suite for SLSA v1 provenance statements, artifact hashing, and DSSE envelope verification."""

    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory(prefix="mios-test-slsa-")

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_compute_artifact_hash_real_file(self):
        test_file = os.path.join(self.temp_dir.name, "sample_build.raw")
        with open(test_file, "wb") as f:
            f.write(b"SAMPLE-BUILD-ARTIFACT-DATA-12345")

        engine = slsa_provenance.SlsaProvenanceEngine(mock=False)
        digest = engine.compute_artifact_hash(test_file)
        self.assertEqual(len(digest), 64)

    def test_generate_statement_schema_compliance(self):
        engine = slsa_provenance.SlsaProvenanceEngine(mock=True)
        stmt = engine.generate_statement(
            artifact_path="build/mios-bootc.raw",
            builder_id="https://github.com/mios-dev/mios/.github/workflows/build-bootc.yml@refs/heads/main",
            source_repo="https://github.com/mios-dev/mios",
            commit_sha="a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
        )

        self.assertEqual(stmt["_type"], "https://in-toto.io/Statement/v1")
        self.assertEqual(stmt["predicateType"], "https://slsa.dev/provenance/v1")
        self.assertEqual(len(stmt["subject"]), 1)
        self.assertEqual(stmt["subject"][0]["name"], "mios-bootc.raw")
        self.assertIn("sha256", stmt["subject"][0]["digest"])

        pred = stmt["predicate"]
        self.assertEqual(pred["buildDefinition"]["buildType"], "https://mios.dev/builds/bootc-bib/v1")
        self.assertEqual(pred["runDetails"]["builder"]["id"], "https://github.com/mios-dev/mios/.github/workflows/build-bootc.yml@refs/heads/main")

    def test_verify_statement_matching_and_mismatching_artifacts(self):
        test_file = os.path.join(self.temp_dir.name, "target_image.img")
        with open(test_file, "wb") as f:
            f.write(b"IMAGE-CONTENT-AAA")

        engine = slsa_provenance.SlsaProvenanceEngine(mock=False)
        stmt = engine.generate_statement(
            artifact_path=test_file,
            builder_id="https://github.com/mios-dev/mios/builder",
            source_repo="https://github.com/mios-dev/mios",
            commit_sha="1111222233334444555566667777888899990000",
        )

        # 1. Match verification
        ver_ok = engine.verify_statement(
            statement=stmt,
            artifact_path=test_file,
            expected_builder="https://github.com/mios-dev/mios/builder",
            expected_source="https://github.com/mios-dev/mios",
        )
        self.assertTrue(ver_ok["valid"])
        self.assertTrue(ver_ok["digest_matched"])

        # 2. Tampered file mismatch
        tampered_file = os.path.join(self.temp_dir.name, "tampered.img")
        with open(tampered_file, "wb") as f:
            f.write(b"TAMPERED-CONTENT-BBB")

        ver_tampered = engine.verify_statement(
            statement=stmt,
            artifact_path=tampered_file,
        )
        self.assertFalse(ver_tampered["valid"])
        self.assertIn("mismatch", ver_tampered["error"])

    def test_sign_and_verify_dsse_envelope(self):
        engine = slsa_provenance.SlsaProvenanceEngine(mock=True)
        stmt = engine.generate_statement("build/mios.raw")
        envelope = engine.sign_envelope(stmt)

        self.assertEqual(envelope["payloadType"], "application/vnd.in-toto+json")
        self.assertIn("payload", envelope)
        self.assertEqual(len(envelope["signatures"]), 1)

        # Verify envelope
        self.assertTrue(engine.verify_envelope(envelope))

    def test_cli_execution_generate(self):
        test_args = [
            "slsa_provenance.py",
            "--generate",
            "--artifact", "build/mios-bootc.raw",
            "--sign",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = slsa_provenance.main()
            self.assertEqual(exit_code, 0)

    def test_cli_execution_verify(self):
        test_args = [
            "slsa_provenance.py",
            "--verify",
            "--artifact", "build/mios-bootc.raw",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = slsa_provenance.main()
            self.assertEqual(exit_code, 0)

def slp_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(slp_TestSlsaProvenance)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ==== from tests/test-sec.py (prefix up_) ====
import os
import sys
import unittest

class TestOwuiCredentialDiagnostics(unittest.TestCase):
    def test_nothing_private_is_logged(self):
        """Neither making, re-aligning nor failing to store the account may name the address, the password or the key."""
        import pwd
        import sqlite3
        marker = "PLANTED-PRIVATE"
        with tempfile.TemporaryDirectory(prefix="mios-owui-privacy-") as folder:
            db, receipt = os.path.join(folder, "webui.db"), os.path.join(folder, "receipt")
            env = {"MIOS_OWUI_DB": db, "MIOS_OWUI_PASSWORD_FILE": receipt, "MIOS_OPERATOR_PASSWORD": marker + "-password",
                   "MIOS_OWUI_API_KEY_FILE": os.path.join(db, "below-a-file")}
            env["MIOS_HOST_TOML"] = os.path.join(folder, "host.toml")
            with open(env["MIOS_HOST_TOML"], "w", encoding="utf-8") as f:
                f.write(f'[identity]\nusername = "{pwd.getpwuid(os.getuid()).pw_name}"\nemail = "{marker}@example.invalid"\n')
            with open(os.path.join(ar__ROOT, "usr/share/mios/mios.toml"), encoding="utf-8") as f:
                config = f.read()

            def sql(script):
                connection = sqlite3.connect(db)
                try:
                    connection.executescript(script)
                finally:
                    connection.close()

            def run(code, message):
                done = run_tool(self, folder, config, "mios-owui-bootstrap-admin", **env)
                self.assertEqual(done.returncode, code, done.stderr)
                self.assertIn(message, done.stderr)
                self.assertNotIn(marker.lower(), (done.stdout + done.stderr).lower())

            sql("CREATE TABLE user(id TEXT, name TEXT, email TEXT, role TEXT, updated_at INTEGER);"
                "CREATE TABLE auth(id TEXT, email TEXT, password TEXT, active INTEGER);"
                "CREATE TABLE api_key(user_id TEXT, key TEXT, created_at INTEGER);")
            run(0, "admin user created")
            sql(f"INSERT INTO api_key SELECT id, '{marker}-key', 1 FROM user;")
            run(0, "api_key export skipped")
            run(0, "reconciled OWUI admin")
            self.assertEqual(os.stat(receipt).st_mode & 0o777, 0o600)
            with open(receipt, encoding="utf-8") as f:
                self.assertNotIn(marker + "-password", f.read())
            sql("DROP TABLE auth;")
            run(1, "failed: ")


class CockpitSelinuxPolicy(unittest.TestCase):
    """Run the shipped loader against owned SELinux tool fixtures, never the host store."""

    def setUp(self):
        from pathlib import Path
        import shutil
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-cockpit-policy-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.state = self.root / "var/selinux"
        self.state.mkdir(parents=True)
        self.share = self.root / "usr/share/mios"
        self.share.mkdir(parents=True)
        self.modules = self.root / "usr/share/selinux/packages/mios"
        self.modules.mkdir(parents=True)
        self.policy = self.modules / "mios_cockpit_proxy.pp"
        self.policy.write_bytes(b"fixture-policy-v1")
        (self.root / "var/.selinux-init-done").touch()
        self.db = self.root / "state.json"
        self.config = dict(ports=[8110, 8120], labels={}, vendor={}, installed=False)
        self.db.write_text(json.dumps(self.config))
        self.events = self.root / "calls.jsonl"
        self.events.touch()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tool = self.bin / "tool"
        tool.write_text("""#!/usr/bin/env python3
import json, os, pathlib, sys
db=pathlib.Path(os.environ['MIOS_POLICY_FIXTURE'])
s=json.loads(db.read_text()); cmd=pathlib.Path(sys.argv[0]).name; a=sys.argv[1:]
with open(os.environ['MIOS_POLICY_CALLS'],'a') as f: f.write(json.dumps([cmd,*a])+'\\n')
def save(): db.write_text(json.dumps(s))
if cmd=='getenforce': print(s.get('mode','Enforcing'))
elif cmd=='logger': pass
elif cmd=='mios-resolver':
 print('MIOS_PORTS_COCKPIT='+str(s['ports'][0]))
 print('MIOS_PORTS_COCKPIT_LINK='+str(s['ports'][1]))
elif cmd=='semodule':
 if a==['-l']:
  if s.get('installed'): print('mios_cockpit_proxy 1.0')
  for m in s.get('modules',[]): print(m)
 elif a and a[0]=='-i':
  if s.get('fail_load'): sys.exit(1)
  names=[pathlib.Path(m).stem for m in a[1:]]
  for m in names:
   if m in s.get('refused',[]):
    sys.exit(f'Failed to resolve allow statement at /var/lib/selinux/targeted/tmp/modules/400/{m}/cil:3\\nsemodule:  Failed!')
  if names==['mios_cockpit_proxy']: s['installed']=True
  else:
   if s.get('locked'): sys.exit('libsemanage.semanage_get_lock: Could not get direct transaction lock')
   s['modules']=sorted({*s.get('modules',[]),*names})
  save()
 else: sys.exit(2)
elif cmd=='semanage':
 if a[:2]==['port','-l']:
  print('SELinux Port Type              Proto    Port Number')
  if '-C' not in a:
   print('unreserved_port_t tcp 1024-65535')
   for p,t in s.get('vendor',{}).items(): print(t+' tcp '+p)
  for p,t in s['labels'].items(): print(t+' tcp '+p)
 elif a[:2]==['port','-a']:
  p=a[-1]; s['add_attempts']=s.get('add_attempts',0)+1; save()
  if p in s['labels'] or s.get('fail_add')==p or s.get('fail_add_number')==s['add_attempts']: sys.exit(1)
  s['labels'][p]=a[a.index('-t')+1]; save()
 elif a[:2]==['port','-d']:
  del s['labels'][a[-1]]; save()
 else: sys.exit(2)
else: sys.exit(2)
""")
        tool.chmod(0o755)
        for name in ("semanage", "semodule", "mios-resolver", "getenforce", "logger"):
            (self.bin / name).symlink_to(tool)
        self.env = dict(os.environ, PATH=str(self.bin) + ":" + os.environ["PATH"],
                        MIOS_VAR_DIR=str(self.root / "var"), MIOS_SHARE_DIR=str(self.share),
                        MIOS_LIBEXEC_DIR=str(self.bin), MIOS_POLICY_FIXTURE=str(self.db),
                        MIOS_POLICY_CALLS=str(self.events))

    def change(self, **values):
        state = json.loads(self.db.read_text())
        state.update(values)
        self.db.write_text(json.dumps(state))

    def run_loader(self, paths_library=None):
        import subprocess
        # Run the unchanged production loader and the real checkout library.
        # Lean CI does not install the overlay into its own /usr. Only this
        # interpreter's exact canonical paths-library request is redirected.
        bridge = r'''
readonly MIOS_FIXTURE_PATHS_LIBRARY="$2"
source() {
    if [[ "$1" == /usr/lib/mios/paths.sh ]]; then
        shift
        builtin source "$MIOS_FIXTURE_PATHS_LIBRARY" "$@"
    else
        builtin source "$@"
    fi
}
source "$1"
'''
        return subprocess.run(
            ["bash", "-c", bridge, "mios-policy-fixture",
             os.path.join(ar__ROOT, "usr/libexec/mios/selinux-init"),
             str(paths_library or os.path.join(ar__ROOT, "usr/lib/mios/paths.sh"))],
            env=self.env, capture_output=True, text=True, timeout=30)

    def test_missing_checkout_paths_library_fails_before_policy_writes(self):
        result = self.run_loader(paths_library=self.root / "absent-paths.sh")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("absent-paths.sh", result.stderr)
        self.assertEqual(self.calls(), [])

    def calls(self):
        return [json.loads(line) for line in self.events.read_text().splitlines()]

    def test_global_sentinel_does_not_skip_proxy_upgrade_and_repeat_is_idempotent(self):
        first = self.run_loader()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(json.loads(self.db.read_text())["labels"],
                         {"8110": "systemd_socket_proxyd_port_t", "8120": "systemd_socket_proxyd_port_t"})
        self.assertTrue((self.state / "mios_cockpit_proxy.sha256").is_file())
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(sum(c[:2] == ["semodule", "-i"] for c in self.calls()), 1)
        self.assertEqual(sum(c[:3] == ["semanage", "port", "-a"] for c in self.calls()), 2)

    def test_matching_hash_does_not_hide_an_uninstalled_module(self):
        self.assertEqual(self.run_loader().returncode, 0)
        self.change(installed=False)
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(sum(c[:2] == ["semodule", "-i"] for c in self.calls()), 2)

    def test_stale_owned_port_changed_by_operator_is_preserved(self):
        self.assertEqual(self.run_loader().returncode, 0)
        self.change(ports=[18110, 18120], labels={"8110": "http_port_t", "8120": "systemd_socket_proxyd_port_t"})
        self.assertEqual(self.run_loader().returncode, 0)
        labels = json.loads(self.db.read_text())["labels"]
        self.assertEqual(labels["8110"], "http_port_t")
        self.assertNotIn("8120", labels)

    def test_invalid_owned_receipt_refuses_before_policy_install(self):
        (self.state / "cockpit-ports").write_text("not-a-port")
        self.assertNotEqual(self.run_loader().returncode, 0)
        self.assertFalse(any(c[:2] == ["semodule", "-i"] for c in self.calls()))

    def test_proxy_units_require_policy_loader_without_legacy_sentinel_gate(self):
        import tomllib
        with open(os.path.join(ar__ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            data = tomllib.load(fh)
        units = data["units"]
        for name in ("mios-cockpit-link.socket", "mios-cockpit-link.service"):
            self.assertIn("mios-selinux-init.service", units[name]["Unit"]["Requires"].split())
            self.assertIn("mios-selinux-init.service", units[name]["Unit"]["After"].split())
        init = units["mios-selinux-init.service"]["Unit"]
        self.assertNotIn("selinux-init-done", init["ConditionPathExists"])
        self.assertIn("systemd-tmpfiles-setup.service", init["After"].split())

    def test_changed_policy_hash_reloads_existing_module(self):
        self.assertEqual(self.run_loader().returncode, 0)
        self.policy.write_bytes(b"fixture-policy-v2")
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(sum(c[:2] == ["semodule", "-i"] for c in self.calls()), 2)

    def test_existing_unowned_proxy_label_is_preserved_on_port_change(self):
        self.change(labels={"8110": "systemd_socket_proxyd_port_t"})
        self.assertEqual(self.run_loader().returncode, 0)
        self.change(ports=[18110, 18120])
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(set(json.loads(self.db.read_text())["labels"]), {"8110", "18110", "18120"})
        self.assertEqual((self.state / "cockpit-ports").read_text().splitlines(), ["18110", "18120"])

    def test_explicit_foreign_range_refuses_before_any_write(self):
        self.change(labels={"8110-8120": "http_port_t"})
        result = self.run_loader()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("explicit local http_port_t", result.stderr)
        self.assertFalse(any(c[:2] == ["semodule", "-i"] or c[:3] == ["semanage", "port", "-a"]
                             for c in self.calls()))

    def test_vendor_foreign_port_is_not_overridden(self):
        self.change(vendor={"8110": "websm_port_t"})
        result = self.run_loader()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("existing websm_port_t", result.stderr)
        self.assertEqual(json.loads(self.db.read_text())["labels"], {})

    def test_failed_module_load_does_not_write_policy_hash_or_port_labels(self):
        self.change(fail_load=True)
        self.assertNotEqual(self.run_loader().returncode, 0)
        self.assertFalse((self.state / "mios_cockpit_proxy.sha256").exists())
        self.assertEqual(json.loads(self.db.read_text())["labels"], {})

    def test_partial_port_add_is_journaled_for_later_owned_cleanup(self):
        # Whichever associative iteration order is used, one successful add remains owned.
        self.change(fail_add_number=2)
        self.assertNotEqual(self.run_loader().returncode, 0)
        state = json.loads(self.db.read_text())
        self.assertEqual(len(state["labels"]), 1)
        self.assertEqual(set((self.state / "cockpit-ports").read_text().splitlines()),
                         set(state["labels"]))
        self.change(fail_add_number=0, ports=[18110, 18120])
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(set(json.loads(self.db.read_text())["labels"]), {"18110", "18120"})

    def test_invalid_resolved_port_refuses_before_any_policy_write(self):
        self.change(ports=["bad", 8120])
        self.assertNotEqual(self.run_loader().returncode, 0)
        self.assertFalse(any(c[:2] == ["semodule", "-i"] for c in self.calls()))

    def module_loads(self):
        """The modules of each semodule transaction, without the Cockpit policy's own."""
        runs = [sorted(os.path.basename(path)[:-len(".pp")] for path in c[2:])
                for c in self.calls() if c[:2] == ["semodule", "-i"]]
        return [names for names in runs if names != ["mios_cockpit_proxy"]]

    def test_staged_modules_load_whenever_the_store_lacks_them(self):
        """A distribution upgrade emptied the store of one Blade and the first-boot marker kept it empty."""
        for name in ("mios_grd", "mios_gdm", "mios_unsupported"):
            (self.modules / f"{name}.pp").write_bytes(b"v1")
        self.change(refused=["mios_unsupported"])
        result = self.run_loader()
        self.assertEqual(result.returncode, 0)
        # One transaction for all, and one more without the module the policy named.
        self.assertEqual(self.module_loads(), [["mios_gdm", "mios_grd", "mios_unsupported"], ["mios_gdm", "mios_grd"]])
        self.assertRegex(result.stderr, r"refuses mios_unsupported: Failed to resolve allow statement")
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(len(self.module_loads()), 2, "nothing changed, yet modules were loaded again")
        self.change(modules=[])  # the upgrade
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(self.module_loads()[2:], [["mios_gdm", "mios_grd"]])
        (self.modules / "mios_grd.pp").write_bytes(b"v2")  # stage 38 re-staged it
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(self.module_loads()[3:], [["mios_grd"]])

    def test_a_held_policy_lock_is_not_a_refusal(self):
        """Recorded as refused, the modules stayed out until the base policy or their bytes changed."""
        (self.modules / "mios_grd.pp").write_bytes(b"v1")
        self.change(locked=True)
        result = self.run_loader()
        self.assertEqual(result.returncode, 0)
        self.assertRegex(result.stderr, r"WARN: modules not loaded.*mios_grd.*transaction lock")
        self.change(locked=False)
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertEqual(self.module_loads(), [["mios_grd"], ["mios_grd"]])

    def test_disabled_selinux_needs_no_proxy_policy(self):
        self.change(mode="Disabled")
        self.policy.unlink()
        self.assertEqual(self.run_loader().returncode, 0)
        self.assertFalse(any(c[0] in ("semanage", "semodule") for c in self.calls()))

    def test_compiled_proxy_module_is_narrow_and_valid(self):
        import re
        import subprocess
        from pathlib import Path
        source = Path(ar__ROOT, "automation/38-selinux.sh").read_text()
        match = re.search(r"MIOS_POLICIES\[cockpit_proxy\]='(.*?)'", source, re.S)
        self.assertIsNotNone(match)
        text = match.group(1)
        self.assertEqual(text.count("allow "), 2)
        self.assertIn("allow init_t systemd_socket_proxyd_t:process2 nnp_transition;", text)
        self.assertIn("allow systemd_socket_proxyd_t websm_port_t:tcp_socket name_connect;", text)
        self.assertNotIn("allow init_t websm_port_t", text)
        self.assertNotIn("connect_any", text)
        import tomllib
        with open(os.path.join(ar__ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            config = tomllib.load(fh)
        self.assertTrue(config["units"]["mios-cockpit-link.service"]["Service"]["NoNewPrivileges"])
        self.assertNotIn("unreserved_port_t", text)
        self.assertNotIn("name_bind", text)
        te = self.root / "mios_cockpit_proxy.te"
        mod = self.root / "mios_cockpit_proxy.mod"
        pp = self.root / "mios_cockpit_proxy.pp"
        te.write_text(text)
        for command in (["checkmodule", "-M", "-m", "-o", str(mod), str(te)],
                        ["semodule_package", "-o", str(pp), "-m", str(mod)]):
            result = subprocess.run(command, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertGreater(pp.stat().st_size, 0)


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    return rc


if __name__ == '__main__':
    sys.exit(main())
