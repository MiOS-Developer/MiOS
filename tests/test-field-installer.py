#!/usr/bin/env python3
# AI-hint: Tests of the field drive's MiOS installer: the [field.image.files.mios] / [field.installer] settings, the ISO's start menu, theme and installer settings rendered from the SSOT, the layer list and opaque markers of the ISO's store, and the installer's disk choice and typed confirmation (unprivileged, in a user namespace, with stub disks). MIOS_FIELD_TEST_IMAGE=<podman image> also builds a real ISO.
# AI-related: installation/field-image.sh, usr/libexec/mios/mios-field-install, usr/lib/dracut/modules.d/90mios-live/mios-live-root.sh, usr/share/mios/mios.toml
"""The MiOS installer of the field drive (installation/field-image.sh installer)."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
FIELD_IMAGE = os.path.join(_ROOT, "installation", "field-image.sh")
INSTALLER = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-field-install")
LIVE_ROOT = os.path.join(_ROOT, "usr", "lib", "dracut", "modules.d", "90mios-live")

with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _fh:
    SSOT = tomllib.load(_fh)


def userns_works() -> bool:
    try:
        r = subprocess.run(["unshare", "--user", "--map-root-user", "id", "-u"], capture_output=True, text=True, check=False)
    except OSError:
        return False
    return r.returncode == 0 and r.stdout.strip() == "0"


class Base(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        self.env = dict(os.environ, HOME=self.path("home"), MIOS_FIELD_CACHE=self.path("cache"), MIOS_NO_COLOR="1")

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)

    def write(self, text, *parts, mode=None):
        os.makedirs(os.path.dirname(self.path(*parts)), exist_ok=True)
        with open(self.path(*parts), "w", encoding="utf-8") as fh:
            fh.write(text)
        if mode:
            os.chmod(self.path(*parts), mode)

    def read(self, *parts):
        with open(self.path(*parts), encoding="utf-8") as fh:
            return fh.read()

    def run_cmd(self, *cmd, check=True, stdin=None, env=None):
        r = subprocess.run(cmd, capture_output=True, text=True, input=stdin, env=env or self.env, check=False)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r


class TestSettings(unittest.TestCase):
    """The SSOT declares MiOS itself, built from the image, instead of Fedora Server."""

    def test_the_drive_carries_the_mios_installer_and_no_fedora_server(self):
        files = SSOT["field"]["image"]["files"]
        self.assertNotIn("fedora_server", files)
        self.assertEqual(files["mios"]["build"], "installer")
        self.assertNotIn("url", files["mios"])
        self.assertTrue(files["mios"]["path"].startswith("Live_Operating_Systems/"))
        for name, entry in files.items():
            with self.subTest(name):
                # Every entry is either downloaded and checked, or built here: never both, never neither.
                self.assertNotEqual("url" in entry, "build" in entry)
                if "url" in entry:
                    self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")

    def test_installer_settings(self):
        inst = SSOT["field"]["installer"]
        self.assertRegex(inst["volume_id"], r"^[A-Z0-9_-]{1,32}$")
        self.assertIn("mios.field.install=", inst["install_kargs"])
        self.assertIn("ostree", inst["dracut_omit"].split())
        self.assertIn("dmsquash-live", inst["dracut_omit"].split())
        self.assertGreater(SSOT["field"]["image"]["reserve_mb"], 0)
        self.assertEqual(SSOT["field"]["image"]["size_mb"], 14800)


class TestRender(Base):
    """`field-image.sh _render`: the ISO's start menu, its theme and the installer's settings."""

    def kargs(self):
        self.write('kargs = ["console=ttyS0", "rootflags=discard", "quiet"]\nmatch-architectures = ["x86_64"]\n', "k", "10-a.toml")
        self.write('kargs = ["arm.only=1"]\nmatch-architectures = ["aarch64"]\n', "k", "20-arm.toml")
        self.write('kargs = ["ostree.composefs=1", "quiet", "mios.blade=hybrid"]\n', "k", "30-b.toml")

    def test_menu_theme_and_settings_come_from_the_ssot(self):
        self.kargs()
        self.write('[field.installer]\nlive_title = "Live here"\nram = "40%"\n[colors]\nbg = "#010203"\n', "home", ".config", "mios", "mios.toml")
        self.run_cmd("bash", FIELD_IMAGE, "_render", self.path("iso"), self.path("k"), "localhost/mios:test")
        cfg = self.read("iso", "EFI", "BOOT", "grub.cfg")
        inst = SSOT["field"]["installer"]
        vol = inst["volume_id"]
        self.assertIn(f"search --no-floppy --set=root --label '{vol}'", cfg)
        self.assertIn(f"set timeout={SSOT['boot']['grub']['timeout_s']}", cfg)
        self.assertIn("menuentry 'Live here' --class mios {", cfg)
        self.assertIn(f"menuentry '{inst['install_title']}' --class mios {{", cfg)
        lines = [line.strip() for line in cfg.splitlines() if line.strip().startswith("linux ")]
        self.assertEqual(len(lines), 2)
        live, install = lines
        # The image's own arguments for x86_64 in file order, each once, the root filesystem's
        # left out, then the SSOT's: the live start finds its medium by the ISO's label.
        self.assertEqual(live, f"linux /images/pxeboot/vmlinuz root=live:CDLABEL={vol} rd.mios.live.ram=40% "
                               f"console=ttyS0 quiet mios.blade=hybrid {inst['kargs']}")
        self.assertEqual(install, f"{live} {inst['install_kargs']}")
        theme = self.read("iso", "boot", "grub2", "themes", "mios", "theme.txt")
        self.assertIn('desktop-color: "#010203"', theme)
        self.assertIn(f'text = "{SSOT["boot"]["grub"]["theme"]["title"]}"', theme)
        self.assertIn(f'item_font = "{SSOT["boot"]["grub"]["theme"]["builtin_font"]}"', theme)
        self.assertIn("set theme=($root)/boot/grub2/themes/mios/theme.txt", cfg)
        env = self.read("iso", "mios-live", "root", "etc", "mios", "field-install.env")
        boot = SSOT["bootc_install"]
        for line in ("MIOS_FIELD_IMAGE=localhost/mios:test", f"MIOS_FIELD_UPDATE_REF={SSOT['image']['ref']}",
                     f"MIOS_FIELD_FS={boot['root_fs_type']}", f"MIOS_FIELD_MIN_GIB={boot['root_min_gb'] + boot['root_padding_gb']}",
                     f"MIOS_FIELD_BOUND_IMAGES={boot['bound_images']}", "MIOS_FIELD_STORE=/run/mios-live/store",
                     "MIOS_FIELD_MEDIUM=/run/mios-live/iso"):
            self.assertIn(line + "\n", env)
        prog = self.path("iso", "mios-live", "root", "usr", "libexec", "mios", "mios-field-install")
        with open(prog, "rb") as a, open(INSTALLER, "rb") as b:
            self.assertEqual(a.read(), b.read())
        unit = self.read("iso", "mios-live", "root", "etc", "systemd", "system", "mios-field-install.service")
        self.assertIn("ConditionKernelCommandLine=mios.field.install", unit)
        self.assertIn("ExecStart=/usr/libexec/mios/mios-field-install --console", unit)
        self.assertEqual(os.readlink(self.path("iso", "mios-live", "root", "etc", "systemd", "system",
                                               "multi-user.target.wants", "mios-field-install.service")),
                         "../mios-field-install.service")

    def test_a_title_with_a_quote_is_refused(self):
        self.kargs()
        self.write("[field.installer]\nlive_title = \"MiOS ' live\"\n", "home", ".config", "mios", "mios.toml")
        r = self.run_cmd("bash", FIELD_IMAGE, "_render", self.path("iso"), self.path("k"), "x", check=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("may not contain quotes", r.stderr)

    def test_the_theme_can_be_switched_off(self):
        self.kargs()
        self.write("[boot.grub.theme]\nenabled = false\n", "home", ".config", "mios", "mios.toml")
        self.run_cmd("bash", FIELD_IMAGE, "_render", self.path("iso"), self.path("k"), "x")
        self.assertNotIn("theme", self.read("iso", "EFI", "BOOT", "grub.cfg"))
        self.assertFalse(os.path.exists(self.path("iso", "boot", "grub2", "themes", "mios", "theme.txt")))


class TestStore(Base):
    """The ISO's container store: the image's layers, top first, and its opaque directories."""

    def test_layers_are_listed_top_first_as_short_links(self):
        store = self.path("store")
        layers = [("a" * 64, None, "BASE"), ("b" * 64, "a" * 64, "MID"), ("c" * 64, "b" * 64, "TOP"), ("d" * 64, None, "OTHER")]
        self.write(json.dumps([{"id": i, **({"parent": p} if p else {})} for i, p, _ in layers]), "store", "overlay-layers", "layers.json")
        self.write(json.dumps([{"id": "img1", "layer": "c" * 64, "names": ["localhost/x:1"]}, {"id": "img2", "layer": "d" * 64}]),
                   "store", "overlay-images", "images.json")
        for i, _, link in layers:
            self.write(link, "store", "overlay", i, "link")
        r = self.run_cmd("bash", FIELD_IMAGE, "_layers", store, "img1")
        self.assertEqual(r.stdout.split(), ["l/TOP", "l/MID", "l/BASE"])
        r = self.run_cmd("bash", FIELD_IMAGE, "_layers", store, "nope", check=False)
        self.assertNotEqual(r.returncode, 0)

    def test_opaque_directories_get_the_marker_root_reads(self):
        d = self.path("store", "overlay", "L1", "diff", "usr", "share", "doc")
        os.makedirs(d)
        os.makedirs(self.path("store", "overlay", "L1", "diff", "usr", "lib"))
        try:
            os.setxattr(d, "user.overlay.opaque", b"y")
        except OSError:
            self.skipTest("this file system keeps no user xattrs")
        r = self.run_cmd("bash", FIELD_IMAGE, "_opaque", self.path("store"))
        self.assertEqual(r.stdout, '"overlay/L1/diff/usr/share/doc" x trusted.overlay.opaque=y\n')


class TestLiveRoot(unittest.TestCase):
    def test_the_live_root_mounts_the_layers_under_a_ram_layer(self):
        with open(os.path.join(LIVE_ROOT, "mios-live-root.sh"), encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("LiveOS/mios.sqfs", text)
        self.assertIn('lowerdir=$lower,upperdir=$live/rw/upper', text)
        with open(os.path.join(LIVE_ROOT, "module-setup.sh"), encoding="utf-8") as fh:
            self.assertIn("return 255", fh.read(), "an installed MiOS must never start from the live root")
        for name in os.listdir(LIVE_ROOT):
            self.assertTrue(os.stat(os.path.join(LIVE_ROOT, name)).st_mode & stat.S_IXUSR, name)


STUB_LSBLK = r"""#!/bin/bash
case "$*" in
  "-nrspo NAME,TYPE /dev/dm-0") printf '/dev/dm-0 dm\n/dev/sdb1 part\n/dev/sdb disk\n' ;;
  "-dnbrpo NAME,SIZE,TYPE,RO,TRAN,MODEL")
    printf '/dev/nvme0n1 2000398934016 disk 0 nvme Samsung\\x20SSD\\x20990\n'
    printf '/dev/sdb 15502147584 disk 0 usb Field\\x20Stick\n'
    printf '/dev/sda 500107862016 disk 0 sata Big\\x20Disk\n'
    printf '/dev/sdc 64023257088 disk 0 usb Small\n'
    printf '/dev/sdd 1000204886016 disk 1 usb Locked\n'
    printf '/dev/sr0 1073741312 rom 0 sata DVD\n'
    printf '/dev/zram0 8589934592 disk 0 - -\n' ;;
  -po*) echo "NAME SIZE FSTYPE LABEL MODEL" ;;
  *) echo "unexpected lsblk $*" >&2; exit 9 ;;
