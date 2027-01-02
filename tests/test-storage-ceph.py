#!/usr/bin/env python3
# AI-hint: Consolidated unit test suite for MiOS Storage & Ceph domain (Bcachefs tiering, CephFS bootstrap and provisioning, shared service data, active-active MDS, and RADOS Gateway).
# AI-related: usr/libexec/mios/storage/, usr/libexec/mios/mios-cephfs-provision, usr/share/mios/mios.toml
"""Consolidated Storage & Ceph Domain Test Suite."""

from __future__ import annotations

import fcntl
import functools
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))

sys.path.insert(0, os.path.join(_ROOT, "usr", "lib", "mios"))
sys.path.insert(0, os.path.join(_ROOT, "lib", "mios"))
sys.path.insert(0, os.path.join(_ROOT, "usr", "libexec", "mios", "storage"))

from bcachefs_tier import BcachefsTierManager
from ceph_mds import CephMDSOperator

# Dynamic loader for mios-cephfs-provision (extensionless executable script)
_PROV_PATH = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-cephfs-provision")
loader = importlib.machinery.SourceFileLoader("cephfs_provision", _PROV_PATH)
spec = importlib.util.spec_from_loader("cephfs_provision", loader)
if spec and spec.loader:
    cephfs_provision = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = cephfs_provision
    spec.loader.exec_module(cephfs_provision)
else:
    raise ImportError(f"Could not load mios-cephfs-provision module from {_PROV_PATH}")


# ============================================================================
# Domain 1.1: Bcachefs Multi-Device Storage Tiering Configurator
# (Migrated from tests/test-bcachefs-tiering.py)
# ============================================================================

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


# ============================================================================
# Domain 1.2: Bcachefs Burst Write (>10 GB/s) and Background Migration
# (Migrated from tests/test-bcachefs-tiered-storage.py)
# ============================================================================

class TestBcachefsTieredStorage(unittest.TestCase):
    """Tests for task_705 & task_706: Bcachefs tiering burst write (>10 GB/s) and migration."""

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


# ============================================================================
# Domain 1.3: Active-Active CephFS MDS Clustering & Failover
# (Migrated from tests/test-ceph-mds-active-active.py)
# ============================================================================

class TestCephMDSActiveActive(unittest.TestCase):
    """Tests for task_683 & task_684: active-active CephFS MDS throughput and failover."""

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


# ============================================================================
# Domain 1.4: CephFS Multi-Tenant User & Keyring Provisioning
# (Migrated from tests/test-cephfs-provision.py)
# ============================================================================

class TestCephFSProvision(unittest.TestCase):
    """Validates CephFS configuration defaults, user info parsing, and keyring paths."""

    def test_cephfs_config_defaults(self):
        cfg = cephfs_provision.load_cephfs_config()
        self.assertIn("cluster_name", cfg)
        self.assertIn("fs_name", cfg)
        self.assertIn("tenant_id", cfg)
        self.assertEqual(cfg["subvolume_mode"], "0700")

    def test_user_info_lookup(self):
        username, gid = cephfs_provision.get_user_info("1000")
        self.assertTrue(len(username) > 0)
        self.assertIsInstance(gid, int)

    def test_user_info_lookup_string_username(self):
        username, gid = cephfs_provision.get_user_info("mios")
        self.assertTrue(len(username) > 0)
        self.assertIsInstance(gid, int)

    def test_resolve_uid_number(self):
        uid_num = cephfs_provision.resolve_uid_number("1000")
        self.assertEqual(uid_num, 1000)
        uid_str = cephfs_provision.resolve_uid_number("mios")
        self.assertIsInstance(uid_str, int)

    def test_pam_auth_file_exists(self):
        pam_path = os.path.join(_ROOT, "usr", "lib", "pam.d", "mios-cephfs-auth")
        self.assertTrue(os.path.exists(pam_path), f"PAM file missing at {pam_path}")
        with open(pam_path, "r", encoding="utf-8") as f:
            content = f.read()
        self.assertIn("pam_exec.so", content)
        self.assertIn("mios-cephfs-provision", content)
        # pam_exec expands nothing: the user comes from PAM_USER, and only when the session opens.
        self.assertNotIn("%u", content)
        self.assertIn("type=open_session", content)
        self.assertIn('validate "$PAM_USER"]', content)

    def test_login_check_runs_only_where_cephfs_is_on(self):
        # Every login runs system-auth; the check starts a program, so a missing list file must skip it without one.
        with open(os.path.join(_ROOT, "usr", "lib", "pam.d", "system-auth"), encoding="utf-8") as f:
            lines = [l.split() for l in f if l.strip() and not l.startswith("#")]
        at = [i for i, l in enumerate(lines) if "mios-cephfs-provision" in " ".join(l)]
        self.assertEqual(len(at), 1, "system-auth must run the CephFS check exactly once")
        with open(os.path.join(_ROOT, "usr", "lib", "pam.d", "mios-cephfs-auth"), encoding="utf-8") as f:
            ceph_line = [l.split() for l in f if "mios-cephfs-provision" in l and not l.startswith("#")][0]
        self.assertEqual(lines[at[0]], ceph_line, "system-auth and mios-cephfs-auth must run the same check")
        gate = lines[at[0] - 1]
        # A jump on failure would make every logout fail: at close libpam replays the chain and the gate's own
        # result becomes the stack's. So the gate jumps on success only (file missing or user listed).
        self.assertEqual(gate[:3], ["session", "[success=1", "default=ignore]"])
        self.assertEqual(gate[3], "pam_listfile.so")
        for arg in ("item=user", "sense=allow", "file=/etc/mios/pam/cephfs-skip-users", "onerr=succeed"):
            self.assertIn(arg, gate[4:])
        with open(os.path.join(_ROOT, "usr", "libexec", "mios", "ceph-bootstrap.sh"), encoding="utf-8") as f:
            self.assertIn('PAM_GATE="${MIOS_CEPH_PAM_GATE:-/etc/mios/pam/cephfs-skip-users}"', f.read())


# ============================================================================
# Domain 1.5: Ceph RADOS Gateway Quadlet Container Configuration
# (Migrated from tests/test-radosgw-gateway.py)
# ============================================================================

