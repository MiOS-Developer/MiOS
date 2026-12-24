# AI-hint: Regression suite for the ONE MiOS tool catalogue: every agent-pipe entry (native loop, Hermes TUI / Open WebUI client-tools turns) gets the full SSOT catalogue and the shared grounding, desktop/app/file intents route to a tool lane, refusal-type answers are caught, and the computer-use approval gate and unavailable reasons hold.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, /usr/lib/mios/agent-pipe/test_mios_tool_catalogue.py, mios_pipe/routing/vision.py, mios_pipe/routing/native_loop.py, mios_pipe/routing/chat.py, mios_pipe/routing/toolsurface.py, mios_dispatch.py, usr/share/mios/mios.toml, usr/share/mios/ai/tool-grounding.md
# AI-functions: TestToolCatalogue

import asyncio
import contextvars
import json
import os
import shlex
import sys
import tomllib
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
VENDOR_TOML = os.path.join(REPO, "usr", "share", "mios", "mios.toml")
os.environ.setdefault("MIOS_TOML", VENDOR_TOML)
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.abspath(os.path.join(HERE, "..")))


def _install_stubs():
    """fastapi stand-ins so the routing modules import on a bare checkout."""
    for name in ("websockets", "uvicorn"):
        sys.modules.setdefault(name, mock.MagicMock(name=name))
    if "fastapi" in sys.modules and hasattr(sys.modules["fastapi"], "responses"):
        return

    class _Resp:
        def __init__(self, content=None, status_code=200, media_type=None, *a, **k):
            self.content = content
            self.status_code = k.get("status_code", status_code)
            self.media_type = media_type
            self.body = json.dumps(content).encode() if isinstance(content, (dict, list)) else b""

    class _App:
        def __getattr__(self, _attr):
            return lambda *a, **k: (lambda fn=None: fn if fn is not None else (lambda f: f))

    fastapi = types.ModuleType("fastapi")
    fastapi.__path__ = []
    fastapi.FastAPI = lambda *a, **k: _App()
    fastapi.APIRouter = lambda *a, **k: _App()
    fastapi.Request = object
    fastapi.WebSocket = object
    fastapi.BackgroundTasks = object
    responses = types.ModuleType("fastapi.responses")
    responses.JSONResponse = type("JSONResponse", (_Resp,), {})
    responses.StreamingResponse = type("StreamingResponse", (_Resp,), {})
    for _c in ("HTMLResponse", "RedirectResponse", "Response", "PlainTextResponse"):
        setattr(responses, _c, type(_c, (_Resp,), {}))
    fastapi.responses = responses
    sys.modules["fastapi"] = fastapi
    sys.modules["fastapi.responses"] = responses


_install_stubs()

from mios_pipe.routing import toolcatalogue as tc  # noqa: E402

with open(VENDOR_TOML, "rb") as _fh:
    VENDOR = tomllib.load(_fh)
VERBS = VENDOR["verbs"]
MODEL_TO_VERB = {str(c.get("model_name")): k for k, c in VERBS.items()
                 if isinstance(c, dict) and c.get("model_name")}


def _resolve(name):
    return name if name in VERBS else MODEL_TO_VERB.get(name, name)


def _pin_vendor_ssot():
    """Read the VENDOR SSOT only, so host drop-ins never change the verdict."""
    tc._ai_section = lambda name: VENDOR.get(name) or {}
    tc.reload()


_pin_vendor_ssot()

# The exact tool names the MiOS-Hermes TUI sends (captured from a live request).
HERMES_TUI_TOOLS = [
    "browser_back", "browser_cdp", "browser_click", "browser_console", "browser_dialog",
    "browser_get_images", "browser_navigate", "browser_press", "browser_scroll",
    "browser_snapshot", "browser_type", "browser_vision", "clarify", "cronjob",
    "delegate_task", "execute_code", "memory", "patch", "process", "read_file",
    "search_files", "session_search", "skill_manage", "skill_view", "skills_list",
    "terminal", "todo", "vision_analyze", "web_extract", "web_search", "write_file"]
