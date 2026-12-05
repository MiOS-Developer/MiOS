#!/usr/bin/env python3
# AI-hint: Hermetic proof of the owner's answer of 5 December 02:00: the Camoufox fetch stays an option of fetch_page, as [verbs.fetch_page] format stealth-md, which Open WebUI's tool reaches last or on request.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/owui/tools/mios_verbs.py, usr/libexec/mios/mios-crawl, usr/lib/mios/agent-pipe/mios_template.py
"""WHEN a page answers the lighter fetches with nothing or a bot check, or the model asks for the stealth fetch,
THE SYSTEM SHALL fetch it through Camoufox (mios-crawl --camoufox). Nothing live is reached: _run is a stand-in."""
from __future__ import annotations

import asyncio
import importlib.machinery
import importlib.util
import json
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ARTICLE = "A real article. " * 40


def tool_module():
    loader = importlib.machinery.SourceFileLoader("mios_verbs_camoufox", str(ROOT / "usr/share/mios/owui/tools/mios_verbs.py"))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


class Recorder:
    def __init__(self, answers):
        self.formats, self.answers = [], answers

    async def __call__(self, verb, args, user, metadata, chat_id=None):
        self.formats.append(args["format"])
        text = self.answers.get(args["format"], "")
        return {"success": True, "output": json.dumps({"success": True, "markdown": text, "engine": args["format"]}),
                "stderr": ""}


class CamoufoxStaysAnOption(unittest.TestCase):
    def fetch(self, answers, **kw):
        tools = tool_module().Tools()
        tools._run = Recorder(answers)
        out = json.loads(asyncio.run(tools.fetch_page("https://example.test/a", **kw)))
        return out, tools._run.formats

    def test_the_verb_has_the_stealth_format_through_camoufox(self):
        sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
        import mios_template
        verb = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["verbs"]["fetch_page"]
        self.assertIn("stealth-md", verb["params"]["format"]["enum"])
        line = mios_template.compile_template(verb["cmd"]).render("fetch_page", {"url": "https://example.test/a",
                                                                                 "format": "stealth-md"})
        self.assertIn("elif [ stealth-md = 'stealth-md' ]; then mios-crawl --camoufox --json", line)

    def test_a_page_the_others_cannot_read_is_fetched_through_camoufox_last(self):
        out, formats = self.fetch({"stealth-md": ARTICLE})
        self.assertEqual(formats, ["text", "index-md", "article-md", "stealth-md"])
        self.assertTrue(out["success"])
        self.assertEqual(out["engine"], "stealth-md")

    def test_a_readable_page_never_waits_for_camoufox(self):
        _out, formats = self.fetch({"text": ARTICLE})
        self.assertEqual(formats, ["text"])

    def test_the_model_may_ask_for_camoufox_at_once(self):
        out, formats = self.fetch({"stealth-md": ARTICLE}, stealth=True)
        self.assertEqual(formats, ["stealth-md"])
        self.assertTrue(out["success"])


if __name__ == "__main__":
    unittest.main()