class TestRADOSGWGateway(unittest.TestCase):
    """Validates Quadlet container unit definition, port binding, S3 configuration, and localhost isolation."""

    def setUp(self):
        self.quadlet_path = os.path.join(
            _ROOT, "usr", "share", "containers", "systemd", "mios-radosgw.container"
        )

    def test_quadlet_file_exists(self):
        self.assertTrue(
            os.path.exists(self.quadlet_path),
            f"Quadlet file missing at {self.quadlet_path}",
        )

    def test_quadlet_sections_and_syntax(self):
        with open(self.quadlet_path, "r", encoding="utf-8") as f:
            content = f.read()

        # Check raw lines
        self.assertIn("[Unit]", content)
        self.assertIn("[Container]", content)
        self.assertIn("[Service]", content)
        self.assertIn("[Install]", content)

    def test_localhost_port_binding_and_no_wan_exposure(self):
        """Verify the S3 gateway port is strictly bound to 127.0.0.1 or mesh, not 0.0.0.0."""
        with open(self.quadlet_path, "r", encoding="utf-8") as f:
            lines = [line.strip() for line in f if line.strip() and not line.startswith("#")]

        publish_lines = [l for l in lines if l.startswith("PublishPort=")]
        self.assertTrue(len(publish_lines) > 0, "Missing PublishPort in mios-radosgw.container")

        for pl in publish_lines:
            val = pl.split("=", 1)[1].strip()
            # Must be bound to 127.0.0.1
            self.assertTrue(
                val.startswith("127.0.0.1:"),
                f"PublishPort '{val}' must explicitly bind to 127.0.0.1 to prevent WAN exposure",
            )
            self.assertIn("8470", val, f"Port 8470 must be referenced in '{val}'")

    def test_container_name_and_image(self):
        with open(self.quadlet_path, "r", encoding="utf-8") as f:
            content = f.read()

        self.assertIn("ContainerName=mios-radosgw", content)
        self.assertIn("Image=quay.io/ceph/ceph", content)
        self.assertIn("Restart=always", content)

    def test_volume_mounts(self):
        with open(self.quadlet_path, "r", encoding="utf-8") as f:
            lines = [line.strip() for line in f if line.strip() and not line.startswith("#")]

        vol_lines = [l.split("=", 1)[1].strip() for l in lines if l.startswith("Volume=")]
        self.assertTrue(any("/etc/ceph" in v for v in vol_lines), "Missing /etc/ceph volume mount")
        self.assertTrue(any("radosgw" in v for v in vol_lines), "Missing radosgw data volume mount")

    def test_healthcheck_configuration(self):
        with open(self.quadlet_path, "r", encoding="utf-8") as f:
            content = f.read()

        self.assertIn("HealthCmd=", content)
        self.assertIn("curl", content)
        self.assertIn("8470", content)


# ============================================================================
# Domain 1.5: CephFS bootstrap (usr/libexec/mios/ceph-bootstrap.sh)
# Every command that could change a machine is a stub that only writes down its arguments.
# ============================================================================

_STUB = r"""#!/usr/bin/env bash
name="${0##*/}"
[[ "$name" == lvs || "$name" == vgs || "$name" == ip ]] || printf '%s\n' "$name $*" >> "$STUB/calls"
[[ -x "$STUB/$name.sh" ]] && exec "$STUB/$name.sh" "$@"
[[ ! -f "$STUB/$name.out" ]] || cat "$STUB/$name.out"
exit "$(cat "$STUB/$name.rc" 2>/dev/null || echo 0)"
"""
_TOML_GET = r"""#!/usr/bin/env python3
import json, os, sys
data = json.load(open(os.environ["STUB"] + "/mios.json"))
args = sys.argv[1:]
def table(name):
    cur = data
    for part in name.split("."):
        cur = cur.get(part, {})
    return cur
if args[0] == "--section":
    print(json.dumps(table(args[1])))
else:
    v = table(args[0]).get(args[1], args[2] if len(args) > 2 else "")
    print(v if isinstance(v, str) else json.dumps(v))
"""


class _Machine:
    """A pretend machine: the real settings from mios.toml, and stubs for every system command."""

    commands = ("ip", "lvs", "vgs", "lvcreate", "lvchange", "wipefs", "cephadm", "ceph", "podman", "systemctl", "firewall-cmd",
                "mount", "umount", "findmnt", "systemd-notify", "hostname")

    def __init__(self, tmp, changes):
        self.dir = tmp
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as fh:
            self.conf = tomllib.load(fh)
        for dotted, value in changes.items():
            *tables, key = dotted.split(".")
            functools.reduce(dict.__getitem__, tables, self.conf)[key] = value
        os.makedirs(os.path.join(tmp, "bin"))
        for name in self.commands:
            self.write(f"bin/{name}", _STUB, 0o755)
        self.write("bin/toml-get", _TOML_GET, 0o755)
        self.save()
        self.write("hostname.out", "b550\n")
        self.write("ip.out", json.dumps([
            {"ifname": "lo", "addr_info": [{"local": "127.0.0.1", "prefixlen": 8, "scope": "host"}]},
            {"ifname": "usb0", "addr_info": [{"local": "10.9.9.2", "prefixlen": 24, "scope": "global"}]},
            {"ifname": "lan0", "addr_info": [{"local": "192.0.2.10", "prefixlen": 24, "scope": "global"}]}]))
        self.write("vgs.out", f"  {700 * 2**30}\n")
        self.write("lvs.rc", "5")
        self.write("meminfo", "MemAvailable: 8388608 kB\n")
        self.env = dict(os.environ, STUB=tmp, PATH=f"{tmp}/bin:{os.environ['PATH']}", MIOS_TOML_GET=f"{tmp}/bin/toml-get",
                        MIOS_MEMINFO=f"{tmp}/meminfo", MIOS_CEPH_ETC=f"{tmp}/etc", MIOS_CEPH_VAR=f"{tmp}/var", MIOS_UNIT_DIR=f"{tmp}/units",
                        MIOS_SHARED_STAGING=f"{tmp}/staging", MIOS_SHARED_WAIT_S="0", MIOS_SHARED_NEWEST=f"{tmp}/newest",
                        MIOS_CEPH_WAIT_S="0", MIOS_CEPH_PAM_GATE=f"{tmp}/pam/cephfs-skip-users",
                        # mios-shared-data reads a folder through the real resolver: the shipped mios.toml, this machine's
                        # [storage.shared.folders] as its host layer, no user layer, no database and no installed binary.
                        MIOS_LIB=os.path.join(_ROOT, "usr/lib/mios"), MIOS_TOML_ROOT=_ROOT, MIOS_HOST_TOML=f"{tmp}/host.toml",
                        MIOS_USER_TOML=f"{tmp}/no-user.toml", MIOS_DB_AUTHORITATIVE="0", MIOS_RESOLVER_NATIVE="0")
        os.makedirs(os.path.join(tmp, "etc"))

    def save(self):
        """The settings as both readers see them: the toml-get stub's JSON, and the resolver's host layer."""
        self.write("mios.json", json.dumps(self.conf, default=str))
        folders = self.conf["storage"]["shared"]["folders"]
        self.write("host.toml", "[storage.shared.folders]\n" + "".join(
            f"{json.dumps(name)} = {json.dumps(folder)}\n" for name, folder in folders.items()))

    def write(self, name, text, mode=0o644):
        path = os.path.join(self.dir, name)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.chmod(path, mode)

    def remove(self, name):
        os.remove(os.path.join(self.dir, name))

    def read(self, name):
        path = os.path.join(self.dir, name)
        if not os.path.exists(path):
            return ""
        with open(path, encoding="utf-8") as fh:
            return fh.read()

    def calls(self):
        return self.read("calls")

    def run(self, script, *args, stdin=""):
        return subprocess.run(["bash", os.path.join(_ROOT, "usr/libexec/mios", script), *args],
                              env=self.env, input=stdin, text=True, capture_output=True, timeout=60)

    def decide(self, *call, stdin=""):
        """One decision of ceph-bootstrap.sh, without running anything else in it."""
        path = os.path.join(_ROOT, "usr/libexec/mios/ceph-bootstrap.sh")
        return subprocess.run(["bash", "-c", 'source "$1"; shift; "$@"', "bash", path, *call],
                              env=self.env, input=stdin, text=True, capture_output=True, timeout=60)


