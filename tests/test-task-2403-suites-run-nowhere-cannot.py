#!/usr/bin/env python3
# AI-hint: Proves tools/ci-suites.py --check fails for a test file no tier, glob or exemption claims, and for one claimed twice.
# AI-related: tools/ci-suites.py, usr/share/mios/mios.toml
import contextlib
import importlib.util
import io
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("ci_suites", ROOT / "tools" / "ci-suites.py")
ci_suites = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_suites)


def violations(files, ci):
    """Run cmd_check on a scratch git repo holding `files`; return its output lines."""
    with tempfile.TemporaryDirectory(prefix="mios-ci-claim-") as d:
        for rel in files:
            p = Path(d, rel)
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("x\n")
        subprocess.run(["git", "-C", d, "init", "-q"], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True)
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(io.StringIO()):
            ci_suites.cmd_check(d, ci)
        return buf.getvalue().splitlines()


BASE = {"tiers": {"unit": ["tests/test-a.py"]}, "max_unclaimed_suites": 1, "max_exempt_suites": 1}
FILES = ["tests/test-a.py", "other/test_b.py"]


def mine(lines):
    return [l for l in lines if "claim" in l or "unclaimed" in l]


class ClaimCheck(unittest.TestCase):
    def test_unclaimed_file_fails(self):
        out = mine(violations(FILES, BASE))
        self.assertTrue(any("other/test_b.py" in l and "no tier or glob claims" in l for l in out), out)

    def test_glob_claims_it(self):
        ci = dict(BASE, globs={"o": {"dir": "other", "glob": "test_*.py", "tier": "unit"}})
        self.assertFalse([l for l in mine(violations(FILES, ci)) if "other/test_b.py" in l])

    def test_unclaimed_baseline_with_reason_passes_but_empty_reason_fails(self):
        ok = dict(BASE, unclaimed={"other/test_b.py": "needs a node runner"})
        self.assertEqual(mine(violations(FILES, ok)), [])
        bad = dict(BASE, unclaimed={"other/test_b.py": " "})
        self.assertTrue(any("carries no reason" in l for l in mine(violations(FILES, bad))))

    def test_stale_baseline_and_ceiling(self):
        ci = dict(BASE, max_unclaimed_suites=0, unclaimed={"other/test_b.py": "r", "gone/test_c.py": "r"})
        out = mine(violations(FILES, ci))
        self.assertTrue(any("gone/test_c.py" in l and "stale" in l for l in out), out)
        self.assertTrue(any("> ceiling 0" in l for l in out), out)

    def test_double_claim_fails(self):
        ci = dict(BASE, globs={"t": {"dir": "tests", "glob": "test-*.py", "tier": "unit"}})
        out = mine(violations(FILES, ci))
        self.assertTrue(any("tests/test-a.py is claimed by 2" in l for l in out), out)

    def test_real_registry_is_clean_of_claim_violations(self):
        ci = ci_suites._load(str(ROOT))
        out = mine(violations_real(ci))
        self.assertEqual(out, [])


def violations_real(ci):
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(io.StringIO()):
        ci_suites.cmd_check(str(ROOT), ci)
    return [l for l in buf.getvalue().splitlines() if "tracked test file" not in l or True]


if __name__ == "__main__":
    unittest.main()
