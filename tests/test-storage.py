#!/usr/bin/env python3
# AI-hint: Storage test suite: remote backup, storage bench, Ceph heal/CephFS quota/cockpit, container GC, ledger sync, tmpfs spill, OPAL LUKS, SMART evacuation, scrubd.
# AI-related: tools/lib/miosd.sh, usr/libexec/mios/storage/mios-backup-remote, usr/libexec/mios/storage/mios-bench-storage, usr/libexec/mios/storage/mios-cephfs-quota, usr/libexec/mios/storage/mios-ledger-sync, usr/libexec/mios/storage/container_gc.py, usr/libexec/mios/mem/mios-tmpfs-spill
"""Consolidated MiOS storage tests. The compiled tools run through tools/lib/miosd.sh; the rest load as modules."""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import zlib

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


def run_tool(name, *args, **env):
    """Run a compiled tool; skip, naming the build, when there is none."""
    done = subprocess.run([os.path.join(_ROOT, "tools/lib/miosd.sh"), name, *map(str, args)],
                          env={**os.environ, "MIOS_TOML_ROOT": _ROOT, **env}, capture_output=True, text=True)
    if done.returncode == 127 and "needs miosd" in done.stderr:
        raise unittest.SkipTest(done.stderr.strip())
    return done


def write(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def read(path):
    with open(path, "rb") as f:
        return f.read()


class ToolTest(unittest.TestCase):
    def setUp(self):
        self.test_dir = tempfile.mkdtemp(prefix="mios-storage-test-")
        self.addCleanup(shutil.rmtree, self.test_dir, ignore_errors=True)

    def path(self, *names):
        return os.path.join(self.test_dir, *names)

    def report(self, name, *args, code=0, **env):
        done = run_tool(name, *args, **env)
        self.assertEqual(done.returncode, code, done.stderr)
        return json.loads(done.stdout)


_ZSTD_MAGIC = b"\x28\xb5\x2f\xfd"
# Stands in for the encoder where compression is not what is tested.
_STORED = """case " $* " in *" -d "*) tail -c +5;; *) printf '\\050\\265\\057\\375'; cat;; esac"""


def zstd_decode(frame):
    """Decode without mios-backup-remote; None when the frame is refused."""
    done = subprocess.run(["zstd", "-d", "-c", "-"], input=frame, capture_output=True)
    return done.stdout if done.returncode == 0 else None


class TestBackupRemote(ToolTest):
    """Delta planning, staging, delivery and restore verification of mios-backup-remote."""

    def setUp(self):
        super().setUp()
        self.src, self.dst, self.records = self.path("src"), self.path("dst"), self.path("records")
        os.mkdir(self.src)

    def only_path(self, zstd=None):
        """A PATH holding what the launcher needs, no transport, and `zstd` as the encoder's script."""
        tools = self.path("bin")
        os.mkdir(tools)
        for name in ("bash", "sh", "dirname", "grep", "cat", "tail"):
            os.symlink(shutil.which(name), os.path.join(tools, name))
        if zstd:
            write(os.path.join(tools, "zstd"), f"#!/bin/sh\n{zstd}\n".encode())
            os.chmod(os.path.join(tools, "zstd"), 0o755)
        return {"PATH": tools}

    def backup(self, *args, dest=None, **env):
        return run_tool("mios-backup-remote", "--json", "--source", self.src, "--dest", dest or self.dst,
                        "--manifest-dir", self.records, *args, **env)

    def delivered(self, *args, **env):
        done = self.backup(*args, **env)
        self.assertEqual(done.returncode, 0, done.stderr)
        report = json.loads(done.stdout)
        self.assertEqual(report["status"], "success")
        return report

    def assert_nothing_written(self):
        self.assertFalse(os.path.exists(self.dst))
        self.assertEqual(os.listdir(self.records), [])

    def test_delta_sends_only_new_chunks(self):
        env, mib = self.only_path(_STORED), 1024 * 1024
        for i in range(5):
            write(self.path("src", f"static_{i}"), f"STATIC_{i:04d}_".encode() * (mib // 12))
        static = 5 * (mib // 12 * 12)
        first = self.delivered("--chunk-size", mib, "--verify", **env)
        self.assertEqual((first["new_chunks_count"], first["reused_chunks_count"]), (5, 0))
        self.assertTrue(first["verified"], first["verification_msg"])

        for i in range(10):
            write(self.path("src", f"new_{i}"), f"DIFF_PAYLOAD_{i:04d}".encode() * (mib // 17))
        new = 10 * (mib // 17 * 17)
        shutil.rmtree(self.dst)
        second = self.delivered("--chunk-size", mib, **env)
        self.assertEqual((second["new_chunks_count"], second["reused_chunks_count"]), (10, 5))
        self.assertEqual(second["total_raw_bytes"], static + new)
        self.assertEqual(second["dedup_ratio_pct"], round(static / (static + new) * 100, 2))
        self.assertGreater(second["dedup_ratio_pct"], 30.0)
        # The target was emptied, so what is there now is exactly what was sent.
        sent = [n for n in os.listdir(self.dst) if n.endswith(".chunk.zst")]
        self.assertEqual(len(sent), 10)
        self.assertEqual(sum(len(read(self.path("dst", n))) - 4 for n in sent), new)

    def test_missing_transport_never_falls_back_to_a_local_copy(self):
        remote = self.path("missing:remote")
        done = self.backup(dest=remote, **self.only_path())
        report = json.loads(done.stdout)
        self.assertEqual((done.returncode, report["status"], report["backend"]), (1, "failed", "rclone"))
        self.assertIn("sync failed: rclone", done.stderr)
        self.assertFalse(os.path.exists(remote))
        self.assertEqual(os.listdir(self.records), [])

    def test_an_unusable_encoder_leaves_no_artifact(self):
        write(self.path("src", "data.bin"), b"NO_ENCODER_PAYLOAD" * 1000)
        for script, code, reason in (
                (None, 2, "zstd CLI could not be executed"),
                ("cat >/dev/null; echo broken >&2; exit 3", 2, "exit status: 3): broken"),
                ("cat", 2, "without a Zstandard frame header"),
                # Works for the first probe only, so the failure comes while chunks are staged.
                (f'if [ -e "$0.used" ]; then exit 4; fi; : > "$0.used"; {_STORED}', 1, "exit status: 4")):
            with self.subTest(reason=reason):
                done = self.backup(**self.only_path(script))
                self.assertEqual(done.returncode, code, done.stderr)
                self.assertIn(reason, done.stderr)
                self.assert_nothing_written()
            shutil.rmtree(self.path("bin"))

    def test_invalid_compression_levels_are_refused(self):
        write(self.path("src", "data.bin"), b"BAD_LEVEL_PAYLOAD" * 100)
        env = self.only_path(_STORED)
        for level in (0, -1, -100, 23, 99, 1000):
            with self.subTest(level=level):
                done = self.backup("--zstd-level", level, **env)
                self.assertEqual(done.returncode, 1)
                self.assertIn("Invalid zstd compression level", done.stderr)
                self.assert_nothing_written()
        for level in ("2.5", "x", ""):
            with self.subTest(level=level):
                self.assertEqual(self.backup(f"--zstd-level={level}", **env).returncode, 2)

    def test_retention_keeps_the_newest_manifests(self):
        for age in range(1, 6):
            path = self.path("records", f"manifest_{age}.json")
            write(path, b"{}")
            os.utime(path, (time.time() - age * 100,) * 2)
        report = self.delivered("--retention-count", 3)
        self.assertEqual(report["pruned_manifests"], 3)
        self.assertEqual(sorted(os.listdir(self.records)),
                         sorted(["manifest_1.json", "manifest_2.json", f"manifest_{report['snapshot_id']}.json"]))

    @unittest.skipUnless(shutil.which("zstd"), "requires the zstd command")
    def test_stored_chunks_are_real_frames_that_restore_the_source(self):
        """Another decoder reads every chunk back, at each level and for awkward payloads."""
        # The decoder can fail: this is not a frame, though it starts like one.
        self.assertIsNone(zstd_decode(_ZSTD_MAGIC + zlib.compress(b"HARNESS" * 200)))
        payloads = {"mixed.bin": bytes(range(256)) * 37 + os.urandom(8192) + bytes(512), "one": b"x",
                    "empty": b"", "run": b"\xff" * 1024, "text": b"STAGED_ROUNDTRIP_BLOCK_" * 4096}
        for name, payload in payloads.items():
            write(self.path("src", name), payload)
        for level in (1, 3, 19, 22):
            with self.subTest(level=level):
                report = self.delivered("--verify", "--chunk-size", 4096, "--zstd-level", level)
                self.assertTrue(report["verified"], report["verification_msg"])
                self.assertLess(report["compressed_payload_bytes"], report["total_raw_bytes"])
                manifest = json.loads(read(self.path("dst", f"manifest_{report['snapshot_id']}.json")))
                self.assertEqual(manifest["total_files"], len(payloads))
                for name, payload in payloads.items():
                    restored = b""
                    for chunk in manifest["files"][name]["chunks"]:
                        frame = read(self.path("dst", f"{chunk['sha256']}.chunk.zst"))
                        self.assertTrue(frame.startswith(_ZSTD_MAGIC))
                        plain = zstd_decode(frame)
                        self.assertEqual(hashlib.sha256(plain).hexdigest(), chunk["sha256"])
                        self.assertEqual(len(plain), manifest["chunk_index"][chunk["sha256"]]["length"])
                        restored += plain
                    self.assertEqual(restored, payload)
            shutil.rmtree(self.dst)
            shutil.rmtree(self.records)

    @unittest.skipUnless(shutil.which("zstd"), "requires the zstd command")
    def test_a_damaged_chunk_fails_verification(self):
        payload = b"CORRUPTION_DETECTION_PAYLOAD_" * 512
        write(self.path("src", "data.bin"), payload)
        self.delivered()
        [chunk] = [self.path("dst", n) for n in os.listdir(self.dst) if n.endswith(".chunk.zst")]
        frame = read(chunk)

        def flipped(at):
            return frame[:at] + bytes([frame[at] ^ 0xFF]) + frame[at + 1:]

        for damage, broken in (("body start", flipped(10)), ("body", flipped(len(frame) // 2)),
                               ("checksum", flipped(len(frame) - 2)), ("cut short", frame[:len(frame) // 2]),
                               ("last byte gone", frame[:-1]), ("trailing bytes", frame + b"GARBAGE_TAIL"),
                               ("no magic", bytes(128)), ("zlib", _ZSTD_MAGIC + zlib.compress(payload))):
            with self.subTest(damage=damage):
                write(chunk, broken)
                # The record says this chunk is already there, so it is checked, not sent again.
                done = self.backup("--verify")
                report = json.loads(done.stdout)
                self.assertEqual((done.returncode, report["new_chunks_count"], report["verified"]), (1, 0, False))
                self.assertIn("failed restore validation", report["verification_msg"])


class TestBenchStorage(ToolTest):
    def test_a_run_measures_everything_and_leaves_only_what_was_there(self):
        write(self.path("mine.dat"), b"keep")
        report = self.report("mios-bench-storage", "--path", self.test_dir, "--file-size", 4,
                             "--duration", 0.1, "--profile", "edge_llm", "--json")
        self.assertEqual(report["file_size_mb"], 4)
        for metric in ("iops_rand_read_4k", "latency_rand_read_4k_us", "iops_rand_write_4k",
                       "latency_rand_write_4k_us", "mbps_seq_read_1m", "mbps_seq_write_1m"):
            self.assertGreater(report[metric], 0.0, metric)
        latency = [report["fsync_latency_us"][key] for key in ("p50_us", "p95_us", "p99_us", "max_us")]
        self.assertGreater(latency[0], 0.0)
        self.assertEqual(latency, sorted(latency))
        self.assertEqual(report["assessment"]["profile"], "edge_llm")
        self.assertIn("meets_ai_inference_floors", report["assessment"])
        self.assertEqual(os.listdir(self.test_dir), ["mine.dat"])


# ======================================================================
# from tests/test-storage.py
# ======================================================================
"""Automated unit test suite for MiOS Ceph Self-Healing Orchestrator."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "storage"))

from ceph_heal import MAX_CLIENT_LATENCY_DEGRADATION_PCT, CephSelfHealingOrchestrator

class ch_TestCephHeal(unittest.TestCase):
    def setUp(self):
        self.orch = CephSelfHealingOrchestrator(max_backfills=1, dry_run=True)

    def test_osd_failure_heals_to_health_ok(self):
        """Test failed OSD rebalances PGs to HEALTH_OK with <10% client latency degradation."""
        rep = self.orch.trigger_osd_failover_and_heal("osd.1", degraded_pg_count=48)
        self.assertEqual(rep.cluster_health_state, "HEALTH_OK")
        self.assertTrue(rep.recovery_completed)
        self.assertLess(rep.client_latency_degradation_pct, MAX_CLIENT_LATENCY_DEGRADATION_PCT)


class TestCephFSQuota(ToolTest):
    def quota(self, *args):
        return self.report("mios-cephfs-quota", "--json", *args)

    def test_set_and_get_quota(self):
        size = 10 * 1024 * 1024
        res = self.quota("set", "--path", self.test_dir, "--max-bytes", "10MiB", "--max-files", 500)
        self.assertEqual((res["ceph.quota.max_bytes"], res["ceph.quota.max_files"]), (size, 500))
        info = self.quota("get", "--path", self.test_dir)
        self.assertEqual((info["max_bytes"], info["max_files"], info["status"]), (size, 500, "OK"))

    def test_subvolume_resize_command(self):
        res = self.quota("resize", "--fs", "cephfs", "--subvolume", "user_subvol_1000", "--group", "tenants",
                         "--size", "200GiB", "--dry-run")
        self.assertEqual(res["status"], "simulated")
        self.assertEqual(res["command"], "ceph fs subvolume resize cephfs user_subvol_1000 "
                                         f"{200 * 1024**3} --group_name tenants")

    def test_service_and_timer_files_exist(self):
        units = os.path.join(_ROOT, "usr/lib/systemd/system")
        self.assertIn(b"mios-cephfs-quota", read(os.path.join(units, "mios-cephfs-quota.service")))
        self.assertIn(b"OnCalendar=", read(os.path.join(units, "mios-cephfs-quota.timer")))


class TestContainerGC(ToolTest):
    """Pinned images are kept, and the rest go least recently used first, above the threshold only."""

    def gc(self, *args):
        report = self.report("container_gc.py", "--mock", "--json", *args)
        self.assertEqual(report["status"], "success")
        return report

    def test_scan_lists_pinned_images(self):
        images = self.gc("--scan")["images"]
        self.assertEqual(len(images), 4)
        pinned = [image["repository"] for image in images if image["is_pinned"]]
        self.assertEqual(len(pinned), 2)
        self.assertIn("ghcr.io/mios-developer/mios", pinned)

    def test_plan_is_least_recently_used_first(self):
        plan = self.gc("--plan", "--threshold", 80.0)["plan"]
        self.assertEqual(plan["unreferenced_images"], 2)
        self.assertEqual([target["repository"] for target in plan["prune_targets"]],
                         ["docker.io/library/alpine", "docker.io/library/node"])
        self.assertEqual(plan["reclaimable_mb"], 192.5)

    def test_nothing_is_planned_below_the_threshold(self):
        plan = self.gc("--plan", "--threshold", 95.0)["plan"]
        self.assertEqual((plan["prune_targets"], plan["reclaimable_mb"]), ([], 0.0))

    def test_prune_reports_what_it_reclaimed(self):
        report = self.gc("--prune", "--threshold", 80.0)
        self.assertEqual((report["images_pruned"], report["reclaimed_mb"]), (2, 192.5))

    def test_the_weekly_cleanup_removes_only_old_untagged_images(self):
        import tomllib
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            command = tomllib.load(f)["units"]["mios-podman-gc.service"]["Service"]["ExecStart"].split()
        self.assertEqual(command[1:4], ["image", "prune", "-f"])
        self.assertIn("until=168h", command)
        self.assertFalse({"-a", "--all", "system"} & set(command))


class TestTmpfsSpill(ToolTest):
    """Secrets stay in tmpfs, the quota is a limit, and a spilled file can be brought back."""

    def setUp(self):
        super().setUp()
        self.target = self.path("nvme")

    def spill(self, *args):
        return self.report("mios-tmpfs-spill", "--json", "--source-dir", self.path("tmp"), "--target-dir", self.target,
                           "--min-idle-seconds", 0, "--mock-psi", 75.0, "--mock-ram-ratio", 0.5, *args)

    def test_secrets_sockets_and_locks_are_never_moved(self):
        sensitive = ["id_rsa", "id_ed25519", "server.key", "ca.crt", "tls.pem", "access_token.jwt",
                     "bearer_token", "admin.password", "app.secret", "ssh-agent.1234", "gpg-agent.socket",
                     "X11-unix.sock", "systemd.lock"]
        for name in [*sensitive, "large_cache.bin"]:
            write(self.path("tmp", name), bytes(1 << 20))
        res = self.spill()
        self.assertTrue(res["spill_action_taken"])
        self.assertEqual(res["files_spilled"], 1)
        self.assertEqual(res["spilled_details"][0]["source"], self.path("tmp", "large_cache.bin"))
        for name in sensitive:
            self.assertTrue(os.path.isfile(self.path("tmp", name)))
            self.assertFalse(os.path.islink(self.path("tmp", name)), name)

    def test_the_quota_leaves_files_where_they_are(self):
        """A file that no longer fits stays in tmpfs; nothing that was moved is deleted for it."""
        files = [self.path("tmp", f"file{i}.dat") for i in range(3)]
        for path in files:
            write(path, bytes(1 << 20))
        room = 5 << 19
        res = self.spill("--max-spill-bytes", room)
        self.assertEqual((res["files_spilled"], res["evicted_files"]), (2, 0))
        self.assertEqual(sum(map(os.path.islink, files)), 2)
        self.assertTrue(all(len(read(path)) == 1 << 20 for path in files))
        self.assertLessEqual(self.spill("--status")["total_spilled_bytes"], room)

    def test_unspill_restores_the_file(self):
        path, content = self.path("tmp", "workload.dat"), b"RESTORATION_INTEGRITY_CHECK_" * 50000
        write(path, content)
        self.spill()
        self.assertTrue(os.path.islink(path))
        self.assertEqual(self.spill("--unspill"), {"unspill_count": 1, "unspill_bytes": len(content)})
        self.assertFalse(os.path.islink(path))
        self.assertEqual(read(path), content)


class TestLedgerSync(ToolTest):
    """Blocks link by hash, and only whole, untampered chains are copied between pools."""

    def setUp(self):
        super().setUp()
        self.src, self.dst, self.log = self.path("src"), self.path("dst"), self.path("log/sync.log")
        # An empty root has no configuration, so no signing key either.
        self.env = {"MIOS_TOML_ROOT": self.path("root")}

    def append(self, *payloads):
        return [self.report("mios-ledger-sync", "--json", "append", "--dir", self.src,
                            "--payload", json.dumps(payload), **self.env) for payload in payloads]

    def verify(self, path, code=0):
        return self.report("mios-ledger-sync", "--json", "verify", "--dir", path, code=code, **self.env)

    def sync(self):
        return run_tool("mios-ledger-sync", "--json", "sync", "--src", self.src, "--dst", self.dst,
                        "--reconciliation-log", self.log, **self.env)

    def edit(self, index, change):
        path = os.path.join(self.src, "blocks", f"block_{index:08d}.json")
        data = json.loads(read(path))
        change(data)
        write(path, json.dumps(data).encode())

    def test_sequential_chain_linking(self):
        payloads = [{"uid": 1000, "action": "create"}, {"nested": {"z": 10, "y": 20}}, {"status": "approved"}]
        blocks, parent = self.append(*payloads), "0" * 64
        for index, (block, payload) in enumerate(zip(blocks, payloads)):
            self.assertEqual((block["index"], block["prev_hash"], block["payload"]), (index, parent, payload))
            canonical = json.dumps(payload, sort_keys=True, separators=(",", ":"))
            self.assertEqual(block["payload_hash"], hashlib.sha256(canonical.encode()).hexdigest())
            parent = block["block_hash"]
        report = self.verify(self.src)
        self.assertEqual((report["valid"], report["block_count"]), (True, 3), report["errors"])

    def test_a_block_that_does_not_follow_its_parent_is_found(self):
        self.append({"tx": 1}, {"tx": 2})

        def relink(block):
            block["prev_hash"] = "f" * 64
            header = f"1:{block['timestamp']}:{block['prev_hash']}:{block['payload_hash']}"
            block["block_hash"] = hashlib.sha256(header.encode()).hexdigest()

        self.edit(1, relink)
        report = self.verify(self.src, code=1)
        self.assertFalse(report["valid"])
        self.assertTrue(any("does not match parent" in e for e in report["errors"]))

    def test_replication_is_incremental_and_logged(self):
        for payloads, synced, total in (([{"entry": i} for i in range(3)], 3, 3), ([{"entry": 3}, {"entry": 4}], 2, 5)):
            self.append(*payloads)
            done = self.sync()
            self.assertEqual(done.returncode, 0, done.stderr)
            report = json.loads(done.stdout)
            self.assertEqual((report["status"], report["synced_blocks"], report["total_blocks"]),
                             ("synchronized", synced, total))
            copy = self.verify(self.dst)
            self.assertEqual((copy["valid"], copy["block_count"]), (True, total))
        self.assertEqual([json.loads(line)["synced_blocks"] for line in read(self.log).splitlines()], [3, 2])

    def test_replication_refuses_corrupted_source(self):
        self.append({"clean": True})
        self.edit(0, lambda block: block["payload"].update(clean=False))
        done = self.sync()
        self.assertEqual(done.returncode, 1)
        self.assertIn("Source ledger integrity failure", done.stderr)
        self.assertEqual(self.verify(self.dst)["block_count"], 0)

    def test_service_unit_file_exists(self):
        content = read(os.path.join(_ROOT, "usr/lib/systemd/system/mios-ledger-sync.service"))
        self.assertIn(b"mios-ledger-sync", content)
        self.assertIn(b"Type=oneshot", content)


# ======================================================================
# from tests/test-storage.py
# ======================================================================
"""Automated tests for Cockpit CephFS & Storage Telemetry Backend."""


import importlib.util
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

_cc_HERE = os.path.dirname(os.path.abspath(__file__))
_cc_ROOT = os.path.normpath(os.path.join(_cc_HERE, ".."))
_cc_MODULE_PATH = os.path.join(_cc_ROOT, "usr", "libexec", "mios", "storage", "cockpit_ceph.py")

cc_spec = importlib.util.spec_from_file_location("cockpit_ceph", _cc_MODULE_PATH)
if cc_spec and cc_spec.loader:
    cc_cockpit_ceph = importlib.util.module_from_spec(cc_spec)
    sys.modules[cc_spec.name] = cc_cockpit_ceph
    cc_spec.loader.exec_module(cc_cockpit_ceph)
else:
    raise ImportError(f"Could not load cockpit_ceph module from {_cc_MODULE_PATH}")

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


# ======================================================================
# from tests/test-storage.py
# ======================================================================
"""Automated tests for Hardware OPAL 2.0 SED / LUKS2 Partitioning Engine."""


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import MagicMock, patch

_olp_HERE = os.path.dirname(os.path.abspath(__file__))
_olp_ROOT = os.path.normpath(os.path.join(_olp_HERE, ".."))
_olp_MODULE_PATH = os.path.join(_olp_ROOT, "usr", "libexec", "mios", "storage", "opal_luks_partition.py")

olp_spec = importlib.util.spec_from_file_location("opal_luks_partition", _olp_MODULE_PATH)
if olp_spec and olp_spec.loader:
    olp_opal_luks = importlib.util.module_from_spec(olp_spec)
    sys.modules[olp_spec.name] = olp_opal_luks
    olp_spec.loader.exec_module(olp_opal_luks)
else:
    raise ImportError(f"Could not load opal_luks_partition module from {_olp_MODULE_PATH}")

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


# ======================================================================
# from tests/test-storage.py
# ======================================================================
"""Automated unit test suite for MiOS S.M.A.R.T. Drive Health and CephFS Evacuation."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "storage"))

from disk_health import SmartHealthMonitor, DriveHealth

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


# ======================================================================
# from tests/test-storage.py
# ======================================================================
"""Automated unit test suite for MiOS Storage Scrubber Daemon."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "storage"))

from scrubd import MAX_PSI_PRESSURE_THRESHOLD, StorageScrubManager

class ss_TestStorageScrubd(unittest.TestCase):
    def setUp(self):
        self.mgr = StorageScrubManager(psi_threshold=20.0, dry_run=True)

    def test_bit_rot_repair_and_low_latency_impact(self):
        """Test scrubber repairs corrupt mirror block and limits latency degradation <5%."""
        rep = self.mgr.execute_pool_scrub("btrfs_root", 10000, simulate_bitrot=True)
        self.assertEqual(rep.bit_rot_blocks_repaired, 1)
        self.assertLess(rep.psi_io_pressure_avg, MAX_PSI_PRESSURE_THRESHOLD)
        self.assertLess(rep.interactive_latency_degradation_pct, 5.0)


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
