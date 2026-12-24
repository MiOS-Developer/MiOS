#!/usr/bin/env python3
# AI-hint: Tests of mios-disk-encrypt plan/apply/backup-check and its off-by-default apply gate ([security.luks].in_place_apply). Unprivileged, fake programs and a pseudo-terminal, no loop devices.
# AI-related: usr/libexec/mios/mios-disk-encrypt, usr/share/mios/mios.toml [security.luks]
"""Tests for mios-disk-encrypt. Every program is a fake under a throwaway folder, called by absolute path (no
fall-through to the real cryptsetup); the "disks" are JSON files. The suite refuses to run as root outside a container."""
from __future__ import annotations

import contextlib
import fcntl
import importlib.machinery
import importlib.util
import io
import json
import os
import pathlib
import select
import sys
import tempfile
import time
import tomllib
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
if os.geteuid() == 0 and not (os.path.exists("/run/.containerenv") or os.path.exists("/.dockerenv")):
    raise SystemExit("test_mios_disk_encrypt: refusing to run as root on a machine; run it as an ordinary login")
sys.path.insert(0, str(REPO / "usr/lib/mios"))
SSOT = tomllib.loads((REPO / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
UUID = "11111111-2222-3333-4444-555555555555"

CRYPTSETUP = r'''#!/usr/bin/env python3
import json, os, sys
fake = os.environ["FAKE"]
args = sys.argv[1:]
open(os.path.join(fake, "log"), "a").write("cryptsetup " + " ".join(args) + "\n")
dev = os.path.basename(args[-1]) if args else ""
def disk(name):
    return json.load(open(os.path.join(fake, "luks", name + ".json")))
if args[0] == "luksDump":
    try: print(json.dumps(disk(dev)))
    except OSError: sys.exit(1)
elif args[0] == "luksUUID":
    print(open(os.path.join(fake, "uuid")).read().strip() if os.path.exists(os.path.join(fake, "uuid")) else "''' + UUID + r'''")
elif args[0] == "open":
    value = disk(dev)
    if "--token-only" in args:
        kind = {"systemd-fido2": "fido2"}.get(value["tokens"][args[args.index("--token-id") + 1]]["type"], "other")
        slot = value["tokens"][args[args.index("--token-id") + 1]]["keyslots"][0]
    else:
        slot = args[args.index("--key-slot") + 1]
        named = {s: t["type"] for t in value["tokens"].values() for s in t["keyslots"]}
        kind = {"systemd-recovery": "recovery", "systemd-fido2": "fido2", "systemd-tpm2": "tpm2"}.get(named.get(slot), "password")
    sys.exit(2 if os.path.exists(os.path.join(fake, "fail-" + kind)) or os.path.exists(os.path.join(fake, "fail-slot-" + slot)) else 0)
elif args[0] == "reencrypt" and os.path.exists(os.path.join(fake, "fail-reencrypt")):
    sys.exit(1)
'''
LOGGER = '#!/bin/sh\necho "$(basename "$0") $*" >> "$FAKE/log"\n'


def load(name: str, path: pathlib.Path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def luks(*kinds: str) -> dict:
    """A LUKS2 header as JSON: slot 0 is a password, then one slot per kind (tpm2, fido2, recovery, password)."""
    value = {"keyslots": {"0": {"type": "luks2"}}, "tokens": {}, "config": {}}
    types = {"tpm2": "systemd-tpm2", "fido2": "systemd-fido2", "recovery": "systemd-recovery"}
    for number, kind in enumerate(kinds, 1):
        value["keyslots"][str(number)] = {"type": "luks2"}
        if kind in types:
            value["tokens"][str(len(value["tokens"]))] = {"type": types[kind], "keyslots": [str(number)]}
    return value


class Sandbox(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = pathlib.Path(folder.name)
        self.root, self.bin, self.fake = self.tmp / "root", self.tmp / "bin", self.tmp / "fake"
        for d in (self.root / "dev", self.root / "proc", self.root / "etc", self.root / "run/lock", self.bin,
                  self.fake / "luks"):
            d.mkdir(parents=True, exist_ok=True)
        (self.fake / "log").write_text("")
        (self.root / "proc/cmdline").write_text("root=/dev/mapper/fedora-root ro quiet\n")
        programs = {"cryptsetup": CRYPTSETUP}
        for name in ("btrfs", "e2fsck", "resize2fs", "umount", "mount", "mios-luks-enroll", "grubby", "rpm-ostree",
                     "dracut", "lsblk-log"):
            programs[name] = LOGGER
        programs["lsblk"] = '#!/bin/sh\necho "lsblk $*" >> "$FAKE/log"\ncat "$FAKE/lsblk.json"\n'
        programs["findmnt"] = ('#!/bin/sh\necho "findmnt $*" >> "$FAKE/log"\ncase "$*" in *OPTIONS*) '
                               'echo "rw,relatime,space_cache=v2,subvolid=257,subvol=/data" ;; '
                               '*) cat "$FAKE/findmnt.json" 2>/dev/null || exit 1 ;; esac\n')
        for name, text in programs.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        master, slave = os.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        self.master = master
        (self.root / "dev/tty").symlink_to(os.ttyname(slave))
        env = mock.patch.dict(os.environ, {"FAKE": str(self.fake)})
        env.start()
        self.addCleanup(env.stop)

    def owner_types(self, *lines: str) -> None:
        os.write(self.master, "".join(line + "\n" for line in lines).encode())

    def screen(self) -> str:
        out = b""
        while select.select([self.master], [], [], 0.05)[0]:
            try:
                out += os.read(self.master, 65536)
            except OSError:
                break
        return out.decode(errors="replace")

    def log(self) -> list:
        return (self.fake / "log").read_text().splitlines()


GIB = 1024 ** 3


def part(name, fs, size, mount=None, start=2048, uuid=None, **extra):
    return {"name": f"/dev/{name}", "path": f"/dev/{name}", "type": "part", "fstype": fs, "size": size,
            "mountpoints": [mount] if mount else [None], "rm": False, "hotplug": False, "uuid": uuid,
            "parttype": extra.pop("parttype", "0fc63daf-8483-4772-8e79-3d69d8477de4"), "start": start, **extra}


def disks() -> dict:
    root_lv = {"name": "/dev/mapper/fedora-root", "path": "/dev/mapper/fedora-root", "type": "lvm", "fstype": "xfs",
               "size": 200 * GIB, "mountpoints": ["/"], "uuid": "R"}
    crypt = {"name": "/dev/mapper/luks-x", "path": "/dev/mapper/luks-x", "type": "crypt", "fstype": "LVM2_member",
             "size": 200 * GIB, "mountpoints": [None], "children": [root_lv]}
    sda = {"name": "/dev/sda", "path": "/dev/sda", "type": "disk", "size": 250 * GIB, "tran": "sata", "rm": False,
           "serial": "SSD1", "children": [
               part("sda1", "vfat", GIB // 2, "/boot/efi", parttype="c12a7328-f81f-11d2-ba4b-00a0c93ec93b", uuid="E"),
               part("sda2", "xfs", GIB, "/boot", start=2048 + GIB // 512, uuid="B"),
               dict(part("sda3", "crypto_LUKS", 200 * GIB, start=4096 + 3 * GIB // 512, uuid="L"), children=[crypt])]}
    mib = 1024 * 1024
    sdb = {"name": "/dev/sdb", "path": "/dev/sdb", "type": "disk", "size": 100 * GIB, "tran": "sata", "rm": False,
           "serial": "HDD2", "children": [
               part("sdb1", "btrfs", 10 * GIB, "/data", start=2048, uuid="U1"),
               part("sdb2", "ext4", 10 * GIB, None, start=2048 + 10 * GIB // 512, uuid="U2"),
               part("sdb3", "ext4", 10 * GIB, "/srv", start=2048 + 20 * GIB // 512, uuid="U3"),
               part("sdb4", "xfs", 10 * GIB, None, start=2048 + 30 * GIB // 512, uuid="U4"),
               part("sdb5", "ntfs", 10 * GIB, None, start=2048 + 40 * GIB // 512 + 100 * mib // 512, uuid="U5")]}
    usb = {"name": "/dev/sdc", "path": "/dev/sdc", "type": "disk", "size": 32 * GIB, "tran": "usb", "rm": True,
           "serial": "USBX", "children": [part("sdc1", "vfat", 32 * GIB, None, uuid="C1")]}
    return {"blockdevices": [sda, sdb, usb]}


S = {"backup_max_age_h": 24, "in_place_apply": True}


class DiskSandbox(Sandbox):
    def setUp(self):
        super().setUp()
        self.m = load("mios_disk_encrypt_under_test", HERE / "mios-disk-encrypt")
        patcher = mock.patch.multiple(self.m, ROOT=str(self.root), BIN=str(self.bin))
        patcher.start()
        self.addCleanup(patcher.stop)
        settings = mock.patch.object(self.m, "settings", return_value=dict(S))   # apply allowed: the gate has its own tests
        settings.start()
        self.settings_on = True
        self.addCleanup(lambda: self.settings_on and settings.stop())
        self.settings = settings
        (self.fake / "lsblk.json").write_text(json.dumps(disks()))
        (self.fake / "luks/sda3.json").write_text(json.dumps(luks("tpm2")))

    def plan(self) -> dict:
        return {e["device"]: e for e in self.m.plan(S)}

    def receipt(self, uuid: str, hours_ago: float, verified: bool = True) -> None:
        folder = self.root / self.m.RECEIPTS.lstrip("/")
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{uuid}.json").write_text(json.dumps({"uuid": uuid, "verified": verified,
                                                         "checked_wall": time.time() - hours_ago * 3600}))

    def apply(self, device: str, *typed: str) -> tuple:
        self.owner_types(*typed)
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            code = self.m.main(["apply", "--disk", device])
        return code, err.getvalue()

    def acted(self) -> list:
        return [line for line in self.log() if not line.startswith(("lsblk", "findmnt", "cryptsetup luksDump",
                                                                    "cryptsetup luksUUID"))]



class DiskEncrypt(DiskSandbox):
    def test_the_plan_is_right_for_every_kind_of_disk(self):
        p = self.plan()
        self.assertEqual((p["/dev/sdb1"]["method"], p["/dev/sdb1"]["can_apply"]), ("shrink-online", True))
        self.assertEqual((p["/dev/sdb2"]["method"], p["/dev/sdb2"]["can_apply"]), ("shrink-offline", True))
        self.assertEqual((p["/dev/sdb3"]["method"], p["/dev/sdb3"]["can_apply"]), ("unmount-first", False))
        self.assertEqual((p["/dev/sdb4"]["method"], p["/dev/sdb4"]["can_apply"]), ("xfs", False))
        self.assertTrue(any("cannot shrink" in n for n in p["/dev/sdb4"]["notes"]))
        self.assertTrue(any("100 MiB are free right after" in n for n in p["/dev/sdb4"]["notes"]))
        self.assertTrue(any("detached" in n for n in p["/dev/sdb4"]["notes"]))
        self.assertEqual((p["/dev/sdb5"]["method"], p["/dev/sdb5"]["can_apply"]), ("windows", False))
        self.assertTrue(any("BitLocker" in n for n in p["/dev/sdb5"]["notes"]))
        self.assertEqual(p["/dev/sda3"]["method"], "encrypted")
        self.assertIn("LVM on LUKS", p["/dev/sda3"]["notes"][0])
        self.assertNotIn("/dev/mapper/fedora-root", p)      # inside LUKS: covered by sda3
        for never, why in (("/dev/sda1", "EFI"), ("/dev/sda2", "/boot"), ("/dev/sdc1", "removable")):
            self.assertEqual(p[never]["method"], "never", never)
            self.assertFalse(p[never]["can_apply"])
            self.assertIn(why, p[never]["notes"][0])
        self.assertEqual(p["/dev/sdb1"]["backup"], "no verified backup")
        self.assertIn("min", p["/dev/sdb1"]["time"])

    def test_plan_is_read_only(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(self.m.main(["plan"]), 0)
        self.assertEqual(self.acted(), [])
        self.assertIn("/dev/sdb4  xfs", out.getvalue())

    def test_the_backup_age_is_reported(self):
        self.receipt("U1", 2)
        self.assertEqual(self.plan()["/dev/sdb1"]["backup"], "verified backup 2.0 h old")
        self.receipt("U1", 30)
        self.assertIn("older than 24 h", self.plan()["/dev/sdb1"]["backup"])
        self.receipt("U1", -5)                               # a receipt from the future counts as none
        self.assertEqual(self.plan()["/dev/sdb1"]["backup"], "no verified backup")

    def test_apply_refuses_what_it_cannot_do(self):
        for device in ("/dev/sdb3", "/dev/sdb4", "/dev/sdb5", "/dev/sda1", "/dev/sda2", "/dev/sda3", "/dev/sdc1",
                       "/dev/nope"):
            self.receipt("U3", 1)
            code, err = self.apply(device, os.path.basename(device))
            self.assertEqual(code, 1, device)
        self.assertEqual(self.acted(), [])

    def test_apply_refuses_without_a_fresh_verified_backup(self):
        for setup in (None, ("U1", 30, True), ("U1", 1, False), ("U1", -3, True), ("U2", 1, True)):
            with self.subTest(setup=setup):
                for f in (self.root / self.m.RECEIPTS.lstrip("/")).glob("*") if (self.root / self.m.RECEIPTS.lstrip("/")).exists() else []:
                    f.unlink()
                if setup:
                    self.receipt(*setup)
                code, err = self.apply("/dev/sdb1", "sdb1")
                self.assertEqual(code, 1)
                self.assertIn("verified backup", err)
        self.assertEqual(self.acted(), [])

    def test_apply_refuses_without_the_owners_approval(self):
        self.receipt("U1", 1)
        for answer in ("", "yes", "sdb2", "y"):
            code, err = self.apply("/dev/sdb1", answer)
            self.assertEqual(code, 1)
            self.assertIn("not approved", err)
        self.assertEqual(self.acted(), [])

    def test_one_disk_at_a_time(self):
        self.receipt("U1", 1)
        lock = self.root / "run/lock/mios-disk-encrypt.lock"
        with open(lock, "w") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 1)
        self.assertIn("one at a time", err)
        busy = luks("tpm2")
        busy["config"]["requirements"] = {"mandatory": ["online-reencrypt-v2"]}
        (self.fake / "luks/sda3.json").write_text(json.dumps(busy))
        code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 1)
        self.assertIn("still being encrypted", err)
        self.assertEqual(self.acted(), [])

    def test_a_mounted_btrfs_disk_is_shrunk_encrypted_online_and_enrolled_in_order(self):
        self.receipt("U1", 1)
        with mock.patch.dict(os.environ, {"PASSWORD": "not-a-real-password"}):
            code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 0, err)
        # Unmounted before the header goes on the device (a mounted file system would write over it), and mounted
        # again through the mapping with its own options (subvol=) before the online part.
        self.assertEqual(self.acted(), [
            "btrfs filesystem resize -32m /data",
            "umount /data",
            "cryptsetup reencrypt --encrypt --type luks2 --init-only --reduce-device-size 32m /dev/sdb1 luks-sdb1",
            "mount -o rw,relatime,space_cache=v2,subvolid=257,subvol=/data /dev/mapper/luks-sdb1 /data",
            "cryptsetup reencrypt --resume-only /dev/sdb1"])
        screen = self.screen()
        self.assertIn("plan only", screen)
        self.assertIn("mios-luks-enroll --interactive", screen)   # named for the owner, never run by this tool
        self.assertIn("tpm2-device=auto", screen)
        # The crypttab line is shown before the long online part, not only at the end.
        self.assertLess(screen.index("/etc/crypttab"), screen.index("[4/6]"))

    def test_a_disk_whose_fstab_line_has_no_nofail_is_refused_until_it_has(self):
        self.receipt("U1", 1)
        (self.root / "etc/fstab").write_text("# comment\nUUID=R / xfs defaults 0 0\nUUID=U1 /data btrfs defaults 0 0\n")
        self.assertIn("no nofail", " ".join(self.plan()["/dev/sdb1"]["notes"]))
        code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 1)
        self.assertIn("nofail", err)
        self.assertEqual(self.acted(), [])
        (self.root / "etc/fstab").write_text("UUID=U1 /data btrfs defaults,nofail 0 0\n")
        code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 0, err)

    def test_an_encryption_that_does_not_start_mounts_the_disk_again(self):
        self.receipt("U1", 1)
        (self.fake / "fail-reencrypt").write_text("")
        code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 1)
        self.assertEqual(self.acted(), [
            "btrfs filesystem resize -32m /data",
            "umount /data",
            "cryptsetup reencrypt --encrypt --type luks2 --init-only --reduce-device-size 32m /dev/sdb1 luks-sdb1",
            "mount -o rw,relatime,space_cache=v2,subvolid=257,subvol=/data /dev/sdb1 /data"])
        self.assertIn("mounted again", self.screen())

    def test_a_running_root_or_a_btrfs_mounted_twice_is_never_encrypted_in_place(self):
        layout = disks()
        sdb = layout["blockdevices"][1]["children"]
        sdb[0]["mountpoints"] = ["/", "/home"]
        sdb.append(part("sdb6", "btrfs", 10 * GIB, None, start=2048 + 60 * GIB // 512, uuid="U6",
                        mountpoints=["/srv/a", "/srv/b"]))
        (self.fake / "lsblk.json").write_text(json.dumps(layout))
        p = self.plan()
        self.assertEqual((p["/dev/sdb1"]["method"], p["/dev/sdb1"]["can_apply"]), ("rescue-boot", False))
        self.assertEqual((p["/dev/sdb6"]["method"], p["/dev/sdb6"]["can_apply"]), ("manual", False))
        for device, uuid in (("/dev/sdb1", "U1"), ("/dev/sdb6", "U6")):
            self.receipt(uuid, 1)
            code, err = self.apply(device, os.path.basename(device))
            self.assertEqual(code, 1, device)
        self.assertEqual(self.acted(), [])

    def test_a_backup_on_the_same_file_system_or_disk_is_not_other_media(self):
        (self.root / "data").mkdir()
        for source, same in (("/dev/sdb1[/backup]", True),   # another Btrfs subvolume: its own st_dev, same disk
                             ("/dev/sdb2", True),            # another partition of the same disk
                             ("/dev/sdx1", False)):          # a disk of its own
            with self.subTest(source=source):
                (self.fake / "findmnt.json").write_text(json.dumps({"filesystems": [{"uuid": "OTHER", "source": source}]}))
                self.assertEqual(self.m.same_disk(str(self.tmp), "/dev/sdb1"), same)
        (self.fake / "findmnt.json").write_text(json.dumps({"filesystems": [{"uuid": "U1", "source": "/dev/mapper/x"}]}))
        self.assertTrue(self.m.same_disk(str(self.tmp), "/dev/sdb1"))
        (self.fake / "findmnt.json").unlink()
        with self.assertRaises(self.m.Refused):
            self.m.same_disk(str(self.tmp), "/dev/sdb1")

    def test_an_unmounted_ext4_disk_is_checked_and_shrunk_by_32_mib(self):
        self.receipt("U2", 1)
        code, err = self.apply("/dev/sdb2", "sdb2")
        self.assertEqual(code, 0, err)
        acted = self.acted()
        self.assertEqual(acted[:2], ["e2fsck -f -p /dev/sdb2", f"resize2fs /dev/sdb2 {(10 * GIB - 32 * 1024 * 1024) // 1024}K"])
        self.assertNotIn("umount", " ".join(acted))

    def test_backup_check_compares_and_refuses_a_backup_that_differs(self):
        source, backup = self.root / "data", self.tmp / "backup"
        for folder in (source, backup):
            (folder / "sub").mkdir(parents=True)
            (folder / "a.txt").write_text("alpha")
            (folder / "sub/b.bin").write_bytes(b"\x00" * 100)
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(self.m.main(["backup-check", "--disk", "/dev/sdb1", "--backup", str(backup)]), 1)
        self.assertIn("same disk", err.getvalue())             # both are in this throwaway folder
        with mock.patch.object(self.m, "same_media", return_value=False):
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.m.main(["backup-check", "--disk", "/dev/sdb1", "--backup", str(backup)]), 0)
            self.assertEqual(self.plan()["/dev/sdb1"]["backup"], "verified backup 0.0 h old")
            (backup / "a.txt").write_text("alphX")             # same size, other bytes
            (self.root / self.m.RECEIPTS.lstrip("/") / "U1.json").unlink()
            with contextlib.redirect_stderr(io.StringIO()) as err2, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.m.main(["backup-check", "--disk", "/dev/sdb1", "--backup", str(backup)]), 1)
            self.assertIn("1 of 2 compared differ", err2.getvalue())
            (backup / "sub/b.bin").unlink()
            with contextlib.redirect_stderr(io.StringIO()) as err3, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(self.m.main(["backup-check", "--disk", "/dev/sdb1", "--backup", str(backup)]), 1)
            self.assertIn("1 files missing", err3.getvalue())
        self.assertEqual(self.plan()["/dev/sdb1"]["backup"], "no verified backup")


class ApplyGate(DiskSandbox):
    """apply is off by default: the vendor SSOT ships [security.luks].in_place_apply = false."""

    def ssot(self, body: str) -> dict:
        if self.settings_on:
            self.settings.stop()
            self.settings_on = False
        vendor = self.tmp / "vendor.toml"
        vendor.write_text(body)
        env = mock.patch.dict(os.environ, {"MIOS_VENDOR_TOML": str(vendor), "MIOS_HOST_TOML": str(self.tmp / "no-host.toml"),
                                           "MIOS_USER_TOML": str(self.tmp / "no-user.toml"), "MIOS_RESOLVER_NATIVE": "0"})
        env.start()
        self.addCleanup(env.stop)
        import mios_toml
        mios_toml.clear_cache()
        self.addCleanup(mios_toml.clear_cache)
        return self.m.settings()

    def test_the_vendor_ssot_ships_apply_off(self):
        luks = SSOT["security"]["luks"]
        self.assertIs(luks["in_place_apply"], False)
        self.assertIsInstance(luks["backup_max_age_h"], int)

    def test_apply_is_refused_while_the_gate_is_off_and_nothing_runs(self):
        self.assertEqual(self.ssot("[security.luks]\nenabled = false\n"), {"backup_max_age_h": 24, "in_place_apply": False})
        self.receipt("U1", 1)
        code, err = self.apply("/dev/sdb1", "sdb1")
        self.assertEqual(code, 1)
        self.assertIn("in_place_apply", err)
        self.assertEqual(self.acted(), [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(self.m.main(["plan"]), 0)        # read-only plan still works with the gate off

    def test_the_gate_opens_only_on_a_true_boolean(self):
        self.assertTrue(self.ssot("[security.luks]\nin_place_apply = true\nbackup_max_age_h = 6\n")["in_place_apply"])
        for bad in ('in_place_apply = "yes"', "backup_max_age_h = 0", 'backup_max_age_h = "24"'):
            with self.subTest(bad=bad), self.assertRaises(self.m.Refused):
                self.ssot(f"[security.luks]\n{bad}\n")

    def test_no_unit_or_timer_starts_the_tool(self):
        units = [p for d in ("usr/lib/systemd/system", "usr/lib/systemd/user", "usr/share/containers/systemd", "etc/systemd")
                 if (REPO / d).is_dir() for p in (REPO / d).rglob("*") if p.is_file()]
        self.assertTrue(units)
        self.assertEqual([str(p) for p in units if "mios-disk-encrypt" in p.read_text(errors="replace")], [])


if __name__ == "__main__":
    unittest.main()
