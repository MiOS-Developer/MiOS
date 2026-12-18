#!/usr/bin/env python3
"""task_1643: the SELinux policy lists live in mios.toml [selinux] and render to the golden stream.

Reference renderer below defines the format `miosd render-selinux` must emit.
Run: python3 tests/test-task-1643-port-selinux-k3s-selinux.py
"""
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GOLDEN = """boolean -m --on container_manage_cgroup
boolean -m --on container_use_cephfs
boolean -m --on daemons_dump_core
boolean -m --on domain_can_mmap_files
boolean -m --on virt_sandbox_use_all_caps
boolean -m --on virt_use_nfs
boolean -m --on virt_use_samba
boolean -m --on nis_enabled
fcontext -a -t boot_t '/boot/bootupd-state.json'
fcontext -a -t accountsd_var_lib_t '/usr/share/accountsservice/interfaces(/.*)?'
fcontext -a -t ceph_var_lib_t '/var/lib/ceph(/.*)?'
fcontext -a -t ceph_log_t '/var/log/ceph(/.*)?'
fcontext -a -t svirt_tmpfs_t '/dev/shm/looking-glass'
fcontext -a -t bin_t '/usr/lib/mios/agents/\\.venv/bin(/.*)?'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models/[^/]+\\.gguf'
port -a -t websm_port_t -p tcp 8090
"""
NAME = re.compile(r"^[a-z0-9_]+$")
TYPE = re.compile(r"^[a-z0-9_]+_t$")


def render(sel):
    out = []
    for b in sel["booleans"]:
        if not NAME.match(b):
            raise ValueError(f"bad boolean {b!r}")
        out.append(f"boolean -m --on {b}\n")
    for f in sel["fcontexts"]:
        if not TYPE.match(f["type"]) or "'" in f["path"] or not f["path"].startswith("/"):
            raise ValueError(f"bad fcontext {f!r}")
        out.append(f"fcontext -a -t {f['type']} '{f['path']}'\n")
    for p in sel["ports"]:
        if not TYPE.match(p["type"]) or p["proto"] not in ("tcp", "udp") or not 0 < p["port"] < 65536:
            raise ValueError(f"bad port {p!r}")
        out.append(f"port -a -t {p['type']} -p {p['proto']} {p['port']}\n")
    return "".join(out)


def load():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
        return tomllib.load(fh).get("selinux")


class SelinuxSsot(unittest.TestCase):
    def test_table_present(self):
        self.assertIsNotNone(load(), "mios.toml has no [selinux] table")

    def test_stream_matches_golden(self):
        self.assertEqual(render(load()), GOLDEN)

    def test_modules_complete(self):
        mods = load()["modules"]
        self.assertEqual(len(mods), 21)
        for name, m in mods.items():
            self.assertTrue(NAME.match(name))
            self.assertRegex(m["te"], rf"(?m)^module mios_{name} \d+\.\d+;$")
            self.assertIsInstance(m["required"], bool)
        self.assertTrue(mods["cockpit_proxy"]["required"])
        self.assertTrue(mods["coderun_broker"]["required"])

    def test_restorecon_roots(self):
        self.assertEqual(load()["restorecon_roots"], ["/boot", "/etc", "/usr", "/var"])

    def test_negative_cases(self):
        sel = load()
        for key, bad in (("booleans", "x; rm -rf /"), ("fcontexts", {"type": "x", "path": "/a"}),
                         ("fcontexts", {"type": "a_t", "path": "/a'b"}),
                         ("ports", {"type": "a_t", "proto": "sctp", "port": 1}),
                         ("ports", {"type": "a_t", "proto": "tcp", "port": 70000})):
            broken = dict(sel)
            broken[key] = list(sel[key]) + [bad]
            with self.assertRaises(ValueError):
                render(broken)
        changed = dict(sel, booleans=sel["booleans"][:-1])
        self.assertNotEqual(render(changed), GOLDEN)


def miosd_bin():
    cands = [os.environ.get("MIOS_MIOSD_BIN", ""),
             "/var/tmp/mios-lane-x570-t1643/target/debug/miosd",
             str(ROOT / "src/mios-rs/target/debug/miosd"), str(ROOT / "src/mios-rs/target/release/miosd")]
    return next((c for c in cands if c and os.access(c, os.X_OK)), None)


class RenderSelinuxPort(unittest.TestCase):
    def run_miosd(self, *args, env=None):
        exe = miosd_bin()
        if not exe:
            self.skipTest("miosd binary not built (cargo build -p miosd)")
        if "--toml" not in args:  # never read the host's layered SSOT
            args = ("--toml", str(ROOT / "usr/share/mios/mios.toml"), *args)
        return subprocess.run([exe, "render-selinux", *args], capture_output=True, text=True, env=env)

    def test_sources_wired(self):
        rs = ROOT / "src/mios-rs/miosd/src/selinux.rs"
        self.assertTrue(rs.is_file(), "miosd selinux module missing")
        self.assertIn("RenderSelinux", (ROOT / "src/mios-rs/miosd/src/main.rs").read_text())
        sh = (ROOT / "automation/38-selinux.sh").read_text()
        self.assertIn("render-selinux", sh)
        self.assertNotIn("EOSEM", sh)
        self.assertNotIn("MIOS_POLICIES", sh)

    def test_stream_byte_identical(self):
        r = self.run_miosd("--emit", "stream")
        self.assertEqual((r.returncode, r.stdout), (0, GOLDEN), r.stderr)

    def test_modules_and_required(self):
        with tempfile.TemporaryDirectory() as d:
            r = self.run_miosd("--emit", "modules", "--out", d)
            self.assertEqual(r.returncode, 0, r.stderr)
            files = sorted(os.listdir(d))
            self.assertEqual(len(files), 22)
            self.assertEqual((Path(d) / "required.txt").read_text(), "cockpit_proxy\ncoderun_broker\n")
            self.assertEqual((Path(d) / "mios_kvmfr.te").read_text(), load()["modules"]["kvmfr"]["te"].strip("\n") + "\n")

    def test_negative_bad_toml_entry(self):
        with tempfile.TemporaryDirectory() as d:
            bad = Path(d) / "m.toml"
            bad.write_text('[selinux]\nbooleans = ["a; b"]\n')
            r = self.run_miosd("--toml", str(bad), "--emit", "stream")
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(r.stdout, "")
            r = self.run_miosd("--toml", str(Path(d) / "none.toml"))
            self.assertNotEqual(r.returncode, 0)

    def test_apply_degrades_open_and_per_entry(self):
        with tempfile.TemporaryDirectory() as d:
            env = dict(os.environ, PATH=d)  # no semanage on PATH
            r = self.run_miosd("--apply", env=env)
            self.assertEqual((r.returncode, r.stdout.strip()), (0, "0"), r.stderr)
            self.assertIn("semanage not installed", r.stderr)
            stub = Path(d) / "semanage"
            log = Path(d) / "log"
            stub.write_text(f'#!/bin/sh\n/usr/bin/cat >> {log}\n/usr/bin/tail -n 1 {log} | /usr/bin/grep -q ceph_var_lib && exit 1\nexit 0\n')
            stub.chmod(0o755)
            r = self.run_miosd("--apply", env=env)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(log.read_text(), GOLDEN)  # one entry per transaction, in order
            self.assertEqual(r.stdout.strip(), "1")  # the ceph_var_lib_t entry failed, the rest applied


if __name__ == "__main__":
    unittest.main()
