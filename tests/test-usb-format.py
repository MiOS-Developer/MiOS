#!/usr/bin/env python3
# AI-hint: Unit and integration tests for the removable USB partition formatter and for the MiOS-Field image builder (memory test image, replacing the MiOS on a drive).
# AI-related: usr/libexec/mios/deploy/usb_format.py, installation/field-image.sh, usr/share/mios/mios.toml, https://github.com/mios-dev/mios-bootstrap/blob/main/field/MiOS-Field.sh
"""Unit and integration test suite for UsbFormatEngine and CLI."""

from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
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
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", repo_size_mb=2048, mock=True, min_data_disk_gb=0)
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
        engine = usb_format.UsbFormatEngine(target_dev="/dev/sdb", mock=True, min_data_disk_gb=32)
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

    def test_mios_data_created_on_512gb_disk_and_skipped_on_small_disk(self):
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as fh:
            ssot = tomllib.load(fh)
        min_gb = int(ssot["field"]["data_partition"]["min_disk_gb"])
        self.assertGreaterEqual(min_gb, 512)

        engine = usb_format.UsbFormatEngine(
            target_dev="/dev/sdb",
            repo_size_mb=2048,
            mock=True,
        )

        # Positive control: 512 GB disk creates both MiOS-Repo and MiOS-Data.
        large_dev = usb_format.DeviceInfo(
            device_path="/dev/sdb",
            model="Large USB SSD",
            size_bytes=min_gb * 1024 * 1024 * 1024,
            size_gb=float(min_gb),
            is_removable=True,
            bus_type="usb",
        )
        large_layout = engine.plan_layout(large_dev)
        self.assertEqual([p.name for p in large_layout], ["MiOS-Repo", "MiOS-Data"])
        large_res = engine.execute_format(large_dev, large_layout)
        self.assertFalse(large_res["data_partition_skipped"])
        self.assertTrue(any("mkfs.exfat" in c for c in large_res["commands_planned"]))

        # Probe rounds size_gb for display, including disks one sector short.
        large_dev.size_bytes -= usb_format.SECTOR_SIZE
        self.assertEqual(len(engine.plan_layout(large_dev)), 1)

        # Negative control: smaller disk (64 GB < min_disk_gb) skips MiOS-Data.
        small_dev = usb_format.DeviceInfo(
            device_path="/dev/sdb",
            model="Small USB Stick",
            size_bytes=64 * 1024 * 1024 * 1024,
            size_gb=64.0,
            is_removable=True,
            bus_type="usb",
        )
        small_layout = engine.plan_layout(small_dev)
        self.assertEqual([p.name for p in small_layout], ["MiOS-Repo"])
        small_res = engine.execute_format(small_dev, small_layout)
        self.assertTrue(small_res["data_partition_skipped"])
        self.assertEqual(small_res["commands_executed"], [])
        self.assertNotIn("-n 2:", small_res["commands_planned"][1])
        self.assertIn("-h 1 ", small_res["commands_planned"][1])
        self.assertFalse(any("mkfs.exfat" in c or "mkfs.ext4" in c for c in small_res["commands_planned"]))

FIELD_IMAGE = os.path.join(_ROOT, "installation", "field-image.sh")
EFI_PROGRAM = "/usr/lib/systemd/boot/efi/systemd-bootx64.efi"
TOOLS = ("curl", "git", "jq", "mcopy", "mformat", "mkfs.vfat", "openssl", "sbsign", "sbverify", "sfdisk", "unzip")


class TestFieldImageFetch(unittest.TestCase):
    def test_source_failures_report_url_and_expected_digest(self):
        with open(FIELD_IMAGE, encoding="utf-8") as source:
            fetch = re.search(r"(?ms)^fetch\(\) \{.*?^\}", source.read())
        self.assertIsNotNone(fetch)
        script = r"""
die() { printf '%s\n' "$*" >&2; exit 1; }
log_info() { :; }
curl() {
    if [[ "$scenario" == unreachable ]]; then return 22; fi
    if [[ "$scenario" == cached ]]; then die 'unexpected download'; fi
    while [[ "$1" != -o ]]; do shift; done
    printf 'wrong payload' > "$2"
}
scenario="$1"
shift
""" + fetch.group() + '\nfetch "$@"\n'
        url = "https://example.invalid/fedora-fixture.iso"
        digest = hashlib.sha256(b"expected fixture payload").hexdigest()

        with tempfile.TemporaryDirectory(prefix="mios-field-fetch-") as tmp:
            for scenario, message in (("unreachable", "download failed"),
                                      ("mismatched", "wrong checksum"),
                                      ("cached", "wrong checksum")):
                with self.subTest(scenario=scenario):
                    cache = os.path.join(tmp, scenario)
                    if scenario == "cached":
                        with open(cache, "wb") as cached:
                            cached.write(b"wrong payload")
                    result = subprocess.run(
                        ["bash", "-eu", "-o", "pipefail", "-c", script,
                         "fixture", scenario, url, digest, cache],
                        capture_output=True, text=True, check=False,
                    )
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(message, result.stderr)
                    self.assertIn(url, result.stderr)
                    self.assertIn(f"expected SHA-256 {digest}", result.stderr)
                    self.assertEqual(os.path.exists(cache), scenario == "cached")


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
        for text in ("one", "two"):
            head = self.repo("mios", {"usr/share/mios/mios.toml": f'mios_repo = "{url}"\n', "a": text})
            self.run_cmd("bash", FIELD_IMAGE, "mios", img, self.path("mios"), self.path("boot"))
        os.makedirs(self.path("stick"))
        self.run_cmd("mcopy", "-s", "-n", "-i", img + "@@5M", "::/repos", "::/gitconfig", "::/RELEASE.txt", "::/install-mios.sh", self.path("stick"))
        packs = os.listdir(self.path("stick", "repos", "MiOS.git", "objects", "pack"))
        self.assertEqual(len([p for p in packs if p.endswith(".pack")]), 1, "the old release is still on the drive")
        # What install-mios.sh does: the installer asks for the published address, the drive answers.
        with open(self.path("stick", "gitconfig"), encoding="utf-8") as fh:
            self.write(fh.read().replace("/root/mios-field-drive", self.path("stick")), "gitconfig")
        self.run_cmd("bash", "-c", '. "$1"; mios_root_merge "$2" "$3" main', "_", os.path.join(_ROOT, "installation", "mios-common.sh"),
                     self.path("root"), url, GIT_CONFIG_SYSTEM=self.path("gitconfig"))
        self.assertEqual(self.run_cmd("git", "-C", self.path("root"), "rev-parse", "HEAD").stdout.strip(), head)
        self.assertEqual(self.run_cmd("git", "-C", self.path("root"), "remote", "get-url", "origin").stdout.strip(), url)
        with open(self.path("root", "a"), encoding="utf-8") as fh:
            self.assertEqual(fh.read(), "two")

    def test_mios_refuses_a_folder_that_is_not_the_drive(self):
        self.repo("boot", {"a": "x"})
        self.repo("mios", {"usr/share/mios/mios.toml": "x\n"})
        r = self.run_cmd("bash", FIELD_IMAGE, "mios", self.path("mios"), self.path("mios"), self.path("boot"), check=False)
        self.assertIn("is not the MiOS-Repo volume", r.stderr)
        self.assertFalse(os.path.exists(self.path("mios", "install-mios.sh")))


COMMON_SH = os.path.join(_ROOT, "installation", "mios-common.sh")
INSTALL_SH = os.path.join(_ROOT, "tools", "install.sh")
MIRROR_TOOLS = ("dnf", "dnf5", "createrepo_c", "flatpak", "pip", "pip3")
SSOT = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
KICKSTART = os.path.join(_ROOT, "usr", "share", "mios", "ventoy", "mios-kickstart.cfg")


