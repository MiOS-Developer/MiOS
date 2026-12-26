#!/usr/bin/env python3
"""PS5 rootfs verification and checked installation with a fake Podman store.

Disk cases require root, udev and disposable loop devices. The rootfs fixtures
do not require a container store or any block devices.
"""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "tools" / "ps5-verify-image.sh"
KARGS = ["console=tty0", "mitigations=off"]
CONFIG = (
    '[ps5]\nimage = "localhost/mios-ps5:latest"\nroot_label = "mios-ps5-m2"\n'
    'rescue_label = "mios-ps5-rescue"\nkargs = ["console=tty0", "mitigations=off"]\n'
)


def stage1(root_label="mios-ps5-m2", rescue="mios-ps5-rescue"):
    """A zstd newc cpio holding only `init`, as the Containerfile builds it."""
    work = Path(tempfile.mkdtemp())
    try:
        (work / "init").write_text(f"#!/bin/sh\nROOT=LABEL={root_label}\nFALLBACK=LABEL={rescue}\n")
        listing = subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=work, input=b"init\n",
                                 capture_output=True, check=True).stdout
        return subprocess.run(["zstd", "-q", "-c"], input=listing, capture_output=True, check=True).stdout
    finally:
        shutil.rmtree(work)


def build(dest, stage1_img="ok", kernel=b"kernel", root_label="mios-ps5-m2"):
    def put(rel, data=b"x", mode=0o644):
        f = dest / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_bytes(data if isinstance(data, bytes) else data.encode())
        f.chmod(mode)

    k = "usr/lib/modules/7.3.3-ps5"
    if stage1_img == "ok":
        put("usr/lib/ps5-boot/stage1.img", stage1(root_label))
    put(f"{k}/vmlinuz", kernel)
    put(f"{k}/initramfs.img", b"initrd")
    put(f"{k}/config", "CONFIG_BLK_DEV_NVME=y\nCONFIG_DRM_AMDGPU=m\nCONFIG_HID_PLAYSTATION=m\nCONFIG_BT_HCIBTUSB=m\n")
    put("usr/lib/firmware/amdgpu/cyan_skillfish2_sdma.bin")
    for p in ("usr/bin/gamescope", "usr/bin/steam", "usr/bin/Hyprland"):
        put(p, b"#!/bin/sh\n", 0o755)
    put("usr/share/wayland-sessions/mios-ps5-gaming.desktop",
        "[Desktop Entry]\nExec=/usr/libexec/mios/ps5/mios-ps5 gaming-session\n")
    put("usr/libexec/mios/ps5/ps5_control", b"elf", 0o755)
    put("usr/libexec/mios/ps5/mios-ps5", b"#!/bin/bash\n", 0o755)
    sysd = "usr/lib/systemd/system/"
    put(sysd + "mios-ps5-control.service", "[Service]\nExecStart=-/usr/libexec/mios/ps5/ps5_control --fan on\n")
    for u in ("mios-ps5-clock-sync.service", "mios-ps5-warm-reboot.service", "boot-efi.mount"):
        put(sysd + u, "[Unit]\n")
    put("usr/lib/bootc/kargs.d/10-mios-ps5.toml", "kargs = [\n" + "".join(f'    "{a}",\n' for a in KARGS) + "]\n")
    put("usr/share/mios/source-revision", "29ce9ccda205\n")


