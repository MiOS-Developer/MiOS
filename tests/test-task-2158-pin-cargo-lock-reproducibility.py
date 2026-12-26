#!/usr/bin/env python3
"""Task 2158: every Cargo member manifest is version-gated, lockfiles are committed."""
import re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "98-drift-checks.sh"


def helper_src():
    m = re.search(r"^_cargo_manifest_version_drift\(\) \{.*?^\}\n", SCRIPT.read_text(), re.S | re.M)
    return m.group(0) if m else None


def run_gate(root, ssot="0.3.0"):
    src = helper_src()
    assert src, "helper _cargo_manifest_version_drift missing from 98-drift-checks.sh"
    r = subprocess.run(["bash", "-c", src + '\n_cargo_manifest_version_drift "$1" "$2"', "x", str(root), ssot],
                       capture_output=True, text=True)
    return r.stdout


def scratch(workspaces):
    d = Path(tempfile.mkdtemp(prefix="mios-t2158-"))
    for workspace, members in workspaces.items():
        ws = d / workspace
        ws.mkdir(parents=True)
        names = list(members)
        (ws / "Cargo.toml").write_text(
            '[workspace]\nresolver = "2"\nmembers = ['
            + ", ".join(f'"{name}"' for name in names)
            + ']\n[workspace.package]\nversion = "0.3.0"\n'
        )
        for name, body in members.items():
            manifest = ws / name / "Cargo.toml"
            manifest.parent.mkdir(parents=True)
            manifest.write_text(body)
            source = manifest.parent / "src/lib.rs"
            source.parent.mkdir(parents=True, exist_ok=True)
            source.write_text("")
    return d


class T(unittest.TestCase):
    def test_gate_covers_unlisted_member_with_drifted_literal(self):
        d = scratch({"tools/native": {
            "crates/ported/new-crate": '[package]\nname="new-crate"\nversion = "9.9.9"\nedition="2021"\n'
        }})
        self.addCleanup(shutil.rmtree, d)
        out = run_gate(d)
        self.assertIn("tools/native/crates/ported/new-crate/Cargo.toml version = [9.9.9]", out)

    def test_miosd_and_new_port_members_fail_on_version_drift(self):
        d = scratch({
            "tools/native": {
                "crates/ported/new-port": '[package]\nname="new-port"\nversion = "9.9.9"\nedition="2021"\n',
            },
            "src/mios-rs": {
                "miosd": '[package]\nname="miosd"\nversion = "8.8.8"\nedition="2021"\n',
            },
        })
        self.addCleanup(shutil.rmtree, d)
        out = run_gate(d)
        self.assertIn("tools/native/crates/ported/new-port/Cargo.toml version = [9.9.9]", out)
        self.assertIn("src/mios-rs/miosd/Cargo.toml version = [8.8.8]", out)

    def test_inherited_and_matching_literal_pass(self):
        d = scratch({"tools/native": {
            "a": '[package]\nname="a"\nversion.workspace = true\nedition="2021"\n',
            "b": '[package]\nname="b"\nversion = "0.3.0"\nedition="2021"\n[dependencies]\nz = { version = "1" }\n',
        }})
        self.addCleanup(shutil.rmtree, d)
        self.assertEqual(run_gate(d), "")

    def test_dependency_version_not_mistaken_for_package_version(self):
        d = scratch({"tools/native": {
            "c": '[package]\nname="c"\nversion.workspace = true\nedition="2021"\n[dependencies]\nversion = "7"\n'
        }})
        self.addCleanup(shutil.rmtree, d)
        self.assertEqual(run_gate(d), "")

    def test_real_tree_is_clean_and_locks_tracked(self):
        self.assertEqual(run_gate(ROOT), "")
        for lock in ("tools/native/Cargo.lock", "src/mios-rs/Cargo.lock"):
            self.assertTrue((ROOT / lock).is_file(), lock)
        for m in (ROOT / "tools/native").glob("*/Cargo.toml"):
            pkg = m.read_text().split("[dependencies]")[0]
            self.assertIsNone(re.search(r'^version\s*=\s*"', pkg, re.M), str(m))


if __name__ == "__main__":
    unittest.main()
