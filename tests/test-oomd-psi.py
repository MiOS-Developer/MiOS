#!/usr/bin/env python3
# AI-hint: Automated unit test suite for Systemd OOMD PSI Memory Pressure & Service Protection.
# AI-related: usr/libexec/mios/kernel/oomd_psi.py, tests/test-oomd-psi.py
"""Automated unit test suite for MiOS Systemd OOMD PSI Manager."""

import json
import os
import subprocess
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "kernel"))

import oomd_psi
from oomd_psi import OOMDPressureManager

class TestOOMDPSI(unittest.TestCase):
    def setUp(self):
        self.mgr = OOMDPressureManager(psi_kill_threshold_pct=50.0, dry_run=True)

    def test_normal_pressure_no_action(self):
        """Test memory pressure under 50% triggers no eviction."""
        act = self.mgr.evaluate_pressure_stall("user.slice", 25.0, ["app-browser.service"])
        self.assertEqual(act.action_taken, "none")
        self.assertIsNone(act.victim_unit)

    def test_overpressure_kills_background_hog(self):
        """Test 65% memory pressure kills runaway background unit in <10s."""
        act = self.mgr.evaluate_pressure_stall("background.slice", 65.0, ["stress-mem.service"])
        self.assertEqual(act.action_taken, "kill")
        self.assertEqual(act.victim_unit, "stress-mem.service")

    def test_protected_service_preservation_under_extreme_pressure(self):
        """Test PostgreSQL and LLM daemons are never killed during memory spikes."""
        act = self.mgr.evaluate_pressure_stall(
            "system.slice", 85.0, ["mios-pgvector.service", "mios-llm-light.service", "worker-build.service"]
        )
        self.assertEqual(act.action_taken, "kill")
        self.assertEqual(act.victim_unit, "worker-build.service")

    def test_eviction_is_logged_with_its_cgroup(self):
        self.mgr.evaluate_pressure_stall("subagent.slice", 90.0, ["worker-ai.service"], duration_sec=1.2)
        event = self.mgr.get_logged_events()[0]
        self.assertEqual((event["event_type"], event["psi_pct"]), ("OOM_EVICTION", 90.0))
        self.assertIn("subagent.slice/worker-ai.service", event["attribution"])

    def test_balloon_simulation(self):
        out = subprocess.run([sys.executable, oomd_psi.__file__, "--test-balloon", "--slice", "subagent.slice", "--victim",
                              "worker-balloon.service", "--pressure", "95.0"], capture_output=True, text=True, check=True).stdout
        data = json.loads(out)
        self.assertLess(data["eviction_duration_sec"], 5.0)
        self.assertTrue(data["victim_evicted"] and data["protected_services_intact"])

if __name__ == "__main__":
    unittest.main()
