#!/usr/bin/env python3
"""Portal R08 green gate: the TS suite has no failures and both bundles match their sources.

Run as `python3 tests/test-portal-r08-green.py`. The repository root is resolved from this file.
"""
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def run(args):
    return subprocess.run(args, cwd=ROOT, capture_output=True, text=True, timeout=600)


def ts_counts(out):
    """The (pass, fail) counts of node's TAP summary, or None when it printed none."""
    found = {k: re.search(r"^# %s (\d+)$" % k, out, re.M) for k in ("pass", "fail")}
    if not all(found.values()):
        return None
    return int(found["pass"].group(1)), int(found["fail"].group(1))


class PortalR08Green(unittest.TestCase):
    def test_ts_suite_reports_zero_failures(self):
        tests = sorted(str(p.relative_to(ROOT)) for p in (ROOT / "tests/portal-home").glob("*.test.ts"))
        self.assertTrue(tests, "no tests/portal-home/*.test.ts found")
        r = run(["node", "--no-warnings", "--test", *tests])
        counts = ts_counts(r.stdout)
        self.assertIsNotNone(counts, "no TAP summary:\n" + r.stdout[-2000:] + r.stderr[-1000:])
        self.assertEqual(counts[1], 0, "TS failures:\n" + "\n".join(l for l in r.stdout.splitlines() if l.startswith("not ok")))
        self.assertGreater(counts[0], 0)
        self.assertEqual(r.returncode, 0)

    def test_bundles_match_sources(self):
        r = run(["node", "--no-warnings", "usr/lib/mios/ts/portal/bundle.ts", "--root", str(ROOT), "--check"])
        out = r.stdout + r.stderr
        self.assertEqual(r.returncode, 0, out)
        self.assertEqual(len(re.findall(r"matches its sources", out)), 3, out)
        for target in ("home.js", "mios.html", "status.js"):
            self.assertIn(target, out)

    # negative cases for the wrapper's own parsing
    def test_counts_parser_rejects_failures_and_garbage(self):
        self.assertEqual(ts_counts("# tests 3\n# pass 2\n# fail 1\n"), (2, 1))
        self.assertEqual(ts_counts("# pass 3\n# fail 0\n"), (3, 0))
        self.assertIsNone(ts_counts("crashed before summary"))


if __name__ == "__main__":
    unittest.main()
