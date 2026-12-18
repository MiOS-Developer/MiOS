#!/usr/bin/env python3
# AI-hint: task_3574 -- composefs seal script is gone; backend decision lives in the SSOT.
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def load(text=None):
    return tomllib.loads(text if text is not None else TOML.read_text())


def violations(ssot, root=ROOT):
    """Return the reasons the composefs decision is not honoured."""
    out = []
    cf = ssot.get("security", {}).get("composefs", {})
    if cf.get("backend") != "ostree":
        out.append("backend is not ostree")
    blockers = " ".join(cf.get("blockers", []))
    if "2540" not in blockers or "boot counting" not in blockers:
        out.append("blockers omit #2540 or boot counting")
    if (root / "automation/93-composefs-seal.sh").exists():
        out.append("93-composefs-seal.sh still shipped")
    for p in ssot.get("build", {}).get("phases", {}).get("list", []):
        if "composefs-seal" in p.get("script", ""):
            out.append("phase registry still lists the seal script")
    if not (root / "automation/77-composefs-verity.sh").exists():
        out.append("77-composefs-verity.sh missing")
    return out


class Task3574(unittest.TestCase):
    def test_real_tree_clean(self):
        self.assertEqual(violations(load()), [])

    def test_negative_wrong_backend(self):
        t = TOML.read_text().replace('backend = "ostree"', 'backend = "composefs"', 1)
        self.assertIn("backend is not ostree", violations(load(t)))

    def test_negative_missing_blockers(self):
        t = re.sub(r'blockers = \[.*\]', 'blockers = []', TOML.read_text(), count=1)
        self.assertIn("blockers omit #2540 or boot counting", violations(load(t)))

    def test_negative_seal_in_registry(self):
        t = TOML.read_text().replace(
            '  { ordinal = "94", name = "cleanup"',
            '  { ordinal = "93", name = "composefs-seal", script = "93-composefs-seal.sh" },\n'
            '  { ordinal = "94", name = "cleanup"', 1)
        self.assertIn("phase registry still lists the seal script", violations(load(t)))


if __name__ == "__main__":
    unittest.main()