class VerifyImage(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.cfg = self.tmp / "mios.toml"
        self.cfg.write_text(CONFIG)
        self.root = self.tmp / "root"
        self.root.mkdir()

    def run_tool(self, *extra):
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_PS5_")}
        return subprocess.run(["bash", str(TOOL), "--rootfs", str(self.root), "--config", str(self.cfg), *extra],
                              capture_output=True, text=True, env=env)

    def assertFails(self, name, r):
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertRegex(r.stdout, rf"(?m)^FAIL {name}\b")

    def test_complete_fixture_passes(self):
        build(self.root)
        r = self.run_tool("--revision", "29ce9ccda205")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("FAIL", r.stdout)
        self.assertRegex(r.stdout, r"(?m)^PASS kernel .*sha256=[0-9a-f]{64}")
        self.assertRegex(r.stdout, r"(?m)^PASS stage1 .*sha256=[0-9a-f]{64}")

    def test_missing_stage1_fails(self):
        build(self.root, stage1_img="none")
        r = self.run_tool()
        self.assertFails("stage1", r)
        self.assertFails("boot-labels", r)

    def test_empty_kernel_fails(self):
        build(self.root, kernel=b"")
        self.assertFails("kernel", self.run_tool())

    def test_wrong_root_label_fails(self):
        build(self.root, root_label="mios-ps5-usb")
        self.assertFails("boot-labels", self.run_tool())

    def test_config_label_mismatch_fails(self):
        build(self.root)
        self.cfg.write_text(CONFIG.replace("mios-ps5-m2", "other-label"))
        self.assertFails("boot-labels", self.run_tool())

    def test_wrong_revision_fails(self):
        build(self.root)
        self.assertFails("revision", self.run_tool("--revision", "deadbeef0000"))

    def test_missing_ps5_control_fails(self):
        build(self.root)
        (self.root / "usr/libexec/mios/ps5/ps5_control").unlink()
        self.assertFails("ps5-control", self.run_tool())


PS5_TOOL = ROOT / "usr/libexec/mios/ps5/mios-ps5"
IMAGE = "localhost/mios-ps5:test"
TOOLS = ("losetup", "sfdisk", "wipefs", "mkfs.vfat", "mkfs.ext4", "udevadm", "findmnt")

PODMAN = r'''#!/usr/bin/env python3
import json, os, pathlib, sys
d = pathlib.Path(os.environ["FAKE"]); a = sys.argv[1:]
have = (d / "have").read_text().split()
with open(d / "calls", "a") as f: f.write(json.dumps(a) + "\n")
def system(r):
    m = r / "usr/lib/modules/7"; m.mkdir(parents=True, exist_ok=True)
    (m / "vmlinuz").write_text("kernel"); (m / "config").write_text("CONFIG_BLK_DEV_NVME=y\n")
    s = r / "usr/lib/ps5-boot"; s.mkdir(parents=True, exist_ok=True); (s / "stage1.img").write_text("stage1")
if a[:2] == ["image", "exists"]: sys.exit(a[2] not in have)
if a[:2] == ["image", "mount"]: system(d / "rootfs"); print(d / "rootfs")
elif a[0] == "history": print(json.dumps([{"size": int((d / "layer").read_text())}, {"size": 1}]))
elif a[0] == "build":
    sys.stdin.read(); (d / "have").write_text("\n".join(have + [a[a.index("-t") + 1]]))
elif a[0] == "run" and "--privileged" in a:
    t = pathlib.Path(next(v for v in a if v.endswith(":/target")).rsplit(":", 1)[0])
    dep = t / "ostree/deploy/default/deploy/abc.0"; (dep / "etc").mkdir(parents=True)
    (t / "ostree/deploy/default/var").mkdir(); (t / "boot").mkdir(); system(dep)
elif a[0] == "run": print((d / "bound").read_text(), end="")
'''
LSBLK = r'''#!/bin/sh
case "$1 $2" in "-dnro TYPE") echo disk ;; "-dno MODEL") echo "TEST DISK" ;; *) exec /usr/bin/lsblk "$@" ;; esac
'''


def run(*cmd, **kw):
    return subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)


def usable():
    if not hasattr(os, "geteuid") or os.geteuid() != 0 or any(shutil.which(t) is None for t in TOOLS):
        return False
    return run("losetup", "-f").returncode == 0 and run("udevadm", "control", "--ping").returncode == 0


