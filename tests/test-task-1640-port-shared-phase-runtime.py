#!/usr/bin/env python3
"""Task 1640: native mios-build modules for common.sh / masking.sh / root-merge.sh."""
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src/mios-rs/mios-build/src"
LIB = ROOT / "automation/lib"


def read(p):
    return p.read_text(encoding="utf-8") if p.is_file() else ""


class NativeModules(unittest.TestCase):
    def test_modules_exist_and_are_declared(self):
        lib = read(SRC / "lib.rs")
        for mod in ("phase_log", "masking", "root_merge"):
            self.assertTrue((SRC / f"{mod}.rs").is_file(), f"{mod}.rs missing")
            self.assertRegex(lib, rf"(?m)^pub mod {mod};", f"{mod} not declared in lib.rs")

    def test_log_prefixes_are_byte_identical_to_common_sh(self):
        src = read(SRC / "phase_log.rs")
        for needle in ('"==> "', '"WARN: "', '"ERROR: "', '"DIAG: "',
                       '"OK {msg}"', '"STEP {msg}"', '"SKIP {msg}"', '"ERR {msg}"'):
            self.assertIn(needle, src)
        sh = read(LIB / "common.sh")
        self.assertIn("log \"STEP $*\"", sh)  # shim keeps the bash prefixes
        self.assertIn("%Y-%m-%d %H:%M:%S", src)

    def test_masker_carries_the_masking_sh_cases(self):
        src = read(SRC / "masking.rs")
        for name in ("struct Masker", "[MASKED]", "binary_stream_is_byte_identical",
                     "secret_is_masked", "github_host_scoping"):
            self.assertIn(name, src)
        sh = read(LIB / "masking.sh")
        for var in re.findall(r"^\s+([A-Z_]+)$", sh.split("register_common_masks")[1].split("}")[0], re.M):
            self.assertIn(f'"{var}"', src, f"{var} not in native common mask list")

    def test_root_merge_module_mirrors_bash_contract(self):
        src = read(SRC / "root_merge.rs")
        for needle in ("pub fn root_merge", "[root-merge] empty root", "FETCH_HEAD", "--depth=1"):
            self.assertIn(needle, src)

    def test_bash_shims_still_source_compatible(self):
        for f in ("common.sh", "masking.sh", "root-merge.sh"):
            r = subprocess.run(["bash", "-n", str(LIB / f)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
        r = subprocess.run(["bash", "-c", f'source "{LIB}/masking.sh"; add_mask s3cret; '
                           'echo "a s3cret b" | mask_filter'], capture_output=True, text=True)
        self.assertEqual(r.stdout, "a [MASKED] b\n")

    def test_dispatch_module_and_miosd_registration(self):
        self.assertIn("pub mod phase_cli;", read(SRC / "lib.rs"))
        cli = read(SRC / "phase_cli.rs")
        for verb in ('"log"', '"step"', '"mask"', '"root-merge"', '"die"'):
            self.assertIn(verb, cli)
        main = read(ROOT / "src/mios-rs/miosd/src/main.rs")
        self.assertIn("PhaseRt {", main)
        self.assertIn("mios_build::phase_cli::run", main)

    def test_common_sh_delegates_only_when_opted_in(self):
        sh = read(LIB / "common.sh")
        self.assertIn("MIOS_PHASE_RT", sh)
        self.assertIn('phase-rt log', sh)
        # default (unset) path keeps the bash prefixes
        r = subprocess.run(["bash", "-c", f'unset MIOS_PHASE_RT; source "{LIB}/common.sh" 2>/dev/null; log hi'],
                           capture_output=True, text=True)
        self.assertRegex(r.stdout, r"^\[\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\] ==> hi\n$")

    # negative controls
    def test_negative_missing_module_is_detected(self):
        self.assertEqual(read(SRC / "no_such_module.rs"), "")
        self.assertNotRegex(read(SRC / "lib.rs"), r"(?m)^pub mod no_such_module;")

    def test_negative_wrong_prefix_not_accepted(self):
        self.assertNotIn('"STEP: {msg}"', read(SRC / "phase_log.rs"))


if __name__ == "__main__":
    unittest.main()
