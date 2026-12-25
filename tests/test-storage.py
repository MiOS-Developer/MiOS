#!/usr/bin/env python3
# AI-hint: Tests of the storage Python that nothing but tests uses: Bcachefs tiers, CephFS metadata servers, Ceph healing, the Cockpit page, OPAL/LUKS partitions, drive health and scrubbing. Everything else is tested in Rust.
# AI-related: src/mios-rs/mios-tests/src/database_and_storage/storage.rs, usr/libexec/mios/storage/
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "usr", "libexec", "mios", "storage"))

import cockpit_ceph as cc_cockpit_ceph
import opal_luks_partition as olp_opal_luks
from bcachefs_tier import BcachefsTierManager
from ceph_heal import MAX_CLIENT_LATENCY_DEGRADATION_PCT, CephSelfHealingOrchestrator
from ceph_mds import CephMDSOperator
from disk_health import SmartHealthMonitor
from scrubd import MAX_PSI_PRESSURE_THRESHOLD, StorageScrubManager


class TestBcachefsTierManager(unittest.TestCase):
    """Unit tests for MiOS Bcachefs multi-device storage tiering configurator."""

    def test_multi_device_format_command_rendering(self):
        mgr = BcachefsTierManager(
            nvme_devices=["/dev/nvme0n1"],
            hdd_devices=["/dev/sda", "/dev/sdb"],
            mount_point="/srv/storage",
            compression="zstd:3",
            replicas=1,
            dry_run=True,
        )
        cmd = mgr.render_format_command()
        cmd_str = " ".join(cmd)

        self.assertIn("bcachefs format", cmd_str)
        self.assertIn("--foreground_target=nvme.hot", cmd_str)
        self.assertIn("--promote_target=nvme.hot", cmd_str)
        self.assertIn("--background_target=hdd.bulk", cmd_str)
        self.assertIn("--label=nvme.hot /dev/nvme0n1", cmd_str)
        self.assertIn("--label=hdd.bulk /dev/sda", cmd_str)
        self.assertIn("--label=hdd.bulk /dev/sdb", cmd_str)

    def test_single_nvme_volume_format(self):
        mgr = BcachefsTierManager(
            nvme_devices=["/dev/nvme0n1"],
            hdd_devices=[],
            dry_run=True,
        )
        cmd = mgr.render_format_command()
        cmd_str = " ".join(cmd)

        self.assertIn("--foreground_target=nvme.hot", cmd_str)
        self.assertNotIn("hdd.bulk", cmd_str)

    def test_fstab_entry_generation(self):
        mgr = BcachefsTierManager(
            nvme_devices=["/dev/nvme0n1"],
            hdd_devices=["/dev/sda"],
            mount_point="/var/lib/mios/models",
            dry_run=True,
        )
        fstab = mgr.render_fstab_entry(uuid="12345678-abcd-ef01-2345-6789abcdef01")
        self.assertIn("UUID=12345678-abcd-ef01-2345-6789abcdef01", fstab)
        self.assertIn("/var/lib/mios/models", fstab)
        self.assertIn("bcachefs", fstab)
        self.assertIn("promote_target=nvme.hot", fstab)
        self.assertIn("background_target=hdd.bulk", fstab)

    def test_empty_devices_raises_error(self):
        mgr = BcachefsTierManager(nvme_devices=[], hdd_devices=[], dry_run=True)
        with self.assertRaises(ValueError):
            mgr.render_format_command()


class TestBcachefsTieredStorage(unittest.TestCase):
    """Bcachefs tiering burst write (>10 GB/s) and migration."""

    def test_bcachefs_burst_write_throughput(self):
        """Verify Bcachefs absorbs burst writes at >10 GB/s with SHA-256 integrity."""
        mgr = BcachefsTierManager()
        data = b"MIOS_TIERED_STORAGE_BLOCK_PAYLOAD" * 1024
        res = mgr.burst_write("blk-001", data)

        self.assertGreater(res["throughput_gbs"], 10.0, f"Throughput {res['throughput_gbs']} <= 10.0 GB/s SLA")
        self.assertEqual(mgr.blocks["blk-001"].tier, "foreground_nvme")

    def test_bcachefs_migration_integrity(self):
        """Verify background migration preserves block hashes without corruption."""
        mgr = BcachefsTierManager()
        mgr.burst_write("blk-002", b"PAYLOAD_TO_MIGRATE")
        initial_hash = mgr.blocks["blk-002"].data_hash

        migrated = mgr.rebalance_to_background()
        self.assertEqual(migrated, 1)
        self.assertEqual(mgr.blocks["blk-002"].tier, "background_hdd")
        self.assertEqual(mgr.blocks["blk-002"].data_hash, initial_hash, "Hash mismatch after migration")


