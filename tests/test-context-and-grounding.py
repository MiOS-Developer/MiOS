#!/usr/bin/env python3
# AI-hint: Two-sided regression tests for agent-pipe tool-output capping, safe compaction retention, Open WebUI context-compaction task detection, and fetch_page 3-tier scraper fallback.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat_history.py, usr/lib/mios/agent-pipe/mios_pipe/routing/owui.py, usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, usr/share/mios/owui/tools/mios_verbs.py
"""Regression tests for context compaction, tool output capping, and scraper fallback."""
from __future__ import annotations

import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
sys.path.insert(0, str(ROOT / "usr/lib/mios"))

from mios_pipe.routing.chat_history import _cap_tool_outputs, _safe_keep_recent
from mios_pipe.routing.owui import is_owui_task_prompt


class ToolOutputCappingTests(unittest.TestCase):
    def test_caps_oversized_tool_payload_and_preserves_head_and_tail(self) -> None:
        huge = "HEAD_MARKER_" + ("X" * 50000) + "_TAIL_MARKER"
        msgs = [
            {"role": "user", "content": "summarize the article"},
            {"role": "tool", "tool_call_id": "call_1", "content": huge},
        ]
        capped = _cap_tool_outputs(msgs, max_chars=8000)
        self.assertEqual(len(capped), 2)
        out = capped[1]["content"]
        self.assertLessEqual(len(out), 8200)
        self.assertIn("HEAD_MARKER_", out)
        self.assertIn("_TAIL_MARKER", out)
        self.assertIn("truncated", out.lower())
        # Input list must not be mutated in place
        self.assertEqual(len(msgs[1]["content"]), len(huge))

    def test_negative_short_tool_and_non_tool_untouched(self) -> None:
        long_user = "U" * 20000
        short_tool = '{"ok": true, "items": [1, 2, 3]}'
        msgs = [
            {"role": "user", "content": long_user},
            {"role": "tool", "tool_call_id": "call_2", "content": short_tool},
        ]
        capped = _cap_tool_outputs(msgs, max_chars=8000)
        self.assertEqual(capped[0]["content"], long_user)
        self.assertEqual(capped[1]["content"], short_tool)


class SafeKeepRecentTests(unittest.TestCase):
    def test_never_evicts_latest_user_turn_behind_tool_messages(self) -> None:
        msgs = [
            {"role": "user", "content": "turn 1"},
            {"role": "assistant", "content": "reply 1"},
            {"role": "user", "content": "turn 2 latest"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "1"}]},
            {"role": "tool", "tool_call_id": "1", "content": "res1"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "2"}]},
            {"role": "tool", "tool_call_id": "2", "content": "res2"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "3"}]},
            {"role": "tool", "tool_call_id": "3", "content": "res3"},
        ]
        keep = _safe_keep_recent(msgs, min_keep=4)
        # Latest user message is at index 2, so keep must include index 2..end (7 msgs)
        self.assertGreaterEqual(keep, 7)
        retained = msgs[-keep:]
        self.assertTrue(any(m.get("content") == "turn 2 latest" for m in retained))

    def test_negative_single_turn_retains_all(self) -> None:
        msgs = [{"role": "user", "content": "only turn"}]
        keep = _safe_keep_recent(msgs, min_keep=4)
        self.assertGreaterEqual(keep, len(msgs))
        self.assertEqual(msgs[-keep:], msgs)


class OwuiCompactionTaskDetectionTests(unittest.TestCase):
    def test_detects_owui_context_compaction_prompt(self) -> None:
        prompt = (
            "Summarize the conversation history into a concise checkpoint so "
            "the assistant can continue seamlessly."
        )
        self.assertTrue(is_owui_task_prompt(prompt))

    def test_negative_normal_user_prompt_not_misclassified(self) -> None:
        self.assertFalse(is_owui_task_prompt("hey hey :) what's new in the world today?"))
        self.assertFalse(is_owui_task_prompt("Search the web for today's top news headlines"))


class FetchPageThreeTierCascadeTests(unittest.TestCase):
    def test_fetch_page_cascades_web_extract_crawl4ai_and_firecrawl(self) -> None:
        src = (ROOT / "usr/share/mios/owui/tools/mios_verbs.py").read_text(encoding="utf-8")
        self.assertIn("async def fetch_page(", src)
        self.assertIn("mios-web-extract", src)
        self.assertIn("mios-crawl --json", src)
        self.assertIn("mios-firecrawl --json", src)


if __name__ == "__main__":
    unittest.main()
