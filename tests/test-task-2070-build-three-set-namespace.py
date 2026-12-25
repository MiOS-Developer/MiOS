#!/usr/bin/env python3
"""task_2070: namespace census (orphan-consumer / dead-key) in mios-ssot-lint."""
import os, pathlib, shutil, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2070/target")
RUSTBIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def build():
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS="4",
               PATH=RUSTBIN + os.pathsep + os.environ["PATH"])
    subprocess.run(["cargo", "build", "-q", "-p", "mios-ssot-lint"], cwd=ROOT / "tools/native",
                   env=env, check=True)
    hits = sorted(pathlib.Path(TARGET).glob("**/debug/mios-ssot-lint"))
    return hits[0]


class Census(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = build()

    def tree(self, refs, resolved, allow=""):
        d = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d, True)
        m = d / "usr/share/mios"
        (m / "reference").mkdir(parents=True)
        (m / "referenced_names.txt").write_text("\n".join(refs) + "\n")
        (m / "reference/env-baseline.txt").write_text("".join(f"{r}=1\n" for r in resolved))
        (m / "mios.toml").write_text(f"[namespace_census]\nallow_orphans = [{allow}]\n")
        (d / "usr/lib/systemd/system").mkdir(parents=True)
        return d

    def run_(self, d, *a):
        env = dict(os.environ, MIOS_SSOT_LINT_ROOT=str(d))
        return subprocess.run([self.bin, "census", *a], env=env, capture_output=True, text=True)

    def test_classification(self):
        d = self.tree(["MIOS_A", "MIOS_B"], ["MIOS_A", "MIOS_C"])
        out = d / "c.tsv"
        r = self.run_(d, "--write", str(out))
        self.assertEqual(r.returncode, 0, r.stderr)
        rows = dict(l.split("\t") for l in out.read_text().splitlines()[1:])
        self.assertEqual(rows, {"MIOS_A": "live", "MIOS_B": "orphan-consumer", "MIOS_C": "dead-key"})

    def test_check_passes_on_baseline_and_fails_on_planted_typo(self):
        d = self.tree(["MIOS_A"], ["MIOS_A"])
        base = d / "usr/share/mios/reference/namespace-census.tsv"
        self.assertEqual(self.run_(d, "--write", str(base)).returncode, 0)
        self.assertEqual(self.run_(d, "--check", str(base)).returncode, 0)
        (d / "usr/lib/systemd/system/x.service").write_text(
            "[Service]\nExecStart=/bin/true ${MIOS_TYPO_XYZ:-1}\n")
        r = self.run_(d, "--check", str(base))
        self.assertEqual(r.returncode, 1)
        self.assertIn("MIOS_TYPO_XYZ", r.stderr)

    def test_allowlist_and_missing_baseline(self):
        d = self.tree(["MIOS_A"], ["MIOS_A"], allow='"MIOS_TYPO_XYZ"')
        base = d / "b.tsv"
        self.run_(d, "--write", str(base))
        (d / "usr/lib/systemd/system/x.service").write_text("Environment=MIOS_TYPO_XYZ=1\n")
        self.assertEqual(self.run_(d, "--check", str(base)).returncode, 0)
        self.assertEqual(self.run_(d, "--check", str(d / "nope.tsv")).returncode, 1)


    def test_committed_census_and_gate_registered(self):
        tsv = ROOT / "usr/share/mios/reference/namespace-census.tsv"
        self.assertTrue(tsv.is_file(), "namespace-census.tsv not committed")
        classes = {l.split("\t")[1] for l in tsv.read_text().splitlines()[1:]}
        self.assertTrue(classes <= {"live", "orphan-consumer", "dead-key"}, classes)
        gate = (ROOT / "automation/98-drift-checks.sh").read_text()
        self.assertIn("check_namespace_census() {", gate)
        main = gate[gate.index("\nmain() {"):]
        self.assertIn("    check_namespace_census\n", main)
        r = subprocess.run([str(self.bin), "census", "--check", str(tsv)],
                           env=dict(os.environ, MIOS_SSOT_LINT_ROOT=str(ROOT)),
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr[-500:])

if __name__ == "__main__":
    unittest.main()
