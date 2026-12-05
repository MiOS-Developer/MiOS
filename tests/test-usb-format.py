#!/usr/bin/env python3
# AI-hint: Unit and integration tests for the removable USB partition formatter and for the MiOS-Field image builder (memory test image, the size plan that stops an over-full drive, replacing the MiOS sources on a drive).
# AI-related: usr/libexec/mios/deploy/usb_format.py, installation/field-image.sh, tests/test-mios-xbox-field-media.py, usr/share/mios/mios.toml, https://github.com/mios-dev/mios-bootstrap/blob/main/field/MiOS-Field.sh
"""Unit and integration test suite for UsbFormatEngine and CLI."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from unittest.mock import patch

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_TARGET_PATH = os.path.join(_ROOT, "usr", "libexec", "mios", "deploy", "usb_format.py")

spec = importlib.util.spec_from_file_location("usb_format", _TARGET_PATH)
if spec and spec.loader:
    usb_format = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = usb_format
    spec.loader.exec_module(usb_format)
else:
    raise ImportError(f"Could not load module from {_TARGET_PATH}")

class TestUsbFormat(unittest.TestCase):
    """Test suite for USB probing, removable safety verification, partition geometry, and CLI."""

    def test_probe_device_mock(self):
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", mock=True)
        dev = engine.probe_device()
        self.assertEqual(dev.device_path, "/dev/sdb")
        self.assertTrue(dev.is_removable)
        self.assertEqual(dev.bus_type, "usb")
        self.assertEqual(dev.size_gb, 32.0)

    def test_validate_safety_removable_drive_passes(self):
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", mock=True)
        dev = engine.probe_device()
        safe, reason = engine.validate_safety(dev)
        self.assertTrue(safe)
        self.assertIsNone(reason)

    def test_validate_safety_system_drive_rejected_without_force(self):
        engine = usb_format.UsbFormatEngine(target_dev="/dev/nvme0n1", force=False, mock=True)
        # Create non-removable mock device simulating system NVMe
        sys_dev = usb_format.DeviceInfo(
            device_path="/dev/nvme0n1",
            model="System NVMe Drive",
            size_bytes=1000 * 1024 * 1024 * 1024,
            size_gb=1000.0,
            is_removable=False,
            bus_type="nvme",
        )
        safe, reason = engine.validate_safety(sys_dev)
        self.assertFalse(safe)
        self.assertIn("Refusing to format potential system disk", reason)

    def test_plan_layout_geometry_and_guids(self):
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", repo_size_mb=2048, mock=True)
        dev = engine.probe_device()
        layout = engine.plan_layout(dev)

        self.assertEqual(len(layout), 2)

        # Partition 1: EFI / Repo
        repo_part = layout[0]
        self.assertEqual(repo_part.name, "MiOS-Repo")
        self.assertEqual(repo_part.filesystem, "vfat")
        self.assertEqual(repo_part.type_guid, usb_format.ESP_GUID)
        self.assertTrue(repo_part.bootable)
        self.assertEqual(repo_part.start_sector, 2048)  # 1MB alignment

        # Partition 2: Data
        data_part = layout[1]
        self.assertEqual(data_part.name, "MiOS-Data")
        self.assertEqual(data_part.filesystem, "exfat")
        self.assertEqual(data_part.type_guid, usb_format.BASIC_DATA_GUID)
        self.assertFalse(data_part.bootable)
        self.assertGreater(data_part.start_sector, repo_part.end_sector)

    def test_run_mock_execution(self):
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", mock=True)
        res = engine.run()
        self.assertEqual(res["status"], "success")
        self.assertEqual(len(res["layout"]), 2)
        self.assertGreaterEqual(len(res["commands_planned"]), 4)

    def test_cli_execution_mock_json(self):
        test_args = [
            "usb_format.py",
            "--target-dev", "/dev/sdb",
            "--repo-size-mb", "2048",
            "--label-repo", "MiOS-Repo",
            "--label-data", "MiOS-Data",
            "--fs-data", "exfat",
            "--mock",
            "--json",
        ]
        with patch.object(sys, "argv", test_args):
            exit_code = usb_format.main()
            self.assertEqual(exit_code, 0)

FIELD_IMAGE = os.path.join(_ROOT, "installation", "field-image.sh")
EFI_PROGRAM = "/usr/lib/systemd/boot/efi/systemd-bootx64.efi"
TOOLS = ("curl", "git", "jq", "mcopy", "mformat", "mkfs.vfat", "openssl", "sbsign", "sbverify", "sfdisk", "unzip")


@unittest.skipUnless(all(shutil.which(c, path=os.environ["PATH"] + ":/usr/sbin") for c in TOOLS), "image tools missing")
class TestFieldImage(unittest.TestCase):
    """installation/field-image.sh, against a publisher and repositories made here (no network)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        self.env = dict(os.environ, HOME=self.path("home"), MIOS_FIELD_CACHE=self.path("cache"), MIOS_NO_COLOR="1",
                        GIT_CONFIG_GLOBAL="/dev/null", GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t",
                        GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)

    def run_cmd(self, *cmd, check=True, **env):
        r = subprocess.run(cmd, capture_output=True, text=True, env={**self.env, **env}, check=False)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def write(self, text, *parts):
        os.makedirs(os.path.dirname(self.path(*parts)), exist_ok=True)
        with open(self.path(*parts), "w", encoding="utf-8") as fh:
            fh.write(text)

    def key(self, name):
        self.run_cmd("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={name}",
                     "-keyout", self.path(name + ".key"), "-out", self.path(name + ".pem"))
        self.run_cmd("openssl", "x509", "-in", self.path(name + ".pem"), "-outform", "der", "-out", self.path(name + ".cer"))

    def publish(self, signer, sha256=None):
        """A memory test release signed by `signer`; the settings trust the key `good`."""
        os.makedirs(self.path("site", "v1.0"), exist_ok=True)
        self.run_cmd("sbsign", "--key", self.path(signer + ".key"), "--cert", self.path(signer + ".pem"),
                     "--output", self.path("signed.efi"), EFI_PROGRAM)
        archive = self.path("site", "v1.0", "mt86plus_1.0.binaries.zip")
        with zipfile.ZipFile(archive, "w") as z:
            z.write(self.path("signed.efi"), "mt86p_10_x86_64")
        digest = {f: hashlib.sha256(open(f, "rb").read()).hexdigest() for f in (archive, self.path("good.cer"))}
        self.write(f"""[field.memtest]
version = "1.0"
url = "file://{self.path('site')}"
sha256 = "{sha256 or digest[archive]}"
ca_url = "file://{self.path('good.cer')}"
ca_sha256 = "{digest[self.path('good.cer')]}"
""", "home", ".config", "mios", "mios.toml")

    @unittest.skipUnless(os.path.exists(EFI_PROGRAM), "no EFI program to sign")
    def test_memory_test_image_starts_with_uefi(self):
        self.key("good")
        self.publish("good")
        self.write("steps", "README.TXT")
        self.run_cmd("bash", FIELD_IMAGE, "memtest", self.path("m.img"), self.path("README.TXT"))
        table = json.loads(self.run_cmd("sfdisk", "-J", self.path("m.img")).stdout)["partitiontable"]
        # Memtest86+ saves reports only to a FAT partition that is not an EFI system partition.
        self.assertEqual([(p["start"], p["type"]) for p in table["partitions"]], [(2048, "c")])
        part = self.path("m.img") + "@@1M"
        self.run_cmd("mcopy", "-n", "-i", part, "::/EFI/BOOT/BOOTX64.EFI", "::/README.TXT", self.path("home"))
        with open(self.path("home", "BOOTX64.EFI"), "rb") as a, open(self.path("signed.efi"), "rb") as b:
            self.assertEqual(a.read(), b.read())

    @unittest.skipUnless(os.path.exists(EFI_PROGRAM), "no EFI program to sign")
    def test_memory_test_refuses_a_wrong_checksum_or_signature(self):
        self.key("good")
        self.key("other")
        for signer, sha256, words in (("good", "0" * 64, "wrong checksum"), ("other", None, "signature is not valid")):
            with self.subTest(words):
                self.publish(signer, sha256)
                r = self.run_cmd("bash", FIELD_IMAGE, "memtest", self.path("m.img"), check=False)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn(words, r.stderr)
                self.assertFalse(os.path.exists(self.path("m.img")))

    @unittest.skipUnless(os.path.exists(EFI_PROGRAM), "no EFI program to sign")
    def test_build_stops_before_the_image_when_the_drive_would_be_too_full(self):
        self.key("good")
        self.publish("good")
        with open(self.path("start.iso"), "wb") as fh:
            fh.write(b"\0" * 3_000_000)
        with open(self.path("start.iso"), "rb") as fh:
            sha = hashlib.sha256(fh.read()).hexdigest()
        # 2048 MB for MiOS, 32 MB Ventoy, 1 MB before the first partition: 4 MB are left, and
        # the start entry (3 MB), the memory test and the free space for reports need more.
        self.write(f"""[field.repo_partition]
label = "MiOS-Repo"
[field.image]
size_mb = 2085
repo_mb = 2048
label = "MiOS-Field"
[field.image.files.start]
path = "Live_Operating_Systems/Start.iso"
url = "file://{self.path('start.iso')}"
sha256 = "{sha}"
size_mb = 3
title = "Start"
[field.toolkit]
budget_mb = 10
reserve_mb = 1
readme = "Toolkit.txt"
title = "Toolkit"
[field.toolkit.winpe]
built = false
reason = "not here"
""", "mios", "usr", "share", "mios", "mios.toml")
        r = self.run_cmd("bash", FIELD_IMAGE, "build", self.path("drive.img"), check=False, MIOS_ROOT=self.path("mios"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("the drive needs", r.stderr)
        self.assertIn("Live_Operating_Systems/Start.iso", r.stderr, "the plan names what goes on the drive")
        self.assertFalse(os.path.exists(self.path("drive.img")), "the image was made although it does not fit")

    def repo(self, name, files):
        self.run_cmd("git", "init", "-q", "-b", "work", self.path(name))
        for file, text in files.items():
            self.write(text, name, file)
        self.run_cmd("git", "-C", self.path(name), "add", "-A")
        self.run_cmd("git", "-C", self.path(name), "commit", "-q", "-m", "x")
        return self.run_cmd("git", "-C", self.path(name), "rev-parse", "HEAD").stdout.strip()

    def test_mios_on_the_drive_is_replaced_and_installed_from_the_drive(self):
        url = "https://github.com/example-org/MiOS.git"
        boot = {"installation/mios-install.sh": 'BOOTSTRAP_REPO="https://github.com/example-org/mios-bootstrap.git"\n'}
        self.repo("boot", boot)
        img = self.path("drive.img")
        self.run_cmd("truncate", "-s", "80M", img)
        subprocess.run(["sfdisk", "-q", img], input='label: gpt\nstart=2048, size=8192\nstart=10240, size=143360, name="MiOS-Repo"\n',
                       text=True, check=True)
        self.run_cmd("mformat", "-i", img + "@@5M", "-F", "-T", "143360", "-h", "64", "-s", "32", "::")
        self.write("old Fedora Server step", "install-mios.sh")
        self.run_cmd("mcopy", "-i", img + "@@5M", self.path("install-mios.sh"), "::/")
        for text in ("one", "two"):
            head = self.repo("mios", {"usr/share/mios/mios.toml": f'mios_repo = "{url}"\n', "a": text})
            self.run_cmd("bash", FIELD_IMAGE, "mios", img, self.path("mios"), self.path("boot"))
        os.makedirs(self.path("stick"))
        self.run_cmd("mcopy", "-s", "-n", "-i", img + "@@5M", "::/repos", "::/gitconfig", "::/RELEASE.txt", self.path("stick"))
        # MiOS installs from its own ISO now: the Fedora Server step is gone, also from older drives.
        self.assertNotIn("INSTALL-MIOS", self.run_cmd("mdir", "-i", img + "@@5M", "::/").stdout.upper())
        packs = os.listdir(self.path("stick", "repos", "MiOS.git", "objects", "pack"))
        self.assertEqual(len([p for p in packs if p.endswith(".pack")]), 1, "the old release is still on the drive")
        # What a copy of the volume at the gitconfig's place answers: the published address, from the drive.
        with open(self.path("stick", "gitconfig"), encoding="utf-8") as fh:
            self.write(fh.read().replace("/root/mios-field-drive", self.path("stick")), "gitconfig")
        self.run_cmd("bash", "-c", '. "$1"; mios_root_merge "$2" "$3" main', "_", os.path.join(_ROOT, "installation", "mios-common.sh"),
                     self.path("root"), url, GIT_CONFIG_SYSTEM=self.path("gitconfig"))
        self.assertEqual(self.run_cmd("git", "-C", self.path("root"), "rev-parse", "HEAD").stdout.strip(), head)
        self.assertEqual(self.run_cmd("git", "-C", self.path("root"), "remote", "get-url", "origin").stdout.strip(), url)
        with open(self.path("root", "a"), encoding="utf-8") as fh:
            self.assertEqual(fh.read(), "two")

    def plan(self, rescue_mib):
        self.write('[field.image]\nsize_mb = 64\nrepo_mb = 8\nreserve_mb = 8\n', "home", ".config", "mios", "mios.toml")
        os.makedirs(self.path("cache", "files"), exist_ok=True)
        self.run_cmd("truncate", "-s", f"{rescue_mib}M", self.path("cache", "files", "systemrescue"))
        return self.run_cmd("bash", FIELD_IMAGE, "plan", check=False)

    def test_plan_keeps_room_for_reports(self):
        # 64 MiB drive: 8 MiB MiOS-Repo, 32 MiB Ventoy, 1 MiB table: the files' volume holds 22 MiB,
        # 21 of them after NTFS's own share.
        r = self.plan(10)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("Live_Operating_Systems/MiOS.iso", r.stdout)
        self.assertIn("(not made yet)", r.stdout)
        self.assertIn("11 MiB stay free (at least 8 MiB)", r.stdout)
        r = self.plan(16)
        self.assertNotEqual(r.returncode, 0, "a drive without room for reports was accepted")
        self.assertIn("5 MiB stay free (at least 8 MiB)", r.stdout)

    def test_mios_xbox_is_a_start_entry_made_by_field_image(self):
        import tomllib
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as fh:
            files = tomllib.load(fh)["field"]["image"]["files"]
        commands = self.run_cmd("bash", FIELD_IMAGE, "--help").stdout
        built = {n: f["build"] for n, f in files.items() if "build" in f}
        self.assertEqual(built.get("mios_xbox"), "xbox")
        for name, build in built.items():
            self.assertIn(f"\n  {build} ", commands, f"[field.image.files.{name}].build names no command")
            self.assertNotIn("url", files[name])
        self.assertEqual(files["mios_xbox"]["path"], "Live_Operating_Systems/MiOS-Xbox.iso")
        r = self.run_cmd("bash", FIELD_IMAGE, "xbox", check=False)
        self.assertEqual(r.returncode, 2)

    def test_mios_refuses_a_folder_that_is_not_the_drive(self):
        self.repo("boot", {"a": "x"})
        self.repo("mios", {"usr/share/mios/mios.toml": "x\n"})
        r = self.run_cmd("bash", FIELD_IMAGE, "mios", self.path("mios"), self.path("mios"), self.path("boot"), check=False)
        self.assertIn("is not the MiOS-Repo volume", r.stderr)
        self.assertFalse(os.path.exists(self.path("mios", "install-mios.sh")))


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1

if __name__ == "__main__":
    sys.exit(main())
