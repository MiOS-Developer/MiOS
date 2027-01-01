#!/usr/bin/env python3
# AI-hint: Consolidated virt test suite: IOMMU parser, VFIO bind, hugepages, virtiofs, vTPM, PipeWire bridge, microVM bridge/sandbox, plus adversarial virt/display (Looking Glass, multimonitor) cases.
"""Consolidated MiOS virtualization and display test suite."""

from __future__ import annotations


# ======================================================================
# from tests/test-virt.py
# ======================================================================
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import unittest

avd__HERE = os.path.dirname(os.path.abspath(__file__))
avd__ROOT = os.path.normpath(os.path.join(avd__HERE, ".."))
avd__VIRT_DIR = os.path.join(avd__ROOT, "usr", "libexec", "mios", "virt")
avd__DISP_DIR = os.path.join(avd__ROOT, "usr", "libexec", "mios", "display")

def avd__import_module(name: str, path: str):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec and spec.loader:
        mod = importlib.util.module_from_spec(spec)
        sys.modules[name] = mod
        spec.loader.exec_module(mod)
        return mod
    raise ImportError(f"Could not load module {name} from {path}")
avd_vfio_bind_mod = avd__import_module("vfio_bind", os.path.join(avd__VIRT_DIR, "vfio_bind.py"))
avd_hugepages_mgr_mod = avd__import_module("hugepages_mgr", os.path.join(avd__VIRT_DIR, "hugepages_mgr.py"))
avd_virtiofs_mount_mod = avd__import_module("virtiofs_mount", os.path.join(avd__VIRT_DIR, "virtiofs_mount.py"))
avd_multimonitor_sync_mod = avd__import_module("multimonitor_sync", os.path.join(avd__DISP_DIR, "multimonitor_sync.py"))

def vfio_fixture_device(root, bdf="0000:01:00.0", *, driver="nvidia", native=None,
                        vendor="0x10de", product="0x2484", boot=False,
                        class_code="0x030000", group="7"):
    """Explicit kernel and ownership evidence for the VFIO simulator."""
    from pathlib import Path
    base = Path(root)
    bus = base / "bus/pci"
    device = bus / "devices" / bdf
    device.mkdir(parents=True, exist_ok=True)
    native = native or driver
    for name in {driver, native, "vfio-pci", "nvidia", "snd_hda_intel", "amdgpu", "i915", "xhci_hcd"}:
        if not name: continue
        directory = bus / "drivers" / name
        directory.mkdir(parents=True, exist_ok=True)
        for attr in ("bind", "unbind"):
            path = directory / attr
            if not path.exists(): path.write_text("")
        module = base / "module" / name
        module.mkdir(parents=True, exist_ok=True)
        if not (directory / "module").exists(): (directory / "module").symlink_to(module)
    for name, value in {"vendor": vendor, "device": product, "class": class_code,
                        "boot_vga": "1" if boot else "0", "driver_override": "(null)",
                        "native_driver": native,
                        "modalias": f"pci:v{int(vendor,16):08X}d{int(product,16):08X}sv00000000sd00000000bc{class_code[2:4]}sc{class_code[4:6]}i{class_code[6:8]}"}.items():
        (device / name).write_text(value + "\n")
    if driver: (device / "driver").symlink_to(bus / "drivers" / driver)
    groups = base / "kernel/iommu_groups" / group
    (groups / "devices").mkdir(parents=True, exist_ok=True)
    (groups / "devices" / bdf).symlink_to(device)
    (device / "iommu_group").symlink_to(groups)
    if not (bus / "drivers_probe").exists(): (bus / "drivers_probe").write_text("")
    (base / "proc").mkdir(exist_ok=True)
    if not (base / "live_domains.json").exists(): (base / "live_domains.json").write_text("[]")
    return str(device)


