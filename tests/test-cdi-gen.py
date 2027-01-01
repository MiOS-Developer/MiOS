#!/usr/bin/env python3
# AI-hint: Private GPU hardware for src/mios-rs/mios-tests/src/security_accounts/sandboxes.rs, the last user; the cases are in src/mios-rs/mios-tests/src/audio_video_gpu/cdi.rs and mios-runtime's mios_cdi_gen.rs.
# AI-doc: usr/share/doc/mios/manual/ch20-container-device-interface-plumbing.md
# AI-related: usr/libexec/mios/mios-cdi-gen, src/mios-rs/mios-tests/src/security_accounts/sandboxes.rs
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

_ROOT = Path(__file__).resolve().parent.parent
_MIOSD = str(_ROOT / "tools/lib/miosd.sh")


class Hardware:
    """Drive mios-cdi-gen against private /dev, /sys and /proc trees and a stub toolkit; no host device mutation."""

    def __init__(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-cdi-hardware-")
        self.root = Path(self.temp.name)
        self.characters = set()
        self.output = self.root / "output"
        self.scope = self.root / "scope.toml"
        self.toolkit = True
        self.tool_status = 0
        self.tool_error = ""
        self.tool_output = None
        self.after_generate = ""
        self.calls = self.root / "toolkit-calls"
        self.hook = self.root / "driver/nvidia-cdi-hook"
        self.hook.parent.mkdir()
        self.hook.write_text("#!/bin/sh\nexit 0\n")
        self.hook.chmod(0o755)
        self.library = self.root / "driver/libcuda.so"
        self.library.write_bytes(b"private driver library")
        # A closed PATH, so a real toolkit on this machine is never found.
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name in ("bash", "sh", "cat", "ln", "grep", "dirname"):
            (self.bin / name).symlink_to(shutil.which(name))

    def path(self, path):
        return str(self.root / path.lstrip("/"))

    def write(self, path, text=""):
        target = Path(self.path(path))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        return target

    def character(self, path):
        """/dev/null is the one character device every machine has, so links to it stand for GPU nodes."""
        self.remove(path)
        target = Path(self.path(path))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.symlink_to("/dev/null")
        self.characters.add(path)

    def remove(self, path):
        Path(self.path(path)).unlink(missing_ok=True)
        self.characters.discard(path)

    def driver(self, device, name):
        target = Path(self.path(device + "/driver"))
        if target.is_symlink():
            target.unlink()
        target.parent.mkdir(parents=True, exist_ok=True)
        target.symlink_to("/sys/bus/pci/drivers/" + name)

    def nvidia(self, address="0000:01:00.0", minor=0, driver="nvidia"):
        pci = "/sys/bus/pci/devices/" + address
        self.write(pci + "/vendor", "0x10de")
        self.write(pci + "/class", "0x030000")
        self.driver(pci, driver)
        self.write("/proc/driver/nvidia/gpus/" + address + "/information", f"Device Minor: {minor}\n")
        for path in (f"/dev/nvidia{minor}", "/dev/nvidiactl", "/dev/nvidia-uvm"):
            self.character(path)

    def dri(self, index=128, vendor="0x1002", driver="amdgpu"):
        render = "/dev/dri/renderD" + str(index)
        card = "/dev/dri/card" + str(index - 128)
        pci = "/sys/class/drm/" + Path(render).name + "/device"
        self.character(render)
        self.character(card)
        self.write(pci + "/vendor", vendor)
        self.write(pci + "/drm/" + Path(card).name)
        self.driver(pci, driver)

    def official_spec(self):
        paths = sorted(path for path in self.characters
                       if path.startswith("/dev/nvidia") and path[11:].isdigit())
        devices = [{"name": Path(path).name[6:], "containerEdits": {"deviceNodes": [{"path": path}]}}
                   for path in paths]
        if "/dev/dxg" in self.characters and not paths:
            devices = [{"name": "0", "containerEdits": {"deviceNodes": [{"path": "/dev/dxg"}]}}]
        if devices:
            devices.append({"name": "all", "containerEdits": {
                "deviceNodes": [node for device in devices for node in device["containerEdits"]["deviceNodes"]]}})
        return {
            "cdiVersion": "0.8.0", "kind": "nvidia.com/gpu",
            "annotations": {"fixture": "official-toolkit-output"},
            "devices": devices,
            "containerEdits": {
                "deviceNodes": [{"path": path} for path in ("/dev/nvidiactl", "/dev/nvidia-uvm")
                                if path in self.characters],
                "env": ["NVIDIA_VISIBLE_DEVICES=void"],
                "mounts": [{"hostPath": str(self.library), "containerPath": "/usr/lib64/libcuda.so",
                            "options": ["ro", "nosuid", "nodev", "bind"]}],
                "hooks": [{"hookName": "createContainer", "path": str(self.hook),
                           "args": ["nvidia-cdi-hook", "update-ldcache"]}],
            },
        }

    def write_toolkit(self):
        tool = self.bin / "nvidia-ctk"
        tool.unlink(missing_ok=True)
        self.calls.unlink(missing_ok=True)
        if not self.toolkit:
            return
        answer = self.root / "toolkit-output"
        answer.write_text(json.dumps(self.official_spec()) if self.tool_output is None else self.tool_output)
        tool.write_text(f"""#!/bin/sh
printf '%s\\n' "$@" >>'{self.calls}'
{self.after_generate}
cat '{answer}'
echo '{self.tool_error}' >&2
exit {self.tool_status}
""")
        tool.chmod(0o755)

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.temp.cleanup()

    def cli(self, *args):
        self.write_toolkit()
        env = dict(os.environ, PATH=str(self.bin), MIOS_CDI_GEN_ROOT=str(self.root), MIOS_CDI_GEN_TOML=str(self.scope))
        result = subprocess.run([_MIOSD, "mios-cdi-gen", "--output-dir", str(self.output), "--json", *args],
                                env=env, text=True, capture_output=True, timeout=30)
        if result.returncode == 127:
            raise unittest.SkipTest(result.stderr.strip())
        return result.returncode, json.loads(result.stdout)