def _oci_archive(path):
    """A minimal OCI image archive that installation/mios-common.sh test_mios_oci_archive accepts."""
    blobs = {}

    def blob(data):
        digest = hashlib.sha256(data).hexdigest()
        blobs[digest] = data
        return {"digest": "sha256:" + digest, "size": len(data)}

    layer_buf = io.BytesIO()
    with tarfile.open(fileobj=layer_buf, mode="w") as layer:
        info = tarfile.TarInfo("etc/os-release")
        info.size = 8
        layer.addfile(info, io.BytesIO(b"ID=mios\n"))
    layer = blob(layer_buf.getvalue())
    config = blob(json.dumps({"os": "linux", "architecture": "amd64",
                              "rootfs": {"type": "layers", "diff_ids": [layer["digest"]]}}).encode())
    manifest = blob(json.dumps({"schemaVersion": 2, "config": config, "layers": [layer]}).encode())
    index = {"schemaVersion": 2, "manifests": [dict(manifest, mediaType="application/vnd.oci.image.manifest.v1+json")]}
    with tarfile.open(path, "w") as out:
        for name, data in [("oci-layout", b'{"imageLayoutVersion": "1.0.0"}'), ("index.json", json.dumps(index).encode())] + \
                [("blobs/sha256/" + d, b) for d, b in blobs.items()]:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            out.addfile(info, io.BytesIO(data))