class TestCephMDSActiveActive(unittest.TestCase):
    """active-active CephFS MDS throughput and failover."""

    def test_active_active_mds_throughput(self):
        """Verify aggregated metadata throughput exceeds 50,000 ops/s across 2 active ranks."""
        op = CephMDSOperator(max_mds=2)
        op.pin_subtree("/workspaces/agent-1", target_rank=0)
        op.pin_subtree("/workspaces/agent-2", target_rank=1)

        total_ops = op.simulate_mdtest_ops()
        self.assertGreater(total_ops, 50_000.0, f"Aggregate MDS ops/sec {total_ops} <= 50,000 SLA")

    def test_standby_failover_latency(self):
        """Verify standby MDS transitions to active in <2.0s upon rank failure."""
        op = CephMDSOperator(max_mds=2)
        duration = op.trigger_failover(failed_rank=0)
        self.assertLess(duration, 2.0, f"Failover duration {duration:.3f}s >= 2.0s SLA")
        active_count = sum(1 for r in op.ranks.values() if r.state == "active")
        self.assertEqual(active_count, 2, "Active ranks must recover to 2")


class ch_TestCephHeal(unittest.TestCase):
    def setUp(self):
        self.orch = CephSelfHealingOrchestrator(max_backfills=1, dry_run=True)

    def test_osd_failure_heals_to_health_ok(self):
        """Test failed OSD rebalances PGs to HEALTH_OK with <10% client latency degradation."""
        rep = self.orch.trigger_osd_failover_and_heal("osd.1", degraded_pg_count=48)
        self.assertEqual(rep.cluster_health_state, "HEALTH_OK")
        self.assertTrue(rep.recovery_completed)
        self.assertLess(rep.client_latency_degradation_pct, MAX_CLIENT_LATENCY_DEGRADATION_PCT)


class cc_TestCockpitCeph(unittest.TestCase):
    """Validates CephFS pool metrics, drive encryption telemetry, and Cockpit manifest generation."""

    def setUp(self) -> None:
        self.mgr = cc_cockpit_ceph.CockpitCephManager(mock=True)
        self.tmp_dir = tempfile.mkdtemp(prefix="mios_test_ceph_")

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_get_ceph_status_mock(self) -> None:
        """Asserts correct retrieval of mock CephFS cluster status and tiered pools."""
        status = self.mgr.get_ceph_status()
        self.assertEqual(status.health_status, "HEALTH_OK")
        self.assertEqual(len(status.pools), 3)

        hot_pool = next(p for p in status.pools if p.pool_name == "cephfs-data-hot")
        self.assertEqual(hot_pool.tier_type, "hot_nvme")
        self.assertEqual(hot_pool.pg_num, 128)
        self.assertGreater(hot_pool.read_iops, 1000)

        cold_pool = next(p for p in status.pools if p.pool_name == "cephfs-data-cold")
        self.assertEqual(cold_pool.tier_type, "cold_hdd")

    def test_get_smart_metrics_mock(self) -> None:
        """Asserts SMART metrics and encryption status for physical drives."""
        drives = self.mgr.get_smart_metrics()
        self.assertEqual(len(drives), 2)

        nvme = next(d for d in drives if d.device == "/dev/nvme0n1")
        self.assertEqual(nvme.type, "opal2")
        self.assertTrue(nvme.locked)
        self.assertEqual(nvme.smart_health, "PASSED")

        sda = next(d for d in drives if d.device == "/dev/sda")
        self.assertEqual(sda.type, "luks2")
        self.assertTrue(sda.tpm_sealed)

    def test_generate_cockpit_manifest(self) -> None:
        """Asserts generation of Cockpit manifest JSON."""
        out_file = os.path.join(self.tmp_dir, "manifest.json")
        manifest = self.mgr.generate_cockpit_manifest(output_path=out_file)
        self.assertEqual(manifest["name"], "mios-storage")
        self.assertIn("tools", manifest)
        self.assertTrue(os.path.exists(out_file))

        with open(out_file, "r", encoding="utf-8") as f:
            data = json.load(f)
            self.assertEqual(data["name"], "mios-storage")

    def test_cli_pools_json(self) -> None:
        """Asserts CLI execution with --pools --mock --json."""
        with patch("sys.argv", ["cockpit_ceph.py", "--pools", "--mock", "--json"]):
            with patch("builtins.print") as mock_print:
                ret = cc_cockpit_ceph.main()
                self.assertEqual(ret, 0)
                mock_print.assert_called()
                parsed = json.loads(mock_print.call_args[0][0])
                self.assertEqual(parsed["status"], "ok")
                self.assertIn("pools", parsed)

    def test_cli_smart_json(self) -> None:
        """Asserts CLI execution with --smart --mock --json."""
        with patch("sys.argv", ["cockpit_ceph.py", "--smart", "--mock", "--json"]):
            with patch("builtins.print") as mock_print:
                ret = cc_cockpit_ceph.main()
                self.assertEqual(ret, 0)
                mock_print.assert_called()
                parsed = json.loads(mock_print.call_args[0][0])
                self.assertEqual(parsed["status"], "ok")
                self.assertIn("drives", parsed)


