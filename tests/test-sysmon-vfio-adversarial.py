#!/usr/bin/env python3
# AI-hint: Adversarial empirical challenge for Milestone M4 (Sysmon hardware isolation and resource consumption).
# Set MIOS_SYSMON_LIVE=1 to include this workstation's physical GPU and desktop checks.
# Verifies:
# 1. Host hardware isolation: PCI 0000:01:00.0/0000:01:00.1 (RTX 4090) is bound to vfio-pci; amdgpu, nouveau, nvidia do NOT attach.
# 2. Resource containment: live Quickshell process CPU and memory stability under baseline and rapid sensor/IPC stress.
# AI-related: usr/share/mios/quickshell/Sysmon.qml, src/mios-rs/mios-tests/src/dock_and_shell_qml/islands.rs

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import threading
import time
import unittest

QS = shutil.which("quickshell")
LIVE_CONFIG_QML = "/usr/share/mios/quickshell/Config.qml"


def get_live_quickshell_pid() -> int | None:
    try:
        out = subprocess.check_output(["pgrep", "-f", "/usr/bin/quickshell"], text=True)
        pids = [int(p) for p in out.strip().splitlines() if p.isdigit()]
        return pids[0] if pids else None
    except Exception:
        return None


@unittest.skipUnless(os.environ.get("MIOS_SYSMON_LIVE") == "1",
                     "live workstation checks require MIOS_SYSMON_LIVE=1")
class TestLiveVfioHardwareIsolation(unittest.TestCase):
    """Adversarial check of live host PCI bus and driver attachments."""

    def test_rtx4090_pci_present_and_bound_to_vfio(self):
        vga_dev = "/sys/bus/pci/devices/0000:01:00.0"
        audio_dev = "/sys/bus/pci/devices/0000:01:00.1"
        self.assertTrue(os.path.exists(vga_dev), f"Missing RTX 4090 VGA device at {vga_dev}")
        self.assertTrue(os.path.exists(audio_dev), f"Missing RTX 4090 Audio device at {audio_dev}")

        # Check driver binding
        vga_driver = os.path.realpath(os.path.join(vga_dev, "driver"))
        audio_driver = os.path.realpath(os.path.join(audio_dev, "driver"))
        self.assertEqual(os.path.basename(vga_driver), "vfio-pci", "RTX 4090 VGA is not bound to vfio-pci")
        self.assertEqual(os.path.basename(audio_driver), "vfio-pci", "RTX 4090 Audio is not bound to vfio-pci")

    def test_host_drivers_not_attached_to_rtx4090(self):
        # 1. nouveau must not be attached and not loaded
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nouveau/0000:01:00.0"))
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nouveau/0000:01:00.1"))
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nouveau"), "nouveau driver unexpectedly loaded in kernel")

        # 2. nvidia must not be attached and not loaded
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nvidia/0000:01:00.0"))
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nvidia/0000:01:00.1"))
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/nvidia"), "nvidia driver unexpectedly loaded in kernel")

        # 3. amdgpu is loaded for host iGPU, but must NOT attach to RTX 4090
        self.assertTrue(os.path.exists("/sys/bus/pci/drivers/amdgpu"), "amdgpu driver should be loaded for host iGPU")
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/amdgpu/0000:01:00.0"), "amdgpu attached to RTX 4090 VGA!")
        self.assertFalse(os.path.exists("/sys/bus/pci/drivers/amdgpu/0000:01:00.1"), "amdgpu attached to RTX 4090 Audio!")

    def test_no_drm_or_hwmon_registered_for_rtx4090(self):
        # Scan /sys/class/drm/card*
        drm_dir = "/sys/class/drm"
        if os.path.exists(drm_dir):
            for c in os.listdir(drm_dir):
                if re.match(r"^card\d+$", c):
                    dev_link = os.path.realpath(os.path.join(drm_dir, c, "device"))
                    self.assertNotIn("0000:01:00.0", dev_link, f"DRM {c} registered for RTX 4090!")

        # Scan /sys/class/hwmon/hwmon*
        hwmon_dir = "/sys/class/hwmon"
        if os.path.exists(hwmon_dir):
            for h in os.listdir(hwmon_dir):
                dev_link = os.path.realpath(os.path.join(hwmon_dir, h, "device"))
                self.assertNotIn("0000:01:00.0", dev_link, f"Hwmon {h} registered for RTX 4090!")

    def test_live_sysmon_state_excludes_rtx4090(self):
        if not QS or not os.path.exists(LIVE_CONFIG_QML):
            self.skipTest("Quickshell or live config not found")
        res = subprocess.run([QS, "ipc", "--path", LIVE_CONFIG_QML, "call", "sysmon", "state"],
                             capture_output=True, text=True, timeout=10)
        self.assertEqual(res.returncode, 0, f"IPC sysmon state failed: {res.stderr}")
        state = json.loads(res.stdout)

        # Sources must not contain any vfio or RTX 4090 references
        gpus = state.get("sources", {}).get("gpus", [])
        self.assertTrue(all("vfio-pci" not in g for g in gpus), f"vfio-pci GPU in live sources: {gpus}")
        self.assertTrue(all("card1:amdgpu" in g for g in gpus), f"Expected card1:amdgpu in live sources, got: {gpus}")

        active_gpus = state.get("gpus", [])
        for g in active_gpus:
            self.assertNotEqual(g.get("driver"), "vfio-pci")