# Open WebUI: the MiOS Verbs tool plus its builtin/native tools.
OWUI_TOOLS = [
    "everything_search", "web_search", "fs_search", "launch_app", "mios_find", "mios_apps",
    "system_status", "service_status", "service_restart", "process_list", "container_status",
    "container_restart", "open_app", "focus_window", "move_window", "close_window",
    "list_windows", "screen_layout", "open_url", "search_memories", "run_command",
    "list_files", "read_file", "write_file", "cu_window_list", "cu_screenshot"]
# The capability denials MiOS AI gave the operator in the Hermes TUI.
OPERATOR_REFUSALS = [
    "I'm sorry, but I don't have the ability to open or write directly to files on your "
    "desktop (or any other user-specific filesystem).",
    "I can't open or write directly to files on your desktop, but I can use the tools that "
    "MiOS provides to fetch the latest information and then let you copy it into a text file.",
    "I'm not able to open Notepad on your desktop or paste any map data directly onto your "
    "desktop, because I don't have a way to interact with the Windows UI or file system.",
]


def _source(*parts):
    with open(os.path.join(HERE, *parts), encoding="utf-8") as fh:
        return fh.read()


def _tools(names):
    return [{"type": "function", "function": {"name": n, "description": n,
             "parameters": {"type": "object", "properties": {}}}} for n in names]


def _names(tools):
    return [((t.get("function") or {}).get("name") or t.get("name")) for t in tools]