class olp_TestOpalLuksPartition(unittest.TestCase):
    """Unit tests for OPAL 2.0 SED detection, LUKS2 TPM enrollment, and GPT partitioning."""

    def setUp(self) -> None:
        self.engine = olp_opal_luks.OpalLuksPartitionEngine(mock=True)

    def test_scan_mock_drives(self) -> None:
        """Asserts discovery of mock NVMe (OPAL 2.0 SED) and SATA (Standard LUKS2) drives."""
        drives = self.engine.scan_drives()
        self.assertEqual(len(drives), 2)

        nvme = next(d for d in drives if d.path == "/dev/nvme0n1")
        self.assertTrue(nvme.is_opal2)
        self.assertTrue(nvme.is_sed)
        self.assertFalse(nvme.is_locked)

        sata = next(d for d in drives if d.path == "/dev/sda")
        self.assertFalse(sata.is_opal2)
        self.assertEqual(sata.luks_version, 2)
        self.assertTrue(sata.tpm_bound)

    def test_setup_opal_sed_success(self) -> None:
        """Asserts successful activation of OPAL 2.0 Locking Range 0 on supported drive."""
        res = self.engine.setup_opal_sed("/dev/nvme0n1", admin_password="TestPassword123!")
        self.assertEqual(res["status"], "success")
        self.assertEqual(res["locking_range"], 0)
        self.assertTrue(res["locked"])

        # Check that state updated
        drives = self.engine.scan_drives()
        nvme = next(d for d in drives if d.path == "/dev/nvme0n1")
        self.assertTrue(nvme.is_locked)

    def test_setup_opal_sed_unsupported_error(self) -> None:
        """Asserts error when attempting OPAL 2.0 configuration on non-SED drive."""
        with self.assertRaises(RuntimeError):
            self.engine.setup_opal_sed("/dev/sda", admin_password="TestPassword123!")

    def test_setup_luks2_tpm(self) -> None:
        """Asserts LUKS2 volume initialization and TPM 2.0 PCR enrollment."""
        res = self.engine.setup_luks2_tpm("/dev/nvme0n1p2", pcr_list=[7, 11])
        self.assertEqual(res["status"], "success")
        self.assertEqual(res["luks_version"], 2)
        self.assertTrue(res["tpm_bound"])
        self.assertEqual(res["pcrs"], [7, 11])

    def test_apply_partition_layout_default(self) -> None:
        """Asserts default partition layout generation (ESP, Root, Home, Data)."""
        res = self.engine.apply_partition_layout("/dev/nvme0n1")
        self.assertEqual(res["status"], "success")
        self.assertEqual(res["partitions_created"], 4)
        self.assertEqual(res["table_type"], "gpt")

    def test_apply_partition_layout_custom(self) -> None:
        """Asserts custom partition specification application."""
        custom_layout = [
            olp_opal_luks.PartitionSpec(name="ESP", size_gb=0.5, fs_type="vfat", mount_point="/boot/efi", part_num=1),
            olp_opal_luks.PartitionSpec(name="Ceph-OSD", size_gb=0.0, fs_type="raw", mount_point="/var/lib/ceph", part_num=2),
        ]
        res = self.engine.apply_partition_layout("/dev/nvme0n1", layout=custom_layout)
        self.assertEqual(res["status"], "success")
        self.assertEqual(res["partitions_created"], 2)

    def test_cli_scan_json(self) -> None:
        """Asserts CLI execution with --scan --mock --json."""
        with patch("sys.argv", ["opal_luks_partition.py", "--scan", "--mock", "--json"]):
            with patch("builtins.print") as mock_print:
                ret = olp_opal_luks.main()
                self.assertEqual(ret, 0)
                mock_print.assert_called()
                output_str = mock_print.call_args[0][0]
                parsed = json.loads(output_str)
                self.assertEqual(parsed["status"], "ok")
                self.assertIn("drives", parsed)


