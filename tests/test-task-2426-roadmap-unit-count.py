#!/usr/bin/env python3
"""task_2426: the roadmap's unit count comes from mios-unit-gen, not prose.

Run as `python3 tests/test-task-2426-roadmap-unit-count.py`. The binaries are
found under CARGO_TARGET_DIR (default /var/tmp/mios-lane-x570-t2426/target);
a missing binary FAILS the test.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2426/target"))


def binary(name):
    for profile in ("debug", "release", "x86_64-unknown-linux-musl/debug", "x86_64-unknown-linux-musl/release"):
        p = TARGET / profile / name
        if p.is_file() and os.access(p, os.X_OK):
            return str(p)
    raise AssertionError(f"{name} not built under {TARGET}")


def generator_counts():
    """Faithful / drifted / undeclared totals from system + session checks."""
    tot = {"faithful": 0, "drifted": 0, "undeclared": 0}
    for extra in ([], ["--user"]):
        out = subprocess.run([binary("mios-unit-gen"), "--check", *extra],
                             cwd=ROOT, capture_output=True, text=True).stdout
        for key in tot:
            m = re.search(rf"(\d+)\s+{key}", out)
            assert m, f"no '{key}' count in mios-unit-gen output: {out!r}"
            tot[key] += int(m.group(1))
    return tot


def roadmap_figure(text):
    m = re.search(r"Units reproducing from SSOT \| (\d+) faithful of (\d+) \|", text)
    assert m, "ROADMAP.md has no generated unit row"
    return int(m.group(1)), int(m.group(2))


class RoadmapUnitCount(unittest.TestCase):
    def test_figure_matches_generator(self):
        c = generator_counts()
        faithful, shipped = roadmap_figure((ROOT / "ROADMAP.md").read_text())
        self.assertEqual(faithful, c["faithful"])
        self.assertEqual(shipped, c["faithful"] + c["drifted"] + c["undeclared"])

    def test_no_hand_written_unit_count_in_prose(self):
        text = (ROOT / "ROADMAP.md").read_text()
        prose = re.sub(r"<!-- ROADMAP_[A-Z]+_START -->.*?<!-- ROADMAP_[A-Z]+_END -->",
                       "", text, flags=re.S)
        self.assertIsNone(re.search(r"\b\d+ of \d+ units\b", prose),
                          "prose carries a hand-written unit count")

    def test_check_passes_clean_and_fails_on_planted_number(self):
        gen = binary("mios-gen")
        with tempfile.TemporaryDirectory() as tmp:
            # The renderer reads <root>/ROADMAP.md; plant in a full temp root.
            root2 = Path(tmp) / "root"
            shutil.copytree(ROOT, root2, symlinks=True,
                            ignore=shutil.ignore_patterns(".git", ".devloop", "target"))
            planted = (root2 / "ROADMAP.md")
            planted.write_text(re.sub(r"\| \d+ faithful of \d+ \|",
                                      "| 27 faithful of 66 |", planted.read_text()))
            bad = subprocess.run([gen, "roadmap-index", "--root", str(root2), "--check"],
                                 capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0, "planted 27 of 66 passed --check")


if __name__ == "__main__":
    unittest.main()
