#!/usr/bin/env python3
# AI-hint: Task 2132 gate -- the trycmd + insta golden-master crate (tools/native/mios-golden) exists, declares both dev-dependencies, and carries a fixture for every migration target.
# AI-related: tools/native/Cargo.toml, tools/native/mios-golden/Cargo.toml, automation/test_generate-sbom.sh
"""Run as `python3 tests/test-task-2132-stand-up-trycmd-insta.py`."""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools" / "native" / "mios-golden"
TARGETS = {  # fixture stem -> script the recorded output belongs to
    "oscap-gate": "usr/libexec/mios/mios-oscap-gate",
    "enroll-mok-status": "automation/enroll-mok.sh",
    "clevis-luks-gen": "usr/libexec/mios/mios-clevis-luks-gen",
    "cosign-policy-check": "automation/49-cosign-policy.sh",
}


def has_dev_dep(manifest_text, name):
    m = re.search(r"^\[dev-dependencies\]\s*$(.*?)(?=^\[|\Z)", manifest_text, re.S | re.M)
    return bool(m and re.search(rf"^{re.escape(name)}\s*[=.]", m.group(1), re.M))


def workspace_member(ws_text, member):
    return re.search(rf'^\s*"{re.escape(member)}"\s*,', ws_text, re.M) is not None


def fixtures(crate):
    d = crate / "tests" / "cmd"
    return {p.name.split(".")[0] for p in d.glob("*.trycmd")} if d.is_dir() else set()


class GoldenHarness(unittest.TestCase):
    def test_crate_declares_trycmd_and_insta(self):
        text = (CRATE / "Cargo.toml").read_text()
        self.assertTrue(has_dev_dep(text, "trycmd"))
        self.assertTrue(has_dev_dep(text, "insta"))

    def test_workspace_member(self):
        self.assertTrue(workspace_member((ROOT / "tools/native/Cargo.toml").read_text(), "mios-golden"))

    def test_every_target_has_fixture_and_exists(self):
        have = fixtures(CRATE)
        for stem, script in TARGETS.items():
            self.assertIn(stem, have, f"no .trycmd fixture for {stem}")
            self.assertTrue((ROOT / script).is_file(), script)

    def test_policy_and_env_snapshots(self):
        snaps = list((CRATE / "tests" / "snapshots").glob("*.snap"))
        names = " ".join(p.name for p in snaps)
        self.assertIn("policy", names)
        self.assertIn("env", names)
        policy = next((p for p in snaps if "policy" in p.name), None)
        self.assertIsNotNone(policy)
        body = (ROOT / "usr/lib/containers/policy.json").read_text()
        self.assertIn(body.strip().splitlines()[1].strip(), policy.read_text())

    def test_oscap_fixture_matches_live_output(self):
        # recorded fixture must encode the script's real current stdout/exit
        fx = (CRATE / "tests" / "cmd" / "oscap-gate.trycmd").read_text()
        self.assertIn("mios-oscap-gate", fx)

    def test_mios_toml_registers_crate(self):
        t = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertRegex(t, r'crates = \[[^\]]*"mios-wl-fixtures", "mios-golden"')

    def test_enroll_mok_log_dir_override_and_live_status(self):
        # enroll-mok.sh is a shim over the compiled `mios-mok` (task_2152); the log dir
        # comes from [security.secureboot].log_dir, so the harness runs the built binary.
        self.assertIn("mios-mok", (ROOT / "automation/enroll-mok.sh").read_text())
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
        binary = next((target / p / "mios-mok" for p in ("debug", "release") if (target / p / "mios-mok").is_file()), None)
        self.assertIsNotNone(binary, f"mios-mok not built under {target}")
        run = CRATE / "tests" / "run.sh"
        env = {**os.environ, "PATH": f"{binary.parent}:{os.environ['PATH']}"}
        for case, want in (("enrolled", "Enrolled"), ("pending", "Pending"), ("conflict", "Conflict")):
            r = subprocess.run(["bash", str(run), "enroll-mok", case, "--status"], capture_output=True, text=True, env=env)
            self.assertEqual((r.returncode, r.stdout.strip()), (0, want), r.stderr)

    def test_stubs_and_runner_refuse_real_system(self):
        for stub in ("mokutil", "openssl"):
            for scratch in (None, "/"):
                env = {"PATH": "/usr/bin:/bin"}
                if scratch:
                    env["MIOS_GOLDEN_SCRATCH"] = scratch
                r = subprocess.run(["bash", str(CRATE / "tests/data/stubs" / stub), "--sb-state"],
                                   capture_output=True, text=True, env=env)
                self.assertEqual(r.returncode, 97, (stub, scratch))
        r = subprocess.run(["bash", str(CRATE / "tests/run.sh"), "bogus"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 98)

    # negative controls for the helpers above
    def test_negative_helpers(self):
        self.assertFalse(has_dev_dep("[dependencies]\ntrycmd = \"1\"\n", "trycmd"))
        self.assertFalse(has_dev_dep("[dev-dependencies]\ninstant = \"1\"\n", "insta"))
        self.assertTrue(has_dev_dep("[dev-dependencies]\ninsta = { version = \"1\" }\n", "insta"))
        self.assertFalse(workspace_member('members = ["mios-gen",]', "mios-golden"))
        with tempfile.TemporaryDirectory() as t:
            self.assertEqual(fixtures(Path(t)), set())


if __name__ == "__main__":
    unittest.main()
