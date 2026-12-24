#!/usr/bin/env python3
# AI-hint: The retired Jules CLI is absent from the agent catalog, generated projections, and CLI selectors.
"""Jules must not remain in SSOT selectors or generated projections."""

from __future__ import annotations

import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOKEN = re.compile(r"\bjules\b", re.I)
SURFACES = [
    "usr/share/mios/mios.toml",
    "usr/share/mios/names.generated.txt",
    "automation/lib/globals.sh",
    "automation/lib/globals.ps1",
    "tools/native/mios-agent-relay/src/front/argv.rs",
    "usr/libexec/mios/mios-dev-agents",
    "usr/libexec/mios/mios-workspace-guard",
    "usr/share/mios/configurator/mios.html",
    "usr/share/mios/tmux/mios-theme.tmux.conf",
    "usr/share/mios/reference/env-baseline.txt",
    "usr/share/mios/reference/namespace-census.tsv",
    "tests/golden/userenv-projection.snap",
    "tests/test-mcp.py",
    "tests/test-ide-agents.py",
]


def references(text):
    return [m.group(0) for m in TOKEN.finditer(text)]


class RetiredJules(unittest.TestCase):
    def test_ssot_catalog_has_no_jules_row(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        names = [row.get("name") for row in data["agent_cli"]["tools"]]
        self.assertNotIn("jules", names)
        self.assertTrue(names, "agent CLI catalog must stay non-empty")

    def test_generated_and_selector_surfaces_have_no_jules(self):
        missing = [rel for rel in SURFACES if not (ROOT / rel).is_file()]
        self.assertEqual(missing, [])
        found = {}
        for rel in SURFACES:
            text = (ROOT / rel).read_text(encoding="utf-8", errors="replace")
            if rel.endswith("mios.toml"):
                data = tomllib.loads(text)
                text = repr(data.get("agent_cli")) + repr(data.get("ide"))
            hits = references(text)
            if hits:
                found[rel] = hits
        self.assertEqual(found, {})

    def test_negative_planted_selector_is_detected(self):
        planted = 'launch_template = "jules remote new --repo {repo}"'
        self.assertEqual(references(planted), ["jules"])
        self.assertEqual(references("claude -p {task}"), [])


if __name__ == "__main__":
    unittest.main()