esac
"""


@unittest.skipUnless(userns_works(), "no user namespaces here")
class TestInstaller(Base):
    """usr/libexec/mios/mios-field-install as root of a user namespace, with stub disks and a stub bootc."""

    def setUp(self):
        super().setUp()
        self.write(STUB_LSBLK, "bin", "lsblk", mode=0o755)
        self.write('#!/bin/bash\n[ "$*" = "-no SOURCE /run/mios-live/iso" ] && echo /dev/dm-0\n', "bin", "findmnt", mode=0o755)
        self.write(f'#!/bin/bash\nprintf "%s\\n" "$@" > "{self.path("bootc.args")}"\ncp "$CONTAINERS_STORAGE_CONF" "{self.path("bootc.conf")}"\n',
                   "bin", "bootc", mode=0o755)
        self.write(f'#!/bin/bash\necho "$*" > "{self.path("systemctl.args")}"\n', "bin", "systemctl", mode=0o755)
        self.write("MIOS_FIELD_IMAGE=localhost/mios:latest\nMIOS_FIELD_UPDATE_REF=ghcr.io/example/mios:latest\n"
                   "MIOS_FIELD_FS=ext4\nMIOS_FIELD_MIN_GIB=81\nMIOS_FIELD_BOUND_IMAGES=stored\n"
                   "MIOS_FIELD_STORE=/run/mios-live/store\nMIOS_FIELD_MEDIUM=/run/mios-live/iso\n", "install.env")
        self.write('[storage]\ndriver = "overlay"\n\n[storage.options]\nadditionalimagestores = [\n  "/usr/lib/containers/storage",\n]\n', "storage.conf")
        self.ienv = dict(self.env, PATH=self.path("bin") + ":" + os.environ["PATH"], MIOS_FIELD_INSTALL_ENV=self.path("install.env"),
                         MIOS_FIELD_RUN_DIR=self.path("run"), MIOS_FIELD_STORAGE_CONF=self.path("storage.conf"))
        for tool in ("bootc", "systemctl", "lsblk", "findmnt"):
            self.assertEqual(shutil.which(tool, path=self.ienv["PATH"]), self.path("bin", tool), "a real program would run")

    def install(self, answers, check=True):
        r = subprocess.run(["unshare", "--user", "--map-root-user", "bash", INSTALLER], input=answers, capture_output=True,
                           text=True, env=self.ienv, check=False)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def test_lists_only_disks_it_may_use(self):
        r = self.install("q\n", check=False)
        self.assertNotEqual(r.returncode, 0)
        listed = [line.split()[1] for line in r.stdout.splitlines() if line.strip()[:2].rstrip(")").isdigit()]
        # Not the drive it started from (below the Ventoy mapping), not one under 81 GiB,
        # not a read-only one, no optical drive or zram.
        self.assertEqual(listed, ["/dev/nvme0n1", "/dev/sda"])
        self.assertIn("Nothing was changed.", r.stdout)
        self.assertFalse(os.path.exists(self.path("bootc.args")))

    def test_nothing_happens_without_the_typed_name(self):
        for answers in ("1\nyes\n", "1\nsda\n", "1\n\n", "3\n", "x\n", "", "2\nnvme0n1\n"):
            with self.subTest(answers=answers):
                r = self.install(answers, check=False)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("Nothing was changed.", r.stdout)
                self.assertFalse(os.path.exists(self.path("bootc.args")))

    def test_installs_on_the_disk_whose_name_was_typed(self):
        r = self.install("2\nsda\nn\n")
        self.assertIn("ALL DATA on /dev/sda (Big Disk", r.stdout)
        self.assertEqual(self.read("bootc.args").split("\n")[:-1], [
            "install", "to-disk", "--source-imgref", "containers-storage:localhost/mios:latest",
            "--target-imgref", "ghcr.io/example/mios:latest", "--skip-fetch-check",
            "--filesystem", "ext4", "--bound-images", "stored", "--wipe", "/dev/sda"])
        with open(self.path("bootc.conf"), "rb") as fh:
            conf = tomllib.load(fh)
        self.assertEqual(conf["storage"]["options"]["additionalimagestores"], ["/run/mios-live/store", "/usr/lib/containers/storage"])
        self.assertFalse(os.path.exists(self.path("systemctl.args")), "it restarted without being asked")
        self.install("1\nnvme0n1\ny\n")
        self.assertEqual(self.read("systemctl.args").strip(), "reboot")

    def test_the_store_is_added_to_any_storage_settings(self):
        for text, stores in (('[storage]\ndriver = "overlay"\n[storage.options]\npull_options = {}\n', ["/run/mios-live/store"]),
                             ('[storage]\ndriver = "overlay"\n', ["/run/mios-live/store"]),
                             ('[storage.options]\nadditionalimagestores = []\n', ["/run/mios-live/store"])):
            with self.subTest(text=text):
                self.write(text, "storage.conf")
                self.install("1\nnvme0n1\n\n")
                with open(self.path("bootc.conf"), "rb") as fh:
                    self.assertEqual(tomllib.load(fh)["storage"]["options"]["additionalimagestores"], stores)

    def test_refuses_without_root(self):
        r = subprocess.run(["bash", INSTALLER], input="1\nnvme0n1\n", capture_output=True, text=True, env=self.ienv, check=False)
        if os.geteuid() == 0:
            self.skipTest("runs as root")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Run this as root", r.stdout)
        self.assertFalse(os.path.exists(self.path("bootc.args")))


@unittest.skipUnless(os.environ.get("MIOS_FIELD_TEST_IMAGE"), "MIOS_FIELD_TEST_IMAGE names no podman image to build an ISO from")
class TestIso(Base):
    """A real ISO from MIOS_FIELD_TEST_IMAGE (a bootc image in this user's podman store)."""

    def test_the_iso_starts_with_uefi_and_carries_the_image_once(self):
        image = os.environ["MIOS_FIELD_TEST_IMAGE"]
        iso = self.path("MiOS.iso")
        self.run_cmd("bash", FIELD_IMAGE, "installer", iso, image)
        listing = self.run_cmd("xorriso", "-indev", iso, "-find", "/", "-type", "f").stdout
        for f in ("/EFI/BOOT/BOOTX64.EFI", "/EFI/BOOT/grubx64.efi", "/EFI/BOOT/grub.cfg", "/images/pxeboot/vmlinuz",
                  "/images/pxeboot/initrd.img", "/LiveOS/mios.sqfs", "/mios-live/root/etc/mios/field-install.env"):
            self.assertIn(f"'{f}'", listing)
        table = json.loads(self.run_cmd("sfdisk", "-J", iso).stdout)["partitiontable"]
        self.assertIn("C12A7328-F81F-11D2-BA4B-00A0C93EC93B", [p["type"] for p in table["partitions"]])


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
