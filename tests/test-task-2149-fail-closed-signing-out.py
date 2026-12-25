#!/usr/bin/env python3
"""Task 2149: enforce_module_signing fails the bake on unsigned out-of-tree modules."""
import re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "68-bake-kvmfr.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"
MAGIC = b"~Module signature appended~\n"


def run_verify(root, enforce):
    text = SCRIPT.read_text()
    m = re.search(r"^mios_verify_module_signatures\(\) \{.*?^\}\n", text, re.S | re.M)
    if not m:
        raise unittest.SkipTest("verify function absent") if False else AssertionError("mios_verify_module_signatures missing")
    prog = "mios_warn(){ echo \"WARN $*\"; }\nmios_log(){ echo \"$*\"; }\n" + m.group(0) + \
        f'mios_verify_module_signatures "{root}" {enforce}\n'
    return subprocess.run(["bash", "-c", prog], capture_output=True, text=True)


class T(unittest.TestCase):
    def tree(self, signed, unsigned):
        tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, tmp, True)
        d = Path(tmp) / "extra"
        (d / "kvmfr").mkdir(parents=True)
        for n in signed:
            (d / "kvmfr" / n).write_bytes(b"\x7fELF" + b"0" * 64 + MAGIC)
        for n in unsigned:
            (d / "kvmfr" / n).write_bytes(b"\x7fELF" + b"0" * 64)
        return d

    def test_toml_key_present_and_default_open(self):
        sec = re.search(r"^\[security\.secureboot\]\n(.*?)^\[", TOML.read_text(), re.S | re.M).group(1)
        self.assertRegex(sec, r"(?m)^enforce_module_signing\s*=\s*false")

    def test_script_runs_check_after_signing(self):
        t = SCRIPT.read_text()
        self.assertLess(t.index("mios_sign_modules \"$KVER\""), t.index("mios_verify_module_signatures \"/usr"))

    def test_enforce_fails_on_unsigned(self):
        r = run_verify(self.tree(["a.ko"], ["kvmfr.ko"]), "true")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("UNSIGNED", r.stdout)

    def test_enforce_passes_when_all_signed(self):
        r = run_verify(self.tree(["kvmfr.ko"], []), "true")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_degrade_open_when_not_enforced(self):
        r = run_verify(self.tree([], ["kvmfr.ko"]), "false")
        self.assertEqual(r.returncode, 0)
        self.assertIn("UNSIGNED", r.stdout)


if __name__ == "__main__":
    unittest.main()
