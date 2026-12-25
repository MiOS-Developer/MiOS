#!/usr/bin/env python3
# AI-hint: Automated unit test suite for the THP madvise and memory compaction tuner.
# AI-doc: usr/share/doc/mios/manual/ch22-cpu-topology-and-performance-pinning.md
from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_THP_TUNE = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-thp-tune")


class TestThpCompaction(unittest.TestCase):
    """Validates the THP and compaction tuner."""

    def test_thp_tune_binary(self):
        self.assertTrue(os.path.isfile(_THP_TUNE), f"Missing {_THP_TUNE}")
        self.assertTrue(os.access(_THP_TUNE, os.X_OK), f"Not executable {_THP_TUNE}")

        res = subprocess.run(
            [sys.executable, _THP_TUNE, "--dry-run", "--apply", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        data = json.loads(res.stdout)
        self.assertEqual(data.get("status"), "success")
        self.assertTrue(data.get("dry_run"))

        knobs = data.get("knobs", {})
        self.assertEqual(knobs.get("enabled", {}).get("target"), "madvise")
        self.assertEqual(knobs.get("defrag", {}).get("target"), "defer+madvise")
        self.assertEqual(knobs.get("compaction_proactiveness", {}).get("target"), "20")


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestThpCompaction)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
