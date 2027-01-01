#!/usr/bin/env python3
# AI-hint: Two-sided verification tests for the non-key-exposing Android/TV per-device release-signing hook wrapper (tools/mios-portal-app/mios-apk-sign-verify.sh) using synthetic test-only fixtures.
# AI-related: tools/mios-portal-app/mios-apk-sign-verify.sh, tools/mios-portal-app/app/build.gradle

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WRAPPER = ROOT / "tools/mios-portal-app/mios-apk-sign-verify.sh"

GOOD_SHA = "5147809e56e2824a000000000000000000000000000000000000000000000001"
BAD_SHA = "8c3c98a46da89b946afeed586be93fe23af398d93c70cbf5d8d5f690c1ff20d0"


class AndroidSignerHookTests(unittest.TestCase):
    def _write_script(self, path: Path, body: str) -> str:
        path.write_text(body, encoding="utf-8")
        return f"sh {path}"

    def test_positive_matching_signer_verifies_and_allows_scoped_install(self):
        with tempfile.TemporaryDirectory(prefix="mios-signer-pos-") as tmp:
            d = Path(tmp)
            in_apk = d / "unsigned.apk"
            out_apk = d / "signed.apk"
            adb_log = d / "adb.log"
            in_apk.write_bytes(b"PK\x03\x04dummy-apk")

            hook = self._write_script(
                d / "hook.sh",
                '#!/bin/sh\ncp "$2" "$3"\n',
            )
            fake_apksigner = self._write_script(
                d / "apksigner.sh",
                f'#!/bin/sh\necho "Signer #1 certificate SHA-256 digest: {GOOD_SHA}"\n',
            )
            fake_adb = self._write_script(
                d / "adb.sh",
                f'#!/bin/sh\necho "$@" >> "{adb_log}"\necho "Success"\n',
            )
            env = dict(os.environ, MIOS_APKSIGNER=fake_apksigner, MIOS_ADB=fake_adb)
            r = subprocess.run(
                [
                    "bash",
                    str(WRAPPER),
                    "--target",
                    "pixel",
                    "--apk",
                    str(in_apk),
                    "--out",
                    str(out_apk),
                    "--expected-sha256",
                    GOOD_SHA,
                    "--signer-hook",
                    hook,
                    "--adb-serial",
                    "TEST-PIXEL:5555",
                    "--install",
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn(f"state=verified target=pixel apk={out_apk} sha256={GOOD_SHA}", r.stdout)
            self.assertIn("state=installed target=pixel serial=TEST-PIXEL:5555", r.stdout)
            self.assertIn("-s TEST-PIXEL:5555 install -r", adb_log.read_text(encoding="utf-8"))

    def test_negative_mismatched_signer_fails_closed_and_never_installs(self):
        with tempfile.TemporaryDirectory(prefix="mios-signer-neg-") as tmp:
            d = Path(tmp)
            in_apk = d / "debug.apk"
            adb_log = d / "adb.log"
            in_apk.write_bytes(b"PK\x03\x04dummy-debug-apk")

            fake_apksigner = self._write_script(
                d / "apksigner.sh",
                f'#!/bin/sh\necho "Signer #1 certificate SHA-256 digest: {BAD_SHA}"\n',
            )
            fake_adb = self._write_script(
                d / "adb.sh",
                f'#!/bin/sh\necho "$@" >> "{adb_log}"\n',
            )
            env = dict(os.environ, MIOS_APKSIGNER=fake_apksigner, MIOS_ADB=fake_adb)
            r = subprocess.run(
                [
                    "bash",
                    str(WRAPPER),
                    "--target",
                    "tv",
                    "--apk",
                    str(in_apk),
                    "--expected-sha256",
                    GOOD_SHA,
                    "--verify-only",
                    "--adb-serial",
                    "TEST-TV:5555",
                    "--install",
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
            self.assertIn("FAIL-CLOSED signer mismatch", r.stderr)
            self.assertFalse(adb_log.exists(), "adb install must never run on signer mismatch")

    def test_negative_invalid_args_fail_closed(self):
        r1 = subprocess.run(
            ["bash", str(WRAPPER), "--target", "pixel", "--apk", str(WRAPPER), "--expected-sha256", "not-a-sha"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r1.returncode, 64)
        r2 = subprocess.run(
            ["bash", str(WRAPPER), "--target", "pixel", "--apk", str(WRAPPER), "--expected-sha256", GOOD_SHA],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r2.returncode, 64)


if __name__ == "__main__":
    unittest.main()