class avd_TestAdversarialVFIOBinder(unittest.TestCase):
    """Adversarial stress-testing for task_358 Dynamic Runtime VFIO Device Unbind and Rebind Utility."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.mkdtemp(prefix="adv_test_vfio_")
        self.sysfs_root = self.tmp_dir

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def _setup_pci_device(
        self,
        bdf: str,
        vendor: str = "0x10de",
        device: str = "0x2484",
        driver: str = "nvidia",
        boot_vga: bool = False,
    ) -> str:
        return vfio_fixture_device(self.sysfs_root, bdf, vendor=vendor,
            product=device, driver=driver, boot=boot_vga)

    def test_primary_gpu_unbind_protection_boot_vga(self) -> None:
        """Adversarial Test: Primary host display GPU (boot_vga=1) unbind is refused unless forced."""
        # Setup primary host GPU on 0000:00:02.0 with boot_vga=1
        self._setup_pci_device("0000:00:02.0", vendor="0x8086", device="0x4680", driver="i915", boot_vga=True)

        binder = avd_vfio_bind_mod.VFIOBinder(sysfs_root=self.sysfs_root, mock=True)
        self.assertTrue(binder.is_primary_gpu("0000:00:02.0"))

        # 1. Unbind attempt without force -> MUST BE REFUSED
        res_refused = binder.bind_to_vfio("0000:00:02.0", force=False)
        self.assertEqual(res_refused["status"], "refused")
        self.assertFalse(res_refused["bound"])
        self.assertIn("primary host display", res_refused["error"])
        self.assertIn("gpu_fractioning_limit", res_refused["invariants"])
        self.assertIn("venus_vs_cuda", res_refused["invariants"])

        # Verify device remained bound to i915
        state = binder.get_device_state("0000:00:02.0")
        self.assertEqual(state.current_driver, "i915")

        # 2. Unbind with force=True -> Succeeded
        res_forced = binder.bind_to_vfio("0000:00:02.0", force=True)
        self.assertEqual(res_forced["status"], "success")
        self.assertTrue(res_forced["bound"])

    def test_companion_functions_bound_and_rebound_atomically(self) -> None:
        """Adversarial Test: Multi-function slot (VGA + Audio) bound to vfio-pci and rebound to host."""
        # Function 0: NVIDIA GPU
        self._setup_pci_device("0000:01:00.0", vendor="0x10de", device="0x2484", driver="nvidia", boot_vga=False)
        # Function 1: Audio Controller
        self._setup_pci_device("0000:01:00.1", vendor="0x10de", device="0x228b", driver="snd_hda_intel", boot_vga=False)

        binder = avd_vfio_bind_mod.VFIOBinder(sysfs_root=self.sysfs_root, mock=True)
        siblings = binder.get_slot_siblings("0000:01:00.0")
        self.assertEqual(len(siblings), 2)
        self.assertIn("0000:01:00.0", siblings)
        self.assertIn("0000:01:00.1", siblings)

        # 1. Bind to VFIO
        bind_res = binder.bind_to_vfio("0000:01:00.0")
        self.assertEqual(bind_res["status"], "success")
        self.assertEqual(len(bind_res["siblings"]), 2)

        # Check driver overrides and state
        state0 = binder.get_device_state("0000:01:00.0")
        state1 = binder.get_device_state("0000:01:00.1")
        self.assertEqual(state0.current_driver, "vfio-pci")
        self.assertEqual(state1.current_driver, "vfio-pci")
        self.assertEqual(state0.driver_override, "vfio-pci")
        self.assertEqual(state1.driver_override, "vfio-pci")

        # 2. Rebind back to host drivers
        rebind_res = binder.rebind_to_host("0000:01:00.0")
        self.assertEqual(rebind_res["status"], "success")

        # Check state after rebind
        state0_after = binder.get_device_state("0000:01:00.0")
        state1_after = binder.get_device_state("0000:01:00.1")
        self.assertEqual(state0_after.current_driver, "nvidia")
        self.assertEqual(state1_after.current_driver, "snd_hda_intel")
        self.assertIsNone(state0_after.driver_override)
        self.assertIsNone(state1_after.driver_override)

class avd_TestAdversarialHugepagesManager(unittest.TestCase):
    """Adversarial stress-testing for task_362 Hugepages Automatic Allocation & Compaction Manager."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.mkdtemp(prefix="adv_test_hp_")
        self.sysfs_root = self.tmp_dir
        self.proc_root = self.tmp_dir

        # Setup synthetic sysfs hugepages pools
        self.p2m_dir = os.path.join(self.sysfs_root, "kernel", "mm", "hugepages", "hugepages-2048kB")
        self.p1g_dir = os.path.join(self.sysfs_root, "kernel", "mm", "hugepages", "hugepages-1048576kB")
        os.makedirs(self.p2m_dir, exist_ok=True)
        os.makedirs(self.p1g_dir, exist_ok=True)

        with open(os.path.join(self.p2m_dir, "nr_hugepages"), "w") as f:
            f.write("0\n")
        with open(os.path.join(self.p2m_dir, "free_hugepages"), "w") as f:
            f.write("0\n")
        with open(os.path.join(self.p1g_dir, "nr_hugepages"), "w") as f:
            f.write("0\n")
        with open(os.path.join(self.p1g_dir, "free_hugepages"), "w") as f:
            f.write("0\n")

        # Setup proc compaction node
        proc_vm = os.path.join(self.proc_root, "sys", "vm")
        os.makedirs(proc_vm, exist_ok=True)
        with open(os.path.join(proc_vm, "compact_memory"), "w") as f:
            f.write("0\n")

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_2m_and_1g_page_count_math_and_validation(self) -> None:
        """Adversarial Test: Exact page count calculations, invalid sizes, odd MB values."""
        mgr = avd_hugepages_mgr_mod.HugepagesManager(sysfs_root=self.sysfs_root, proc_root=self.proc_root)

        # 2MB calculations
        self.assertEqual(mgr.calculate_page_count(2, "2M"), 1)
        self.assertEqual(mgr.calculate_page_count(2048, "2M"), 1024)
        self.assertEqual(mgr.calculate_page_count(8192, "2M"), 4096)
        self.assertEqual(mgr.calculate_page_count(16384, "2M"), 8192)

        # Odd MB with 2M page size must be rejected
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(2049, "2M")

        # 1GB calculations
        self.assertEqual(mgr.calculate_page_count(1024, "1G"), 1)
        self.assertEqual(mgr.calculate_page_count(8192, "1G"), 8)
        self.assertEqual(mgr.calculate_page_count(16384, "1G"), 16)
        self.assertEqual(mgr.calculate_page_count(32768, "1G"), 32)

        # Non-1024 multiple with 1G page size must be rejected
        self.assertEqual(mgr.calculate_page_count(2048, "1G"), 2)

        with self.assertRaises(ValueError):
            mgr.calculate_page_count(1500, "1G")

        # Zero or negative sizes
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(0, "2M")
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(-8192, "2M")

        # Unsupported page size
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(8192, "4K")

    def test_allocation_compaction_and_release_lifecycle(self) -> None:
        """Adversarial Test: Allocation triggers compaction, updates pool, and release decrements cleanly."""
        mgr = avd_hugepages_mgr_mod.HugepagesManager(sysfs_root=self.sysfs_root, proc_root=self.proc_root)

        # 1. Allocate 8192 MB of 2M hugepages (4096 pages)
        alloc_res = mgr.allocate(8192, page_size="2M", compact=True)
        self.assertEqual(alloc_res["status"], "allocated")
        self.assertEqual(alloc_res["requested_pages"], 4096)
        self.assertEqual(alloc_res["target_pages"], 4096)
        self.assertTrue(alloc_res["compaction"]["compaction_triggered"])

        # Check compaction node was written
        with open(os.path.join(self.proc_root, "sys", "vm", "compact_memory"), "r") as f:
            self.assertEqual(f.read().strip(), "1")

        # Check sysfs pool status
        pool_st = mgr.get_pool_status("2M")
        self.assertEqual(pool_st["nr_hugepages"], 4096)
        self.assertEqual(pool_st["allocated_mb"], 8192)

        # 2. Allocate an additional 4096 MB (2048 pages)
        alloc_res2 = mgr.allocate(4096, page_size="2M", compact=False)
        self.assertEqual(alloc_res2["target_pages"], 6144)

        # 3. Release 8192 MB (4096 pages)
        rel_res = mgr.release(8192, page_size="2M")
        self.assertEqual(rel_res["status"], "released")
        self.assertEqual(rel_res["pages_freed"], 4096)
        self.assertEqual(rel_res["remaining_pages"], 2048)

        # 4. Release remaining and ensure no negative underflow
        rel_res2 = mgr.release(8192, page_size="2M")
        self.assertEqual(rel_res2["remaining_pages"], 0)

