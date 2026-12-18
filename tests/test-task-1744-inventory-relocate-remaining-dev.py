#!/usr/bin/env python3
"""task 1744: dev-only scratch scripts live under tools/dev/ and are classified in mios.toml."""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NAMES = ["ascii-sweep", "journal-sync", "refresh-env"]


def load():
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def stale_refs(text, names):
    """Return names still referenced by their old tools/<name>.py path."""
    return [n for n in names if re.search(r"tools/" + re.escape(n) + r"\.py", text)]


class Relocation(unittest.TestCase):
    def test_classified_with_evidence(self):
        cls = load()["tools"]["classification"]
        paths = {e["path"]: e["evidence"] for e in cls["dev_only"]}
        for n in NAMES:
            self.assertTrue(paths.get(f"tools/dev/{n}.py"), n)

    def test_files_moved(self):
        for n in NAMES:
            if n == "ascii-sweep":  # task 1009 ported it to tools/native/mios-ascii-sweep
                self.assertTrue((ROOT / "tools/native/mios-ascii-sweep/src/main.rs").is_file(), n)
            else:
                self.assertTrue((ROOT / f"tools/dev/{n}.py").is_file(), n)
            self.assertFalse((ROOT / f"tools/{n}.py").exists(), n)

    def test_no_stale_references(self):
        files = ["automation/ai-bootstrap.sh", "tests/drift-gate-negatives.sh",
                 "usr/share/mios/mios.toml", "usr/share/mios/reference/python-untested-baseline.txt"]
        for f in files:
            text = (ROOT / f).read_text(encoding="utf-8")
            self.assertEqual(stale_refs(text, NAMES), [], f)

    def test_retired_stay_gone(self):
        for r in load()["tools"]["classification"]["retired"]:
            self.assertFalse((ROOT / r).exists(), r)


class Negative(unittest.TestCase):
    def test_detector_flags_old_path(self):
        self.assertEqual(stale_refs("python3 tools/journal-sync.py", NAMES), ["journal-sync"])

    def test_detector_ignores_dev_path(self):
        self.assertEqual(stale_refs("python3 tools/dev/journal-sync.py", NAMES), [])


if __name__ == "__main__":
    sys.exit(unittest.main())
