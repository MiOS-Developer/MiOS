#!/usr/bin/env python3
"""task 3790: the Portal spec-snapshot writer is the static miosd verb `portal-spec`, not mios_pipe.portal_spec.

Static checks always run. The live checks run the built miosd (MIOSD_BIN, else the lane target dir) against a
scratch root and skip when no binary exists.
"""
import json
import os
import shutil
import stat
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
MIOSD = Path(os.environ.get("MIOSD_BIN") or "/var/tmp/mios-lane-x570-t3790/target/debug/miosd")

VENDOR = """
[portal.status]
snapshot_dir = "{snap}"
repo_root = "{repo}"
probe_timeout_s = {timeout}
[units."mios-podman-ps.service".Service]
TimeoutStopSec = "60s"
"""


class StaticContract(unittest.TestCase):
    def setUp(self):
        self.unit = tomllib.loads(TOML.read_text())["units"]["mios-podman-ps.service"]["Service"]

    def test_exec_stop_post_runs_miosd(self):
        self.assertEqual(self.unit["ExecStopPost"], "-/usr/bin/miosd portal-spec")

    def test_no_python_writer_in_unit(self):
        self.assertNotIn("portal_spec", json.dumps(self.unit))
        self.assertNotIn("PYTHONPATH", self.unit.get("Environment", ""))

    def test_rust_module_registered(self):
        src = ROOT / "src/mios-rs/miosd/src"
        self.assertTrue((src / "portal_spec.rs").is_file())
        self.assertIn("mod portal_spec;", (src / "main.rs").read_text())
        self.assertIn("mios.status.spec.v1", (src / "portal_spec.rs").read_text())


@unittest.skipUnless(MIOSD.is_file(), "no built miosd")
class Live(unittest.TestCase):
    def run_verb(self, timeout=20, repo=True, schema_file=None):
        tmp = Path(tempfile.mkdtemp(prefix="t3790-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        snap, repo_dir = tmp / "snap", tmp / "repo"
        snap.mkdir()
        repo_dir.mkdir()
        if repo:
            git = ["git", "-C", str(repo_dir)]
            subprocess.run(git + ["init", "-q"], check=True)
            (repo_dir / "f").write_text("a\n")
            subprocess.run(git + ["add", "f"], check=True)
            subprocess.run(git + ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"], check=True)
            (repo_dir / "f").write_text("b\n")
        conf = tmp / "usr/share/mios"
        conf.mkdir(parents=True)
        (conf / "mios.toml").write_text(VENDOR.format(snap=snap, repo=repo_dir, timeout=timeout))
        done = subprocess.run([str(MIOSD), "portal-spec", "--root", str(tmp)], capture_output=True, text=True,
                              env={"PATH": "/usr/bin:/bin"})
        return done, snap / "spec.json"

    def test_writes_spec_v1_mode_0640(self):
        done, spec = self.run_verb()
        self.assertEqual(done.returncode, 0, done.stderr)
        doc = json.loads(spec.read_text())
        self.assertEqual(doc["schema"], "mios.status.spec.v1")
        self.assertEqual(stat.S_IMODE(spec.stat().st_mode), 0o640)
        self.assertEqual(set(doc["bootc"]), {"state", "booted_image", "booted_digest", "staged_image", "rollback_image"})
        if os.geteuid() == 0:
            self.assertEqual(doc["git_dirty"], 1)
        self.assertEqual([p.name for p in spec.parent.iterdir()], ["spec.json"])

    def test_refuses_budget_violation_and_writes_nothing(self):
        done, spec = self.run_verb(timeout=40)  # 2 x 40 >= TimeoutStopSec 60s
        self.assertEqual(done.returncode, 1)
        self.assertFalse(spec.exists())

    def test_non_repo_is_null_dirt(self):
        done, spec = self.run_verb(repo=False)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIsNone(json.loads(spec.read_text())["git_dirty"])


if __name__ == "__main__":
    unittest.main()