class avd_TestAdversarialVirtIOFS(unittest.TestCase):
    """Adversarial stress-testing for task_363 VirtIO-FS Shared Directory Mount Daemon."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.mkdtemp(prefix="adv_test_vfs_")
        self.run_root = os.path.join(self.tmp_dir, "run", "libvirt")
        self.shared_dir = os.path.join(self.tmp_dir, "var", "home", "mios", "Shared")

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_malformed_mount_tags_and_vm_ids(self) -> None:
        """Adversarial Test: Injection strings in mount tag."""
        vfs = avd_virtiofs_mount_mod.VirtioFSManager(run_root=self.run_root, default_shared_dir=self.shared_dir)

        malformed_tags = [
            "",
            "   ",
            "../escape",
            "shared; rm -rf /",
            "tag with spaces",
            "tag/slash",
            "tag`whoami`",
        ]

        for tag in malformed_tags:
            with self.assertRaises(ValueError, msg=f"Should reject malformed tag: {tag}"):
                vfs.get_socket_path("win11", mount_tag=tag)

    def test_directory_creation_and_persistent_var_check(self) -> None:
        """Adversarial Test: Directory creation and Invariant 1 verification."""
        vfs = avd_virtiofs_mount_mod.VirtioFSManager(run_root=self.run_root, default_shared_dir=self.shared_dir)

        # Before create
        info1 = vfs.verify_source_directory(create=False)
        self.assertFalse(info1["exists"])

        # Create
        info2 = vfs.verify_source_directory(create=True)
        self.assertTrue(info2["exists"])
        self.assertTrue(info2["created"])

        # Invariant 1 verification on default canonical path
        vfs_default = avd_virtiofs_mount_mod.VirtioFSManager(mock=True)
        def_info = vfs_default.verify_source_directory()
        self.assertTrue(def_info["persistent_var_path"])
        self.assertEqual(def_info["source_dir"], "/var/home/mios/Shared")

    def test_dax_cache_window_and_domain_xml_matrix(self) -> None:
        """Adversarial Test: DAX window boundary options in daemon command and libvirt XML."""
        vfs = avd_virtiofs_mount_mod.VirtioFSManager(run_root=self.run_root, default_shared_dir=self.shared_dir)

        # 1. Without DAX (dax_size_mb=0)
        cmd_no_dax = vfs.build_daemon_cmd("win11", mount_tag="hostshare", dax_size_mb=0)
        self.assertFalse(any(arg.startswith("--dax-size") for arg in cmd_no_dax))
        xml_no_dax = vfs.generate_domain_xml(mount_tag="hostshare", dax_size_mb=0)
        self.assertNotIn("<dax", xml_no_dax)

        # 2. With 2048MB DAX cache window
        cmd_dax = vfs.build_daemon_cmd("win11", mount_tag="hostshare", dax_size_mb=2048)
        self.assertIn("--dax-size=2048M", cmd_dax)
        self.assertIn("--posix-acl", cmd_dax)
        self.assertIn("--xattr", cmd_dax)

        xml_dax = vfs.generate_domain_xml(mount_tag="hostshare", dax_size_mb=2048)
        self.assertIn('<filesystem type="mount" accessmode="passthrough">', xml_dax)
        self.assertIn('<driver type="virtiofs" queue="1024"/>', xml_dax)
        self.assertIn('<target dir="hostshare"/>', xml_dax)
        self.assertIn('<dax unit="KiB">2097152</dax>', xml_dax)
        self.assertIn('<source type="memfd"/>', xml_dax)
        self.assertIn('<access mode="shared"/>', xml_dax)

class avd_TestAdversarialMultiMonitorSync(unittest.TestCase):
    """Adversarial stress-testing for task_367 Multi-Monitor Looking Glass Display Geometry & Synchronizer."""

    def test_shm_buffer_sizing_across_resolutions(self) -> None:
        """Adversarial Test: Power-of-2 IVSHMEM sizing across standard, ultrawide, and extreme 8K displays."""
        calc = avd_multimonitor_sync_mod.MultiMonitorSyncManager.compute_shm_size_mb

        # 1080p: 1920x1080 -> 32 MB
        self.assertEqual(calc(1920, 1080), 32)

        # 1440p: 2560x1440 -> 64 MB
        self.assertEqual(calc(2560, 1440), 64)

        # Ultrawide 1440p: 3440x1440 -> 64 MB
        self.assertEqual(calc(3440, 1440), 64)

        # Super Ultrawide: 5120x1440 -> 128 MB
        self.assertEqual(calc(5120, 1440), 128)

        # 4K: 3840x2160 -> 128 MB
        self.assertEqual(calc(3840, 2160), 128)

        # 8K: 7680x4320 -> 512 MB
        self.assertEqual(calc(7680, 4320), 512)

        # Invalid zero or negative dimensions
        with self.assertRaises(ValueError):
            calc(0, 1080)
        with self.assertRaises(ValueError):
            calc(1920, -1080)

    def test_cursor_warp_transitions_horizontal_topology(self) -> None:
        """Adversarial Test: Cross-monitor cursor warp transitions in dual 1440p side-by-side."""
        monitors = [
            {"id": 0, "name": "DP-1", "width": 2560, "height": 1440, "x": 0, "y": 0},
            {"id": 1, "name": "DP-2", "width": 2560, "height": 1440, "x": 2560, "y": 0},
        ]
        mgr = avd_multimonitor_sync_mod.MultiMonitorSyncManager(monitors=monitors)

        # 1. Cursor inside Head 0 -> No transition
        w1 = mgr.calculate_cursor_warp(0, 1000.0, 500.0)
        self.assertFalse(w1["transition"])
        self.assertEqual(w1["target_head"], 0)

        # 2. Cursor crossing right of Head 0 into Head 1
        w2 = mgr.calculate_cursor_warp(0, 2570.0, 600.0)
        self.assertTrue(w2["transition"])
        self.assertEqual(w2["direction"], "right")
        self.assertEqual(w2["target_head"], 1)
        self.assertEqual(w2["target_coords"], [10.0, 600.0])

        # 3. Cursor crossing left of Head 1 into Head 0
        w3 = mgr.calculate_cursor_warp(1, -25.0, 450.0)
        self.assertTrue(w3["transition"])
        self.assertEqual(w3["direction"], "left")
        self.assertEqual(w3["target_head"], 0)
        self.assertEqual(w3["target_coords"], [2535.0, 450.0])

    def test_cursor_warp_transitions_vertical_and_negative_offsets(self) -> None:
        """Adversarial Test: Vertical stack and negative monitor coordinates (secondary to the left)."""
        # Topology with secondary display positioned to the left (negative x)
        monitors = [
            {"id": 0, "name": "DP-1", "width": 1920, "height": 1080, "x": -1920, "y": 0},
            {"id": 1, "name": "DP-2", "width": 2560, "height": 1440, "x": 0, "y": 0},
        ]
        mgr = avd_multimonitor_sync_mod.MultiMonitorSyncManager(monitors=monitors)

        # On Head 0 (-1920..0), crossing right (x >= 1920) into Head 1 (0..2560)
        w_right = mgr.calculate_cursor_warp(0, 1930.0, 500.0)
        self.assertTrue(w_right["transition"])
        self.assertEqual(w_right["direction"], "right")
        self.assertEqual(w_right["target_head"], 1)
        self.assertEqual(w_right["target_coords"], [10.0, 500.0])

        # On Head 1 (0..2560), crossing left (x < 0) into Head 0 (-1920..0)
        w_left = mgr.calculate_cursor_warp(1, -50.0, 500.0)
        self.assertTrue(w_left["transition"])
        self.assertEqual(w_left["direction"], "left")
        self.assertEqual(w_left["target_head"], 0)
        self.assertEqual(w_left["target_coords"], [1870.0, 500.0])


# ======================================================================
# from tests/test-virt.py
# ======================================================================
"""
Automated unit tests for dynamic hugepages allocation, kernel memory compaction triggering,
pool status calculation, release teardown, and libvirt XML generation.
"""


import importlib.util
import json
import os
import shutil
import sys
import tempfile
import unittest

hm__HERE = os.path.dirname(os.path.abspath(__file__))
hm__ROOT = os.path.normpath(os.path.join(hm__HERE, ".."))
hm__TARGET_PATH = os.path.join(hm__ROOT, "usr", "libexec", "mios", "virt", "hugepages_mgr.py")

hm_spec = importlib.util.spec_from_file_location("hugepages_mgr", hm__TARGET_PATH)
if hm_spec and hm_spec.loader:
    hugepages_mgr = importlib.util.module_from_spec(hm_spec)
    sys.modules[hm_spec.name] = hugepages_mgr
    hm_spec.loader.exec_module(hugepages_mgr)
else:
    raise ImportError(f"Could not load hugepages_mgr module from {hm__TARGET_PATH}")

class hm_TestHugepagesManager(unittest.TestCase):
    """Tests hugepages allocation, compaction trigger, teardown, and XML generation."""

    def setUp(self) -> None:
        self.temp_dir = tempfile.mkdtemp(prefix="mios-test-hugepages-")
        self.sysfs_root = os.path.join(self.temp_dir, "sys")
        self.proc_root = os.path.join(self.temp_dir, "proc")

        # Setup synthetic 2M and 1G sysfs directories
        for kb in [2048, 1048576]:
            pool_dir = os.path.join(self.sysfs_root, "kernel", "mm", "hugepages", f"hugepages-{kb}kB")
            os.makedirs(pool_dir, exist_ok=True)
            with open(os.path.join(pool_dir, "nr_hugepages"), "w", encoding="utf-8") as f:
                f.write("0\n")
            with open(os.path.join(pool_dir, "free_hugepages"), "w", encoding="utf-8") as f:
                f.write("0\n")

        # Setup synthetic /proc/sys/vm/compact_memory
        vm_dir = os.path.join(self.proc_root, "sys", "vm")
        os.makedirs(vm_dir, exist_ok=True)
        with open(os.path.join(vm_dir, "compact_memory"), "w", encoding="utf-8") as f:
            f.write("0\n")

        # Setup synthetic /proc/meminfo
        with open(os.path.join(self.proc_root, "meminfo"), "w", encoding="utf-8") as f:
            f.write("MemTotal:       32768000 kB\nMemFree:        24000000 kB\nMemAvailable:   26000000 kB\n")

    def tearDown(self) -> None:
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir, ignore_errors=True)

    def test_page_count_calculation_2m(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(mock=True)
        self.assertEqual(mgr.calculate_page_count(8192, page_size="2M"), 4096)
        self.assertEqual(mgr.calculate_page_count(16384, page_size="2M"), 8192)
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(8193, page_size="2M")  # Not multiple of 2

    def test_page_count_calculation_1g(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(mock=True)
        self.assertEqual(mgr.calculate_page_count(8192, page_size="1G"), 8)
        self.assertEqual(mgr.calculate_page_count(16384, page_size="1G"), 16)
        with self.assertRaises(ValueError):
            mgr.calculate_page_count(8190, page_size="1G")  # Not multiple of 1024

    def test_memory_compaction_trigger(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(
            sysfs_root=self.sysfs_root,
            proc_root=self.proc_root,
            mock=False,
        )
        res = mgr.trigger_compaction()
        self.assertTrue(res["compaction_triggered"])
        compact_file = os.path.join(self.proc_root, "sys", "vm", "compact_memory")
        with open(compact_file, "r", encoding="utf-8") as f:
            self.assertEqual(f.read().strip(), "1")

    def test_allocate_and_release_lifecycle(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(
            sysfs_root=self.sysfs_root,
            proc_root=self.proc_root,
            mock=False,
        )
        # Allocate 4096 MB (2048 pages of 2M) with compaction
        alloc_res = mgr.allocate(4096, page_size="2M", compact=True)
        self.assertEqual(alloc_res["status"], "allocated")
        self.assertEqual(alloc_res["requested_pages"], 2048)
        self.assertEqual(alloc_res["target_pages"], 2048)
        self.assertTrue(alloc_res["compaction"]["compaction_triggered"])

        # Verify on synthetic sysfs
        pool_2m = mgr.get_pool_status("2M")
        self.assertEqual(pool_2m["nr_hugepages"], 2048)
        self.assertEqual(pool_2m["allocated_mb"], 4096)

        # Release 4096 MB
        rel_res = mgr.release(4096, page_size="2M")
        self.assertEqual(rel_res["status"], "released")
        self.assertEqual(rel_res["remaining_pages"], 0)

        pool_2m_after = mgr.get_pool_status("2M")
        self.assertEqual(pool_2m_after["nr_hugepages"], 0)

    def test_domain_xml_generation(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(mock=True)
        xml_2m = mgr.generate_domain_xml(8192, page_size="2M")
        self.assertIn('<page size="2048" unit="KiB"/>', xml_2m)
        self.assertIn('<locked/>', xml_2m)

        xml_1g = mgr.generate_domain_xml(8192, page_size="1G")
        self.assertIn('<page size="1048576" unit="KiB"/>', xml_1g)
        self.assertIn('<locked/>', xml_1g)

    def test_mock_status_and_meminfo(self) -> None:
        mgr = hugepages_mgr.HugepagesManager(mock=True)
        mem = mgr.get_meminfo()
        self.assertIn("MemTotal", mem)
        self.assertIn("Hugepagesize", mem)

        st = mgr.get_pool_status("2M")
        self.assertEqual(st["page_size"], "2M")
        self.assertEqual(st["page_size_kb"], 2048)


import importlib.util
import json
import os
import shutil
import sys
import tempfile
import unittest


import importlib.util
import json
import os
import sys
import tempfile
import unittest


# ======================================================================
# from tests/test-virt.py
# ======================================================================
"""Automated unit test suite for MiOS MicroVM Sandbox Manager."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "virt"))


