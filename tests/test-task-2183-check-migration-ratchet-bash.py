#!/usr/bin/env python3
"""task_2183: check_migration_ratchet fails when bash grows or cargo tests shrink."""
import pathlib, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
DRIFT = ROOT / "automation" / "98-drift-checks.sh"


def run(root, *extra):
    script = (
        '_violation(){ echo "VIOLATION: $*"; return 1; }\n'
        'source <(sed -n "/^check_migration_ratchet()/,/^}/p" "$1")\n'
        'check_migration_ratchet "$2" "${@:3}"\n'
    )
    return subprocess.run(["bash", "-c", script, "x", str(DRIFT), str(root), *extra],
                          capture_output=True, text=True)


def scratch(td, bash_max, test_min):
    r = pathlib.Path(td)
    (r / "usr/share/mios").mkdir(parents=True)
    (r / "automation").mkdir()
    (r / "usr/libexec/mios").mkdir(parents=True)
    (r / "src").mkdir()
    (r / "usr/share/mios/mios.toml").write_text(
        f"[migration]\nmax_bash_scripts = {bash_max}\nmin_cargo_tests = {test_min}\n[other]\nx = 1\n")
    (r / "automation/a.sh").write_text("#!/bin/bash\n" + "echo hi\n" * 20)
    (r / "usr/libexec/mios/shim").write_text("#!/bin/bash\nexec /usr/bin/true \"$@\"\n")
    (r / "src/t.rs").write_text("#[test]\nfn a(){}\n#[test]\nfn b(){}\n")
    return r


class Ratchet(unittest.TestCase):
    def test_function_present(self):
        self.assertIn("check_migration_ratchet()", DRIFT.read_text())

    def test_real_tree_within_baseline(self):
        out = run(ROOT)
        self.assertIn("migration ratchet:", out.stdout)
        self.assertNotIn("VIOLATION", out.stdout)

    def test_counts_skip_shim(self):
        with tempfile.TemporaryDirectory() as td:
            r = scratch(td, 1, 2)
            self.assertEqual(run(r, "--count").stdout.split(), ["1", "2"])
            self.assertNotIn("VIOLATION", run(r).stdout)

    def test_new_bash_script_fails(self):
        with tempfile.TemporaryDirectory() as td:
            r = scratch(td, 1, 2)
            (r / "automation/new.sh").write_text("#!/usr/bin/env bash\n" + "echo x\n" * 20)
            self.assertIn("VIOLATION", run(r).stdout)

    def test_deleted_cargo_test_fails(self):
        with tempfile.TemporaryDirectory() as td:
            r = scratch(td, 1, 2)
            (r / "src/t.rs").write_text("#[test]\nfn a(){}\n")
            self.assertIn("VIOLATION", run(r).stdout)

    def test_missing_baseline_fails(self):
        with tempfile.TemporaryDirectory() as td:
            r = scratch(td, 1, 2)
            (r / "usr/share/mios/mios.toml").write_text("[migration]\n")
            self.assertIn("VIOLATION", run(r).stdout)


if __name__ == "__main__":
    unittest.main()
