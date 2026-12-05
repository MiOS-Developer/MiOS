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
        # Open WebUI's tool walks the formats of [verbs.fetch_page], lightest first; agent-pipe runs the verb's command
        # (mios-wf-owui-launch: the container itself runs nothing).
        import tomllib
        src = (ROOT / "usr/share/mios/owui/tools/mios_verbs.py").read_text(encoding="utf-8")
        self.assertIn("async def fetch_page(", src)
        self.assertIn('("text", "index-md", "article-md", "stealth-md")', src)
        self.assertNotIn("mios-web-extract", src)
        cmd = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["verbs"]["fetch_page"]["cmd"]
        for program in ("mios-web-extract", "mios-crawl --json", "mios-crawl --camoufox --json", "mios-firecrawl"):
            self.assertIn(program, cmd)


class MultiTurnContextBudget24kTests(unittest.TestCase):
    def test_five_turn_tool_loop_never_overflows_24k_nctx(self) -> None:
        import mios_tokenize
        from mios_pipe.routing import vision_context as vc
        from mios_pipe.routing import vision

        # Build a realistic 38-tool OWUI-shaped schema (~14k tokens uncompacted)
        tools = []
        for i in range(38):
            tools.append({
                "type": "function",
                "function": {
                    "name": f"mios_tool_{i}",
                    "description": f"Execute MiOS action {i}. " + ("Detailed usage guidance. " * 25),
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "target": {"type": "string", "description": "Long parameter documentation " * 20},
                            "options": {"type": "string", "description": "Extra options documentation " * 20},
                        },
                        "required": ["target"],
                    },
                },
            })

        # 5-turn conversation with an 8-step tool loop in Turn 3 + huge tool outputs
        msgs = [{"role": "system", "content": "You are MiOS AI. " + ("System rules. " * 250)}]
        msgs.append({"role": "user", "content": "Turn 1: how are you?"})
        msgs.append({"role": "assistant", "content": "I am MiOS AI, running locally."})
        msgs.append({"role": "user", "content": "Turn 2: what are you and your tasks?"})
        msgs.append({"role": "assistant", "content": "I am MiOS, an Apache-2.0 local agentic AI OS."})
        msgs.append({"role": "user", "content": "Turn 3: launch a web browser"})
        for step in range(8):
            cid = f"t3_call_{step}"
            msgs.append({
                "role": "assistant",
                "content": "",
                "tool_calls": [{"id": cid, "type": "function", "function": {
                    "name": f"mios_tool_{step}",
                    "arguments": '{"target": "' + ("arg_payload_" * 40) + '"}',
                }}],
            })
            msgs.append({
                "role": "tool",
                "tool_call_id": cid,
                "name": f"mios_tool_{step}",
                "content": f"Step {step} output: " + ("stdout_line " * 300),
            })
        msgs.append({"role": "assistant", "content": "Browser launched on desktop."})
        msgs.append({"role": "user", "content": "Turn 4: open notepad and type a secret message"})
        msgs.append({"role": "assistant", "content": "Notepad opened and message typed."})
        msgs.append({"role": "user", "content": "Turn 5: search the web and write a python snippet"})

        req = {"messages": msgs, "tools": tools, "max_tokens": 2048}

        # Negative control: raw request blows past 24,576 n_ctx
        raw_est = vc._estimate_request_tokens(req["messages"], req["tools"])
        self.assertGreater(raw_est, 24576, f"expected overflow >24576, got {raw_est}")

        # Positive control: pruned request strictly fits prompt_tokens + max_tokens <= 24576 - 1024
        pruned = vc._prune_request_to_context_budget(req, max_ctx=24576)
        pruned_est = vc._estimate_request_tokens(pruned["messages"], pruned.get("tools"))
        self.assertLessEqual(
            pruned_est + pruned["max_tokens"],
            24576 - 1024,
            f"est={pruned_est} + max_tokens={pruned['max_tokens']} exceeded 24576 - 1024",
        )
        self.assertEqual(len(pruned.get("tools") or []), 38, "proactive schema compaction should keep all 38 tools")
        self.assertTrue(
            any(m.get("role") == "user" and "Turn 5" in str(m.get("content") or "") for m in pruned["messages"]),
            "latest Turn 5 user prompt must survive pruning",
        )
        # Prior Turn 3 8-step tool messages should be collapsed cleanly
        tool_msgs = [m for m in pruned["messages"] if m.get("role") == "tool"]
        self.assertEqual(len(tool_msgs), 0, "stale prior-turn tool traces should be collapsed")
        # Identity hardening check on _CLIENT_TOOLS_IDENTITY
        self.assertIn("IBM", vision._CLIENT_TOOLS_IDENTITY)
        self.assertIn("Notepad", vision._CLIENT_TOOLS_IDENTITY)

    def test_parse_overflow_and_tool_calls_token_counting(self) -> None:
        import mios_tokenize
        from mios_pipe.routing import vision_context as vc

        ov = vc.parse_ctx_overflow_error(
            "error: request (25892 tokens) exceeds the available context size (24576 tokens)"
        )
        self.assertEqual(ov, (25892, 24576))
        self.assertIsNone(vc.parse_ctx_overflow_error("unrelated bad request"))

        vc._BACKEND_CTX_CACHE.clear()
        vc.record_backend_ctx("http://127.0.0.1:8520/v1", 24576)
        self.assertEqual(vc.effective_tool_ctx("http://127.0.0.1:8520/v1"), 24576)

        m_plain = [{"role": "assistant", "content": "hi"}]
        m_tc = [{"role": "assistant", "content": "hi", "tool_calls": [
            {"id": "1", "function": {"name": "web_search", "arguments": '{"query": "' + ("a" * 400) + '"}'}}
        ]}]
        self.assertGreater(mios_tokenize.count_messages(m_tc), mios_tokenize.count_messages(m_plain) + 80)


if __name__ == "__main__":
    unittest.main()
