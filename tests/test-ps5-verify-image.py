#!/usr/bin/env python3
"""tools/ps5-verify-image.sh against a tiny fixture root (no container store)."""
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
    put(f"{k}/config",
        "CONFIG_BLK_DEV_NVME=y\nCONFIG_DRM_AMDGPU=m\nCONFIG_HID_PLAYSTATION=m\n"
        "CONFIG_BT_HCIBTUSB=m\nCONFIG_NETFILTER_XT_MATCH_NFACCT=m\n"
        "CONFIG_NETFILTER_NETLINK_ACCT=m\n")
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

    def test_missing_nfacct_fails(self):
        build(self.root)
        cfg = self.root / "usr/lib/modules/7.3.3-ps5/config"
        cfg.write_text(cfg.read_text().replace("CONFIG_NETFILTER_XT_MATCH_NFACCT=m\n",
                                               "# CONFIG_NETFILTER_XT_MATCH_NFACCT is not set\n"))
        self.assertFails("kernel-nfacct", self.run_tool())


if __name__ == "__main__":
    unittest.main()
