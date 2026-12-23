#!/usr/bin/env python3
"""PS5 kernel provider provenance: digest pin, signed RPMs, nfacct admission."""
import os
import re
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.environ.get("MIOS_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PS5 = os.path.join(ROOT, "usr/libexec/mios/ps5/mios-ps5")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
CONTAINERFILE = os.path.join(ROOT, "Containerfile.ps5")
JUSTFILE = os.path.join(ROOT, "Justfile")
DOC = os.path.join(ROOT, "usr/share/doc/mios/ps5.md")
PLAN = os.path.join(ROOT, "usr/share/doc/mios/ps5-kernel-signed-build.md")

with open(PS5, encoding="utf-8") as fh:
    SRC = fh.read()
SIGNED_FN = re.search(r"^kernel_rpm_signed\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)
REQUIRE_FN = re.search(r"^kernel_require_signed_rpms\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)
CFG_FN = re.search(r"^cfg\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)


def ps5_table():
    with open(TOML, "rb") as fh:
        return tomllib.load(fh)["ps5"]


class Provenance(unittest.TestCase):
    def test_ssot_pins_exact_digest_and_source_revision(self):
        ps5 = ps5_table()
        self.assertEqual(ps5["kernel_image"], "ghcr.io/psboot-dev/ps5-kernel:7.3.3")
        self.assertNotIn(":latest", ps5["kernel_image"])
        self.assertRegex(ps5["kernel_digest"], r"^sha256:[0-9a-f]{64}$")
        self.assertEqual(
            ps5["kernel_digest"],
            "sha256:74af8783afd26b0dc3eb5fc3548012d7f25276f15d7272ca91c3d5faa9ab482b",
        )
        self.assertEqual(ps5["kernel_source_revision"], "7c88fd94d052c3736b816c3573df01686bdbed15")
        self.assertIs(ps5["kernel_require_signature"], True)

    def test_containerfile_and_justfile_use_the_ssot_pin(self):
        ps5 = ps5_table()
        with open(CONTAINERFILE, encoding="utf-8") as fh:
            container = fh.read()
        with open(JUSTFILE, encoding="utf-8") as fh:
            just = fh.read()
        self.assertIn(f'ARG KERNEL_IMAGE={ps5["kernel_image"]}', container)
        self.assertIn('_get kernel_digest', just)
        self.assertIn('KERNEL_IMAGE="$_kimg"', just)
        self.assertIn('"${_kimg}@${_kdig}"', just)

    def test_docs_record_unsigned_incompatible_provider(self):
        with open(DOC, encoding="utf-8") as fh:
            doc = fh.read()
        self.assertIn("CONFIG_NETFILTER_XT_MATCH_NFACCT", doc)
        self.assertIn("sha256:74af8783afd26b0dc3eb5fc3548012d7f25276f15d7272ca91c3d5faa9ab482b", doc)
        self.assertIn("kernel_require_signature", doc)
        self.assertIn("unsigned", doc)
        self.assertIn("ps5-kernel-signed-build.md", doc)

    def test_signed_build_plan_pins_official_source_and_mios_signer(self):
        with open(PLAN, encoding="utf-8") as fh:
            plan = fh.read()
        self.assertIn("7c88fd94d052c3736b816c3573df01686bdbed15", plan)
        self.assertIn("d50d994bffa3c7c6db2d8bc4c5f0c55e3f46b0cd", plan)
        self.assertIn("768f934b42dad9319cfcd14a4a8c25599d9e7488", plan)
        self.assertIn("1059b15f6b53ab4b91ee1a835a9d34160771b034", plan)
        self.assertIn("CONFIG_NETFILTER_XT_MATCH_NFACCT=m", plan)
        self.assertIn("844025365BF3724240DAC2D623B0B6F5892063CF", plan)
        self.assertIn("mios_rpm_signing_key", plan)
        self.assertIn("Never transplant the private signing key", plan)
        self.assertIn("HOLD", plan)
        self.assertIn("sha256:74af8783afd26b0dc3eb5fc3548012d7f25276f15d7272ca91c3d5faa9ab482b", plan)

    def test_image_build_checks_signatures_before_dnf_install(self):
        self.assertLess(SRC.index("kernel_require_signed_rpms \"$rpms\""),
                        SRC.index('install --allowerasing "$rpms"/*.rpm'))
        self.assertLess(SRC.index('kernel_require_cluster_netfilter "$kver"'),
                        SRC.index("DRACUT_NO_XATTR=1 dracut"))

    def _signed(self, rpm_qf, stub_dir):
        env = {**os.environ, "PATH": stub_dir + os.pathsep + os.environ.get("PATH", "")}
        script = (
            "rpm() { case \"$*\" in *RSAHEADER*) printf '%s\\n' \"$RSA\" ;; "
            "*SIGPGP*) printf '%s\\n' \"$PGP\" ;; esac; }\n"
            + SIGNED_FN
            + 'kernel_rpm_signed "$1"'
        )
        return subprocess.run(
            ["bash", "-euo", "pipefail", "-c", script, "_", "pkg.rpm"],
            env={**env, "RSA": rpm_qf[0], "PGP": rpm_qf[1]},
            check=False,
        ).returncode == 0

    def test_unsigned_and_none_headers_are_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertFalse(self._signed(("(none)", "(none)"), d))
            self.assertFalse(self._signed(("", ""), d))
            self.assertTrue(self._signed(
                ("RSA/SHA256, Sun Dec  6 15:33:52 2026, Key ID 655a4b02f577861e", "(none)"), d))

    def test_require_signed_rpms_fails_closed_on_unsigned_fixture(self):
        with tempfile.TemporaryDirectory() as d:
            rpm_dir = os.path.join(d, "rpm")
            os.makedirs(rpm_dir)
            open(os.path.join(rpm_dir, "kernel-ps5-core.rpm"), "w").close()
            stub = os.path.join(d, "bin")
            os.makedirs(stub)
            rpm = os.path.join(stub, "rpm")
            with open(rpm, "w", encoding="utf-8") as fh:
                fh.write("#!/bin/sh\nprintf '(none)\\n'\n")
            os.chmod(rpm, 0o755)
            script = (
                'die() { echo "$*" >&2; exit 1; }\n'
                'log() { echo "$*" >&2; }\n'
                + CFG_FN + SIGNED_FN + REQUIRE_FN
                + 'kernel_require_signed_rpms "$1"'
            )
            result = subprocess.run(
                ["bash", "-euo", "pipefail", "-c", script, "_", rpm_dir],
                env={**os.environ, "PATH": stub + os.pathsep + os.environ.get("PATH", ""),
                     "MIOS_PS5_KERNEL_REQUIRE_SIGNATURE": "true"},
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unsigned", result.stderr)


if __name__ == "__main__":
    unittest.main()