class TestToolCatalogue(unittest.TestCase):

    def setUp(self):
        _pin_vendor_ssot()

    # ---------------------------------------------------------------- SSOT
    def test_catalogue_covers_every_capability_class(self):
        cats = tc.categories()
        for need in ("desktop", "apps", "files", "web", "terminal"):
            self.assertIn(need, cats)
        verbs = tc.catalogue_verbs()
        missing = [v for v in verbs if v not in VERBS]
        self.assertEqual(missing, [], "catalogue names verbs that [verbs] does not declare")
        names = set(tc.model_names(VERBS))
        for need in ("launch_windows_app", "windows_desktop_type_text", "windows_desktop_press_key",
                     "windows_desktop_screenshot", "windows_desktop_click", "list_windows",
                     "create_file", "file_edit", "read_file", "web_search", "fetch_page",
                     "open_url", "run_in_shell", "linux_desktop_type_text"):
            self.assertIn(need, names)

    def test_android_verbs_reach_the_phone_unconfined_and_quoted(self):
        import mios_argval
        from mios_pipe.routing import dispatch_cmd as dc
        verbs = {k: v for k, v in VERBS.items() if k.startswith("android_")}
        reads = {k for k, v in verbs.items() if v["permission"] == "read"}
        self.assertEqual(reads, {"android_devices", "android_screenshot", "android_ui", "android_logs"})
        # What the phone shows or logs is untrusted; what types, taps or runs there needs the operator's OK.
        self.assertLessEqual(reads - {"android_devices"}, set(VENDOR["security"]["taint_verbs"]))
        for verb in ("android_tap", "android_swipe", "android_type", "android_key", "android_shell"):
            self.assertTrue(tc.approval_required(verb), verb)
        self.assertFalse(tc.approval_required("android_ui"))
        saved = (dc._VERB_CATALOG, dc.SANDBOX_ENFORCE)
        mios_argval.configure(VERBS, {})
        try:
            dc.configure(verb_catalog=VERBS, sandbox_enforce=True)
            nasty = "it's; $(id) --serial X"
            for verb, args, want in (
                    ("android_ui", {}, ["ui"]),
                    ("android_ui", {"serial": nasty}, ["ui", "--serial", nasty]),
                    ("android_connect", {"endpoint": None}, ["connect", "--"]),
                    ("android_type", {"text": nasty}, ["type", "--", nasty]),
                    ("android_tap", {"x": 5, "y": 0, "text": ""}, ["tap", "--", "5", "0"]),
                    ("android_shell", {"command": nasty}, ["shell", "--", "sh", "-c", nasty])):
                cmd = dc._build_dispatch_cmd(verb, dict(args))
                run, workspace = dc._sandbox_wrap_cmd(verb, cmd, dc._dispatch_sandbox_profile(verb))
                self.assertIsNone(workspace)
                self.assertEqual(shlex.split(run), ["/usr/libexec/mios/miosd", "android"] + want)
            # Negative control: an opted-in read verb is confined without a network, out of reach of the adb server.
            dc.configure(verb_catalog={**VERBS, "android_ui": {**VERBS["android_ui"], "sandbox_profile": "strict"}})
            run, _ = dc._sandbox_wrap_cmd("android_ui", "x", dc._dispatch_sandbox_profile("android_ui"))
            self.assertIn("mios-sandbox-exec", run)
            self.assertNotIn("--net", shlex.split(run))
        finally:
            dc.configure(verb_catalog=saved[0], sandbox_enforce=saved[1])

    def test_grounding_states_capabilities_and_renders_the_catalogue(self):
        g = tc.grounding_text(VERBS)
        self.assertTrue(g, "grounding_file must exist and render")
        self.assertNotIn("{catalogue}", g)
        self.assertNotIn("<!--", g, "HTML comments must never reach a prompt")
        self.assertIn("DO control this computer", g)
        self.assertIn("Never answer that you cannot open apps", g)
        self.assertIn("mios_unavailable", g)
        self.assertIn('replying "yes"', g)
        for name in tc.model_names(VERBS):
            self.assertIn(name, g)
        compact = tc.compact_grounding(VERBS, ["desktop", "apps"])
        self.assertIn("windows_desktop_type_text", compact)
        self.assertIn("launch_windows_app", compact)
        self.assertLess(len(compact), len(g))

    # ------------------------------------------------------------- routing
    def test_action_intents_route_to_a_tool_lane(self):
        cases = {
            "open notepad and type hello": {"open_app", "pc_type"},
            "create a file on my desktop with the latest Toronto news": {"text_create", "web_search"},
            "take a screenshot": {"pc_screenshot"},
            "just get the latest and open notepad directly and type directly into it":
                {"open_app", "pc_type", "web_search"},
        }
        for text, need in cases.items():
            plan = tc.ensure_action_route({"intent": "chat", "reply": "canned", "hint_tools": []},
                                          text, None, VERBS)
            self.assertEqual(plan["intent"], "agent", text)
            self.assertNotIn("reply", plan, text)
            self.assertTrue(need.issubset(set(plan["hint_tools"])), (text, plan["hint_tools"]))
        # A router timeout leaves no plan at all: the request still reaches a tool lane.
        plan = tc.ensure_action_route(None, "open notepad and type hello", None, VERBS)
        self.assertEqual(plan["intent"], "agent")
        # Conversation and pure web lookups keep their path.
        for text in ("hello! how are you today MiOS? :)", "what type of model are you?",
                     "search the web for rust news"):
            chat = {"intent": "chat", "reply": "hi"}
            self.assertIs(tc.ensure_action_route(chat, text, None, VERBS), chat, text)
        # Deterministic dispatch plans are never rewritten.
        disp = {"intent": "dispatch", "tool": "open_app", "args": {"name": "notepad"}}
        self.assertEqual(tc.ensure_action_route(disp, "open notepad", None, VERBS)["intent"], "dispatch")

    def test_short_follow_up_inherits_the_previous_request(self):
        msgs = [{"role": "user", "content": "just get the latest and open notepad directly and type directly into it"},
                {"role": "assistant", "content": OPERATOR_REFUSALS[0]},
                {"role": "user", "content": "yes you do with MiOS and MCP use computer use browser use etc-etc"}]
        self.assertIn("desktop", tc.action_match(msgs[-1]["content"], msgs))
        self.assertEqual(tc.action_match("Review the conversation above and update the skills "
                                         "library with anything new that is worth keeping for "
                                         "later turns and sessions", msgs), [])

    def test_chat_router_applies_the_action_route_on_every_refine_path(self):
        src = _source("mios_pipe", "routing", "chat.py")
        self.assertGreaterEqual(src.count("_toolcat.ensure_action_route("), 2,
                                "streaming and non-streaming refine paths must both promote action intents")
        self.assertIn("_toolcat.conversation_key(body, request.headers)", src)

    # ------------------------------------------------------------ refusals
    def test_refusal_type_answers_are_caught(self):
        for text in OPERATOR_REFUSALS:
            self.assertTrue(tc.is_refusal(text), text)
        for text in ("Opened Notepad and typed hello.", "Here are the latest Toronto headlines:",
                     "Typing needs your OK: reply yes to run windows_desktop_type_text."):
            self.assertFalse(tc.is_refusal(text), text)
        corr = tc.refusal_correction(["launch_windows_app", "windows_desktop_type_text"])
        self.assertIn("launch_windows_app", corr)

    # --------------------------------------------------- native-loop surface
    def test_native_loop_surface_carries_hidden_catalogue_verbs(self):
        from mios_pipe.routing import toolsurface
        from mios_pipe.routing.verbcatalog import _verb_to_openai_tool
        toolsurface.configure(verb_catalog=VERBS, verb_to_openai_tool=_verb_to_openai_tool,
                              worker_tools_scope="all")
        names = set(_names(toolsurface._worker_tools_surface()))
        for need in ("launch_windows_app", "windows_desktop_type_text", "create_file",
                     "windows_desktop_press_key", "list_windows"):
            self.assertIn(need, names, "hidden catalogue verb missing from the worker surface")
        # A non-catalogue hidden verb stays off the generic surface.
        hidden_other = [k for k, c in VERBS.items() if isinstance(c, dict) and c.get("hidden")
                        and k not in tc.catalogue_verbs()]
        if hidden_other:
            facing = str(VERBS[hidden_other[0]].get("model_name") or hidden_other[0])
            self.assertNotIn(facing, names)

    def test_compact_lane_keeps_the_matched_catalogue_tools(self):
        from mios_pipe.routing.verbcatalog import _verb_to_openai_tool
        cats = tc.action_match("open notepad and type hello")
        merged = tc.merge_catalogue_tools(_tools(["web_search", "apps"]), cats, VERBS,
                                          _verb_to_openai_tool)
        ranked = tc.ranked_verbs(cats, VERBS)[:max(3, tc.compact_tool_cap())]
        self.assertIn("pc_type", ranked)
        self.assertIn("open_app", ranked)
        self.assertIn("windows_desktop_type_text", _names(merged))
        self.assertEqual(_names(merged)[:2], ["web_search", "apps"], "stable prefix is kept")
        src = _source("mios_pipe", "routing", "native_loop.py")
        for needle in ("_toolcat.grounding_text(_VERB_CATALOG)",
                       "_toolcat.compact_grounding(_VERB_CATALOG, _action_cats)",
                       "_toolcat.merge_catalogue_tools(", "_toolcat.compact_tool_cap()",
                       "_toolcat.is_refusal(_raw)", 'tool_choice="required"',
                       "_toolcat.pending_approval_note()", "action_steps=len(_action_cats)"):
            self.assertIn(needle, src)
        # A CPU lane keeps one tool round per matched category ("open X and type Y").
        loop = _source("mios_pipe", "routing", "secondary_loop.py")
        self.assertIn("if not action_steps:", loop)

    # ------------------------------------------------ client-tools entry points
    def _vision(self):
        from mios_pipe.routing import vision as mios_vision
        from mios_pipe.routing.verbcatalog import _verb_to_openai_tool
        mios_vision.configure(verb_catalog=VERBS, resolve_verb_key=_resolve,
                              verb_to_openai_tool=_verb_to_openai_tool,
                              select_child_tools=None, default_tool_cap=24,
                              agent_contract=lambda: "")
        return mios_vision

    def _run_loop(self, client, text, replies):
        mv = self._vision()
        captured = []

        async def backend(req):
            captured.append(json.loads(json.dumps(req)))
            return replies[min(len(captured), len(replies)) - 1]

        body = {"messages": [{"role": "system", "content": "client persona"},
                             {"role": "user", "content": text}],
                "tools": _tools(client)}
        with mock.patch.object(mv, "_client_tools_backend", backend):
            out = asyncio.run(mv._client_tools_loop(body, set(client), "cid-test"))
        return captured, out

    def _assert_catalogue_and_grounding(self, req, need):
        names = _names(req.get("tools") or [])
        for name in need:
            self.assertIn(name, names)
        self.assertEqual(len(names), len(set(names)), "a tool name must appear once")
        system = req["messages"][0]["content"]
        self.assertIn("MiOS AI CAPABILITIES", system)
        self.assertIn("client persona", system)

    def test_hermes_tui_turn_gets_the_catalogue_and_grounding(self):
        reply = {"choices": [{"message": {"role": "assistant", "content": "done"}}]}
        captured, _ = self._run_loop(HERMES_TUI_TOOLS, "open notepad and type hello", [reply])
        self._assert_catalogue_and_grounding(captured[0], (
            "launch_windows_app", "windows_desktop_type_text", "windows_desktop_press_key",
            "windows_desktop_screenshot", "windows_desktop_click", "list_windows", "create_file",
            "file_edit", "open_url", "run_in_shell"))
        names = _names(captured[0]["tools"])
        # The caller's own tools stay the caller's: no duplicate read_file / web_search.
        self.assertEqual(names.count("read_file"), 1)
        self.assertEqual(names.count("web_search"), 1)

    def test_owui_turn_gets_the_catalogue_and_grounding(self):
        reply = {"choices": [{"message": {"role": "assistant", "content": "done"}}]}
        captured, _ = self._run_loop(OWUI_TOOLS, "take a screenshot", [reply])
        # Open WebUI brings its own open_app / list_windows / cu_screenshot: those
        # stay its own, and the rest of the catalogue is merged beside them.
        self._assert_catalogue_and_grounding(captured[0], (
            "windows_desktop_type_text", "windows_desktop_press_key", "windows_desktop_screenshot",
            "windows_desktop_click", "create_file", "file_edit", "run_in_shell"))
        names = _names(captured[0]["tools"])
        self.assertNotIn("launch_windows_app", names, "the caller's open_app owns the launch verb")
        self.assertEqual(names.count("open_app"), 1)

    def test_client_tools_refusal_is_corrected_with_a_forced_tool_call(self):
        refusal = {"choices": [{"message": {"role": "assistant", "content": OPERATOR_REFUSALS[0]}}]}
        call = {"choices": [{"message": {"role": "assistant", "content": None, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "terminal",
                                                          "arguments": "{\"command\": \"true\"}"}}]}}]}
        captured, out = self._run_loop(HERMES_TUI_TOOLS, "open notepad and type hello",
                                       [refusal, call])
        self.assertEqual(len(captured), 2, "the refusal must trigger exactly one retry")
        self.assertEqual(captured[1].get("tool_choice"), "required")
        self.assertTrue(any("CORRECTION" in str(m.get("content")) for m in captured[1]["messages"]))
        self.assertTrue(out.get("tool_calls"), "the corrected turn hands the tool call back")
        # Conversation is never pushed into a tool call.
        hello = {"choices": [{"message": {"role": "assistant", "content": "I don't have a way to feel, but I'm well!"}}]}
        captured, out = self._run_loop(HERMES_TUI_TOOLS, "hello how are you?", [hello])
        self.assertEqual(len(captured), 1)

    # ------------------------------------------------------------ approvals
    def test_computer_use_input_waits_for_approval(self):
        self.assertTrue(tc.approval_required("pc_type", {"text": "hello"}))
        self.assertTrue(tc.approval_required("windows_input", {"action": "type", "text": "x"}))
        self.assertFalse(tc.approval_required("windows_input", {"action": "find", "name": "OK"}))
        self.assertFalse(tc.approval_required("open_app", {"name": "notepad"}))
        self.assertFalse(tc.approval_required("pc_screenshot", {"path": "/tmp/s.png"}))
        import mios_dispatch
        approved = contextvars.ContextVar("approved", default=None)
        conv = contextvars.ContextVar("conv", default="conv:test")
        with mock.patch.multiple(mios_dispatch, _hitl_approved_var=approved, _conv_key_var=conv,
                                 _VERB_CATALOG=VERBS, create=True):
            reason = asyncio.run(mios_dispatch._computer_use_approval_reason(
                "pc_type", {"text": "hello"}, None))
            self.assertIn("windows_desktop_type_text", reason)
            self.assertIn("NOT executed", reason)
            approved.set(mios_dispatch._pending_hash("pc_type", {"text": "hello"}))
            self.assertIsNone(asyncio.run(mios_dispatch._computer_use_approval_reason(
                "pc_type", {"text": "hello"}, None)))
            self.assertIsNone(asyncio.run(mios_dispatch._computer_use_approval_reason(
                "open_app", {"name": "notepad"}, None)))
        src = _source("mios_dispatch.py")
        self.assertIn("_hitl_reason = await _computer_use_approval_reason(tool, args, session_id)", src)
        note = tc.approval_note({"tool": "pc_type", "args": {"text": "hello"}, "action_hash": "h"})
        self.assertIn("mios_proposed_action", note)
        self.assertIn("Reply **yes**", note)

    def test_approval_round_trip_key_is_stable_per_conversation(self):
        t1 = {"messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "open notepad and type hello"}]}
        t2 = {"messages": t1["messages"] + [{"role": "assistant", "content": "reply yes"},
                                            {"role": "user", "content": "yes"}]}
        self.assertEqual(tc.conversation_key(t1), tc.conversation_key(t2))
        self.assertNotEqual(tc.conversation_key(t1), tc.conversation_key(
            {"messages": [{"role": "user", "content": "take a screenshot"}]}))
        headers = {"x-openwebui-chat-id": "abc"}
        self.assertEqual(tc.conversation_key(t1, headers), "openwebui:abc")

    # ---------------------------------------------------------- unavailable
    def test_unavailable_reason_is_specific(self):
        blocked = {"success": False, "stdout": '{"ok": false, "reason": "input_injection_blocked"}',
                   "stderr": "mios-pc-control: executor verdict is unconfirmed"}
        out = tc.annotate_unavailable(blocked)
        info = out["mios_unavailable"]
        self.assertEqual(info["reason_code"], "input_injection_blocked")
        self.assertIn("locked", info["reason"])
        self.assertTrue(any("create_file" in a for a in info["alternatives"]))
        down = tc.annotate_unavailable({"success": False, "stderr": "mios-pc-control: executor request failed (URLError)"})
        self.assertEqual(down["mios_unavailable"]["reason_code"], "executor_unreachable")
        self.assertNotIn("mios_unavailable", tc.annotate_unavailable({"success": True, "output": "ok"}))
        lane = tc.unavailable_text("lane_unavailable")
        self.assertIn("nothing changed", lane)
        self.assertIn("What I can do instead", lane)
        # A failed tool lane on an action request never returns tool-less fallback prose
        # (it claimed "Notepad launched and hello was typed" with no tool run).
        src = _source("mios_pipe", "routing", "native_loop.py")
        self.assertIn("if _action_cats and not _fired and _tool_loop_failed:", src)
        self.assertIn('_toolcat.unavailable_text("lane_unavailable")', src)
        from mios_pipe.routing.toolexec import _format_tool_error
        err = _format_tool_error(out)
        self.assertEqual(err["mios_unavailable"]["reason_code"], "input_injection_blocked")
        self.assertTrue(_format_tool_error({"success": False, "stderr": "x", "hitl_blocked": True})["hitl_blocked"])

    def test_only_package_tools_get_the_long_time_limit(self):
        self.assertEqual(900, tc.time_limit({"section": "Package management"}, 24.0))
        self.assertEqual(24.0, tc.time_limit({"section": "Web"}, 24.0))
        self.assertEqual(24.0, tc.time_limit(None, 24.0))


if __name__ == "__main__":
    unittest.main()
