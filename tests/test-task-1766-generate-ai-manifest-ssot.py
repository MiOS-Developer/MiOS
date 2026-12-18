#!/usr/bin/env python3
# AI-hint: Task 1766 -- the AGNTCY manifest is a pydantic AiManifest projected from mios.toml [agntcy].
"""Verifies mios_pipe.lifecycle.manifest.AiManifest / build_ai_manifest."""
import os
import pathlib
import sys
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr" / "lib" / "mios" / "agent-pipe"))
from mios_pipe.lifecycle import manifest as M  # noqa: E402

CARD = {"name": "MiOS", "description": "d", "version": "1.2.3",
        "provider": {"url": "https://x"},
        "capabilities": {"streaming": True, "pushNotifications": False},
        "x-mios": {"contextSharing": True},
        "skills": [{"id": "s1", "name": "S1", "description": "sd", "tags": ["t"],
                    "inputModes": ["text"], "outputModes": ["text"]}]}
VERBS = {"a": {"section": "X", "desc": "da", "tier": "common"},
         "b": {"section": "X", "desc": "db", "tier": "rare"}}
KW = dict(base="http://localhost:1", mcp_port=2, a2a_version="1.0")


def build(cfg):
    return M.build_ai_manifest(CARD, VERBS, 3, cfg, **KW)


class AiManifestTest(unittest.TestCase):
    def setUp(self):
        for k in ("MIOS_AGNTCY_AGENT_ID", "MIOS_AGNTCY_LICENSE"):
            os.environ.pop(k, None)
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            self.cfg = tomllib.load(fh).get("agntcy")

    def test_toml_section_projects_into_manifest(self):
        self.assertIsInstance(self.cfg, dict)
        d = build(self.cfg).served()
        self.assertEqual(d["vendor"], self.cfg["vendor"])
        self.assertEqual(d["license"], self.cfg["license"])
        self.assertEqual(d["id"], self.cfg["agent_id"])
        self.assertEqual(d["oasf_version"], self.cfg["oasf_version"])
        self.assertIn(self.cfg["oasf_version"], d["$schema"])
        self.assertEqual(d["protocols"][1]["version"], self.cfg["mcp_protocol_version"])
        self.assertEqual(d["name"], "MiOS")
        self.assertEqual([r["name"] for r in d["resources"]], ["a"])  # rare skipped
        self.assertEqual(d["x-mios"]["verb_catalog_size"], 2)
        self.assertEqual(d["x-mios"]["agents_in_registry"], 3)

    def test_degrade_open_is_byte_identical(self):
        full = build(self.cfg).served()
        for missing in (None, {}, "garbage"):
            self.assertEqual(build(missing).served(), full)
        self.assertEqual(list(full)[:3], ["$schema", "oasf_version", "id"])

    def test_negative_cfg_changes_output(self):
        d = build({"vendor": "Other", "license": "Apache-2.0"}).served()
        self.assertEqual((d["vendor"], d["license"]), ("Other", "Apache-2.0"))
        os.environ["MIOS_AGNTCY_LICENSE"] = "GPL"
        try:
            self.assertEqual(build(self.cfg).served()["license"], "GPL")
        finally:
            os.environ.pop("MIOS_AGNTCY_LICENSE")

    def test_model_rejects_missing_field(self):
        with self.assertRaises(Exception):
            M.AiManifest.model_validate({"oasf_version": "0.7.0"})



class A2aWiringTest(unittest.TestCase):
    """federation/a2a.py serves the model, not a parallel hand-built dict."""
    SRC = (ROOT / "usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py").read_text()

    def body(self):
        a = self.SRC.index("def _build_agntcy_manifest")
        return self.SRC[a:self.SRC.index("async def a2a_skill_directory_logic")]

    def test_served_through_model(self):
        b = self.body()
        self.assertIn("build_ai_manifest(", b)
        self.assertIn('_toml_section("agntcy")', b)
        self.assertIn(".served()", b)

    def test_no_hardcoded_identity_literals(self):
        b = self.body()
        for lit in ('"vendor": "MiOS"', '"2025-06-18"', "agent.mios.local-mios"):
            self.assertNotIn(lit, b)

if __name__ == "__main__":
    unittest.main()
