#!/usr/bin/env python3
# AI-hint: task_2167 -- the golden master of the full 98-drift-checks.sh output exists, matches a fresh run over an empty root, and a dropped or reworded line is caught.
# AI-related: automation/98-drift-checks.sh, src/mios-rs/miosd/tests/golden_drift.rs, src/mios-rs/miosd/tests/golden/drift-checks-empty-root.txt
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "98-drift-checks.sh"
GOLDEN = ROOT / "src/mios-rs/miosd/tests/golden/drift-checks-empty-root.txt"
HARNESS = ROOT / "src/mios-rs/miosd/tests/golden_drift.rs"


def normalize(raw: str, root: str) -> str:
    raw = raw.replace(str(SCRIPT), "<SCRIPT>").replace(root, "<ROOT>")
    return re.sub(r": line \d+:", ":", raw)


def capture() -> str:
    with tempfile.TemporaryDirectory(prefix="mios-golden-") as tmp:
        root = os.path.realpath(tmp)
        env = {k: v for k, v in os.environ.items()
               if k not in ("MIOS_TOML_ROOT", "MIOS_DRIFT_CHECK_SOFT")}
        env.update(MIOS_DRIFT_CHECK_ROOT=root, LC_ALL="C")
        p = subprocess.run(["bash", str(SCRIPT)], cwd=root, env=env,
                           capture_output=True, text=True, timeout=600)
        return (normalize(p.stdout, root) + "---- stderr ----\n"
                + normalize(p.stderr, root) + f"---- exit {p.returncode} ----\n")


class GoldenDriftMaster(unittest.TestCase):
    def test_golden_and_harness_exist(self):
        self.assertTrue(GOLDEN.is_file(), "golden master missing")
        self.assertTrue(HARNESS.is_file(), "cargo harness missing")
        h = HARNESS.read_text()
        self.assertIn("UPDATE_GOLDENFILES", h)
        self.assertIn("drift-checks-empty-root.txt", h)

    def test_golden_is_path_free_and_complete(self):
        g = GOLDEN.read_text()
        self.assertNotIn(str(ROOT), g)
        self.assertNotIn("/var/tmp", g)
        self.assertNotRegex(g, r": line \d+:")
        self.assertIn("---- exit 1 ----", g)
        self.assertGreater(g.count("[98-drift-checks] VIOLATION"), 20)

    def test_fresh_run_matches_golden(self):
        self.assertEqual(capture(), GOLDEN.read_text())

    def test_dropped_or_reworded_line_is_detected(self):
        g = GOLDEN.read_text()
        lines = g.splitlines(keepends=True)
        self.assertNotEqual("".join(lines[:5] + lines[6:]), g)
        self.assertNotEqual(g.replace("VIOLATION", "violation", 1), g)


if __name__ == "__main__":
    unittest.main()
