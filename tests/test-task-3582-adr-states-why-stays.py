#!/usr/bin/env python3
"""task 3582: ADR-0005 must state that M: stays NTFS and why (replaces the
'missed opportunity' note)."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ADR = ROOT / "usr/share/doc/mios/adr/0005-sovereign-run-off-m-drive.md"


def check(text):
    """Return a list of problems with the ADR text."""
    bad = []
    if "ReFS" not in text:
        bad.append("ReFS not mentioned")
    if not re.search(r"M:\s+stays\s+NTFS", text):
        bad.append("no 'M: stays NTFS' statement")
    if "metadata" not in text:
        bad.append("WSL metadata-option reason missing")
    if re.search(r"forgoes ReFS", text):
        bad.append("old 'missed opportunity' wording still present")
    return bad


class Adr0005(unittest.TestCase):
    def test_adr_states_ntfs_and_why(self):
        self.assertEqual(check(ADR.read_text(encoding="utf-8")), [])

    def test_negative_old_note_rejected(self):
        old = "- M: is NTFS, not a ReFS Dev Drive — forgoes ReFS block-cloning."
        self.assertTrue(check(old))

    def test_negative_missing_reason_rejected(self):
        self.assertIn("WSL metadata-option reason missing", check("M: stays NTFS ReFS"))


if __name__ == "__main__":
    unittest.main()