@unittest.skipUnless(os.environ.get("MIOS_SYSMON_LIVE") == "1",
                     "live workstation checks require MIOS_SYSMON_LIVE=1")
class TestLiveQuickshellCpuAndMemoryContainment(unittest.TestCase):
    """Measures actual CPU and memory consumption of the live Quickshell process."""

    def test_live_quickshell_resource_stability(self):
        pid = get_live_quickshell_pid()
        if not pid:
            self.skipTest("Live Quickshell process not running")

        hz = os.sysconf("SC_CLK_TCK")

        def read_proc():
            with open(f"/proc/{pid}/stat") as f:
                p = f.read().rsplit(")", 1)[1].split()
            utime, stime = int(p[11]), int(p[12])
            with open(f"/proc/{pid}/status") as f:
                st = f.read()
            rss = 0
            for l in st.splitlines():
                if l.startswith("VmRSS:"):
                    rss = int(l.split()[1])
            return utime + stime, rss

        # 1. Baseline measurement over 5.0 s
        t0 = time.monotonic()
        c0, r0 = read_proc()
        time.sleep(5.0)
        t1 = time.monotonic()
        c1, r1 = read_proc()

        base_cpu = 100.0 * (c1 - c0) / hz / (t1 - t0)
        print(f"\n[live quickshell] Baseline CPU over 5s: {base_cpu:.3f}% of one core (RSS={r1} kB)")
        self.assertLess(base_cpu, 0.8, f"Baseline CPU usage too high: {base_cpu:.3f}%")

        # 2. Rapid IPC / sensor query stress over 5.0 s
        stop = threading.Event()

        def stress():
            cmd_state = [QS, "ipc", "--path", LIVE_CONFIG_QML, "call", "sysmon", "state"]
            cmd_reload = [QS, "ipc", "--path", LIVE_CONFIG_QML, "call", "sysmon", "reload"]
            while not stop.is_set():
                subprocess.run(cmd_state, capture_output=True, timeout=5)
                subprocess.run(cmd_reload, capture_output=True, timeout=5)
                time.sleep(0.05)

        th = threading.Thread(target=stress)
        th.start()
        try:
            t_s0 = time.monotonic()
            c_s0, r_s0 = read_proc()
            time.sleep(5.0)
            t_s1 = time.monotonic()
            c_s1, r_s1 = read_proc()
        finally:
            stop.set()
            th.join()

        stress_cpu = 100.0 * (c_s1 - c_s0) / hz / (t_s1 - t_s0)
        rss_delta_kb = r_s1 - r0
        print(f"[live quickshell] Under rapid sensor/IPC reload: {stress_cpu:.3f}% of one core (RSS delta={rss_delta_kb:+} kB)")

        # Assertions: CPU stays strictly contained (< 5.0% even under 20 queries/s), RSS delta < 5 MB
        self.assertLess(stress_cpu, 5.0, f"CPU spiked under stress: {stress_cpu:.3f}%")
        self.assertLess(abs(rss_delta_kb), 5120, f"Memory RSS grew by {rss_delta_kb} kB")


if __name__ == "__main__":
    unittest.main()
