#!/usr/bin/env python3
"""Every Python heredoc left in automation/98-drift-checks.sh has a mutation verdict in the audit table."""
import re, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GATE = REPO / "automation" / "98-drift-checks.sh"
AUDIT = REPO / "docs" / "design" / "audits" / "gate-heredocs-2391.md"


class AuditTable(unittest.TestCase):
    def test_every_remaining_heredoc_has_a_verdict(self):
        heredocs = re.findall(r"<<'?PY'?", GATE.read_text())
        self.assertTrue(AUDIT.is_file(), "audit table missing")
        txt = AUDIT.read_text()
        rows = re.findall(r"(?m)^\|\s*(check_\w+)\s*\|[^|]*\|\s*(RED-CONFIRMED|UN-FAILABLE[^|]*)\s*\|", txt)
        self.assertEqual(len(rows), len(heredocs), f"{len(heredocs)} heredocs, {len(rows)} verdict rows")


if __name__ == "__main__":
    unittest.main()
