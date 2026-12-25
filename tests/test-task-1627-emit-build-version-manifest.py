#!/usr/bin/env python3
"""miosd capture-quadlet-digests, which nothing but this test calls."""
import os, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class T(unittest.TestCase):
    def test_capture_no_subjects(self):
        with tempfile.TemporaryDirectory() as d:
            r = subprocess.run(["bash", str(ROOT / "tools/lib/native.sh"), "miosd", "capture-quadlet-digests", "--dir", d],
                               capture_output=True, text=True, env=dict(os.environ, MIOS_VERSION_MANIFEST=d + "/v.tsv"))
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        self.assertEqual(r.returncode, 125, r.stderr)


if __name__ == "__main__":
    unittest.main()