class _MachineTest(unittest.TestCase):
    def machine(self, changes=None):
        tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        return _Machine(tmp, changes or {})

    def assertRefused(self, result, reason):
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(reason, result.stderr)


class TestCephBootstrapDecisions(_MachineTest):
    """Which disk, how much memory, how many copies, which address, whom the firewall lets in."""

    def test_unassigned_space_becomes_a_new_volume(self):
        self.assertEqual(self.machine().decide("volume_state", "fedora/mios-osd", "100").stdout, "create\n")

    def test_disks_and_partitions_are_refused(self):
        for name in ("/dev/sdb", "/dev/sdb1", "sdb", "/dev/fedora/root", "", "a/b/c", "--all/x"):
            self.assertRefused(self.machine().decide("volume_state", name, "100"), "never a disk or partition")

    def test_a_volume_not_created_for_ceph_is_refused(self):
        for tags in ("", "someone-elses", "ceph.osd_id=0,ceph.osd_fsid=1"):
            m = self.machine()
            m.remove("lvs.rc")
            m.write("lvs.out", f"  {tags}\n")
            self.assertRefused(m.decide("volume_state", "fedora/root", "100"), "may hold data")

    def test_a_volume_with_foreign_data_is_refused(self):
        m = self.machine()
        m.remove("lvs.rc")
        m.write("lvs.out", "  mios-osd\n")
        self.assertEqual(m.decide("volume_state", "fedora/mios-osd", "100").stdout, "prepare\n")
        m.write("wipefs.out", "mios-osd 0x0 xfs\n")
        self.assertRefused(m.decide("volume_state", "fedora/mios-osd", "100"), "data Ceph did not write")
        m.remove("wipefs.out")
        m.write("wipefs.rc", "1")                                              # no answer is not "empty"
        self.assertRefused(m.decide("volume_state", "fedora/mios-osd", "100"), "cannot be read")

    def test_a_finished_volume_is_used_again(self):
        m = self.machine()
        m.remove("lvs.rc")
        m.write("lvs.out", "  ceph.osd_fsid=1,ceph.osd_id=0,mios-osd,mios-osd-ready\n")
        m.write("wipefs.out", "mios-osd 0x0 crypto_LUKS\n")
        self.assertEqual(m.decide("volume_state", "fedora/mios-osd", "100").stdout, "ready\n")
        m.write("lvs.out", "  ceph.osd_fsid=1,ceph.osd_id=0,mios-osd\n")        # the power went while Ceph prepared it
        self.assertRefused(m.decide("volume_state", "fedora/mios-osd", "100"), "never held data")

    def test_no_second_cluster_beside_an_older_one(self):
        m = self.machine({"storage.cephfs.osd_volume": "fedora/mios-osd"})
        self.assertEqual(m.decide("first_cluster", "create").returncode, 0)
        lost = m.decide("first_cluster", "ready")
        self.assertRefused(lost, "Do not remove the volume")
        os.makedirs(os.path.join(m.dir, "var", "bootstrap-osd"))
        self.assertEqual(m.decide("first_cluster", "create").returncode, 0)
        os.makedirs(os.path.join(m.dir, "var", "0f3c1d2e-aaaa-bbbb-cccc-0123456789ab"))
        self.assertRefused(m.decide("first_cluster", "create"), "a cluster without keys: 0f3c1d2e-aaaa-bbbb-cccc-0123456789ab")

    def test_a_full_volume_group_is_refused(self):
        m = self.machine()
        m.write("vgs.out", f"  {99 * 2**30}\n")
        self.assertRefused(m.decide("volume_state", "fedora/mios-osd", "100"), "does not have 100 GiB unassigned")

    def test_memory_limits(self):
        self.assertEqual(self.machine().decide("memory_fits").returncode, 0)
        self.assertRefused(self.machine({"storage.cephfs.osd_memory_target_mib": 512}).decide("memory_fits"), "896 or more")
        self.assertRefused(self.machine({"storage.cephfs.osd_memory_target_mib": 4096}).decide("memory_fits"), "more than memory_limit_gib")
        m = self.machine()
        m.write("meminfo", f"MemAvailable: {4300 * 1024} kB\n")
        self.assertRefused(m.decide("memory_fits"), "free 820 MiB of memory first")

    def test_never_more_copies_than_machines(self):
        m = self.machine()
        for copies, machines, ok in (("1", "1", True), ("2", "1", False), ("3", "3", True), ("3", "2", False), ("0", "3", False), ("x", "3", False)):
            self.assertEqual(m.decide("copies_fit", copies, machines).returncode == 0, ok, (copies, machines))

    def test_the_address_is_never_guessed(self):
        self.assertRefused(self.machine().decide("mon_address"), "set [storage.cephfs].monitors")
        m = self.machine({"storage.cephfs.monitors": ["203.0.113.5", "192.0.2.10:6789"]})
        self.assertEqual(m.decide("mon_address").stdout, "192.0.2.10/24\n")

    def test_the_firewall_names_machines_not_networks(self):
        m = self.machine()
        rules = m.decide("peer_rules", stdin="192.0.2.11\n").stdout.splitlines()
        self.assertEqual(rules, ['rule family="ipv4" source address="192.0.2.11" service name="%s" accept' % s for s in ("ceph", "ceph-mon")])
        for wide in ("0.0.0.0", "0.0.0.0/0", "192.0.2.0/24", "any"):
            self.assertRefused(m.decide("peer_rules", stdin=wide + "\n"), "single IPv4 addresses")

    def test_the_image_is_a_release(self):
        self.assertEqual(self.machine().decide("ceph_image").stdout, "quay.io/ceph/ceph:v21\n")
        self.assertRefused(self.machine({"versions.ceph": "latest"}).decide("ceph_image"), "must name a release")