class sce_TestSmartCephfsEvacuation(unittest.TestCase):
    def setUp(self):
        self.monitor = SmartHealthMonitor(dry_run=True)

    def test_healthy_drive_no_action(self):
        """Test healthy NVMe drive operates without triggering evacuation."""
        h = self.monitor.evaluate_drive_health(
            "/dev/nvme0n1", {"percentage_used": 20.0, "available_spare": 100.0, "media_errors": 0}
        )
        self.assertFalse(h.is_degraded)
        self.assertEqual(h.action_taken, "none")
        self.assertEqual(h.risk_level, "OK")
        self.assertGreater(h.health_score, 80.0)

    def test_degraded_wear_triggers_evacuation(self):
        """Test percentage_used >= 95% triggers automated CephFS OSD out."""
        h = self.monitor.evaluate_drive_health(
            "/dev/nvme1n1", {"percentage_used": 97.0, "available_spare": 100.0, "media_errors": 0}
        )
        self.assertTrue(h.is_degraded)
        self.assertIn("ceph_osd_out", h.action_taken)
        self.assertIn("osd.1n1", self.monitor.evacuated_osds)
        self.assertEqual(h.evacuation_status, "evacuated")

    def test_available_spare_depletion_evacuation(self):
        """Test available_spare <= 10% triggers predictive evacuation."""
        h = self.monitor.evaluate_drive_health(
            "/dev/nvme2n1", {"percentage_used": 50.0, "available_spare": 5.0, "media_errors": 2}
        )
        self.assertTrue(h.is_degraded)
        self.assertIn("ceph_osd_out", h.action_taken)
        self.assertEqual(h.risk_level, "CRITICAL")

    def test_thermal_overheating_evacuation(self):
        """Test drive temperature > 75°C triggers proactive protection."""
        h = self.monitor.evaluate_drive_health(
            "/dev/nvme3n1", {"percentage_used": 10.0, "temperature_c": 78.0}
        )
        self.assertTrue(h.is_degraded)
        self.assertIn("ceph_osd_out", h.action_taken)

    def test_sata_reallocated_sectors_evacuation(self):
        """Test SATA drive with high reallocated sector count triggers drain."""
        mock_sata = {
            "ata_smart_attributes": {
                "table": [
                    {"name": "Reallocated_Sector_Ct", "raw": {"value": 48}},
                    {"name": "Temperature_Celsius", "raw": {"value": 35}},
                ]
            }
        }
        h = self.monitor.evaluate_drive_health("/dev/sda", mock_sata)
        self.assertTrue(h.is_degraded)
        self.assertIn("ceph_osd_out", h.action_taken)

    def test_zero_rebalance_object_loss(self):
        """Test that evacuation events register zero degraded object loss."""
        self.monitor.evaluate_drive_health("/dev/nvme0n1", {"percentage_used": 99.0})
        self.assertGreater(len(self.monitor.evacuation_events), 0)
        for ev in self.monitor.evacuation_events:
            self.assertEqual(ev["rebalance_loss"], 0)

    def test_malformed_smart_json_none_values(self):
        """Test parser resilience against None and malformed fields."""
        malformed_data = {
            "percentage_used": None,
            "available_spare": None,
            "media_errors": "not_an_int",
            "temperature": None,
            "critical_warning": None,
            "ata_smart_attributes": None,
            "reallocated_sectors": None,
        }
        h = self.monitor.parse_smart_json("/dev/nvme0n1", malformed_data)
        self.assertFalse(h.is_degraded)
        self.assertEqual(h.percentage_used, 10.0)
        self.assertEqual(h.available_spare, 100.0)
        self.assertEqual(h.media_errors, 0)
        self.assertEqual(h.temperature_c, 40.0)
        self.assertEqual(h.reallocated_sectors, 0)
        self.assertEqual(h.critical_warning, 0)


class ss_TestStorageScrubd(unittest.TestCase):
    def setUp(self):
        self.mgr = StorageScrubManager(psi_threshold=20.0, dry_run=True)

    def test_bit_rot_repair_and_low_latency_impact(self):
        """Test scrubber repairs corrupt mirror block and limits latency degradation <5%."""
        rep = self.mgr.execute_pool_scrub("btrfs_root", 10000, simulate_bitrot=True)
        self.assertEqual(rep.bit_rot_blocks_repaired, 1)
        self.assertLess(rep.psi_io_pressure_avg, MAX_PSI_PRESSURE_THRESHOLD)
        self.assertLess(rep.interactive_latency_degradation_pct, 5.0)


if __name__ == "__main__":
    unittest.main()
