#!/usr/bin/env python3
"""task_1669: mios-ssot-regen runs every generator and aggregates exit codes.

Runs the real script against a scratch MIOS_ROOT whose generators are stubs.
"""
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "usr/libexec/mios/mios-ssot-regen"


def _exe(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class SsotRegen(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name) / "root"
        self.bin = Path(self.td.name) / "bin"
        self.log = Path(self.td.name) / "calls.log"
        self.addCleanup(self.td.cleanup)
        for name in ("mios-ai-manifest-gen", "mios-ai-capabilities-gen"):
            self._py(self.root / "usr/libexec/mios" / name, name)
        self._py(self.root / "tools/mios-dup-report", "dup-report")
        self._mios_gen()

    def _py(self, path, label):
        _exe(path, "#!/usr/bin/env python3\nimport os,sys\n"
             f"open({str(self.log)!r},'a').write('{label} '+os.environ['MIOS_TOML']+'\\n')\n"
             f"sys.exit(3 if '{label}' in os.environ.get('STUB_FAIL','').split(',') else 0)\n")

    def _mios_gen(self):
        _exe(self.bin / "mios-gen", "#!/usr/bin/env bash\n"
             f"echo \"mios-gen $1\" >> {self.log}\n"
             "[[ \",${STUB_FAIL:-},\" == *\",mios-gen-$1,\"* ]] && exit 4\nexit 0\n")

    def run_regen(self, fail="", path_gen=True):
        env = dict(os.environ, MIOS_ROOT=str(self.root), STUB_FAIL=fail, MIOS_MIOSD="",
                   PATH=(str(self.bin) + ":" if path_gen else "") + "/usr/bin:/bin")
        return subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True)

    def calls(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_all_pass(self):
        r = self.run_regen()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(self.calls()), 5)
        self.assertIn(f"{self.root}/usr/share/mios/mios.toml", self.calls()[0])

    def test_manifest_failure_exits_nonzero_and_others_still_run(self):
        r = self.run_regen("mios-ai-manifest-gen")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-ai-manifest-gen failed with exit status 3", r.stderr)
        self.assertEqual(len(self.calls()), 5 - 0 - 0)  # all five still attempted

    def test_capabilities_failure(self):
        self.assertNotEqual(self.run_regen("mios-ai-capabilities-gen").returncode, 0)

    def test_dup_report_failure(self):
        r = self.run_regen("dup-report")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-dup-report", r.stderr)

    def test_index_failure(self):
        r = self.run_regen("mios-gen-gate-index")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("gate-index", r.stderr)

    def test_missing_generator_is_failure(self):
        (self.root / "usr/libexec/mios/mios-ai-manifest-gen").unlink()
        self.assertNotEqual(self.run_regen().returncode, 0)

    def test_missing_mios_gen_is_failure(self):
        self.assertNotEqual(self.run_regen(path_gen=False).returncode, 0)



MIOSD = Path(os.environ.get("MIOS_MIOSD", "/var/tmp/mios-lane-x570-t1669/target/debug/miosd"))


class MiosdSource(unittest.TestCase):
    def test_subcommand_module_and_registration(self):
        src = REPO / "src/mios-rs/miosd/src"
        self.assertTrue((src / "ssot_regen.rs").is_file())
        main = (src / "main.rs").read_text()
        self.assertIn("mod ssot_regen;", main)
        self.assertIn("SsotRegen", main)
        self.assertNotIn("|| true", (src / "ssot_regen.rs").read_text())

    def test_shim_delegates_to_miosd(self):
        self.assertIn("ssot-regen", SCRIPT.read_text())


@unittest.skipUnless(MIOSD.is_file(), "miosd not built (cargo build -p miosd)")
class MiosdSubcommand(SsotRegen):
    """Same scenarios, driven through `miosd ssot-regen` via the shim."""

    def run_regen(self, fail="", path_gen=True):
        env = dict(os.environ, MIOS_ROOT=str(self.root), STUB_FAIL=fail, MIOS_MIOSD=str(MIOSD),
                   PATH=(str(self.bin) + ":" if path_gen else "") + "/usr/bin:/bin")
        return subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True)

    def test_manifest_failure_exits_nonzero_and_others_still_run(self):
        r = self.run_regen("mios-ai-manifest-gen")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("FAILED generators: mios-ai-manifest-gen", r.stderr)
        self.assertEqual(len(self.calls()), 5)


if __name__ == "__main__":
    unittest.main()
