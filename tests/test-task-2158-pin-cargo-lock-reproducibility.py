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


def scratch(members):
    d = Path(tempfile.mkdtemp(prefix="mios-t2158-"))
    (d / "tools/native").mkdir(parents=True)
    (d / "tools/native/Cargo.toml").write_text('[workspace.package]\nversion = "0.3.0"\n')
    for name, body in members.items():
        (d / "tools/native" / name).mkdir()
        (d / "tools/native" / name / "Cargo.toml").write_text(body)
    return d


class T(unittest.TestCase):
    def test_gate_covers_unlisted_member_with_drifted_literal(self):
        d = scratch({"brand-new-crate": '[package]\nname="x"\nversion = "9.9.9"\n'})
        self.addCleanup(shutil.rmtree, d)
        out = run_gate(d)
        self.assertIn("brand-new-crate/Cargo.toml version = [9.9.9]", out)

    def test_inherited_and_matching_literal_pass(self):
        d = scratch({"a": '[package]\nname="a"\nversion.workspace = true\n',
                     "b": '[package]\nname="b"\nversion = "0.3.0"\n[dependencies]\nz = { version = "1" }\n'})
        self.addCleanup(shutil.rmtree, d)
        self.assertEqual(run_gate(d), "")

    def test_dependency_version_not_mistaken_for_package_version(self):
        d = scratch({"c": '[package]\nname="c"\n[dependencies]\nversion = "7"\n'})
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