@unittest.skipUnless(usable(), "needs root, loop devices and udev")
class Disks(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ps5-disks.", dir="/var/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp)
        (self.tmp / "bin").mkdir()
        for name, text in (("podman", PODMAN), ("lsblk", LSBLK)):
            (self.tmp / "bin" / name).write_text(text)
            (self.tmp / "bin" / name).chmod(0o755)
        (self.tmp / "have").write_text(IMAGE)
        (self.tmp / "bound").write_text("")
        (self.tmp / "layer").write_text("1000")
        (self.tmp / "key").write_text("tskey-test\n")
        self.stick = self.loop("stick", 1 << 30)
        self.ssd = self.loop("ssd", 6 << 30)
        # The stick was exFAT: its signature sits where the new FAT goes.
        with open(self.stick, "r+b") as f:
            f.seek(2048 * 512)
            f.write(b"\xeb\x76\x90EXFAT   " + bytes(499) + b"\x55\xaa")
        with open(self.ssd, "r+b") as f:
            f.write(b"PS5")
        self.ok(self.tool("-y", "m2-init"))

    def loop(self, name, size):
        path = self.tmp / name
        with open(path, "wb") as f:
            f.truncate(size)
        dev = run("losetup", "-P", "-f", "--show", path).stdout.strip()
        self.assertTrue(dev.startswith("/dev/loop"), dev)
        self.addCleanup(run, "losetup", "-d", dev)
        return dev

    def tool(self, *args):
        env = dict(os.environ, FAKE=str(self.tmp), TMPDIR=str(self.tmp), MIOS_PS5_M2_DISK=self.ssd,
                   PATH=f"{self.tmp / 'bin'}:{os.environ['PATH']}", MIOS_PS5_FAT_PARTLABEL=f"ps5test{os.getpid()}",
                   MIOS_PS5_ROOT_LABEL="ps5test-m2", MIOS_PS5_RESCUE_LABEL="ps5test-resc", MIOS_PS5_FAT_LABEL="PS5TEST")
        return run("bash", PS5_TOOL, *args, env=env, stdin=subprocess.DEVNULL)

    def flash(self, *more, model="TEST DISK"):
        return self.tool("-y", "flash", "--stick", self.stick, "--stick-model", model, "--disk", self.ssd,
                         "--disk-model", model, "--image", IMAGE, *more)

    def ok(self, r):
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def refused(self, r, text):
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn(text, r.stdout + r.stderr)
        with open(self.stick, "rb") as f:
            f.seek(2048 * 512 + 3)
            self.assertEqual(f.read(5), b"EXFAT", "the stick was written although the run was refused")

    def calls(self):
        return [json.loads(line) for line in (self.tmp / "calls").read_text().splitlines()]

    def test_flash_writes_both_and_exits_0(self):
        r = self.ok(self.flash("--tailnet", self.tmp / "key"))
        self.assertIn("EXIT 0", r.stdout)
        fat = self.tmp / "fat"
        fat.mkdir()
        self.ok(run("mount", "-t", "vfat", "-o", "ro", self.stick + "p2", fat))
        files = sorted(p.name for p in fat.iterdir())
        self.ok(run("umount", fat))
        self.assertEqual(files, ["bzImage", "cmdline.txt", "initrd.img", "vram.txt"])
        install = next(c for c in self.calls() if "--privileged" in c)
        self.assertIn("TMPDIR=/mios-spool", install)
        spool = next(v for v in install if v.endswith(":/mios-spool"))
        self.assertTrue(spool.startswith(f"{self.tmp}/mios-ps5-spool."), spool)
        self.assertEqual(list(self.tmp.glob("mios-ps5-spool.*")), [])
        root = self.tmp / "root"
        root.mkdir()
        self.ok(run("mount", "-t", "ext4", "-o", f"ro,noload,offset={67584 * 512}", self.ssd, root))
        key = root / "ostree/deploy/default/deploy/abc.0/etc/mios/ps5-tailnet.key"
        text, mode = key.read_text(), key.stat().st_mode & 0o777
        self.ok(run("umount", root))
        self.assertEqual((text, mode), ("tskey-test", 0o600))

    def test_wrong_model_is_refused(self):
        self.refused(self.flash(model="OTHER"), "Nothing written")
        alias = self.tmp / "stick-alias"
        alias.symlink_to(self.stick)
        self.refused(self.flash("--disk", alias), "same disk")

    def test_missing_bound_image_is_refused(self):
        (self.tmp / "bound").write_text("quay.io/x/y:1\n")
        self.refused(self.flash(), "missing bound image: quay.io/x/y:1")

    def test_without_bound_images_installs_a_derived_image(self):
        (self.tmp / "bound").write_text("quay.io/x/y:1\nlocalhost/z:1\n")
        r = self.ok(self.flash("--without-bound-images", "--target-imgref", "ghcr.io/o/i:1"))
        self.assertIn("not in any registry, copy it over yourself: localhost/z:1", r.stdout + r.stderr)
        install = next(c for c in self.calls() if "--privileged" in c)
        self.assertIn(IMAGE + "-unbound", install)
        self.assertEqual(install[install.index("--target-imgref") + 1], "ghcr.io/o/i:1")

    def test_spool_without_room_is_refused(self):
        (self.tmp / "layer").write_text(str(10**16))
        self.refused(self.flash(), "Set TMPDIR to a bigger disk")


if __name__ == "__main__":
    unittest.main()