class TestFieldDataImage(unittest.TestCase):
    """The stager writes the OCI archive at [field.data_partition].image_archive inside MiOS-Data,
    and tools/install.sh finds it there on a mounted MiOS-Data (deploy-plane-state H6)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        self.stick = os.path.join(self.tmp, "stick")
        repo = os.path.join(self.stick, "MiOS-Repo")
        # Pre-staged clones keep the stager off the network.
        for name in ("MiOS", "mios-bootstrap"):
            os.makedirs(os.path.join(repo, "repos", name))
        shutil.copy(SSOT, os.path.join(repo, "mios.toml"))
        os.makedirs(os.path.join(self.tmp, "src"))
        self.bin = os.path.join(self.tmp, "bin")
        os.makedirs(self.bin)
        self.archive = os.path.join(self.tmp, "fixture.tar")
        _oci_archive(self.archive)
        self.env = {k: v for k, v in os.environ.items() if k not in ("MIOS_OCI_ARCHIVE", "MIOS_DATA_MP")}
        # No real dnf/createrepo_c/flatpak/pip: the stager's offline mirrors would hit the network.
        farm = os.path.join(self.tmp, "farm")
        os.makedirs(farm)
        for d in os.environ["PATH"].split(os.pathsep):
            if not os.path.isdir(d):
                continue
            for entry in os.scandir(d):
                dst = os.path.join(farm, entry.name)
                if entry.name in MIRROR_TOOLS or os.path.lexists(dst) or not os.access(entry.path, os.X_OK):
                    continue
                os.symlink(entry.path, dst)
        self.env.update(HOME=os.path.join(self.tmp, "home"), MIOS_NO_COLOR="1", PATH=self.bin + os.pathsep + farm)
        with open(SSOT, "rb") as fh:
            self.rel = tomllib.load(fh)["field"]["data_partition"]["image_archive"]

    def tool(self, name, body):
        path = os.path.join(self.bin, name)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write("#!/usr/bin/env bash\n" + body)
        os.chmod(path, 0o755)

    def stage(self, *extra):
        return subprocess.run(
            ["bash", "-c", '. "$1"; shift; invoke_mios_stage "$@"', "_", COMMON_SH, self.stick,
             "--source-root", os.path.join(self.tmp, "src"), "--min-disk-gb", "512",
             "--simulated-disk-gb", "600", "--simulated-free-gb", "100", *extra],
            capture_output=True, text=True, env=self.env, cwd=self.tmp, check=False)

    def install_source(self, **env):
        """What tools/install.sh hands mios-install, by default from a MiOS-Data mounted at MIOS_DATA_MP."""
        self.tool("mios-install", 'printf "%s\\n" "$@"\n')
        env = env or {"MIOS_DATA_MP": os.path.join(self.stick, "MiOS-Data")}
        r = subprocess.run(["bash", INSTALL_SH, "--target-disk", "/dev/null", "--dry-run"], capture_output=True,
                           text=True, env=dict(self.env, **env), check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r.stdout.splitlines()[r.stdout.splitlines().index("--source") + 1]

    def assert_staged_and_found(self, r):
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        staged = os.path.join(self.stick, "MiOS-Data", self.rel)
        with open(staged, "rb") as a, open(self.archive, "rb") as b:
            self.assertEqual(a.read(), b.read())
        with open(os.path.join(self.stick, "MiOS-Data", "manifest.json"), encoding="utf-8") as fh:
            self.assertEqual(json.load(fh)["oci_archive"]["path"], "MiOS-Data/" + self.rel)
        self.assertEqual(self.install_source(), "oci-archive:" + staged)

    def test_prebuilt_archive_lands_where_install_sh_looks(self):
        self.tool("podman", "exit 1\n")
        self.assert_staged_and_found(self.stage("--archive", self.archive))

        # A restage may repair only the bytes authorized by the published pair.
        from pathlib import Path
        data = Path(self.stick, "MiOS-Data")
        repo = Path(self.stick, "MiOS-Repo")
        dest = data / self.rel
        manifest = data / "manifest.json"
        record = json.loads(manifest.read_bytes())
        record["release_commit"] = "a" * 40
        release = repo / "RELEASE.txt"
        record["bootstrap_commit"] = "c" * 40
        release_text = record["release_commit"] + " fixture\n" + record["bootstrap_commit"] + " bootstrap\n"
        release.write_text(release_text, encoding="ascii")
        record["release_sha256"] = hashlib.sha256(release.read_bytes()).hexdigest()
        manifest.write_text(json.dumps(record), encoding="utf-8")
        bundle = data / "manifest.json.bundle"
        bundle.write_bytes(b"fixture")
        helper = Path(_ROOT, "usr/libexec/mios/mios-stage-oci-archive").read_text(encoding="utf-8")
        code = helper.split("<<'PY'\n", 1)[1].split("\nsource, data, target, label, repo =", 1)[0]
        ns = {}
        exec(compile(code, "stage-archive", "exec"), ns)
        original = (manifest.read_bytes(), bundle.read_bytes())
        dest.write_bytes(b"old")
        def stage():
            ns["stage"](Path(self.archive), data, dest, "MiOS-Data", repo)
        def preserved():
            self.assertEqual(dest.read_bytes(), b"old")
            self.assertEqual((manifest.read_bytes(), bundle.read_bytes()), original)
            self.assertFalse(list(dest.parent.glob(".mios-*")))
        with patch.object(Path, "is_file", autospec=True, side_effect=lambda path: path in (manifest, bundle)):
            with self.assertRaises(SystemExit):
                stage()
        preserved()
        # Stub only signature acceptance, never the hash, release or copy logic.
        ns["verify"] = lambda doc, sig: self.assertEqual((doc, sig), original)
        source = Path(self.archive)
        valid = source.read_bytes()
        source.write_bytes(b"wrong")
        with self.assertRaises(SystemExit):
            stage()
        preserved()
        source.write_bytes(valid)
        release.write_text("b" * 40 + " fixture\n", encoding="ascii")
        with self.assertRaises(SystemExit):
            stage()
        preserved()
        release.write_text(release_text, encoding="ascii")
        with patch.object(shutil, "copyfileobj", side_effect=OSError("copy failed")):
            with self.assertRaises(OSError):
                stage()
        preserved()
        stage()
        self.assertEqual(dest.read_bytes(), valid)
        self.assertEqual((manifest.read_bytes(), bundle.read_bytes()), original)

    def test_local_image_is_saved_with_podman_when_no_archive_exists(self):
        log = os.path.join(self.tmp, "podman.log")
        self.tool("podman", f'''echo "$*" >> "{log}"
[[ "$1 $2" == "image exists" ]] && {{ [[ "$3" == localhost/mios:latest ]]; exit; }}
if [[ "$1" == save ]]; then
    while [[ $# -gt 0 ]]; do [[ "$1" == -o ]] && {{ cp "{self.archive}" "$2"; exit 0; }}; shift; done
fi
exit 1
''')
        self.assert_staged_and_found(self.stage())
        with open(log, encoding="utf-8") as fh:
            calls = fh.read()
        self.assertIn("save --format oci-archive -o", calls)
        self.assertNotIn("build", calls)
        self.assertNotIn("pull", calls)

    # One-drive media: invoke_mios_stage writes MiOS-Repo/ and MiOS-Data/ as directories on one
    # volume, with no labelled partition (blkid finds none).
    def test_one_drive_archive_is_found_in_the_data_directory_of_the_volume(self):
        self.tool("podman", "exit 1\n")
        self.tool("blkid", "exit 2\n")
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        staged = os.path.join(self.stick, "MiOS-Data", self.rel)
        self.assertTrue(os.path.isfile(staged))
        self.assertEqual(self.install_source(MIOS_USB_MP=self.stick), "oci-archive:" + staged)

    def test_one_drive_small_stick_uses_the_legacy_archive_in_the_repo_directory(self):
        self.tool("blkid", "exit 2\n")
        legacy = os.path.join(self.stick, "MiOS-Repo", "mios-latest.tar")
        shutil.copy(self.archive, legacy)
        self.assertEqual(self.install_source(MIOS_USB_MP=self.stick), "oci-archive:" + legacy)

    def test_no_archive_and_no_local_image_is_refused(self):
        self.tool("podman", "exit 1\n")
        r = self.stage()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Large media requires a real MiOS OCI archive", r.stderr)


class TestFieldOfflineMirrors(unittest.TestCase):
    """`stage` (and `update`, which re-runs it) fills MiOS-Data's dnf/flatpak/pip mirrors from the
    SSOT's own lists into the [field.mirrors] dirs and stamps each one into manifest.json; a missing
    tool is a named skip and the stage still exits 0 (ADR-0008 D4, task_241). setUp's PATH carries
    no real mirror tool."""

    setUp = TestFieldDataImage.setUp
    tool = TestFieldDataImage.tool
    stage = TestFieldDataImage.stage

    def ssot(self):
        with open(SSOT, "rb") as fh:
            data = tomllib.load(fh)
        pkgs = data["packages"]
        rpms = []

        def closure(name):
            for dep in pkgs[name].get("requires_sections", []):
                closure(dep)
            rpms.extend(pkgs[name]["pkgs"])
        for name in pkgs["sections"]:
            if pkgs[name].get("enable", True):
                closure(name)
        return (data["field"]["mirrors"], list(dict.fromkeys(rpms)),
                [r.split(":", 1)[-1] for r in data["desktop"]["flatpaks"]], pkgs["ai"]["python_requirements"])

    def recording_stubs(self):
        log = os.path.join(self.tmp, "mirrors.log")
        rec = f'printf "%s" "$(basename "$0")" >> "{log}"; printf "\\t%s" "$@" >> "{log}"; echo >> "{log}"\n'
        self.tool("podman", "exit 1\n")
        self.tool("dnf", rec + 'while [[ $# -gt 0 ]]; do [[ "$1" == --destdir ]] && { mkdir -p "$2"; : > "$2/a-1.rpm"; }; shift; done\n')
        self.tool("createrepo_c", rec + 'mkdir -p "${@: -1}/repodata"; : > "${@: -1}/repodata/repomd.xml"\n')
        self.tool("flatpak", rec)
        self.tool("pip", rec + 'while [[ $# -gt 0 ]]; do [[ "$1" == -d ]] && : > "$2/w-1-py3-none-any.whl"; shift; done\n')
        return log

    def manifest(self):
        with open(os.path.join(self.stick, "MiOS-Data", "manifest.json"), encoding="utf-8") as fh:
            return json.load(fh)

    def test_mirrors_run_with_the_ssot_lists_into_the_ssot_dirs(self):
        log = self.recording_stubs()
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        cfg, rpms, flatpaks, reqs = self.ssot()
        self.assertTrue(rpms and flatpaks and reqs)
        data = os.path.join(self.stick, "MiOS-Data")
        with open(log, encoding="utf-8") as fh:
            calls = {line.split("\t")[0]: line.split("\t")[1:] for line in fh.read().splitlines()}
        self.assertEqual(calls["dnf"], ["download", "--resolve", "--alldeps", "--destdir",
                                        os.path.join(data, cfg["dnf_dir"], "Packages"), *rpms])
        self.assertEqual(calls["createrepo_c"], ["--update", os.path.join(data, cfg["dnf_dir"])])
        self.assertEqual(calls["flatpak"], ["create-usb", "--allow-partial", os.path.join(data, cfg["flatpak_dir"]), *flatpaks])
        self.assertEqual(calls["pip"], ["download", "-d", os.path.join(data, cfg["pip_dir"]),
                                        *[a for q in reqs for a in ("-r", os.path.join(_ROOT, q))]])
        mirrors = self.manifest()["mirrors"]
        for name, tool, count in (("dnf", "dnf+createrepo_c", 1), ("flatpak", "flatpak", len(flatpaks)), ("pip", "pip", 1)):
            self.assertEqual(mirrors[name]["status"], "ok", mirrors[name])
            self.assertEqual(mirrors[name]["tool"], tool)
            self.assertEqual(mirrors[name]["count"], count)
            self.assertEqual(mirrors[name]["path"], "MiOS-Data/" + cfg[name + "_dir"])
        self.assertEqual(mirrors["dnf"]["requested"], len(rpms))
        # `update` re-runs the stage: the mirrors run again and the manifest is re-stamped.
        os.remove(os.path.join(data, "manifest.json"))
        self.assertEqual(self.stage("--archive", self.archive).returncode, 0)
        with open(log, encoding="utf-8") as fh:
            self.assertEqual(sum(1 for line in fh if line.startswith("dnf\t")), 2)
        self.assertEqual(self.manifest()["mirrors"]["pip"]["status"], "ok")

    def test_absent_tools_are_named_skips_and_the_stage_still_passes(self):
        self.tool("podman", "exit 1\n")
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        mirrors = self.manifest()["mirrors"]
        self.assertEqual({n: (m["status"], m["reason"], m["count"]) for n, m in mirrors.items()},
                         {"dnf": ("skipped", "dnf not found on PATH", 0),
                          "flatpak": ("skipped", "flatpak not found on PATH", 0),
                          "pip": ("skipped", "pip3/pip not found on PATH", 0)})

    # The consumer: mios-kickstart.cfg's %pre turns an ok dnf mirror into an Anaconda repo line.
    def kickstart_pre(self, data_mp=None, usb_mp=None, repo_mp=True):
        """Run the kickstart's %pre with bash against this stick; returns (include text, blkid args).
        usb_mp is the one-drive volume (MIOS_KS_USB_MP); without it an empty one keeps the %pre off
        this machine's real mounts and block devices. repo_mp=False leaves MiOS-Repo to be found."""
        with open(KICKSTART, encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("%include /tmp/mios-field-repo.ks\n", text)
        body = text.split("\n%pre --log=/tmp/mios-field-repo.log\n", 1)[1].split("\n%end\n", 1)[0]
        self.assertIn('out="${MIOS_KS_INCLUDE:-/tmp/mios-field-repo.ks}"', body)
        script = os.path.join(self.tmp, "pre.sh")
        with open(script, "w", encoding="utf-8") as fh:
            fh.write(body + "\n")
        blkid_log = os.path.join(self.tmp, "blkid.log")
        self.tool("blkid", f'echo "$*" >> "{blkid_log}"; exit 2\n')
        include = os.path.join(self.tmp, "mios-field-repo.ks")
        empty = os.path.join(self.tmp, "no-volume")
        os.makedirs(empty, exist_ok=True)
        env = dict(self.env, MIOS_KS_INCLUDE=include, MIOS_KS_USB_MP=usb_mp or empty)
        if repo_mp:
            env["MIOS_KS_REPO_MP"] = os.path.join(self.stick, "MiOS-Repo")
        if os.path.exists(blkid_log):
            os.remove(blkid_log)
        env.pop("MIOS_KS_DATA_MP", None)
        if data_mp:
            env["MIOS_KS_DATA_MP"] = data_mp
        r = subprocess.run(["bash", "-n", script], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        r = subprocess.run(["bash", script], capture_output=True, text=True, env=env, cwd=self.tmp, check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        with open(include, encoding="utf-8") as fh:
            out = fh.read()
        blkid = open(blkid_log, encoding="utf-8").read() if os.path.exists(blkid_log) else ""
        return out, blkid

    def test_kickstart_installs_from_an_ok_dnf_mirror(self):
        self.recording_stubs()
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.manifest()["mirrors"]["dnf"]["status"], "ok")
        cfg = self.ssot()[0]
        data = os.path.join(self.stick, "MiOS-Data")
        out, _ = self.kickstart_pre(data)
        self.assertEqual(out, "repo --name=mios-field --baseurl=file://"
                         + os.path.join(data, cfg["dnf_dir"]) + " --cost=10\n")

    def test_kickstart_keeps_cdrom_when_the_dnf_mirror_was_skipped(self):
        self.tool("podman", "exit 1\n")
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.manifest()["mirrors"]["dnf"]["status"], "skipped")
        out, _ = self.kickstart_pre(os.path.join(self.stick, "MiOS-Data"))
        self.assertTrue(out.startswith("# ") and "repo " not in out, out)

    def test_kickstart_ignores_repodata_when_the_manifest_marks_the_dnf_mirror_skipped(self):
        cfg = self.ssot()[0]
        data = os.path.join(self.tmp, "fixture-data")
        os.makedirs(os.path.join(data, cfg["dnf_dir"], "repodata"))
        open(os.path.join(data, cfg["dnf_dir"], "repodata", "repomd.xml"), "w").close()
        manifest = os.path.join(data, "manifest.json")
        with open(manifest, "w", encoding="utf-8") as fh:
            json.dump({"mirrors": {"dnf": {"status": "skipped", "path": "MiOS-Data/" + cfg["dnf_dir"]}}}, fh)
        out, _ = self.kickstart_pre(data)
        self.assertTrue(out.startswith("# ") and "repo " not in out, out)
        # The same tree marked ok gives the repo line, so only the status made the difference.
        with open(manifest, "w", encoding="utf-8") as fh:
            json.dump({"mirrors": {"dnf": {"status": "ok", "path": "MiOS-Data/" + cfg["dnf_dir"]}}}, fh)
        out, _ = self.kickstart_pre(data)
        self.assertIn("repo --name=mios-field", out)

    def test_kickstart_finds_one_drive_directories_without_labelled_partitions(self):
        self.recording_stubs()
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        cfg = self.ssot()[0]
        out, blkid = self.kickstart_pre(usb_mp=self.stick, repo_mp=False)
        self.assertIn("-L MiOS-Repo", blkid)
        self.assertIn("-L MiOS-Data", blkid)
        self.assertEqual(out, "repo --name=mios-field --baseurl=file://"
                         + os.path.join(self.stick, "MiOS-Data", cfg["dnf_dir"]) + " --cost=10\n")
        # A volume without the directories leaves the comment.
        out, _ = self.kickstart_pre(repo_mp=False)
        self.assertTrue(out.startswith("# ") and "repo " not in out, out)

    def test_kickstart_reads_label_and_dir_from_the_ssot_and_falls_back_without_the_volume(self):
        with open(os.path.join(self.stick, "MiOS-Repo", "mios.toml"), "w", encoding="utf-8") as fh:
            fh.write('[field.data_partition]\nlabel = "FIELD-X"\n[field.mirrors]\ndnf_enable = true\ndnf_dir = "rpms"\n')
        data = os.path.join(self.tmp, "fixture-data")
        os.makedirs(os.path.join(data, "rpms", "repodata"))
        open(os.path.join(data, "rpms", "repodata", "repomd.xml"), "w").close()
        with open(os.path.join(data, "manifest.json"), "w", encoding="utf-8") as fh:
            json.dump({"mirrors": {"dnf": {"status": "ok", "path": "MiOS-Data/rpms"}}}, fh)
        out, _ = self.kickstart_pre(data)
        self.assertEqual(out, f"repo --name=mios-field --baseurl=file://{data}/rpms --cost=10\n")
        # No volume mounted and blkid finds no FIELD-X: the network/cdrom path stays.
        out, blkid = self.kickstart_pre()
        self.assertIn("-L FIELD-X", blkid)
        self.assertTrue(out.startswith("# ") and "repo " not in out, out)

    # mios-kickstart.cfg's %post copies mios-bootstrap (and MiOS) from the stick before it clones.
    def kickstart_post(self, usb_mp):
        """Run the %post repo search against the volume usb_mp; returns (git calls, bootstrap, tree)."""
        with open(KICKSTART, encoding="utf-8") as fh:
            text = fh.read()
        body = text.split("# --- Locate the MiOS payload", 1)[1].split("# --- Apply the MiOS FHS overlay", 1)[0]
        script = os.path.join(self.tmp, "post.sh")
        with open(script, "w", encoding="utf-8") as fh:
            fh.write("set -euo pipefail\n# ---" + body)
        git_log = os.path.join(self.tmp, "git.log")
        if os.path.exists(git_log):
            os.remove(git_log)
        self.tool("blkid", "exit 2\n")
        self.tool("git", f'echo "$*" >> "{git_log}"\n')
        dest = tempfile.mkdtemp(dir=self.tmp)
        boot, tree = os.path.join(dest, "mios-bootstrap"), os.path.join(dest, "mios")
        env = dict(self.env, MIOS_KS_USB_MP=usb_mp, MIOS_KS_BOOT_DEST=boot, MIOS_KS_MIOS_TREE=tree)
        r = subprocess.run(["bash", script], capture_output=True, text=True, env=env, cwd=self.tmp, check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        calls = open(git_log, encoding="utf-8").read() if os.path.exists(git_log) else ""
        return calls, boot, tree

    def test_kickstart_post_copies_the_one_drive_repos_without_cloning(self):
        self.tool("podman", "exit 1\n")
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        repos = os.path.join(self.stick, "MiOS-Repo", "repos")
        # What the stager's clones hold: the bootstrap entry point and the MiOS overlay.
        open(os.path.join(repos, "mios-bootstrap", "build-mios.sh"), "w").close()
        os.makedirs(os.path.join(repos, "MiOS", "usr", "share", "mios"))
        calls, boot, tree = self.kickstart_post(self.stick)
        self.assertEqual(calls, "")
        self.assertTrue(os.path.isfile(os.path.join(boot, "build-mios.sh")))
        self.assertTrue(os.path.isdir(os.path.join(tree, "usr", "share", "mios")))
        # A volume without the directories falls back to the network clone.
        empty = tempfile.mkdtemp(dir=self.tmp)
        calls, boot, _ = self.kickstart_post(empty)
        self.assertEqual(calls, f"clone --depth 1 https://github.com/mios-dev/mios-bootstrap.git {boot}\n")


STAGE_SH = os.path.join(_ROOT, "installation", "stage-mios-repo.sh")
OCI_KS = os.path.join(_ROOT, "usr", "share", "mios", "ventoy", "mios-oci-install.ks")


class TestFieldKickstartLoader(unittest.TestCase):
    """field/loopback.cfg's OCI-archive entry finds mios-oci-install.ks on a labelled MiOS-Repo
    partition and on a one-drive stick (MiOS-Repo/ as a directory on the Ventoy volume)."""

    setUp = TestFieldDataImage.setUp
    tool = TestFieldDataImage.tool
    stage = TestFieldDataImage.stage

    def labels(self):
        with open(SSOT, "rb") as fh:
            field = tomllib.load(fh)["field"]
        return field["repo_partition"]["label"], field["data_partition"]["label"]

    def stage_repo(self, repo_mp, data_mp):
        """installation/stage-mios-repo.sh onto mounted volumes; returns the rendered GRUB menu."""
        r, _, menu_path = self.stage_outputs(repo_mp, data_mp)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        with open(menu_path, encoding="utf-8") as fh:
            return fh.read()

    def stage_outputs(self, repo_mp, data_mp, root=None):
        """Run the one menu renderer; return its result and both staged menu paths."""
        source_root = root or _ROOT
        build = os.path.join(self.tmp, "build")
        with open(os.path.join(source_root, "VERSION"), encoding="utf-8") as fh:
            version = fh.read().strip()
        for rel in (f"oci-archive/mios-{version}.tar", "iso/MiOS.iso"):
            os.makedirs(os.path.dirname(os.path.join(build, rel)), exist_ok=True)
            open(os.path.join(build, rel), "w").close()
        env = dict(self.env, MIOS_ROOT=source_root, MIOS_REPO_MP=repo_mp, MIOS_DATA_MP=data_mp,
                   MIOS_BUILD_DIR=build, MIOS_STAGE_REPOS="0")
        r = subprocess.run(["bash", STAGE_SH], capture_output=True, text=True, env=env, check=False)
        return (r, os.path.join(repo_mp, "ventoy", "mios-loopback.cfg"),
                os.path.join(data_mp, "ventoy", "ventoy_grub.cfg"))

    def scratch_menu_root(self, include_template=True, repo_label=None):
        root = os.path.join(self.tmp, "menu-source-" + ("with-template" if include_template else "missing-template"))
        os.makedirs(os.path.join(root, "usr/share/mios/ventoy"), exist_ok=True)
        shutil.copyfile(SSOT, os.path.join(root, "usr/share/mios/mios.toml"))
        shutil.copyfile(os.path.join(_ROOT, "VERSION"), os.path.join(root, "VERSION"))
        shutil.copyfile(OCI_KS, os.path.join(root, "usr/share/mios/ventoy/mios-oci-install.ks"))
        if include_template:
            os.makedirs(os.path.join(root, "field"), exist_ok=True)
            shutil.copyfile(os.path.join(_ROOT, "field/loopback.cfg"), os.path.join(root, "field/loopback.cfg"))
        if repo_label:
            with open(os.path.join(root, "usr/share/mios/mios.toml"), encoding="utf-8") as fh:
                text = fh.read()
            old = 'label              = "MiOS-Repo"'
            self.assertEqual(text.count(old), 1)
            with open(os.path.join(root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
                fh.write(text.replace(old, f'label              = "{repo_label}"', 1))
        return root

    def resolve(self, menu, volumes):
        """The kernel's inst.ks= and the file it names, from the OCI-archive menuentry, where
        volumes maps each filesystem label to its directory (GRUB's search --label/--file)."""
        entry = menu.split('menuentry "Install MiOS from OCI archive', 1)[1].split("\n}\n", 1)[0]
        self.assertRegex(entry, r"inst\.ks=\$mios_ks\b")
        label = re.search(r"search --no-floppy --set=ksdev --label (\S+); then", entry).group(1)
        ks = re.search(r'set mios_ks="hd:LABEL=([^:"]+):([^"]+)"', entry)
        self.assertEqual(ks.group(1), label)
        if label in volumes:
            return ks.group(0).split('"')[1], os.path.join(volumes[label], ks.group(2).lstrip("/"))
        found = re.search(r"for kspath in ([^;]+); do", entry)
        if found:
            # The one-drive branch must pass the label GRUB probed on the volume where the
            # file search hit, not a fixed label: emulate exactly those two lines.
            loop = entry[found.end():].split("done", 1)[0]
            self.assertRegex(loop, r"search --no-floppy --set=ksdev --file \$kspath")
            self.assertRegex(loop, r"probe --set=kslabel --label \$ksdev")
            self.assertIn('set mios_ks="hd:LABEL=${kslabel}:${kspath}"', loop)
        for path in (found.group(1).split() if found else []):
            for name, vol in volumes.items():
                if os.path.isfile(os.path.join(vol, path.lstrip("/"))):
                    return f"hd:LABEL={name}:{path}", os.path.join(vol, path.lstrip("/"))
        return "", ""

    def assert_resolves(self, menu, volumes, want):
        ks, path = self.resolve(menu, volumes)
        self.assertEqual(ks, want)
        with open(path, encoding="utf-8") as a, open(OCI_KS, encoding="utf-8") as b:
            self.assertEqual(a.read(), b.read())

    def test_labelled_partitions(self):
        repo_label, data_label = self.labels()
        repo, data = os.path.join(self.tmp, "part-repo"), os.path.join(self.tmp, "part-data")
        menu = self.stage_repo(repo, data)
        self.assert_resolves(menu, {repo_label: repo, data_label: data},
                             f"hd:LABEL={repo_label}:/ventoy/mios-oci-install.ks")

    def test_one_drive_staged_by_stage_mios_repo(self):
        repo_label, _ = self.labels()
        vol = os.path.join(self.tmp, "ventoy-vol")
        menu = self.stage_repo(os.path.join(vol, repo_label), vol)
        self.assert_resolves(menu, {"Ventoy": vol}, f"hd:LABEL=Ventoy:/{repo_label}/ventoy/mios-oci-install.ks")

    def test_single_template_stages_both_menus_byte_identically(self):
        repo_label, data_label = self.labels()
        repo, data = os.path.join(self.tmp, "byte-repo"), os.path.join(self.tmp, "byte-data")
        result, repo_menu, data_menu = self.stage_outputs(repo, data)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        template = open(os.path.join(_ROOT, "field/loopback.cfg"), "rb").read()
        expected = template.replace(b"@@REPO_LABEL@@", repo_label.encode()).replace(b"@@DATA_LABEL@@", data_label.encode())
        self.assertEqual(open(repo_menu, "rb").read(), expected)
        self.assertEqual(open(data_menu, "rb").read(), expected)
        self.assertFalse(os.path.exists(os.path.join(_ROOT, "cat/loopback.cfg")))
        self.assertIn('local tmpl="$ROOT/field/loopback.cfg"', open(STAGE_SH, encoding="utf-8").read())

    def test_changed_ssot_repo_label_changes_both_rendered_menus(self):
        old_label, data_label = self.labels()
        new_label = "MiOS-Repo-Changed"
        root = self.scratch_menu_root(repo_label=new_label)
        repo, data = os.path.join(self.tmp, "changed-repo"), os.path.join(self.tmp, "changed-data")
        result, repo_menu, data_menu = self.stage_outputs(repo, data, root=root)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        template = open(os.path.join(root, "field/loopback.cfg"), "rb").read()
        expected = template.replace(b"@@REPO_LABEL@@", new_label.encode()).replace(b"@@DATA_LABEL@@", data_label.encode())
        repo_bytes, data_bytes = open(repo_menu, "rb").read(), open(data_menu, "rb").read()
        self.assertEqual(repo_bytes, expected)
        self.assertEqual(data_bytes, expected)
        self.assertNotEqual(repo_bytes, template.replace(b"@@REPO_LABEL@@", old_label.encode()).replace(b"@@DATA_LABEL@@", data_label.encode()))

    def test_missing_single_template_fails_instead_of_using_an_inline_twin(self):
        root = self.scratch_menu_root(include_template=False)
        repo, data = os.path.join(self.tmp, "missing-repo"), os.path.join(self.tmp, "missing-data")
        result, repo_menu, data_menu = self.stage_outputs(repo, data, root=root)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Template", result.stderr)
        self.assertIn("field/loopback.cfg", result.stderr)
        self.assertFalse(os.path.exists(data_menu))

    def test_one_drive_staged_by_the_bootstrap_stager(self):
        repo_label, _ = self.labels()
        r = self.stage("--simulated-disk-gb", "16")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertFalse(os.path.isdir(os.path.join(self.stick, "MiOS-Data")))
        # The stager's clone of MiOS carries the kickstart at its source path.
        dst = os.path.join(self.stick, repo_label, "repos", "MiOS", "usr", "share", "mios", "ventoy")
        os.makedirs(dst)
        shutil.copy(OCI_KS, dst)
        with open(os.path.join(_ROOT, "field", "loopback.cfg"), encoding="utf-8") as fh:
            menu = fh.read().replace("@@REPO_LABEL@@", repo_label).replace("@@DATA_LABEL@@", self.labels()[1])
        self.assert_resolves(menu, {"MiOS-Field": self.stick},
                             f"hd:LABEL=MiOS-Field:/{repo_label}/repos/MiOS/usr/share/mios/ventoy/mios-oci-install.ks")
        # A volume with neither layout resolves nothing.
        self.assertEqual(self.resolve(menu, {"Ventoy": tempfile.mkdtemp(dir=self.tmp)}), ("", ""))


class TestFieldPartDMenusAndPathB(unittest.TestCase):
    """Part D <512 GiB stick fixes: loopback.cfg Path A/Live fallbacks, stage-mios-repo.sh
    ISO glob non-collision + MiOS-Field/MiOS-Data staging + --dry-run, and end-to-end Path B
    resolution across mios-oci-install.ks and tools/install.sh."""

    setUp = TestFieldDataImage.setUp
    tool = TestFieldDataImage.tool

    def _version(self):
        with open(os.path.join(_ROOT, "VERSION"), encoding="utf-8") as fh:
            return fh.read().strip()

    def test_loopback_path_a_and_live_fallback_with_uuid(self):
        with open(os.path.join(_ROOT, "field", "loopback.cfg"), encoding="utf-8") as fh:
            cfg = fh.read()
        self.assertIn("@@DATA_LABEL@@", cfg)
        self.assertIn("@@REPO_LABEL@@", cfg)

        path_a = cfg.split('menuentry "Install MiOS (Immutable bootc Workstation & Agentic AI OS)"', 1)[1].split("\n}\n", 1)[0]
        self.assertRegex(path_a, r"if search --no-floppy --set=root --label @@DATA_LABEL@@\s*; then")
        self.assertIn('set iso_label="@@DATA_LABEL@@"', path_a)
        self.assertIn("search --no-floppy --set=root --file $iso", path_a)
        self.assertIn("probe --set=iso_label --label $root", path_a)
        self.assertIn("inst.stage2=hd:LABEL=${iso_label}:$iso", path_a)
        self.assertIn("probe --set=iso_uuid --fs-uuid $root", path_a)
        self.assertIn("inst.stage2=hd:UUID=${iso_uuid}:$iso", path_a)

        live = cfg.split('menuentry "MiOS Live / Rescue Environment"', 1)[1]
        self.assertRegex(live, r"if search --no-floppy --set=root --label @@DATA_LABEL@@\s*; then")
        self.assertIn("search --no-floppy --set=root --file $iso", live)

    def test_stage_mios_repo_iso_glob_non_collision_and_xbox_staging(self):
        version = self._version()
        build = os.path.join(self.tmp, "build-iso")
        os.makedirs(os.path.join(build, "iso"), exist_ok=True)
        os.makedirs(os.path.join(build, "oci-archive"), exist_ok=True)
        shutil.copy(self.archive, os.path.join(build, "oci-archive", f"mios-{version}.tar"))
        # 'MiOS-Xbox.iso' sorts before 'MiOS.iso' in ASCII; verify no collision.
        with open(os.path.join(build, "iso", "MiOS-Xbox.iso"), "wb") as fh:
            fh.write(b"xbox-iso-bytes")
        with open(os.path.join(build, "iso", "MiOS.iso"), "wb") as fh:
            fh.write(b"mios-iso-bytes")

        repo = os.path.join(self.tmp, "part-repo")
        data = os.path.join(self.tmp, "part-data")
        os.makedirs(repo, exist_ok=True)
        os.makedirs(data, exist_ok=True)
        env = dict(self.env, MIOS_ROOT=_ROOT, MIOS_REPO_MP=repo, MIOS_DATA_MP=data,
                   MIOS_BUILD_DIR=build, MIOS_STAGE_REPOS="0")
        r = subprocess.run(["bash", STAGE_SH], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        with open(os.path.join(data, "Live_Operating_Systems", "MiOS.iso"), "rb") as fh:
            self.assertEqual(fh.read(), b"mios-iso-bytes")
        with open(os.path.join(data, "Live_Operating_Systems", "MiOS-Xbox.iso"), "rb") as fh:
            self.assertEqual(fh.read(), b"xbox-iso-bytes")
        self.assertTrue(os.path.isfile(os.path.join(data, self.rel)))
        self.assertTrue(os.path.isfile(os.path.join(data, "manifest.json")))

        # When MiOS.iso is absent, MiOS-Xbox.iso must still never be mis-staged as MiOS.iso.
        os.remove(os.path.join(build, "iso", "MiOS.iso"))
        data2 = os.path.join(self.tmp, "part-data-2")
        os.makedirs(data2, exist_ok=True)
        env["MIOS_DATA_MP"] = data2
        r2 = subprocess.run(["bash", STAGE_SH], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
        self.assertFalse(os.path.exists(os.path.join(data2, "Live_Operating_Systems", "MiOS.iso")))
        self.assertTrue(os.path.isfile(os.path.join(data2, "Live_Operating_Systems", "MiOS-Xbox.iso")))

    def test_stage_mios_repo_ventoy_root_archive_manifest_and_preserves_ventoy_json(self):
        version = self._version()
        build = os.path.join(self.tmp, "build-ventoy")
        os.makedirs(os.path.join(build, "iso"), exist_ok=True)
        os.makedirs(os.path.join(build, "oci-archive"), exist_ok=True)
        shutil.copy(self.archive, os.path.join(build, "oci-archive", f"mios-{version}.tar"))
        with open(os.path.join(build, "iso", "MiOS.iso"), "wb") as fh:
            fh.write(b"mios-iso-bytes")

        repo = os.path.join(self.tmp, "stick-repo")
        field = os.path.join(self.tmp, "stick-field")
        os.makedirs(repo, exist_ok=True)
        os.makedirs(os.path.join(field, "ventoy"), exist_ok=True)
        sentinel_vj = '{"sentinel": "preserve-existing-ventoy-json"}\n'
        with open(os.path.join(field, "ventoy", "ventoy.json"), "w", encoding="utf-8") as fh:
            fh.write(sentinel_vj)

        self.tool("blkid", '''
if [[ "$1" == "-L" ]]; then
    case "$2" in
        MiOS-Repo) echo "/dev/fake-repo"; exit 0 ;;
        MiOS-Field) echo "/dev/fake-field"; exit 0 ;;
        *) exit 2 ;;
    esac
fi
exit 2
''')
        self.tool("findmnt", f'''
for a in "$@"; do
    case "$a" in
        /dev/fake-repo) echo "{repo}"; exit 0 ;;
        /dev/fake-field) echo "{field}"; exit 0 ;;
    esac
done
exit 1
''')
        env = {k: v for k, v in self.env.items() if k not in ("MIOS_REPO_MP", "MIOS_DATA_MP")}
        env.update(MIOS_ROOT=_ROOT, MIOS_BUILD_DIR=build, MIOS_STAGE_REPOS="0")
        r = subprocess.run(["bash", STAGE_SH], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

        with open(os.path.join(field, "ventoy", "ventoy.json"), encoding="utf-8") as fh:
            self.assertEqual(fh.read(), sentinel_vj)
        staged_tar = os.path.join(field, "MiOS-Data", self.rel)
        self.assertTrue(os.path.isfile(staged_tar))
        with open(staged_tar, "rb") as a, open(self.archive, "rb") as b:
            self.assertEqual(a.read(), b.read())
        manifest_path = os.path.join(field, "MiOS-Data", "manifest.json")
        self.assertTrue(os.path.isfile(manifest_path))
        with open(manifest_path, encoding="utf-8") as fh:
            manifest = json.load(fh)
        self.assertTrue(manifest["gate_passed"])
        self.assertEqual(manifest["oci_archive"]["path"], "MiOS-Data/" + self.rel)
        with open(self.archive, "rb") as fh:
            expected_sha = hashlib.sha256(fh.read()).hexdigest()
        self.assertEqual(manifest["oci_archive"]["sha256"], expected_sha)
        self.assertFalse(os.path.exists(os.path.join(repo, "mios-latest.tar")))
        self.assertTrue(os.path.isfile(os.path.join(field, "Live_Operating_Systems", "MiOS.iso")))

        # A repeat through the initial staging path must not split the existing pair.
        with open(manifest_path, "rb") as fh:
            original_manifest = fh.read()
        with open(os.path.join(build, "oci-archive", f"mios-{version}.tar"), "wb") as fh:
            fh.write(b"different image")
        again = subprocess.run(["bash", STAGE_SH], capture_output=True, text=True, env=env)
        self.assertNotEqual(again.returncode, 0)
        self.assertIn("Existing Field release", again.stdout + again.stderr)
        with open(staged_tar, "rb") as fh:
            self.assertEqual(hashlib.sha256(fh.read()).hexdigest(), expected_sha)
        with open(manifest_path, "rb") as fh:
            self.assertEqual(fh.read(), original_manifest)

    def test_stage_mios_repo_dry_run_is_side_effect_free(self):
        version = self._version()
        build = os.path.join(self.tmp, "build-dry")
        os.makedirs(os.path.join(build, "iso"), exist_ok=True)
        os.makedirs(os.path.join(build, "oci-archive"), exist_ok=True)
        shutil.copy(self.archive, os.path.join(build, "oci-archive", f"mios-{version}.tar"))
        open(os.path.join(build, "iso", "MiOS.iso"), "wb").close()

        repo = os.path.join(self.tmp, "dry-repo")
        os.makedirs(repo, exist_ok=True)
        self.tool("blkid", '''
if [[ "$1" == "-L" && "$2" == "MiOS-Field" ]]; then
    echo "/dev/fake-field"; exit 0
fi
exit 2
''')
        self.tool("findmnt", "exit 1\n")
        env = dict(self.env, MIOS_ROOT=_ROOT, MIOS_REPO_MP=repo, MIOS_BUILD_DIR=build, MIOS_STAGE_REPOS="0")
        r = subprocess.run(["bash", STAGE_SH, "--dry-run"], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(os.listdir(repo), [])

    def test_path_b_end_to_end_archive_resolution_small_stick(self):
        repo = os.path.join(self.tmp, "pb-repo")
        field = os.path.join(self.tmp, "pb-field")
        os.makedirs(os.path.join(repo, "repos", "MiOS", "tools"), exist_ok=True)
        os.makedirs(os.path.join(repo, "repos", "MiOS", "usr", "share", "mios"), exist_ok=True)
        shutil.copy(SSOT, os.path.join(repo, "mios.toml"))
        shutil.copy(SSOT, os.path.join(repo, "repos", "MiOS", "usr", "share", "mios", "mios.toml"))
        staged_install_sh = os.path.join(repo, "repos", "MiOS", "tools", "install.sh")
        shutil.copy(INSTALL_SH, staged_install_sh)

        staged_tar = os.path.join(field, "MiOS-Data", self.rel)
        os.makedirs(os.path.dirname(staged_tar), exist_ok=True)
        shutil.copy(self.archive, staged_tar)
        with open(os.path.join(field, "MiOS-Data", "manifest.json"), "w", encoding="utf-8") as fh:
            json.dump({"gate_passed": True, "oci_archive": {"path": "MiOS-Data/" + self.rel}}, fh)

        self.tool("blkid", '''
if [[ "$1" == "-L" ]]; then
    case "$2" in
        MiOS-Repo) echo "/dev/fake-repo"; exit 0 ;;
        MiOS-Field) echo "/dev/fake-field"; exit 0 ;;
        *) exit 2 ;;
    esac
fi
exit 2
''')
        self.tool("findmnt", f'''
for a in "$@"; do
    case "$a" in
        /dev/fake-repo) echo "{repo}"; exit 0 ;;
        /dev/fake-field) echo "{field}"; exit 0 ;;
    esac
done
exit 1
''')
        install_args_log = os.path.join(self.tmp, "mios-install.args")
        self.tool("mios-install", f'printf "%s\\n" "$@" > "{install_args_log}"\n')
        self.tool("id", 'if [[ "${1:-}" == "-u" ]]; then echo 0; else /usr/bin/id "$@"; fi\n')
        self.tool("lsblk", 'echo "sda disk 0"\n')

        env = {k: v for k, v in self.env.items() if k not in ("MIOS_USB_MP", "MIOS_DATA_MP", "MIOS_OCI_ARCHIVE")}
        r_direct = subprocess.run(
            ["bash", staged_install_sh, "--target-disk", "/dev/sda", "--dry-run"],
            capture_output=True, text=True, env=env, check=False,
        )
        self.assertEqual(r_direct.returncode, 0, r_direct.stdout + r_direct.stderr)
        with open(install_args_log, encoding="utf-8") as fh:
            direct_lines = fh.read().splitlines()
        self.assertEqual(direct_lines[direct_lines.index("--source") + 1], "oci-archive:" + staged_tar)

        # Verify mios-oci-install.ks %post syntax and end-to-end execution into tools/install.sh
        with open(OCI_KS, encoding="utf-8") as fh:
            ks_text = fh.read()
        post_body = ks_text.split("%post --nochroot --log=/var/log/mios-oci-install.log --erroronfail\n", 1)[1].split("\n%end", 1)[0]
        post_script = os.path.join(self.tmp, "oci-post.sh")
        with open(post_script, "w", encoding="utf-8") as fh:
            fh.write(post_body + "\n")
        syntax = subprocess.run(["bash", "-n", post_script], capture_output=True, text=True)
        self.assertEqual(syntax.returncode, 0, syntax.stderr)

        os.remove(install_args_log)
        # Never open the real console. A non-TTY cannot authorize a write.
        self.assertNotIn('echo "YES"', post_body)
        self.assertNotIn("TYPE,RM | awk", post_body)
        isolated = post_body.replace("exec 3<>/dev/console", "exec 3<>/dev/null")
        r_ks = subprocess.run(["bash", "-c", isolated], capture_output=True, text=True, env=env, check=False)
        self.assertNotEqual(r_ks.returncode, 0)
        self.assertIn("No interactive installer console", r_ks.stderr)
        self.assertFalse(os.path.exists(install_args_log))
        # Preserve the small-drive resolution check with only the console simulated
        # and the existing native stub restricted to a dry run.
        isolated = isolated.replace('[[ -t 3 ]]', 'true').replace('IFS= read -r target <&3',
                                                                 'target=/dev/disk/by-id/test-drive')
        isolated = 'bash() { command bash "$@" --dry-run; }\n' + isolated
        result = subprocess.run(["bash", "-c", isolated], capture_output=True, text=True, env=env, check=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        with open(install_args_log, encoding="utf-8") as fh:
            ks_lines = fh.read().splitlines()
        self.assertEqual(ks_lines[ks_lines.index("--target-disk") + 1], "/dev/disk/by-id/test-drive")
        self.assertEqual(ks_lines[ks_lines.index("--source") + 1], "oci-archive:" + staged_tar)
        self.assertNotIn("--yes", ks_lines)

        # Exercise the actual identity predicate with synthetic lsblk/planner JSON.
        with open(staged_install_sh, encoding="utf-8") as fh:
            source = fh.read()
        validator = source.split("disk_identity() {", 1)[1].split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        disk = {"path": "/dev/example", "type": "disk", "rm": False, "ro": False, "size": 1024,
                "serial": "test-ID", "wwn": None, "maj:min": "8:0", "mountpoints": [None],
                "label": None, "partlabel": None}
        target = {"device_path": disk["path"], "status": "eligible", "model": "example",
                  "size_bytes": disk["size"], "serial": disk["serial"], "is_current_boot": False,
                  "is_removable": False}
        def sample(rows, seq="1", **changes):
            plan = {"target": dict(target, **changes), "status": "success", "executed": False, "dry_run": True}
            return subprocess.run([sys.executable, "-I", "-B", "-c", validator, disk["path"], seq,
                                   json.dumps(plan), json.dumps({"blockdevices": rows}), "8:1", "8:2"],
                                  capture_output=True, text=True, timeout=5)
        approved = sample([disk])
        self.assertEqual(approved.returncode, 0, approved.stderr)
        self.assertNotEqual(approved.stdout, sample([disk], seq="2").stdout)
        for refused in (sample([]), sample([disk, dict(disk, path="/dev/other")]),
                        sample([disk], is_current_boot=True), sample([disk], serial=""),
                        sample([dict(disk, mountpoints=["/boot"])]),
                        sample([dict(disk, label="MiOS-Field")]),
                        sample([dict(disk, children=[dict(disk, type="part", **{"maj:min": "8:1"})])])):
            self.assertNotEqual(refused.returncode, 0)


class TestFieldImageMenuAutorunAndDryRun(unittest.TestCase):
    """Part D field-image.sh --dry-run, menu_json, autorun staging, theme colors, and verify."""

    setUp = TestFieldDataImage.setUp

    def _ssot(self):
        with open(SSOT, "rb") as fh:
            return tomllib.load(fh)

    @unittest.skipUnless(all(shutil.which(c, path=os.environ["PATH"] + ":/usr/sbin")
                             for c in ("sfdisk", "mkntfs", "mkfs.vfat", "mcopy", "jq", "curl", "tar", "xzcat", "unshare", "ntfs-3g")),
                         "image tools missing")
    def test_field_image_build_dry_run_is_non_destructive(self):
        cfg = self._ssot()
        img = os.path.join(self.tmp, "stick.img")
        env = dict(self.env, PATH=self.env["PATH"] + ":/usr/sbin", MIOS_ROOT=_ROOT)
        for cmd in (["bash", FIELD_IMAGE, "build", "--dry-run", img],
                    ["bash", FIELD_IMAGE, "--dry-run", "build", img]):
            with self.subTest(cmd=cmd):
                r = subprocess.run(cmd, capture_output=True, text=True, env=env, check=False)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertFalse(os.path.exists(img), "--dry-run created an image file")
                self.assertIn(cfg["field"]["sysrescue"]["ar_source_label"], r.stdout)
                self.assertIn(cfg["field"]["repo_partition"]["label"], r.stdout)
                self.assertIn("VTOYEFI", r.stdout)
                self.assertIn("build plan verified", r.stdout)

    @unittest.skipUnless(shutil.which("jq"), "jq missing")
    def test_menu_json_autorun_theme_and_verify_with_xbox_iso(self):
        cfg = self._ssot()
        mnt = os.path.join(self.tmp, "mnt-field")
        os.makedirs(mnt)
        for entry in cfg["field"]["image"]["files"].values():
            p = os.path.join(mnt, entry["path"])
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "wb") as fh:
                fh.write(b"iso")
        for rel in (
            "Live_Operating_Systems/Memtest86+.efi",
            "Live_Operating_Systems/MiOS.iso",
            "Live_Operating_Systems/MiOS-Xbox.iso",
            "ventoy/mios-oci-install.ks",
            "ventoy/mios-kickstart.cfg",
            "ventoy/sysrescue_grub.cfg",
            "ventoy/sysrescue_syslinux.cfg",
            "ventoy/theme/uefi/theme.txt",
        ):
            p = os.path.join(mnt, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "wb") as fh:
                fh.write(b"stub")

        glass_sh = os.path.join(_ROOT, "installation", "field-glass.sh")
        autorun_src = os.path.join(_ROOT, "usr", "share", "mios", "ventoy", "autorun")
        r_glass = subprocess.run(["bash", glass_sh, autorun_src, mnt],
                                 capture_output=True, text=True, env=self.env, check=False)
        self.assertEqual(r_glass.returncode, 0, r_glass.stdout + r_glass.stderr)
        shutil.copy2(os.path.join(autorun_src, "01-sysrescue-firstboot.sh"),
                     os.path.join(mnt, "autorun", "01-sysrescue-firstboot.sh"))

        env = dict(self.env, MIOS_ROOT=_ROOT)
        r_menu = subprocess.run(["bash", FIELD_IMAGE, "_menu", mnt],
                                capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r_menu.returncode, 0, r_menu.stdout + r_menu.stderr)
        menu = json.loads(r_menu.stdout)
        with open(os.path.join(mnt, "ventoy", "ventoy.json"), "w", encoding="utf-8") as fh:
            fh.write(r_menu.stdout)

        r_verify = subprocess.run(["bash", FIELD_IMAGE, "verify", mnt],
                                  capture_output=True, text=True, env=env, check=False)
        self.assertEqual(r_verify.returncode, 0, r_verify.stdout + r_verify.stderr)

        images = {item["image"]: item["alias"] for item in menu["menu_alias"]}
        self.assertIn("/Live_Operating_Systems/MiOS.iso", images)
        self.assertIn("/Live_Operating_Systems/MiOS-Xbox.iso", images)
        self.assertIn("/Live_Operating_Systems/Memtest86+.efi", images)
        self.assertEqual(menu["theme"]["file"], "/ventoy/theme/uefi/theme.txt")
        self.assertEqual(menu["theme"]["ventoy_color"], cfg["colors"]["warning"])
        self.assertEqual(
            {(a["image"], a["template"]) for a in menu["auto_install"]},
            {
                ("/Live_Operating_Systems/MiOS.iso", "/ventoy/mios-oci-install.ks"),
                ("/Live_Operating_Systems/Fedora-Server.iso", "/ventoy/mios-kickstart.cfg"),
            },
        )
        self.assertTrue(os.path.isfile(os.path.join(mnt, "autorun", "mios.ico")))
        self.assertTrue(os.path.isfile(os.path.join(mnt, "autorun", "glass", "Theme", "PATheme.ini")))
        self.assertTrue(os.path.isfile(os.path.join(mnt, "autorun.inf")))

        # Negative control: missing autorun/01-sysrescue-firstboot.sh fails verify naming it.
        os.remove(os.path.join(mnt, "autorun", "01-sysrescue-firstboot.sh"))
        r_bad = subprocess.run(["bash", FIELD_IMAGE, "verify", mnt],
                               capture_output=True, text=True, env=env, check=False)
        self.assertNotEqual(r_bad.returncode, 0)
        self.assertIn("autorun/01-sysrescue-firstboot.sh", r_bad.stderr)

    def test_shipped_ventoy_json_uses_ssot_palette_and_autorun_honors_header_flag(self):
        cfg = self._ssot()
        vj_path = os.path.join(_ROOT, "usr", "share", "mios", "ventoy", "ventoy.json")
        with open(vj_path, encoding="utf-8") as fh:
            raw = fh.read()
        vj = json.loads(raw)
        self.assertEqual(vj["theme"]["ventoy_color"], cfg["colors"]["warning"])
        self.assertEqual(vj["theme_uefi"]["ventoy_color"], cfg["colors"]["warning"])
        self.assertEqual(vj["theme_legacy"]["ventoy_color"], cfg["colors"]["accent"])
        self.assertNotIn("#F35C15", raw)
        self.assertNotIn("#1A407F", raw)

        firstboot = os.path.join(_ROOT, "usr", "share", "mios", "ventoy", "autorun", "01-sysrescue-firstboot.sh")
        syn = subprocess.run(["bash", "-n", firstboot], capture_output=True, text=True, check=False)
        self.assertEqual(syn.returncode, 0, syn.stderr)
        with open(firstboot, encoding="utf-8") as fh:
            fb_text = fh.read()
        self.assertIn('if [ "${MIOS_HEADER:-1}" != "0" ]; then', fb_text)
        self.assertIn('"$(basename "$(dirname "$0")")" = "autorun"', fb_text)


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1

if __name__ == "__main__":
    sys.exit(main())
