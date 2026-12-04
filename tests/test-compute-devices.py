#!/usr/bin/env python3
# AI-hint: Tests compute_devices.py with made-up hardware: what a machine really has, and which saved entries are refused.
# AI-related: usr/libexec/mios/ai/compute_devices.py
import copy
import importlib.util
import tempfile
import unittest
from pathlib import Path

SOURCE = Path(__file__).resolve().parent.parent / "usr/libexec/mios/ai/compute_devices.py"
spec = importlib.util.spec_from_file_location("compute_devices", SOURCE)
cd = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cd)

NVIDIA, AMD, NPU, SPARE = "0000:01:00.0", "0000:7a:00.0", "0000:7b:00.1", "0000:02:00.0"


class Machine:
    """A made-up /sys and /proc."""

    def __init__(self, test, boot="first-start"):
        tmp = tempfile.TemporaryDirectory()
        test.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.file("proc/sys/kernel/random/boot_id", boot)
        self.file("proc/meminfo", "MemTotal:       33554432 kB\nMemAvailable:   1 kB")
        self.nvidia = {}

    def file(self, path, text):
        path = self.root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text + "\n")

    def pci(self, address, vendor, driver, cls="0x030000", render=True, vram=None):
        path = f"sys/bus/pci/devices/{address}"
        self.file(f"{path}/class", cls)
        self.file(f"{path}/vendor", vendor)
        self.bind(address, driver)
        if render:
            (self.root / path / "drm/renderD128").mkdir(parents=True)
        if vram:
            self.file(f"{path}/mem_info_vram_total", str(vram << 20))

    def bind(self, address, driver):
        target = self.root / "sys/bus/pci/drivers" / driver
        target.mkdir(parents=True, exist_ok=True)
        link = self.root / "sys/bus/pci/devices" / address / "driver"
        link.unlink(missing_ok=True)
        link.symlink_to(target)

    def npu(self, address):
        self.pci(address, "0x1022", "amdxdna", cls="0x118000", render=False)
        accel = self.root / "sys/class/accel/accel0"
        accel.mkdir(parents=True)
        (accel / "device").symlink_to(self.root / "sys/bus/pci/devices" / address)

    def read(self):
        return cd.devices(self.root, 4096, self.nvidia)


class TestDevices(unittest.TestCase):
    def setUp(self):
        self.m = Machine(self)
        self.m.pci(NVIDIA, "0x10de", "nvidia")
        self.m.nvidia[NVIDIA] = 24564
        self.m.pci(AMD, "0x1002", "amdgpu", vram=512)
        self.m.npu(NPU)

    def test_each_device_is_listed_once_with_its_facts(self):
        boot = {"boot": "first-start"}
        self.assertEqual(self.m.read(), [
            boot | {"id": "cpu", "kind": "cpu", "driver": "", "apis": ["cpu"], "memory_mib": 32768, "separate": True},
            boot | {"id": NVIDIA, "kind": "gpu", "driver": "nvidia", "apis": ["cuda", "vulkan"], "memory_mib": 24564,
                    "separate": True},
            boot | {"id": AMD, "kind": "gpu", "driver": "amdgpu", "apis": ["vulkan"], "memory_mib": 512,
                    "separate": False},
            boot | {"id": NPU, "kind": "npu", "driver": "amdxdna", "apis": [], "memory_mib": None, "separate": False},
        ])

    def test_an_amd_card_with_its_own_memory_is_separate(self):
        self.m.pci(SPARE, "0x1002", "amdgpu", vram=16384)
        self.assertTrue(next(d for d in self.m.read() if d["id"] == SPARE)["separate"])

    def test_a_machine_without_a_gpu_still_has_its_cpu(self):
        self.assertEqual([d["id"] for d in Machine(self).read()], ["cpu"])

    def test_a_virtual_gpu_is_not_a_device(self):
        self.m.pci(SPARE, "0x1af4", "virtio-pci")
        self.m.pci("0000:01:00.4", "0x10de", "nvidia")
        self.m.file("sys/bus/pci/devices/0000:01:00.4/physfn/class", "0x030000")
        self.assertEqual([d["id"] for d in self.m.read()], ["cpu", NVIDIA, AMD, NPU])

    def test_wsl_uses_the_nvidia_gpu_of_the_windows_machine(self):
        wsl = Machine(self)
        wsl.pci("44b7:00:00.0", "0x1414", "dxgkrnl", cls="0x030200", render=False)
        wsl.nvidia[NVIDIA] = 8192
        self.assertEqual([(d["id"], d["kind"], d["driver"], d["apis"], d["memory_mib"]) for d in wsl.read()[1:]],
                         [(NVIDIA, "gpu", "dxgkrnl", ["cuda"], 8192)])
        self.assertEqual(cd.refused(wsl.read(), wsl.read()), [])

    def test_a_gpu_that_is_not_ready_offers_nothing(self):
        self.m.nvidia.clear()                       # its driver does not answer
        self.m.bind(AMD, "vfio-pci")                # given to a virtual machine
        self.assertEqual([d["apis"] for d in self.m.read()], [["cpu"], [], [], []])

    def test_vulkan_needs_a_render_device(self):
        self.m.pci(SPARE, "0x10de", "nvidia", render=False)
        self.m.nvidia[SPARE] = 8192
        self.assertEqual(next(d for d in self.m.read() if d["id"] == SPARE)["apis"], ["cuda"])


class TestRefused(unittest.TestCase):
    def setUp(self):
        self.m = Machine(self)
        self.m.pci(NVIDIA, "0x10de", "nvidia")
        self.m.nvidia[NVIDIA] = 24564
        self.m.npu(NPU)
        self.saved = self.m.read()

    def test_true_entries_pass(self):
        self.assertEqual(cd.refused(copy.deepcopy(self.saved), self.m.read()), [])

    def test_false_entries_are_refused(self):
        cpu, gpu, npu = self.saved
        for name, entry in {
            "an NPU that its engine calls a GPU": npu | {"kind": "gpu", "apis": ["openvino"]},
            "an API that the device does not have": gpu | {"apis": ["cuda", "hip"]},
            "free memory instead of all memory": gpu | {"memory_mib": 20000},
            "an extra value": gpu | {"free_mib": 20000},
            "a missing value": {k: v for k, v in gpu.items() if k != "separate"},
            "another type": gpu | {"separate": 1},
            "a GPU that is not there": gpu | {"id": SPARE},
            "the CPU as a GPU": cpu | {"kind": "gpu"},
        }.items():
            with self.subTest(name):
                self.assertEqual(cd.refused([cpu, entry], self.m.read()), [entry])

    def test_a_file_without_a_list_is_refused(self):
        for text in ({}, None, {"cpu": self.saved[0]}, "cpu"):
            self.assertEqual(cd.refused(text, self.m.read()), [text])

    def test_one_gpu_does_not_count_twice(self):
        gpu = self.saved[1]
        self.assertEqual(cd.refused([gpu, gpu], self.m.read()), [gpu])

    def test_old_entries_are_refused(self):
        self.m.file("proc/sys/kernel/random/boot_id", "second-start")
        self.assertEqual(cd.refused(self.saved, self.m.read()), self.saved)

    def test_a_gpu_given_away_since_then_is_refused(self):
        self.m.bind(NVIDIA, "vfio-pci")
        self.assertEqual(cd.refused(self.saved, self.m.read()), [self.saved[1]])


if __name__ == "__main__":
    unittest.main()
