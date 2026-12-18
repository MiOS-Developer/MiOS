#!/usr/bin/env python3
"""Task 2073: mios-env-snapshot.ps1 + check_ps_env_parity (globals.ps1 vs env-baseline.txt)."""
import os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PS = ROOT / "usr/libexec/mios/mios-env-snapshot.ps1"
GLOBALS = ROOT / "automation/lib/globals.ps1"
BASE = ROOT / "usr/share/mios/reference/env-baseline.txt"
CHECKS = ROOT / "automation/98-drift-checks.sh"
PWSH = shutil.which("pwsh")
ENV = {"PATH": "/usr/bin:/bin", "HOME": tempfile.gettempdir()}


def snapshot(globals_path):
    r = subprocess.run([PWSH, "-NoProfile", "-File", str(PS), "-Globals", str(globals_path)],
                       env=ENV, capture_output=True, text=True, timeout=300)
    return r


def run_gate(globals_path, path_override=None):
    """Run check_ps_env_parity alone, extracted from 98-drift-checks.sh."""
    src = CHECKS.read_text()
    m = re.search(r"^check_ps_env_parity\(\) \{.*?^\}\n", src, re.S | re.M)
    assert m, "check_ps_env_parity not defined"
    need = re.search(r"^_need_python\(\) \{.*?^\}\n", src, re.S | re.M).group(0)
    script = (f'ROOT="{ROOT}"\n_violation() {{ echo "VIOLATION: $*"; }}\n{need}{m.group(0)}check_ps_env_parity\n')
    env = dict(ENV, MIOS_PS_ENV_PARITY_GLOBALS=str(globals_path))
    if path_override is not None:
        env["PATH"] = path_override
    return subprocess.run(["/bin/bash", "-c", script], env=env, capture_output=True, text=True, timeout=600)


@unittest.skipUnless(PWSH, "pwsh absent")
class PsSnapshot(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-t2073-"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_snapshot_format_sorted_subset(self):
        self.assertTrue(PS.is_file(), "mios-env-snapshot.ps1 missing")
        r = snapshot(GLOBALS)
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.split("\n")
        self.assertEqual(lines[-1], "")
        lines = lines[:-1]
        self.assertTrue(all(re.match(r"^MIOS_[A-Z0-9_]+=", l) for l in lines))
        keys = [l.split("=", 1)[0] for l in lines]
        self.assertEqual(lines, sorted(lines, key=lambda k: k.encode()))
        self.assertIn("MIOS_FORGE_UID=816", lines)
        base_keys = {l.split("=", 1)[0] for l in BASE.read_text().splitlines() if "=" in l}
        self.assertGreater(len(set(keys) & base_keys), 1000)

    def test_gate_green_on_real_globals(self):
        r = run_gate(GLOBALS)
        self.assertNotIn("VIOLATION", r.stdout + r.stderr, r.stdout + r.stderr)

    def test_gate_fails_on_drifted_forge_uid(self):
        bad = self.tmp / "globals.ps1"
        text = GLOBALS.read_text(encoding="utf-8-sig")
        drifted = text.replace("-Default (816) }", "-Default (817) }").replace(
            "} else { \"$($script:MIOS_SERVICES_FORGE_UID)\" }", "} else { '817' }")
        self.assertNotEqual(drifted, text)
        bad.write_text(drifted, encoding="utf-8")
        r = run_gate(bad)
        self.assertIn("VIOLATION", r.stdout)
        self.assertIn("MIOS_FORGE_UID", r.stdout + r.stderr)

    def test_gate_skips_open_without_pwsh(self):
        empty = self.tmp / "bin"
        empty.mkdir(exist_ok=True)
        for t in ("env", "mktemp", "rm", "head", "python3"):
            p = shutil.which(t)
            if p:
                (empty / t).symlink_to(p)
        r = run_gate(GLOBALS, path_override=str(empty))
        self.assertNotIn("VIOLATION", r.stdout)
        self.assertIn("skipped", r.stdout)


if __name__ == "__main__":
    unittest.main()