class TestCephBootstrapRun(_MachineTest):
    ON_B550 = {"storage.cephfs.osd_volume": "fedora/mios-osd", "storage.cephfs.monitors": ["192.0.2.10"]}
    CEPH = r"""#!/usr/bin/env bash
case "$*" in
    fsid) echo f5 ;;
    "auth get "*) printf '[%s]\n\tkey = SECRET\n' "$3" ;;
    "osd dump"*) echo '{"osds": [{"osd": 0, "uuid": "u-1", "up": 1}]}' ;;
    "config-key get dm-crypt/osd/u-1/luks") echo SECRET ;;
    "osd pool ls") ;;
    "fs ls"*) echo '[]' ;;
    "fs status"*) echo '{"mdsmap": [{"state": "active"}]}' ;;
    "fs authorize"*) printf '[client.mios-shared]\n\tkey = SECRET\n' ;;
esac
"""

    def test_nothing_runs_until_a_volume_is_named(self):
        m = self.machine()
        self.assertEqual(m.run("ceph-bootstrap.sh").returncode, 0)
        self.assertEqual(m.calls(), "")
        self.assertFalse(os.path.exists(os.path.join(m.dir, "var", ".bootstrapped")))
        self.assertFalse(os.path.exists(os.path.join(m.dir, "pam", "cephfs-skip-users")), "login check turned on while CephFS is off")

    def test_cephfs_on_turns_the_login_check_on(self):
        m = self.machine(self.ON_B550)
        gate = os.path.join(m.dir, "pam", "cephfs-skip-users")
        self.assertEqual(m.decide("login_check_on").returncode, 0)
        self.assertTrue(os.path.isfile(gate), "CephFS is on but the login check stays off")
        with open(gate, "w", encoding="utf-8") as f:
            f.write("svc-backup\n")                  # an operator's skip list survives a second run
        self.assertEqual(m.decide("login_check_on").returncode, 0)
        self.assertEqual(m.read("pam/cephfs-skip-users"), "svc-backup\n")

    def test_a_refusal_changes_nothing(self):
        m = self.machine(self.ON_B550)
        m.write("meminfo", "MemAvailable: 1048576 kB\n")
        self.assertRefused(m.run("ceph-bootstrap.sh"), "nothing was changed")
        self.assertEqual(m.calls(), "")

    def test_a_volume_of_another_cluster_is_never_called_empty(self):
        m = self.machine(self.ON_B550)
        m.remove("lvs.rc")
        m.write("lvs.out", "  ceph.osd_fsid=u-9,ceph.osd_id=0,mios-osd,mios-osd-ready\n")
        m.write("ceph.sh", self.CEPH, 0o755)
        refused = m.decide("add_osd")
        self.assertRefused(refused, "may hold its data")
        m.write("ceph.sh", "#!/usr/bin/env bash\nexit 1\n", 0o755)
        unreachable = m.decide("add_osd")
        self.assertRefused(unreachable, "does not answer")
        self.assertNotIn("lvremove", refused.stderr + unreachable.stderr)

    def test_the_weekly_cleanup_keeps_the_ceph_image(self):
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:    # the image carries this label
            self.assertIn("--filter label!=ceph=True", tomllib.load(fh)["units"]["mios-podman-gc.service"]["Service"]["ExecStart"])

    def test_a_whole_run(self):
        m = self.machine(self.ON_B550)
        m.write("ceph.sh", self.CEPH, 0o755)
        m.write("cephadm.sh", '#!/usr/bin/env bash\ncase "$*" in *bootstrap*) printf "[global]\\nfsid = f5\\n" > "$STUB/etc/ceph.conf"; '
                'echo SECRET > "$STUB/etc/ceph.client.admin.keyring"; while [[ "$1" != --config ]]; do shift; done; cp "$2" "$STUB/settings";; '
                '*) cat >> "$STUB/stdin";; esac\n', 0o755)
        m.write("lvcreate.sh", '#!/usr/bin/env bash\nrm -f "$STUB/lvs.rc"; echo "  ceph.encrypted=1,ceph.osd_fsid=u-1,ceph.osd_id=0,mios-osd" > "$STUB/lvs.out"\n', 0o755)
        m.write("systemctl.sh", '#!/usr/bin/env bash\n[[ "$1" != is-active ]]\n', 0o755)
        m.write("umount.sh", '#!/usr/bin/env bash\nrm -rf "${1:?}/services"\n', 0o755)
        m.write("firewall-cmd.sh", '#!/usr/bin/env bash\ncase "$*" in *--get-zone*) echo public;; *--list-rich-rules*) '
                'for s in ceph ssh; do echo "rule family=\\"ipv4\\" source address=\\"192.0.2.99\\" service name=\\"$s\\" accept"; done;; esac\n', 0o755)
        done = m.run("ceph-bootstrap.sh")
        self.assertEqual(done.returncode, 0, done.stderr)
        calls = m.calls()
        boot = next(line for line in calls.splitlines() if " bootstrap " in line)
        for part in ("--image quay.io/ceph/ceph:v21", "--mon-ip 192.0.2.10 ", "--skip-firewalld", "--skip-ssh"):
            self.assertIn(part, boot)
        self.assertNotIn("--single-host-defaults", boot)
        self.assertIn("lvcreate --yes --wipesignatures y --addtag mios-osd --size 100g --name mios-osd fedora", calls)
        self.assertRegex(calls, r"lvm prepare --data fedora/mios-osd --dmcrypt\n(.*\n)*?lvchange --quiet --addtag mios-osd-ready fedora/mios-osd\n")
        for daemon in ("osd.0", "mds.cephfs.b550"):
            self.assertRegex(calls, rf"deploy --fsid f5 --name {daemon} --skip-firewalld --config-json -")
        self.assertIn("MemoryMax=4G", calls)
        starts = m.read("units/ceph-f5@.service.d/10-mios.conf")
        for line in ('grep -qF " 192.0.2.10/"', "StartLimitIntervalSec=0\n[Service]", f"RequiresMountsFor={m.dir}/var\n", "OOMScoreAdjust=-900\n"):
            self.assertIn(line, starts)
        settings = m.read("settings")
        for line in ("osd_pool_default_size = 1", "osd_memory_target = 1073741824", "osd_memory_target_autotune = false",
                     "mon_memory_target = 536870912", "mds_cache_memory_limit = 1073741824"):
            self.assertIn(line + "\n", settings)
        self.assertNotIn("SECRET", calls + done.stdout + done.stderr)      # keys go through a pipe only
        self.assertIn("SECRET", m.read("stdin"))
        for key in ("ceph.client.mios-shared.keyring", "osd-u-1.luks"):        # the disk key, outside the monitor's records
            self.assertIn("SECRET", m.read("etc/" + key))
            self.assertEqual(os.stat(os.path.join(m.dir, "etc", key)).st_mode & 0o777, 0o600)
        self.assertIn('--remove-rich-rule=rule family="ipv4" source address="192.0.2.99" service name="ceph" accept', calls)
        self.assertNotIn('service name="ssh"', calls)                      # other rules stay

