#!/usr/bin/env python3
# AI-hint: Checks the VM side of the MiOS-Xbox build in the tree and on the host: the shipped domain templates use the 4M Secure Boot firmware in qcow2 format, a TPM 2.0 emulator and a UTC clock with the Hyper-V timer; the firmware package holds those files; the swtpm CA directory has the owner and mode of its package. The image gate and the answer file are tested in the Rust crate (tools/native/mios-install, module xbox).
# AI-related: usr/libexec/mios/Xbox-AutoEnroll.xml, usr/libexec/mios/Xbox-Final-NoAutoSelect.xml, tools/win11-secureboot-template.xml, usr/lib/tmpfiles.d/50-mios.conf, tools/ci-suites.py
"""Run: python3 -I tests/test-xbox-r3-regression.py -v"""

import json
import os
import re
import shutil
import subprocess
import sys
import unittest
import xml.etree.ElementTree as ET

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TEMPLATES = ("usr/libexec/mios/Xbox-AutoEnroll.xml", "usr/libexec/mios/Xbox-Final-NoAutoSelect.xml",
             "tools/win11-secureboot-template.xml")
CODE = "/usr/share/edk2/ovmf/OVMF_CODE_4M.secboot.qcow2"
VARS = "/usr/share/edk2/ovmf/OVMF_VARS_4M.secboot.qcow2"


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


def domain_errors(text):
    """The settings of a domain that differ from what the MiOS-Xbox VM needs, by name."""
    root = ET.fromstring(text)

    def attr(path, name):
        el = root.find(path)
        return None if el is None else el.get(name)
    loader = root.find("os/loader")
    timer = "clock/timer[@name='hypervclock']"
    want = {
        "loader": (None if loader is None else (loader.text or "").strip(), CODE),
        "loader format": (attr("os/loader", "format"), "qcow2"),
        "loader secure": (attr("os/loader", "secure"), "yes"),
        "loader readonly": (attr("os/loader", "readonly"), "yes"),
        "nvram template": (attr("os/nvram", "template"), VARS),
        "nvram templateFormat": (attr("os/nvram", "templateFormat"), "qcow2"),
        "nvram format": (attr("os/nvram", "format"), "qcow2"),
        "tpm model": (attr("devices/tpm", "model"), "tpm-crb"),
        "tpm type": (attr("devices/tpm/backend", "type"), "emulator"),
        "tpm version": (attr("devices/tpm/backend", "version"), "2.0"),
        "clock offset": (attr("clock", "offset"), "utc"),
        "hypervclock": (attr(timer, "present"), "yes"),
    }
    return {name for name, (got, wanted) in want.items() if got != wanted}


def swtpm_row(text):
    rows = [ln.split() for ln in text.splitlines() if ln.split()[1:2] == ["/var/lib/swtpm-localca"]]
    return [row[:1] + row[2:5] for row in rows]


class TestDomain(unittest.TestCase):
    def test_templates_have_the_firmware_tpm_and_clock(self):
        for rel in TEMPLATES:
            with self.subTest(rel):
                self.assertEqual(domain_errors(read(rel)), set())

    def test_each_wrong_setting_is_named(self):
        good = read(TEMPLATES[0])
        raw = lambda text: re.sub(r"(?<=[fF]ormat=)(['\"])qcow2\1", "'raw'", text)
        formats = {"loader format", "nvram templateFormat", "nvram format"}
        paths = {"loader", "nvram template"}
        for name, bad, want in (
            ("2M raw firmware", raw(good.replace("_4M.secboot.qcow2", ".secboot.fd")), formats | paths),
            ("4M firmware declared raw", raw(good), formats),
            ("edk2/x64 does not exist", good.replace("/edk2/ovmf/", "/edk2/x64/"), paths),
            ("no TPM", re.sub(r"(?s)<tpm.*?</tpm>", "", good), {"tpm model", "tpm type", "tpm version"}),
            ("TPM 1.2", re.sub(r"(?s)<tpm.*?</tpm>", "<tpm model='tpm-tis'><backend type='emulator' version='1.2'/></tpm>", good),
             {"tpm model", "tpm version"}),
            ("local time, no timer", re.sub(r"(?s)<clock.*?</clock>", "<clock offset='localtime'/>", good),
             {"clock offset", "hypervclock"}),
        ):
            with self.subTest(name):
                self.assertEqual(domain_errors(bad), want)


class TestHost(unittest.TestCase):
    def test_lean_ci_provisions_the_real_firmware_package(self):
        """The CI image must install the firmware that the next two tests read."""
        r = subprocess.run([sys.executable, os.path.join(ROOT, "tools", "ci-suites.py"), "--dnf-packages"],
                           cwd=ROOT, capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("edk2-ovmf", r.stdout.split())

    def test_host_firmware_files_exist_and_format(self):
        for path, size in ((CODE, 3_000_000), (VARS, 500_000)):
            self.assertTrue(os.path.isfile(path), f"{path} is missing (install edk2-ovmf)")
            with open(path, "rb") as fh:
                self.assertEqual(fh.read(4), b"QFI\xfb", path)
            self.assertGreater(os.path.getsize(path), size, path)

    def test_qemu_firmware_descriptor_prioritizes_4m_qcow2(self):
        path = "/usr/share/qemu/firmware/30-edk2-ovmf-4m-qcow2-x64-sb-enrolled.json"
        self.assertTrue(os.path.isfile(path), f"{path} is missing (install edk2-ovmf)")
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
        for part, firmware in (("executable", CODE), ("nvram-template", VARS)):
            self.assertEqual(data["mapping"][part], {"filename": firmware, "format": "qcow2"})
        self.assertLessEqual({"secure-boot", "enrolled-keys"}, set(data["features"]))

    def test_swtpm_ca_directory_matches_its_package(self):
        self.assertEqual(swtpm_row(read("usr/lib/tmpfiles.d/50-mios.conf")), [["d", "0750", "tss", "root"]])
        self.assertEqual(swtpm_row("d /var/lib/swtpm-localca 0755 root root -\n"), [["d", "0755", "root", "root"]])
        if shutil.which("rpm"):
            r = subprocess.run(["rpm", "-qlv", "swtpm-tools"], capture_output=True, text=True)
            rows = [ln.split() for ln in r.stdout.splitlines() if ln.endswith(" /var/lib/swtpm-localca")]
            for row in rows if r.returncode == 0 else []:
                self.assertEqual((row[0], row[2], row[3]), ("drwxr-x---", "tss", "root"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