import importlib.util
import json
import os
import sys
import unittest


# ======================================================================
# from tests/test-virt.py
# ======================================================================
"""
Automated unit tests for VFIO dynamic runtime unbind/rebind, primary display guard,
slot-sibling coordination, and driver_override management.
"""
import shutil
import tempfile

vb__HERE = os.path.dirname(os.path.abspath(__file__))
vb__ROOT = os.path.normpath(os.path.join(vb__HERE, ".."))
vb__TARGET_PATH = os.path.join(vb__ROOT, "usr", "libexec", "mios", "virt", "vfio_bind.py")

vb_spec = importlib.util.spec_from_file_location("vfio_bind", vb__TARGET_PATH)
if vb_spec and vb_spec.loader:
    vfio_bind = importlib.util.module_from_spec(vb_spec)
    sys.modules[vb_spec.name] = vfio_bind
    vb_spec.loader.exec_module(vfio_bind)
else:
    raise ImportError(f"Could not load vfio_bind module from {vb__TARGET_PATH}")

class vb_TestVFIOBind(unittest.TestCase):
    """Tests VFIO dynamic binding, primary display protection, and sysfs state transitions."""

    def setUp(self) -> None:
        self.temp_dir = tempfile.mkdtemp(prefix="mios-test-vfio-")

    def tearDown(self) -> None:
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir, ignore_errors=True)

    def _setup_synthetic_gpu(
        self,
        sysfs_root: str,
        bdf_vga: str = "0000:01:00.0",
        bdf_audio: str = "0000:01:00.1",
        primary_vga: bool = False,
        initial_driver: str = "nvidia",
    ) -> None:
        vfio_fixture_device(sysfs_root, bdf_vga, driver=initial_driver,
                            boot=primary_vga)
        vfio_fixture_device(sysfs_root, bdf_audio, driver="snd_hda_intel",
                            native="snd_hda_intel", product="0x228b", class_code="0x040300")

    def test_bdf_normalization(self) -> None:
        self.assertEqual(vfio_bind.normalize_bdf("0000:01:00.0"), "0000:01:00.0")
        self.assertEqual(vfio_bind.normalize_bdf("01:00.1"), "0000:01:00.1")
        self.assertEqual(vfio_bind.normalize_bdf("0000_02_00.0"), "0000:02:00.0")
        with self.assertRaises(ValueError):
            vfio_bind.normalize_bdf("invalid-format")

    def test_mock_bind_and_rebind(self) -> None:
        self._setup_synthetic_gpu(self.temp_dir)
        binder = vfio_bind.VFIOBinder(sysfs_root=self.temp_dir, mock=True)
        res_vfio = binder.bind_to_vfio("0000:01:00.0")
        self.assertEqual(res_vfio["status"], "success")
        self.assertTrue(res_vfio["bound"])
        self.assertEqual(res_vfio["target_driver"], "vfio-pci")

        res_host = binder.rebind_to_host("0000:01:00.0", host_driver="nvidia")
        self.assertEqual(res_host["status"], "success")
        self.assertTrue(res_host["bound"])

    def test_primary_gpu_unbind_refused_without_force(self) -> None:
        self._setup_synthetic_gpu(self.temp_dir, primary_vga=True)
        binder = vfio_bind.VFIOBinder(sysfs_root=self.temp_dir, mock=True)

        res = binder.bind_to_vfio("0000:01:00.0", force=False)
        self.assertEqual(res["status"], "refused")
        self.assertFalse(res["bound"])
        self.assertIn("primary host display", res["error"])
        self.assertIn("Wayland", res["error"])

    def test_primary_gpu_unbind_succeeds_with_force(self) -> None:
        self._setup_synthetic_gpu(self.temp_dir, primary_vga=True)
        binder = vfio_bind.VFIOBinder(sysfs_root=self.temp_dir, mock=True)

        res = binder.bind_to_vfio("0000:01:00.0", force=True)
        self.assertEqual(res["status"], "success")
        self.assertTrue(res["bound"])

    def test_synthetic_full_bind_unbind_cycle(self) -> None:
        # Set up secondary GPU (VGA + Audio companion)
        self._setup_synthetic_gpu(self.temp_dir, primary_vga=False, initial_driver="nvidia")
        binder = vfio_bind.VFIOBinder(sysfs_root=self.temp_dir, mock=True)

        # Check initial status
        st = binder.get_status("0000:01:00.0")
        self.assertFalse(st["is_primary_gpu"])
        self.assertEqual(len(st["slot_devices"]), 2)

        # 1. Bind to VFIO
        res_vfio = binder.bind_to_vfio("0000:01:00.0")
        self.assertEqual(res_vfio["status"], "success")
        self.assertEqual(len(res_vfio["siblings"]), 2)

        # Verify driver_override file on disk
        vga_fs = vfio_bind.sanitize_bdf_for_fs("0000:01:00.0")
        override_file = os.path.join(self.temp_dir, "bus", "pci", "devices", vga_fs, "driver_override")
        with open(override_file, "r", encoding="utf-8") as f:
            self.assertEqual(f.read().strip(), "vfio-pci")

        # 2. Rebind back to host drivers
        res_host = binder.rebind_to_host("0000:01:00.0", host_driver="nvidia")
        self.assertEqual(res_host["status"], "success")
        self.assertEqual(len(res_host["siblings"]), 2)

        # Verify driver_override cleared on disk
        with open(override_file, "r", encoding="utf-8") as f:
            self.assertEqual(f.read().strip(), "")

    def test_status_json_structure(self) -> None:
        self._setup_synthetic_gpu(self.temp_dir)
        binder = vfio_bind.VFIOBinder(sysfs_root=self.temp_dir, mock=True)
        st = binder.get_status("0000:01:00.0")
        self.assertIn("target_bdf", st)
        self.assertIn("is_primary_gpu", st)
        self.assertIn("slot_devices", st)
        self.assertIsInstance(st["slot_devices"], list)