# ============================================================================
# Domain 1.6: Service data on CephFS (usr/libexec/mios/mios-shared-data)
# `mount` and `findmnt` pretend that a folder is on CephFS; the lock and the copy are real.
# ============================================================================

class TestSharedData(_MachineTest):
    def service(self, on_cephfs, name="forge"):
        """A machine whose [storage.shared] puts the service's folder in a scratch directory."""
        folder = os.path.join(tempfile.mkdtemp(), "data")
        self.addCleanup(shutil.rmtree, os.path.dirname(folder), ignore_errors=True)
        os.makedirs(folder)
        m = self.machine({"storage.shared.services": [name] if on_cephfs else [], f"storage.shared.folders.{name}": folder})
        m.folder = folder
        with open(os.path.join(folder,"forgejo.db"),"wb") as db: db.write(b"pre-existing disposable Forge database")
        patch=os.path.join(_ROOT,"usr/share/mios/forge/password-stdin.patch")
        import hashlib
        with open(patch,"rb") as fh: patch_sha=hashlib.sha256(fh.read()).hexdigest()
        receipt=os.path.join(m.dir,"forge-build.json")
        with open(receipt,"w",encoding="utf-8") as fh:
            json.dump({"source_ref":"v17.0.1","source_commit":"a"*40,"base_image":"forgejo/base","base_digest":"sha256:"+"c"*64,"builder_image":"forgejo/builder","builder_digest":"sha256:"+"d"*64,"patch_sha256":patch_sha,"image_digest":"sha256:"+"b"*64,"stdin_password":1},fh)
        podman=os.path.join(m.dir,"bin","forge-podman")
        with open(podman,"w",encoding="utf-8") as fh:
            fh.write('#!/bin/sh\n[ "$1 $2" = "image exists" ] && exit 0\ncat <<\'EOF\'\n[{"Digest":"sha256:'+"b"*64+'","Labels":{"org.mios.forge.source-ref":"v17.0.1","org.mios.forge.source-commit":"'+"a"*40+'","org.mios.forge.patch-sha256":"'+patch_sha+'","org.mios.forge.stdin-password":"1"}}]\nEOF\n')
        os.chmod(podman,0o755)
        m.env.update({"MIOS_FORGE_BUILD_RECEIPT":receipt,"MIOS_FORGE_PATCH":patch,"MIOS_PODMAN_BIN":podman})
        # mounts: one line per folder that is on CephFS now
        m.write("mount.sh", '#!/usr/bin/env bash\n[[ ! -e "$STUB/no-ceph" ]] && echo "$4" >> "$STUB/mounts"\n', 0o755)
        m.write("umount.sh", '#!/usr/bin/env bash\nsed -i "\\|^$1\\$|d" "$STUB/mounts"\n', 0o755)
        m.write("findmnt.sh", '#!/usr/bin/env bash\ngrep -qxF "${@: -1}" "$STUB/mounts" 2>/dev/null && echo ceph\n', 0o755)
        # The service is stopped, and has the one-machine check.
        m.write("systemctl.sh", '#!/usr/bin/env bash\n[[ "$1" == is-active ]] && { cat "$STUB/active" 2>/dev/null || echo inactive; exit 3; }\n'
                'cat "$STUB/requires" 2>/dev/null || echo "mios-shared-data@forge.service"\n', 0o755)
        return m

    def hold(self, m):
        """Start the lock holder as systemd would, and wait until it is ready or gives up."""
        proc = subprocess.Popen(["bash", os.path.join(_ROOT, "usr/libexec/mios/mios-shared-data"), "hold", "forge"],
                                env=m.env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(proc.stderr.close)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        deadline = time.monotonic() + 30
        while proc.poll() is None and "systemd-notify" not in m.calls() and time.monotonic() < deadline:
            time.sleep(0.05)
        return proc

    def test_the_old_folder_is_the_default(self):
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            self.assertEqual(tomllib.load(fh)["storage"]["shared"]["services"], [])
        m = self.service(on_cephfs=False)
        self.assertEqual(self.hold(m).wait(30), 0)
        self.assertIn("systemd-notify --ready", m.calls())
        self.assertNotIn("mount -t ceph", m.calls())

    def test_one_machine_at_a_time(self):
        first = self.service(on_cephfs=True)
        with open(os.path.join(first.folder, ".mios-copied"), "w", encoding="utf-8") as fh:
            fh.write("copied\n")
        second = self.service(on_cephfs=True)
        second.conf["storage"]["shared"]["folders"]["forge"] = first.folder    # the same CephFS folder
        second.save()
        second.write("hostname.out", "x870e\n")
        running = self.hold(first)
        self.assertIsNone(running.poll())
        refused = self.hold(second)
        self.assertEqual(refused.wait(30), 75)
        self.assertIn("already runs on b550", refused.stderr.read())
        self.assertNotIn("systemd-notify", second.calls())
        running.kill()                                                         # the machine dies: its lock goes with it
        running.wait()
        self.assertIsNone(self.hold(second).poll())

    def test_its_own_lock_from_before_a_power_cut(self):
        before = self.service(on_cephfs=True)
        with open(os.path.join(before.folder, ".mios-copied"), "w", encoding="utf-8") as fh:
            fh.write("copied\n")
        old = self.hold(before)
        after = self.service(on_cephfs=True)
        after.conf["storage"]["shared"]["folders"]["forge"] = before.folder
        after.save()
        after.env["MIOS_SHARED_WAIT_S"] = "20"
        threading.Timer(2, old.kill).start()                                   # CephFS gives the old lock up
        self.assertIsNone(self.hold(after).poll())
        self.assertIn("systemd-notify --ready", after.calls())

    def test_never_back_to_the_old_folder_by_accident(self):
        m = self.service(on_cephfs=True)
        m.write("no-ceph", "")
        self.assertEqual(self.hold(m).wait(30), 1)                             # CephFS is down
        m.remove("no-ceph")
        self.assertEqual(self.hold(m).wait(30), 75)                            # nothing was copied there
        m.write("mios.json", "{}")
        self.assertEqual(self.hold(m).wait(30), 75)                            # mios.toml cannot be read
        self.assertNotIn("systemd-notify", m.calls())

    def test_a_dropped_machine_starts_over(self):
        m = self.service(on_cephfs=True)
        m.env["MIOS_SHARED_CHECK_S"] = "0.2"
        with open(os.path.join(m.folder, ".mios-copied"), "w", encoding="utf-8") as fh:
            fh.write("copied\n")
        running = self.hold(m)
        time.sleep(1)
        self.assertIsNone(running.poll())
        with open(os.path.join(m.folder, ".mios-writer"), "w", encoding="utf-8") as fh:
            fh.write("x870e\n")                                                # another machine took over
        self.assertEqual(running.wait(30), 1)                                  # systemd restarts it, and the service with it

    def test_a_service_that_gave_up_waiting_starts_later(self):
        m = self.service(on_cephfs=True)
        m.write("systemctl.sh", '#!/usr/bin/env bash\ncase "$*" in *NRestarts*) cat "$STUB/restarts";; *RequiredBy*) echo "mios-a.service mios-b.service";; '
                '"is-enabled mios-a.service") echo enabled;; is-enabled*) echo static; exit 1;; esac\n', 0o755)
        m.write("restarts", "0\n")
        self.assertEqual(m.run("mios-shared-data", "resume", "forge").returncode, 0)
        self.assertNotIn("--no-block", m.calls())                              # a normal start: nothing to add
        m.write("restarts", "1\n")
        self.assertEqual(m.run("mios-shared-data", "resume", "forge").returncode, 0)
        self.assertIn("systemctl start --no-block mios-forge.service mios-a.service\n", m.calls())

    def test_switching_back(self):
        m = self.service(on_cephfs=False)
        m.write("mounts", m.folder + "\n")                                     # still on CephFS from before
        self.assertEqual(self.hold(m).wait(30), 0)
        self.assertIn(f"umount {m.folder}", m.calls())
        self.assertEqual(m.read("mounts"), "")
        m.conf["storage"]["shared"]["services"] = ["forge"]                    # and to CephFS again, without a new copy
        m.save()
        stale = self.hold(m)
        self.assertEqual(stale.wait(30), 75)
        self.assertIn("newer data in its old folder", stale.stderr.read())

    def test_copy(self):
        m = self.service(on_cephfs=False)
        with open(os.path.join(m.folder, "forgejo.db"), "w", encoding="utf-8") as fh:
            fh.write("first")
        copy = lambda *more: m.run("mios-shared-data", "copy", "forge", *more)
        for state in ("active", "activating"):
            m.write("active", state + "\n")
            self.assertRefused(copy(), "stop mios-forge.service first")
        m.remove("active")
        m.write("requires", "sysinit.target\n")
        self.assertRefused(copy(), "two machines could run it")
        m.remove("requires")
        with open(os.path.join(m.dir, "staging-forge.lock"), "w", encoding="utf-8") as fh:
            fcntl.flock(fh, fcntl.LOCK_EX)
            self.assertEqual(self.hold(m).wait(30), 75)                        # nothing starts during a copy
            self.assertRefused(copy(), "try again")
        self.assertEqual(copy().returncode, 0)
        late = self.hold(m)                                                    # nor on the old folder after it
        self.assertEqual(late.wait(30), 75)
        self.assertIn("was copied to CephFS", late.stderr.read())
        self.assertEqual(m.read("staging/forge/forgejo.db"), "first")
        self.assertIn("copied from b550", m.read("staging/forge/.mios-copied"))
        self.assertEqual(os.listdir(m.folder), ["forgejo.db"])                 # the old folder is as it was
        with open(os.path.join(m.folder, "forgejo.db"), "w", encoding="utf-8") as fh:
            fh.write("second")
        self.assertRefused(copy(), "--replace keeps that copy aside")
        self.assertEqual(copy("--replace").returncode, 0)
        self.assertEqual(m.read("staging/forge/forgejo.db"), "second")
        aside = [d for d in os.listdir(os.path.join(m.dir, "staging")) if d.startswith("forge.")]
        self.assertEqual(m.read(f"staging/{aside[0]}/forgejo.db"), "first")
        other = os.path.join(m.dir, "from-x870e")                              # another machine's copy
        os.makedirs(other)
        with open(os.path.join(other, "forgejo.db"), "w", encoding="utf-8") as fh:
            fh.write("third")
        self.assertEqual(copy("--replace", other).returncode, 0)
        self.assertEqual(m.read("staging/forge/forgejo.db"), "third")

    def test_a_service_on_cephfs_is_not_copied_over(self):
        self.assertRefused(self.service(on_cephfs=True).run("mios-shared-data", "copy", "forge"), "already on CephFS")

    def test_the_three_services_use_it(self):
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            conf = tomllib.load(fh)
        folders = conf["storage"]["shared"]["folders"]
        self.assertEqual(set(folders), {"pgvector", "forge", "open-webui"})
        # pgvector's folder IS its data_dir: one declaration, which the script reads resolved.
        self.assertEqual(folders["pgvector"], "${MIOS_PGVECTOR_DATA_DIR}")
        m = self.machine()
        folder_of = lambda name: subprocess.run(
            ["bash", "-c", 'source "$1"; folder_of "$2"', "bash", os.path.join(_ROOT, "usr/libexec/mios/mios-shared-data"), name],
            env=m.env, text=True, capture_output=True, timeout=60)
        self.assertEqual(folder_of("pgvector").stdout, conf["pgvector"]["data_dir"] + "\n")
        self.assertEqual(folder_of("forge").stdout, folders["forge"] + "\n")
        m.conf["storage"]["shared"]["folders"]["pgvector"] = "${MIOS_NO_SUCH_KEY}"   # a reference to nothing is refused
        m.save()
        self.assertNotEqual(folder_of("pgvector").returncode, 0)
        self.assertEqual(folder_of("pgvector").stdout, "")
        for name, folder in folders.items():
            unit, lock = conf["containers"][f"mios-{name}"], f"mios-shared-data@{name}.service"
            self.assertIn(lock, unit["Unit"]["Requires"].split())
            self.assertIn(lock, unit["Unit"]["After"].split())
            self.assertTrue(any(v.startswith((folder + ":", "${MIOS_PGVECTOR_DATA_DIR")) for v in unit["Container"]["Volume"]))

    def test_the_units_around_it(self):
        with open(os.path.join(_ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            units = tomllib.load(fh)["units"]
        holder = units["mios-shared-data@.service"]["Service"]
        # mount.ceph reads the key in a child that gives up its rights; without CAP_SETPCAP that fails, and so does every mount.
        self.assertLessEqual({"CAP_SYS_ADMIN", "CAP_SETPCAP"}, set(holder["CapabilityBoundingSet"].split()))
        self.assertIn("mios-shared-data resume %i", holder["ExecStartPost"])
        # The migration guard must not touch the old folder when CephFS is down, nor hold the lock after it has run.
        guard = units["mios-pgvector-major-upgrade.service"]
        self.assertEqual(guard["Unit"]["Requires"], "mios-shared-data@pgvector.service")
        self.assertNotIn("RemainAfterExit", guard["Service"])


class TestForgeAdmission(unittest.TestCase):
    def test_full_bundle_restore_rejects_db_only_tampering_and_rolls_back(self):
        import stat
        with tempfile.TemporaryDirectory(prefix="mios-forge-bundle-trial-") as root:
            data=os.path.join(root,"source"); config=os.path.join(root,"source-config")
            os.makedirs(os.path.join(data,"git","repositories","owner","repo.git"))
            os.makedirs(os.path.join(data,"git","lfs","objects")); os.makedirs(config)
            import sqlite3
            con=sqlite3.connect(os.path.join(data,"forgejo.db")); con.execute("create table fixture(value text)"); con.execute("insert into fixture values ('ok')"); con.commit(); con.close()
            with open(os.path.join(data,"git","repositories","owner","repo.git","HEAD"),"w") as fh: fh.write("ref: refs/heads/main\n")
            with open(os.path.join(data,"git","lfs","objects","obj"),"wb") as fh: fh.write(b"lfs fixture")
            with open(os.path.join(config,"app.ini"),"w") as fh: fh.write("[repository]\nROOT=/data/git/repositories\n")
            bin_dir=os.path.join(root,"bin"); os.makedirs(bin_dir)
            findmnt=os.path.join(bin_dir,"findmnt")
            with open(findmnt,"w") as fh: fh.write('#!/bin/sh\necho ext4\n')
            systemctl=os.path.join(bin_dir,"systemctl")
            with open(systemctl,"w") as fh: fh.write('#!/bin/sh\nexit 3\n')
            os.chmod(findmnt,0o755); os.chmod(systemctl,0o755)
            env={**os.environ,"MIOS_FINDMNT_BIN":findmnt,"MIOS_SYSTEMCTL_BIN":systemctl}
            script=os.path.join(_ROOT,"usr/libexec/mios/mios-shared-data")
            def call(args): return subprocess.run(["bash","-c",'source "$1"; SVC=forge; forge_bundle "$2" "${@:3}"',"bash",script,*args],env=env,capture_output=True)
            bundle=os.path.join(root,"bundle")
            made=call(["backup",data,config,bundle]); self.assertEqual(made.returncode,0,made.stderr.decode())
            active_bundle=os.path.join(root,"active-writer-bundle")
            with open(systemctl,"w") as fh: fh.write('#!/bin/sh\nexit 0\n')
            self.assertNotEqual(call(["backup",data,config,active_bundle]).returncode,0,"active Forge writer must block a full-data backup")
            with open(systemctl,"w") as fh: fh.write('#!/bin/sh\nexit 3\n')
            self.assertEqual(stat.S_IMODE(os.stat(bundle).st_mode),0o700)
            self.assertEqual(stat.S_IMODE(os.stat(os.path.join(bundle,"manifest.json")).st_mode),0o600)
            self.assertEqual(call(["verify",bundle]).returncode,0)
            restored=os.path.join(root,"restored"); restored_config=os.path.join(root,"restored-config")
            restore=call(["restore",bundle,restored,restored_config]); self.assertEqual(restore.returncode,0,restore.stderr.decode())
            self.assertTrue(os.path.isfile(os.path.join(restored,"git","repositories","owner","repo.git","HEAD")))
            self.assertTrue(os.path.isfile(os.path.join(restored,"git","lfs","objects","obj")))
            self.assertTrue(os.path.isfile(os.path.join(restored_config,"app.ini")))
            self.assertFalse(os.path.exists(os.path.join(restored,".mios-writer")))
            patch=os.path.join(root,"patch")
            with open(patch,"wb") as fh: fh.write(b"trusted patch fixture")
            import hashlib
            with open(patch,"rb") as fh: patch_sha=hashlib.sha256(fh.read()).hexdigest()
            receipt=os.path.join(root,"receipt.json")
            producer=subprocess.run(["bash",os.path.join(_ROOT,"usr/libexec/mios/57-mios-sys-build.sh"),"--write-forge-receipt",receipt,"v17.0.1","a"*40,"forgejo/base","sha256:"+"c"*64,"forgejo/builder","sha256:"+"d"*64,patch_sha,"sha256:"+"b"*64],capture_output=True)
            self.assertEqual(producer.returncode,0,producer.stderr.decode())
            with open(receipt,encoding="utf-8") as fh: produced=json.load(fh)
            self.assertEqual(produced["stdin_password"],1)
            self.assertEqual(produced["base_digest"],"sha256:"+"c"*64)
            self.assertEqual(produced["builder_digest"],"sha256:"+"d"*64)
            podman=os.path.join(bin_dir,"podman")
            with open(podman,"w") as fh: fh.write('#!/bin/sh\n[ "$1 $2" = "image exists" ] && exit 0\necho \'[{"Digest":"sha256:'+"b"*64+'","Labels":{"org.mios.forge.source-ref":"v17.0.1","org.mios.forge.source-commit":"'+"a"*40+'","org.mios.forge.patch-sha256":"'+patch_sha+'","org.mios.forge.stdin-password":"1"}}]\'\n')
            os.chmod(podman,0o755)
            env.update({"MIOS_FORGE_BUILD_RECEIPT":receipt,"MIOS_FORGE_PATCH":patch,"MIOS_PODMAN_BIN":podman})
            admit=subprocess.run(["bash","-c",'source "$1"; DIR="$2"; SHARED=false; admit_forge',"bash",script,restored],env=env,capture_output=True)
            self.assertEqual(admit.returncode,0,admit.stderr.decode() or "restored full bundle must pass the Forge admission entry point")
            missing_flag=dict(produced); missing_flag.pop("stdin_password")
            with open(receipt,"w",encoding="utf-8") as fh: json.dump(missing_flag,fh)
            no_stdin=subprocess.run(["bash","-c",'source "$1"; DIR="$2"; SHARED=false; admit_forge',"bash",script,restored],env=env,capture_output=True)
            self.assertEqual(no_stdin.returncode,75,"producer receipts without stdin-password proof must fail")
            missing_digest=dict(produced); missing_digest.pop("image_digest")
            with open(receipt,"w",encoding="utf-8") as fh: json.dump(missing_digest,fh)
            no_digest=subprocess.run(["bash","-c",'source "$1"; DIR="$2"; SHARED=false; admit_forge',"bash",script,restored],env=env,capture_output=True)
            self.assertEqual(no_digest.returncode,75,"producer receipts without image digest must fail")
            with open(receipt,"w",encoding="utf-8") as fh: json.dump(produced,fh)
            db_only=os.path.join(root,"db-only"); os.mkdir(db_only,0o700)
            shutil.copy2(os.path.join(bundle,"database","forgejo.db"),db_only)
            with open(os.path.join(db_only,"manifest.json"),"w") as fh: json.dump({"components":{"database":"."},"sha256":{}},fh)
            os.chmod(os.path.join(db_only,"manifest.json"),0o600)
            self.assertNotEqual(call(["verify",db_only]).returncode,0,"DB-only bundles cannot seed replicas")
            manifest_path=os.path.join(bundle,"manifest.json")
            with open(manifest_path,encoding="utf-8") as fh: original_manifest=json.load(fh)
            redirected=dict(original_manifest); redirected["components"]=dict(original_manifest["components"],repositories="../source-config")
            with open(manifest_path,"w",encoding="utf-8") as fh: json.dump(redirected,fh)
            os.chmod(manifest_path,0o600)
            self.assertNotEqual(call(["verify",bundle]).returncode,0,"manifest path redirection must fail")
            with open(manifest_path,"w",encoding="utf-8") as fh: json.dump(original_manifest,fh)
            os.chmod(manifest_path,0o600)
            with open(os.path.join(bundle,"lfs","objects","obj"),"ab") as fh: fh.write(b"tamper")
            self.assertNotEqual(call(["verify",bundle]).returncode,0,"tampered full-data bundles must fail")
            with open(os.path.join(bundle,"lfs","objects","obj"),"wb") as fh: fh.write(b"lfs fixture")
            os.chmod(manifest_path,0o644)
            self.assertNotEqual(call(["verify",bundle]).returncode,0,"loose manifest permissions must fail")
            shutil.rmtree(restored); shutil.rmtree(restored_config); shutil.rmtree(bundle); shutil.rmtree(db_only)
            self.assertEqual(sorted(os.listdir(root)),["bin","patch","receipt.json","source","source-config"],"rollback leaves no bundle, restored DB, or lock artifacts")

    def test_fail_closed_admission_and_disposable_rollback(self):
        with tempfile.TemporaryDirectory(prefix="mios-forge-admission-") as root:
            data=os.path.join(root,"data"); os.makedirs(data)
            patch=os.path.join(root,"patch")
            with open(patch,"wb") as fh: fh.write(b"fixture patch\n")
            import hashlib
            with open(patch,"rb") as fh: digest=hashlib.sha256(fh.read()).hexdigest()
            receipt=os.path.join(root,"receipt.json")
            with open(receipt,"w",encoding="utf-8") as fh: json.dump({"source_ref":"v17.0.1","source_commit":"a"*40,"base_image":"forgejo/base","base_digest":"sha256:"+"c"*64,"builder_image":"forgejo/builder","builder_digest":"sha256:"+"d"*64,"patch_sha256":digest,"image_digest":"sha256:"+"b"*64,"stdin_password":1},fh)
            db=os.path.join(data,"forgejo.db")
            with open(db,"wb") as fh: fh.write(b"pre-existing fixture database")
            with open(os.path.join(data,".mios-copied"),"w",encoding="utf-8") as fh: fh.write("fixture\n")
            stub=os.path.join(root,"bin"); os.makedirs(stub)
            podman=os.path.join(stub,"podman")
            with open(podman,"w") as f:
                f.write('#!/bin/sh\n[ "$1 $2" = "image exists" ] && exit 0\ncat <<\'EOF\'\n[{"Digest":"sha256:'+"b"*64+'","Labels":{"org.mios.forge.source-ref":"v17.0.1","org.mios.forge.source-commit":"'+"a"*40+'","org.mios.forge.patch-sha256":"'+digest+'","org.mios.forge.stdin-password":"1"}}]\nEOF\n')
            os.chmod(podman,0o755)
            command='source "$1"; DIR="$2"; SHARED=true; admit_forge'
            env={**os.environ,"PATH":stub+os.pathsep+os.environ["PATH"],"MIOS_FORGE_BUILD_RECEIPT":receipt,"MIOS_FORGE_PATCH":patch}
            good=subprocess.run(["bash","-c",command,"bash",os.path.join(_ROOT,"usr/libexec/mios/mios-shared-data"),data],env=env,capture_output=True)
            self.assertEqual(good.returncode,0,good.stderr.decode())
            with open(podman,encoding="utf-8") as fh: image_stub=fh.read()
            with open(podman,"w",encoding="utf-8") as fh: fh.write(image_stub.replace(digest,"0"*64))
            wrong_patch=subprocess.run(["bash","-c",command,"bash",os.path.join(_ROOT,"usr/libexec/mios/mios-shared-data"),data],env=env,capture_output=True)
            self.assertEqual(wrong_patch.returncode,75,"wrong-patch image must fail closed")
            with open(podman,"w",encoding="utf-8") as fh: fh.write(image_stub)
            os.remove(db)
            empty=subprocess.run(["bash","-c",command,"bash",os.path.join(_ROOT,"usr/libexec/mios/mios-shared-data"),data],env=env,capture_output=True)
            self.assertEqual(empty.returncode,75)
            self.assertFalse(os.path.exists(db),"admission must not bootstrap an empty database")
            self.assertFalse(os.path.exists(os.path.join(data,".mios-writer")),"failed admission must not leave a writer lock")
            # TemporaryDirectory cleanup is the rollback: no live Forge path is used.


if __name__ == "__main__":
    unittest.main()
