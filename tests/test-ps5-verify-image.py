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


class FlashAdmission(unittest.TestCase):
    """Exercise only the writer's pure validators. No installer, device or loop."""
    def setUp(self):
        self.source = (ROOT / "usr/libexec/mios/ps5/mios-ps5").read_text(encoding="utf-8")

    def check_fragment(self, name, args, data="", *, ok):
        import sys
        body = self.source.split("\nflash_" + name + "() {\n", 1)[1]
        if name == "layout":
            code = body.split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        else:
            code = body.split("python3 -I -c '\n", 1)[1].split("\n' ", 1)[0]
        result = subprocess.run([sys.executable, "-I", "-B", "-c", code, *args],
                                input=data, capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode == 0, ok, result.stderr)
        return result.stdout

    def test_target_identity_and_source_exclusion(self):
        import json
        def row(path, name, number):
            return {"path": path, "model": name, "type": "disk", "tran": "usb",
                    "serial": name+"-serial", "wwn": None, "maj:min": number,
                    "mountpoints": [None], "ro": False, "log-sec": 512, "size": 1 << 34}
        a, b = row("stick", "small", "8:0"), row("ssd", "large", "8:16")
        def check(rows, ok=False):
            return self.check_fragment("inventory", ["stick", "small", "ssd", "large"],
                                       json.dumps({"blockdevices": rows}), ok=ok)
        before = check([a, b], True)
        self.assertNotEqual(before, check([dict(a, serial="swapped"), b], True))
        check([a, b, row("other", "small", "8:32")])
        check([a, dict(b, serial=a["serial"])])
        check([a, {**b, "maj:min": a["maj:min"]}])
        check([a, dict(b, children=[{"type": "part", "mountpoints": ["/var/lib/containers"], "ro": False}])])
        check([dict(a, mountpoints=["/"]), b])
        check([dict(a, ro=True), b])
        check([dict(a, model="small extra"), b])

    def test_provenance_subject_and_revision(self):
        import base64
        import json
        statement = {"predicateType": "https://slsa.dev/provenance/v1",
                     "subject": [{"digest": {"sha256": "a"*64}}],
                     "predicate": {"buildDefinition": {"externalParameters": {"source": {
                         "uri": "https://github.com/MiOS-Developer/MiOS", "digest": {"sha1": "b"*40}}}}}}
        envelope = json.dumps({"payload": base64.b64encode(json.dumps(statement).encode()).decode()})
        for digest, revision, ok in [("a", "b", True), ("c", "b", False), ("a", "d", False)]:
            self.check_fragment("provenance", [digest*64, revision*40], envelope, ok=ok)

    def test_geometry_rejects_corruption_in_either_copy(self):
        import struct
        import uuid
        import zlib
        # Compact geometry uses the same header and table lengths as m2-init.
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "fixture.raw"
            args = [str(path), "8192", "0", "0", "target"]
            kind = uuid.UUID("0fc63daf-8483-4772-8e79-3d69d8477de4").bytes_le
            table = struct.pack("<16s16sQQQ72s", kind, bytes(range(16)), 2048, 6143, 0,
                                "target".encode("utf-16-le")).ljust(4096, b"\0")
            with path.open("wb") as f:
                for here, other, offset in [(1, 8191, 2), (8191, 1, 8183)]:
                    h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 65536, 92, 0, 0,
                                    here, other, 10, 8182, bytes(range(16)), offset, 32, 128, zlib.crc32(table))
                    f.seek(here*512)
                    f.write(h[:16]+struct.pack("<I", zlib.crc32(h))+h[20:])
                    f.seek(offset*512)
                    f.write(table)
            self.assertTrue(self.check_fragment("layout", args, ok=True).startswith("2048 6143 "))
            self.check_fragment("layout", args[:-1]+["wrong"], ok=False)
            for sector in (1, 2, 8183, 8191):
                with path.open("r+b") as f:
                    f.seek(sector*512)
                    old = f.read(1)
                    f.seek(-1, 1)
                    f.write(b"!")
                self.check_fragment("layout", args, ok=False)
                with path.open("r+b") as f:
                    f.seek(sector*512)
                    f.write(old)


if __name__ == "__main__":
    unittest.main()