# ======================================================================
# from tests/test-virt.py
# ======================================================================
"""
Automated unit tests for VirtIO-FS daemon command construction, POSIX ACL / xattr configuration,
persistent /var/home/mios/Shared verification, and libvirt domain XML generation.
"""
import shutil

vm__HERE = os.path.dirname(os.path.abspath(__file__))
vm__ROOT = os.path.normpath(os.path.join(vm__HERE, ".."))
vm__TARGET_PATH = os.path.join(vm__ROOT, "usr", "libexec", "mios", "virt", "virtiofs_mount.py")

vm_spec = importlib.util.spec_from_file_location("virtiofs_mount", vm__TARGET_PATH)
if vm_spec and vm_spec.loader:
    virtiofs_mount = importlib.util.module_from_spec(vm_spec)
    sys.modules[vm_spec.name] = virtiofs_mount
    vm_spec.loader.exec_module(virtiofs_mount)
else:
    raise ImportError(f"Could not load virtiofs_mount module from {vm__TARGET_PATH}")

class vm_TestVirtioFSMount(unittest.TestCase):
    """Tests VirtIO-FS mount configuration, daemon commands, and libvirt XML."""

    def setUp(self) -> None:
        self.temp_dir = tempfile.mkdtemp(prefix="mios-test-virtiofs-")
        self.run_root = os.path.join(self.temp_dir, "run")
        self.share_root = os.path.join(self.temp_dir, "var", "home", "mios", "Shared")

    def tearDown(self) -> None:
        if os.path.exists(self.temp_dir):
            shutil.rmtree(self.temp_dir, ignore_errors=True)

    def test_tag_validation(self) -> None:
        self.assertEqual(virtiofs_mount.validate_tag("shared"), "shared")
        self.assertEqual(virtiofs_mount.validate_tag("host_share_01"), "host_share_01")
        with self.assertRaises(ValueError):
            virtiofs_mount.validate_tag("invalid tag spaces")
        with self.assertRaises(ValueError):
            virtiofs_mount.validate_tag("../escape")

    def test_socket_path_generation(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager(run_root="/run/libvirt")
        sock = vfs.get_socket_path("win11", "shared")
        self.assertEqual(sock, "/run/libvirt/virtiofsd-win11-shared.sock")

    def test_daemon_command_building(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager(run_root="/run/libvirt")
        cmd = vfs.build_daemon_cmd(
            "win11",
            source_dir="/var/home/mios/Shared",
            mount_tag="shared",
            dax_size_mb=2048,
            posix_acl=True,
            xattr=True,
        )
        self.assertEqual(cmd[0], "virtiofsd")
        self.assertIn("--socket-path=/run/libvirt/virtiofsd-win11-shared.sock", cmd)
        self.assertIn("--shared-dir=/var/home/mios/Shared", cmd)
        self.assertIn("--posix-acl", cmd)
        self.assertIn("--xattr", cmd)
        self.assertIn("--dax-size=2048M", cmd)

    def test_domain_xml_generation(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager()
        xml = vfs.generate_domain_xml(
            source_dir="/var/home/mios/Shared",
            mount_tag="shared",
            dax_size_mb=1024,
        )
        self.assertIn('<filesystem type="mount" accessmode="passthrough">', xml)
        self.assertIn('<driver type="virtiofs" queue="1024"/>', xml)
        self.assertIn('<source dir="/var/home/mios/Shared"/>', xml)
        self.assertIn('<target dir="shared"/>', xml)
        self.assertIn('<dax unit="KiB">1048576</dax>', xml)
        self.assertIn('<memoryBacking>', xml)
        self.assertIn('<access mode="shared"/>', xml)

    def test_guest_mount_commands(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager()
        cmds = vfs.generate_guest_mount_command(mount_tag="shared", guest_mount_point="/mnt/shared")
        self.assertEqual(cmds["mount_tag"], "shared")
        self.assertEqual(cmds["shell_command"], "sudo mount -t virtiofs shared /mnt/shared")
        self.assertIn("virtiofs", cmds["fstab_entry"])

    def test_source_directory_verification_and_creation(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager(default_shared_dir=self.share_root, mock=False)
        res = vfs.verify_source_directory(create=True)
        self.assertTrue(res["exists"])
        self.assertTrue(os.path.isdir(self.share_root))

    def test_status_report(self) -> None:
        vfs = virtiofs_mount.VirtioFSManager(
            run_root=self.run_root,
            default_shared_dir=self.share_root,
            mock=False,
        )
        os.makedirs(self.run_root, exist_ok=True)
        sock_path = vfs.get_socket_path("win11", "shared")
        with open(sock_path, "w") as f:
            f.write("mock-sock")

        st = vfs.get_status("win11", "shared")
        self.assertEqual(st["vm_id"], "win11")
        self.assertTrue(st["socket_active"])
        self.assertEqual(st["protocol"], "virtiofs")
        self.assertTrue(st["legacy_9p_avoided"])


class tx_TestVFIOTransactions(unittest.TestCase):
    """Actual transaction logic with explicit, private kernel side effects."""
    def setUp(self):
        from pathlib import Path
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-vfio-transaction-")
        self.root = Path(self.tmp.name)
        self.gpu = "0000:01:00.0"
        self.audio = "0000:01:00.1"
        vfio_fixture_device(self.root, self.gpu)
        vfio_fixture_device(self.root, self.audio, driver="snd_hda_intel",
                            product="0x228b", class_code="0x040300")
        self.binder = vfio_bind.VFIOBinder(str(self.root), mock=True)
        self.before = self.binder._snapshot(self.gpu)

    def tearDown(self):
        self.tmp.cleanup()

    def assert_restored(self, result):
        self.assertEqual(result["status"], "failed", result)
        self.assertFalse(result["bound"])
        self.assertTrue(result["rollback"]["success"], result)
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)
        self.assertFalse(list(self.root.rglob("current_driver")))

    def test_three_functions_roundtrip_preserves_native_drivers(self):
        usb = "0000:01:00.2"
        vfio_fixture_device(self.root, usb, driver="xhci_hcd", product="0x1ad8", class_code="0x0c0330")
        original = self.binder._snapshot(self.gpu)
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "success")
        result = self.binder.rebind_to_host(self.gpu, host_driver="nvidia")
        self.assertEqual(result["status"], "success", result)
        self.assertEqual(result["schema_version"], 1)
        self.assertTrue(result["simulated"])
        self.assertEqual(len(result["before"]), 3)
        self.assertEqual(len(result["after"]), 3)
        self.assertIsNone(result["rollback"])
        self.assertEqual(self.binder._snapshot(self.gpu), original)
        self.assertEqual([item["new_driver"] for item in result["siblings"]],
                         ["nvidia", "snd_hda_intel", "xhci_hcd"])
        self.assertFalse(list(self.root.rglob("current_driver")))
        self.assertFalse(list(self.root.rglob("new_id")))

    def test_real_reads_never_use_synthetic_state(self):
        device = self.root / "bus/pci/devices" / self.gpu
        (device / "driver").unlink()
        (device / "current_driver").write_text("fake-nvidia")
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        self.assertIsNone(real.get_device_state(self.gpu).current_driver)
        result = real.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused")
        self.assertIn("explicit mock", result["error"])
        (device / "vendor").unlink()
        with self.assertRaises(vfio_bind.BindingError): real.get_device_state(self.gpu)
        with self.assertRaises(vfio_bind.BindingError): real.get_device_state("0000:ff:00.0")

    def test_real_writes_do_not_create_attributes_or_unlink_driver(self):
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        real._locked = True
        missing = self.root / "bus/pci/drivers/missing/unbind"
        with self.assertRaises(FileNotFoundError): real._write_sysfs(str(missing), self.gpu + "\n")
        self.assertFalse(missing.parent.exists())
        path = self.root / "bus/pci/drivers/nvidia/unbind"
        real._write_sysfs(str(path), self.gpu + "\n")
        self.assertEqual(real.get_device_state(self.gpu).current_driver, "nvidia")
        real._locked = False
        with self.assertRaises(vfio_bind.BindingError): real.unbind_device(self.gpu)
        with self.assertRaises(vfio_bind.BindingError): real._write_sysfs(str(path), self.gpu + "\n")

    def test_explicit_mock_cannot_point_at_real_sysfs(self):
        with self.assertRaises(vfio_bind.BindingError): vfio_bind.VFIOBinder("/sys", mock=True)
        with tempfile.TemporaryDirectory(prefix="mios-empty-sysfs-") as root:
            binder = vfio_bind.VFIOBinder(root, mock=True)
            self.assertEqual(binder.bind_to_vfio(self.gpu)["status"], "refused")

    def test_every_vfio_write_failure_rolls_back_all_functions(self):
        from unittest import mock
        original_write = self.binder._write_sysfs
        for fail_at in range(1, 7):
            with self.subTest(fail_at=fail_at):
                calls = []
                def write(path, data):
                    calls.append(path)
                    return False if len(calls) == fail_at else original_write(path, data)
                with mock.patch.object(self.binder, "_write_sysfs", write):
                    self.assert_restored(self.binder.bind_to_vfio(self.gpu))

    def test_every_host_write_failure_restores_vfio(self):
        from unittest import mock
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "success")
        self.before = self.binder._snapshot(self.gpu)
        original_write = self.binder._write_sysfs
        for fail_at in range(1, 9):
            with self.subTest(fail_at=fail_at):
                calls = []
                def write(path, data):
                    calls.append(path)
                    return False if len(calls) == fail_at else original_write(path, data)
                with mock.patch.object(self.binder, "_write_sysfs", write):
                    self.assert_restored(self.binder.rebind_to_host(self.gpu))

    def test_acknowledged_write_without_kernel_change_fails(self):
        from unittest import mock
        original_write = self.binder._write_sysfs
        for operation in ("driver_override", "unbind", "drivers_probe"):
            skipped = []
            def write(path, data):
                if os.path.basename(path) == operation and not skipped:
                    skipped.append(path)
                    return True
                return original_write(path, data)
            with self.subTest(operation=operation), mock.patch.object(self.binder, "_write_sysfs", write):
                self.assert_restored(self.binder.bind_to_vfio(self.gpu))

    def test_keyboard_interrupt_rolls_back_and_cli_sigterm_rolls_back(self):
        from unittest import mock
        import subprocess
        original = self.binder._write_sysfs
        interrupted = []
        def write(path, data):
            result = original(path, data)
            if not interrupted:
                interrupted.append(True)
                raise KeyboardInterrupt()
            return result
        with mock.patch.object(self.binder, "_write_sysfs", write):
            self.assert_restored(self.binder.bind_to_vfio(self.gpu))
        code = """import sys, importlib.util, os, signal
spec=importlib.util.spec_from_file_location('mios_vfio_signal_test',sys.argv[1])
m=importlib.util.module_from_spec(spec);sys.modules[spec.name]=m;spec.loader.exec_module(m)
original=m.VFIOBinder._write_sysfs
interrupted=[]
def write(self,path,data):
 result=original(self,path,data)
 if not interrupted:
  interrupted.append(True);os.kill(os.getpid(),signal.SIGTERM)
 return result
m.VFIOBinder._write_sysfs=write
sys.argv=[sys.argv[1],'--sysfs-root',sys.argv[2],'--device','0000:01:00.0','--mock','--to-vfio','--json']
raise SystemExit(m.main())
"""
        result = subprocess.run([sys.executable, "-c", code, vb__TARGET_PATH, str(self.root)],
                                text=True, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assert_restored(json.loads(result.stdout))

    def test_incomplete_rollback_reports_actual_state(self):
        from unittest import mock
        original_write = self.binder._write_sysfs
        calls = []
        def write(path, data):
            calls.append(path)
            return False if len(calls) in (6, 8) else original_write(path, data)
        with mock.patch.object(self.binder, "_write_sysfs", write):
            result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "failed", result)
        self.assertFalse(result["bound"])
        self.assertFalse(result["rollback"]["success"], result)
        self.assertTrue(result["rollback"]["errors"])
        self.assertEqual(self.binder.get_device_state(self.gpu), self.before[0])
        self.assertIsNone(self.binder.get_device_state(self.audio).current_driver)
        observed = {state["bdf"]: state for state in result["rollback"]["observed"]}
        self.assertIsNone(observed[self.audio]["current_driver"])

    def process(self, resource=None, mapped=False):
        proc = self.root / "proc/42"
        (proc / "fd").mkdir(parents=True, exist_ok=True)
        (proc / "maps").write_text("")
        if resource:
            if mapped:
                (proc / "maps").write_text("1000-2000 rw-s 0000 00:01 1 " + resource + "\n")
            else: (proc / "fd/3").symlink_to(resource)
        return proc

    def gpu_nodes(self):
        for cls, name, bdf in (("drm", "renderD129", self.gpu), ("sound", "controlC1", self.audio)):
            node = self.root / "class" / cls / name
            node.mkdir(parents=True)
            (node / "device").symlink_to(self.root / "bus/pci/devices" / bdf)

    def test_process_container_compositor_and_vfio_holders_refused(self):
        self.gpu_nodes()
        for resource in ("/dev/vfio/7", "/dev/vfio/devices/vfio0", "anon_inode:[vfio-device]",
                         "/dev/iommu", "/dev/nvidia0", "/dev/nvidiactl", "/dev/nvidia-uvm",
                         "/dev/nvidia-caps/nvidia-cap1", "/dev/dri/renderD129", "/dev/snd/controlC1"):
            with self.subTest(resource=resource):
                proc = self.process(resource)
                result = self.binder.bind_to_vfio(self.gpu, force=True)
                self.assertEqual(result["status"], "refused", result)
                self.assertIn("in use", result["error"])
                self.assertEqual(self.binder._snapshot(self.gpu), self.before)
                (proc / "fd/3").unlink()

    def test_mapped_device_and_unattributed_stale_drm_are_refused(self):
        self.gpu_nodes()
        proc = self.process("/dev/dri/renderD129", mapped=True)
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "refused")
        (proc / "maps").write_text("")
        (proc / "fd/3").symlink_to("/dev/dri/renderD140")
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "refused")

    def test_container_alias_fd_and_mapping_use_character_identity(self):
        self.gpu_nodes()
        # /dev/null supplies a real character inode without touching any GPU.
        (self.root / "class/drm/renderD129/dev").write_text("1:3")
        proc = self.process("/dev/null")
        result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("in use", result["error"])
        (proc / "fd/3").unlink()
        (proc / "maps").write_text("1000-2000 rw-s 0000 00:01 1 /dev/private-container-gpu\n")
        (proc / "map_files").mkdir()
        (proc / "map_files/1000-2000").symlink_to("/dev/null")
        result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("mapped_device", result["error"])
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)

    def test_unrelated_desktop_gpu_can_remain_in_use(self):
        node = self.root / "class/drm/renderD128"
        node.mkdir(parents=True)
        other = self.root / "devices/0000:03:00.0"
        other.mkdir(parents=True)
        (node / "device").symlink_to(other)
        self.process("/dev/dri/renderD128")
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "success")

    def test_live_vm_hostdev_ownership_is_not_forceable(self):
        domain = '<domain><devices><hostdev type="pci"><source><address domain="0x0000" bus="0x01" slot="0x00" function="0x0"/></source></hostdev></devices></domain>'
        (self.root / "live_domains.json").write_text(json.dumps([domain]))
        result = self.binder.rebind_to_host(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("live_vm", result["error"])
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)

    def test_unavailable_ownership_evidence_is_refused(self):
        from unittest import mock
        with mock.patch.object(self.binder, "_live_domain_xml", side_effect=PermissionError("denied")):
            self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "refused")
        proc = self.process()
        (proc / "maps").unlink()
        result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("ownership evidence", result["error"])
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)

    def test_ownership_changes_before_unbind_are_refused(self):
        from unittest import mock
        original_write = self.binder._write_sysfs
        writes = []
        def write(path, data):
            writes.append(path)
            result = original_write(path, data)
            if len(writes) == 1: self.process("/dev/nvidia0")
            return result
        with mock.patch.object(self.binder, "_write_sysfs", write):
            result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "failed", result)
        self.assertFalse(result["rollback"]["success"])
        self.assertFalse(any(path.endswith("/unbind") for path in writes))
        self.assertEqual(self.binder.get_device_state(self.gpu).current_driver, "nvidia")
        self.assertIn("in use", result["error"])

    def test_extra_iommu_member_and_primary_sibling_refused(self):
        vfio_fixture_device(self.root, "0000:02:00.0", driver="i915")
        result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("outside this slot", result["error"])
        (self.root / "kernel/iommu_groups/7/devices/0000:02:00.0").unlink()
        (self.root / "bus/pci/devices" / self.audio / "boot_vga").write_text("1\n")
        result = self.binder.bind_to_vfio(self.gpu)
        self.assertEqual(result["status"], "refused", result)
        self.assertIn("primary host display", result["error"])

    def test_driver_preparation_state_race_is_reported(self):
        from unittest import mock
        original_native = self.binder._native_driver
        def native(state, requested):
            result = original_native(state, requested)
            if state.bdf == self.gpu:
                (self.root / "bus/pci/devices" / self.audio / "device").write_text("0x1234\n")
            return result
        with mock.patch.object(self.binder, "_native_driver", native):
            result = self.binder.rebind_to_host(self.gpu)
        self.assertEqual(result["status"], "failed", result)
        self.assertIn("state changed", result["error"])
        self.assertFalse(result["rollback"]["success"])
        self.assertEqual(self.binder.get_device_state(self.gpu), self.before[0])

    def test_process_lock_and_symlink_lock_are_refused(self):
        import subprocess
        with self.binder._lock():
            result = subprocess.run([sys.executable, vb__TARGET_PATH, "--device", self.gpu,
                "--sysfs-root", str(self.root), "--mock", "--to-vfio", "--json"],
                text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertEqual(json.loads(result.stdout)["status"], "refused")
            self.assertEqual(self.binder._snapshot(self.gpu), self.before)
        os.unlink(self.binder.lock_path)
        os.symlink(self.root / "live_domains.json", self.binder.lock_path)
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "refused")
        self.assertEqual((self.root / "live_domains.json").read_text(), "[]")

    def test_read_only_plan_and_cli_never_change_bindings(self):
        import subprocess
        before = {str(path): path.read_bytes() for path in self.root.rglob("*") if path.is_file()}
        self.assertEqual(self.binder.plan(self.gpu, to_host=True)["status"], "planned")
        result = subprocess.run([sys.executable, vb__TARGET_PATH, "--device", self.gpu,
            "--sysfs-root", str(self.root), "--mock", "--plan", "--to-host", "--json"],
            text=True, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "planned")
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)
        self.assertEqual(before, {str(path): path.read_bytes() for path in self.root.rglob("*") if path.is_file()})
        self.assertFalse(os.path.exists(self.binder.lock_path))

    def test_native_resolver_uses_modalias_and_per_function_drivers(self):
        from unittest import mock
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        gpu = real.get_device_state(self.gpu)
        audio = real.get_device_state(self.audio)
        calls = []
        def run(command):
            calls.append(command)
            if command[1] == "--resolve-alias":
                return "nvidia\n" if command[-1] == gpu.modalias else "snd_hda_intel\n"
            self.assertEqual(command[:4], ["modprobe", "--use-blacklist", "--show-depends", "--"])
            return "insmod /modules/" + command[-1] + ".ko\n"
        with mock.patch.object(real, "_run", run):
            self.assertEqual(real._native_driver(gpu, "nvidia"), "nvidia")
            self.assertEqual(real._native_driver(audio, None), "snd_hda_intel")
        self.assertNotEqual(gpu.modalias, audio.modalias)
        self.assertEqual(len(calls), 3)  # automatic policy is verified even for a loaded module
        self.assertEqual(real._native_modules, {self.gpu: "nvidia", self.audio: "snd_hda_intel"})
        directory = self.root / "bus/pci/drivers/nouveau"
        directory.mkdir()
        module = self.root / "module/nouveau"
        module.mkdir()
        (directory / "module").symlink_to(module)
        def ambiguous(command): return "nvidia\nnouveau\n" if command[1] == "--resolve-alias" else ""
        with mock.patch.object(real, "_run", ambiguous):
            with self.assertRaises(vfio_bind.BindingError): real._native_driver(gpu, None)
            self.assertEqual(real._native_driver(gpu, "nvidia"), "nvidia")
            with self.assertRaises(vfio_bind.BindingError): real._native_driver(audio, "snd_hda_intel")
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)

    def test_unloaded_requested_driver_is_resolved_without_premature_load(self):
        from unittest import mock
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        state = real.get_device_state(self.gpu)
        # The actual NVIDIA PCI driver may be absent while VFIO owns its only GPU.
        shutil.rmtree(self.root / "bus/pci/drivers/nvidia")
        calls = []
        def resolve(command):
            calls.append(command)
            self.assertEqual(command[:2], ["modprobe", "--resolve-alias"])
            return "nvidia\n"
        with mock.patch.object(real, "_run", resolve):
            self.assertEqual(real._native_driver(state, "nvidia"), "nvidia")
        self.assertEqual(len(calls), 1)
        self.assertEqual(state.current_driver, "nvidia")

    def _real_transition_case(self, *, deny_explicit=False, blacklist_audio=False):
        from unittest import mock
        self.assertEqual(self.binder.bind_to_vfio(self.gpu)["status"], "success")
        prior = self.binder._snapshot(self.gpu)
        shutil.rmtree(self.root / "bus/pci/drivers/nvidia")
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        real.proc_root = str(self.root / "proc")
        real.lock_path = str(self.root / ".mios-real-branch.lock")
        # Explicit kernel adapter, separate from the real-mode transaction under test.
        kernel = vfio_bind.VFIOBinder(str(self.root), mock=True)
        kernel._locked = True
        writes, loads = [], []
        gpu = real.get_device_state(self.gpu)
        def write(path, data):
            writes.append((path, data))
            return kernel._write_sysfs(path, data)
        def command(argv):
            if argv[0] == "virsh": return ""
            if argv[1] == "--resolve-alias":
                return "nouveau\nnvidia_drm\nnvidia\n" if argv[-1] == gpu.modalias else "snd_hda_intel\n"
            if "--show-depends" in argv:
                self.assertEqual(argv, ["modprobe", "--use-blacklist", "--show-depends", "--", "snd_hda_intel"])
                return "" if blacklist_audio else "insmod /modules/snd_hda_intel.ko\n"
            function = self.gpu if argv[-1] == "nvidia" else self.audio
            expected = ["modprobe", "--", "nvidia"] if function == self.gpu else ["modprobe", "--use-blacklist", "--", "snd_hda_intel"]
            self.assertEqual(argv, expected)
            state = real.get_device_state(function)
            self.assertIsNone(state.current_driver, "module load attempted before VFIO released the function")
            self.assertEqual(state.driver_override, "nvidia" if function == self.gpu else "snd_hda_intel")
            loads.append(function)
            if function == self.gpu:
                if deny_explicit:
                    raise vfio_bind.BindingError("normal module install rule denied loading")
                driver = self.root / "bus/pci/drivers/nvidia"
                driver.mkdir()
                (driver / "unbind").write_text("")
                (driver / "module").symlink_to(self.root / "module/nvidia")
                # Successful module registration may bind its device immediately.
                kernel._simulate_write(str(self.root / "bus/pci/drivers_probe"), self.gpu)
            return ""
        with mock.patch.object(real, "_require_runtime", return_value=None), \
             mock.patch.object(real, "_write_sysfs", write), mock.patch.object(real, "_run", command):
            result = real.rebind_to_host(self.gpu, host_driver="nvidia")
        return result, writes, loads, prior

    def test_real_transition_loads_requested_driver_after_unbind(self):
        result, writes, loads, _ = self._real_transition_case()
        self.assertEqual(result["status"], "success", result)
        self.assertFalse(result["simulated"])
        self.assertEqual(loads, [self.gpu, self.audio])
        probes = [data.strip() for path, data in writes if path.endswith("/drivers_probe")]
        self.assertEqual(probes, [self.audio])
        self.assertEqual(self.binder._snapshot(self.gpu), self.before)

    def test_explicit_module_keeps_normal_install_deny_rules(self):
        result, writes, loads, prior = self._real_transition_case(deny_explicit=True)
        self.assertEqual(result["status"], "failed", result)
        self.assertIn("install rule denied", result["error"])
        self.assertTrue(result["rollback"]["success"], result)
        self.assertEqual(loads, [self.gpu])
        self.assertEqual(self.binder._snapshot(self.gpu), prior)

    def test_automatic_companion_blacklist_blocks_before_any_release(self):
        result, writes, loads, prior = self._real_transition_case(blacklist_audio=True)
        self.assertEqual(result["status"], "failed", result)
        self.assertIn("blacklisted", result["error"])
        self.assertTrue(result["rollback"]["success"])
        self.assertFalse(writes)
        self.assertFalse(loads)
        self.assertEqual(self.binder._snapshot(self.gpu), prior)

    def test_driver_module_mapping_is_retained_without_guessing(self):
        from unittest import mock
        driver = self.root / "bus/pci/drivers/nvidia"
        (driver / "module").unlink()
        module = self.root / "module/video_core"
        module.mkdir()
        (driver / "module").symlink_to(module)
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        state = real.get_device_state(self.gpu)
        calls = []
        def run(command):
            calls.append(command)
            self.assertEqual(command[:2], ["modprobe", "--resolve-alias"])
            return "video_core\n"
        with mock.patch.object(real, "_run", run):
            self.assertEqual(real._native_driver(state, "nvidia"), "nvidia")
            self.assertEqual(real._native_modules[self.gpu], "video_core")
            with self.assertRaises(vfio_bind.BindingError): real._native_driver(state, "unmatched_driver")
            with self.assertRaises(vfio_bind.BindingError): real._native_driver(state, "../../unsafe")
        self.assertEqual(len(calls), 3)
        self.assertEqual(self.binder.get_device_state(self.gpu), self.before[0])

    def test_automatic_blacklisted_loaded_module_does_not_rebind(self):
        from unittest import mock
        real = vfio_bind.VFIOBinder(str(self.root), mock=False)
        state = real.get_device_state(self.gpu)
        calls = []
        def run(command):
            calls.append(command)
            if command[1] == "--resolve-alias": return "nvidia\n"
            self.assertEqual(command, ["modprobe", "--use-blacklist", "--show-depends", "--", "nvidia"])
            return ""  # kmod's blacklist-filtered plan is empty, even when already loaded
        with mock.patch.object(real, "_run", run):
            with self.assertRaises(vfio_bind.BindingError): real._native_driver(state, None)
        self.assertEqual(len(calls), 2)
        self.assertEqual(self.binder.get_device_state(self.gpu), self.before[0])

    def test_driver_prepare_failure_has_verified_unchanged_rollback(self):
        from unittest import mock
        with mock.patch.object(self.binder, "_native_driver", side_effect=OSError("modprobe failed")):
            self.assert_restored(self.binder.rebind_to_host(self.gpu))


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    return rc


if __name__ == '__main__':
    sys.exit(main())
