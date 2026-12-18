#!/usr/bin/env python3
"""task_2270: reading material must not describe a removed component.

The gate reads [docs.removed_components] from usr/share/mios/mios.toml: a line
naming a removed component must carry a retirement marker or live in an
allowlisted path (with a reason). Run: python3 tests/test-task-2270-*.py
"""
import re
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CFG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
SECTION = CFG.get("docs", {}).get("removed_components", {})


def scan(root, section):
    """Return 'path:line: text' for every unmarked mention of a removed component."""
    allow = section.get("allow", {})
    markers = [m.lower() for m in section.get("markers", [])]
    comps = [(c["name"], re.compile(c["pattern"])) for c in section.get("component", [])]
    hits = []
    for entry in section.get("scan", []):
        base = root / entry
        files = [base] if base.is_file() else sorted(base.rglob("*.md")) if base.is_dir() else []
        for f in files:
            rel = f.relative_to(root).as_posix()
            if any(rel == a or rel.startswith(a + "/") for a in allow):
                continue
            lines = f.read_text(encoding="utf-8", errors="replace").splitlines()
            for n, line in enumerate(lines, 1):
                # a retirement marker within 3 lines (same wrapped sentence/paragraph) clears the mention
                near = " ".join(lines[max(0, n - 4):n + 3]).lower()
                if any(rx.search(line) for _, rx in comps) and not any(m in near for m in markers):
                    hits.append(f"{rel}:{n}: {line.strip()[:120]}")
    return hits


class RemovedComponentGate(unittest.TestCase):
    def test_ssot_declares_gate(self):
        self.assertTrue(SECTION.get("component"), "[docs.removed_components] missing")
        for path, why in SECTION["allow"].items():
            self.assertTrue(why.strip(), f"allowlist entry {path} has no reason")
            self.assertTrue((ROOT / path).exists(), f"allowlist entry {path} does not exist")

    def test_repo_reading_material_is_clean(self):
        hits = scan(ROOT, SECTION)
        self.assertEqual(hits, [], "docs name a removed component:\n" + "\n".join(hits))

    def test_negative_stale_line_is_flagged(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "README.md").write_text("Models are served by Ollama on localhost:11434.\n")
            self.assertEqual(len(scan(root, {**SECTION, "scan": ["README.md"], "allow": {}})), 1)

    def test_negative_marked_and_allowlisted_lines_pass(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "README.md").write_text("Ollama is retired; only API-compat remains.\n")
            (root / "hist.md").write_text("Run ollama pull.\n")
            sec = {**SECTION, "scan": ["README.md", "hist.md"], "allow": {"hist.md": "history"}}
            self.assertEqual(scan(root, sec), [])


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=1) or 0)
