#!/usr/bin/env python3
# AI-hint: Unit-proves the GPU arbiter state machine: legal claim/release paths, the sleep-vs-pause fallback, driver rebinding per PCI function, QMP hotplug payloads, published state, and refusal of illegal transitions.
# AI-related: usr/libexec/mios/gpu_arbiter.py, usr/share/doc/mios/manual/gpu-arbiter.md
# AI-functions: TestGpuArbiter, TestQMPClient

import importlib.util
import os
import sys
import tempfile
import unittest
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_SPEC = importlib.util.spec_from_file_location("gpu_arbiter", os.path.join(_HERE, "gpu_arbiter.py"))
gpu_arbiter = importlib.util.module_from_spec(_SPEC)
sys.modules["gpu_arbiter"] = gpu_arbiter
_SPEC.loader.exec_module(gpu_arbiter)


class _Hermetic(unittest.TestCase):
    """Keeps every arbiter side effect inside a temp dir and recorded in-process."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.state_file = os.path.join(self._tmp.name, "run", "gpu-state")
        secondary = os.path.join(self._tmp.name, "run-secondary", "gpu-state")
        self.binds = []
        self.qmp_payloads = []
        patches = [
            mock.patch.object(gpu_arbiter, "STATE_FILE_SECONDARY", secondary),
            mock.patch.object(
                gpu_arbiter,
                "bind_pci_driver",
                side_effect=lambda dev, drv: self.binds.append((dev, drv)) or True,
            ),
            mock.patch.object(
                gpu_arbiter.QMPClient,
                "send_command",
                autospec=True,
                side_effect=lambda _self, payload: (
                    self.qmp_payloads.append(payload) or (True, {"return": {}})
                ),
            ),
        ]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)
        self.addCleanup(self._tmp.cleanup)
        self.secondary = secondary

    def arbiter(self, sleep_ok=True):
        arb = gpu_arbiter.GPUArbiter(
            pci_devices=["0000:01:00.0", "0000:01:00.1"],
            qmp_socket=os.path.join(self._tmp.name, "absent.qmp"),
            vllm_port=1,
            state_file=self.state_file,
        )
        arb.vllm = mock.Mock()
        arb.vllm.sleep.return_value = sleep_ok
        arb.vllm.wake_up.return_value = True
        arb.vllm.pause_container.return_value = True
        arb.vllm.unpause_container.return_value = True
        return arb

    def published(self):
        with open(self.state_file, encoding="utf-8") as fh:
            primary = fh.read()
        with open(self.secondary, encoding="utf-8") as fh:
            secondary = fh.read()
        self.assertEqual(primary, secondary)
        return primary


class TestGpuArbiter(_Hermetic):
    def test_starts_ai_exclusive_and_publishes_it(self):
        arb = self.arbiter()
        self.assertEqual(arb.get_state()["state"], gpu_arbiter.STATE_AI_EXCLUSIVE)
        self.assertEqual(arb.get_state()["held_by"], "ai")
        self.assertEqual(self.published(), "AI_EXCLUSIVE\n")

    def test_claim_gaming_sleeps_vllm_binds_vfio_and_hotplugs(self):
        arb = self.arbiter(sleep_ok=True)
        out = arb.claim_gaming()
        self.assertEqual(out["state"], gpu_arbiter.STATE_VM_ATTACHED)
        self.assertEqual(out["previous_state"], gpu_arbiter.STATE_AI_EXCLUSIVE)
        self.assertEqual(out["held_by"], "gaming")
        self.assertTrue(out["vllm_sleeping"])
        self.assertFalse(out["container_paused"])
        arb.vllm.pause_container.assert_not_called()
        self.assertEqual(self.binds, [("0000:01:00.0", "vfio-pci"), ("0000:01:00.1", "vfio-pci")])
        adds = [p for p in self.qmp_payloads if p["execute"] == "device_add"]
        self.assertEqual([a["arguments"]["host"] for a in adds], ["01:00.0", "01:00.1"])
        self.assertEqual([a["arguments"]["id"] for a in adds], ["gpu_vga", "gpu_audio"])
        self.assertEqual(self.published(), "VM_ATTACHED\n")

    def test_claim_falls_back_to_container_pause_when_sleep_fails(self):
        arb = self.arbiter(sleep_ok=False)
        out = arb.claim_gaming()
        arb.vllm.pause_container.assert_called_once_with()
        self.assertTrue(out["container_paused"])
        self.assertFalse(out["vllm_sleeping"])

    def test_release_rebinds_each_function_to_its_host_driver(self):
        arb = self.arbiter(sleep_ok=True)
        arb.claim_gaming()
        self.binds.clear()
        self.qmp_payloads.clear()
        out = arb.release_gaming()
        self.assertEqual(out["state"], gpu_arbiter.STATE_AI_EXCLUSIVE)
        self.assertEqual(out["previous_state"], gpu_arbiter.STATE_VM_ATTACHED)
        self.assertEqual(
            self.binds, [("0000:01:00.0", "nvidia"), ("0000:01:00.1", "snd_hda_intel")]
        )
        self.assertEqual([p["execute"] for p in self.qmp_payloads], ["device_del", "device_del"])
        arb.vllm.wake_up.assert_called_once()
        arb.vllm.unpause_container.assert_not_called()
        self.assertEqual(self.published(), "AI_EXCLUSIVE\n")

    def test_release_unpauses_a_paused_container(self):
        arb = self.arbiter(sleep_ok=False)
        arb.claim_gaming()
        out = arb.release_gaming()
        arb.vllm.unpause_container.assert_called_once_with()
        arb.vllm.wake_up.assert_not_called()
        self.assertFalse(out["container_paused"])

    def test_repeat_claim_and_release_are_idempotent(self):
        arb = self.arbiter()
        self.assertEqual(arb.release_gaming()["message"], "Already released to AI")
        arb.claim_gaming()
        self.binds.clear()
        again = arb.claim_gaming()
        self.assertEqual(again["message"], "Already claimed for gaming")
        self.assertEqual(self.binds, [])

    def test_illegal_transitions_are_refused(self):
        arb = self.arbiter()
        arb.force_state(gpu_arbiter.STATE_DRAINING_SLEEP)
        with self.assertRaises(gpu_arbiter.InvalidStateTransitionError):
            arb.claim_gaming()
        with self.assertRaises(gpu_arbiter.InvalidStateTransitionError):
            arb.release_gaming()
        self.assertEqual(self.binds, [])

    def test_force_state_rejects_unknown_states(self):
        arb = self.arbiter()
        for bad in ("GAMING", "", None, 3):
            with self.assertRaises(gpu_arbiter.InvalidStateTransitionError):
                arb.force_state(bad)
        self.assertEqual(arb.state, gpu_arbiter.STATE_AI_EXCLUSIVE)
        arb.force_state(gpu_arbiter.STATE_VM_ATTACHED)
        self.assertEqual(arb.held_by, "gaming")
        self.assertEqual(self.published(), "VM_ATTACHED\n")


class TestQMPClient(unittest.TestCase):
    def test_dry_run_reports_success_without_a_socket(self):
        client = gpu_arbiter.QMPClient(qmp_socket="/nonexistent/qmp.sock", dry_run=True)
        self.assertEqual(client.send_command({"execute": "query-status"}), (True, {"return": {}}))

    def test_a_failed_device_add_fails_the_hotplug(self):
        client = gpu_arbiter.QMPClient(dry_run=True)
        with mock.patch.object(client, "send_command", side_effect=[(True, {}), (False, None)]):
            self.assertFalse(client.hotplug_gpu(["0000:02:00.0", "0000:02:00.1"]))


if __name__ == "__main__":
    unittest.main()
