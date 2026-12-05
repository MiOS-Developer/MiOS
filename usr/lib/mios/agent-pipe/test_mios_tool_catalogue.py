# AI-hint: Regression suite for the ONE MiOS tool catalogue: every agent-pipe entry (native loop, Hermes TUI / Open WebUI client-tools turns) gets the full SSOT catalogue and the shared grounding, an answer that only pretends becomes the tool call that it lacks, and the computer-use approval gate and unavailable reasons hold.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, /usr/lib/mios/agent-pipe/test_mios_tool_catalogue.py, mios_pipe/routing/vision.py, mios_pipe/routing/native_loop.py, mios_pipe/routing/chat.py, mios_pipe/routing/toolsurface.py, mios_dispatch.py, usr/share/mios/mios.toml, usr/share/mios/ai/tool-grounding.md
# AI-functions: TestToolCatalogue

import asyncio
import contextvars
import json
import os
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

    # ---------------------------------------------------- what the model decides from
    def test_the_short_list_says_what_each_tool_does(self):
        with mock.patch.object(tc, "has_windows", return_value=True):
            tools = tc.brief_tools(VERBS)
        rows = VENDOR["ai"]["tool_catalogue"]["brief"]
        self.assertEqual(_names(tools), [row["verb"] for row in rows], "a row names a verb that [verbs] lacks")
        for tool, row in zip(tools, rows):
            self.assertTrue(tool["function"]["description"])
            for name in row["takes"]:
                self.assertIn(name.rstrip("?"), VERBS[row["verb"]]["params"], row["verb"])
        with mock.patch.object(tc, "has_windows", return_value=False):
            self.assertEqual(_names(tc.brief_tools(VERBS)), [r["verb"] for r in rows if not r.get("windows")])

    # ------------------------------------------- answers that only pretend
    def test_the_model_says_which_call_an_answer_lacks(self):
        def call(tool, **args):
            return {"id": "c", "type": "function", "function": {"name": tool, "arguments": json.dumps(args)}}
        asked = []
        tools = tc.brief_tools(VERBS)

        def check(answer, done=(), calls=()):
            async def ask(request):
                asked.append(request)
                return {"choices": [{"message": {"content": "", "tool_calls": list(calls)}}]}
            request = {"messages": [{"role": "user", "content": "Öffne Spotify"}], "tools": tools, "stream": True}
            return asyncio.run(tc.missing_calls(ask, request, answer, done))
        self.assertEqual(check("Spotify läuft."), [])
        self.assertEqual([m["role"] for m in asked[0]["messages"]], ["user", "assistant", "user"])
        self.assertEqual((asked[0]["tools"], asked[0]["stream"]), (tools, False))
        opened = call("open_app", name="spotify")
        self.assertEqual(check("Spotify läuft.", calls=[opened]), [opened])
        self.assertEqual(check("Spotify läuft.", done=[opened], calls=[opened]), [], "a call that ran does not run again")
        self.assertIn("open_app", asked[-1]["messages"][-1]["content"])
        written = call("file_edit", op="insert", path="~/notes.txt", content="milk")
        self.assertEqual(check("Done.", done=[written], calls=[call("file_edit", op="create", path="~/notes.txt", content="milk")]), [],
                         "nothing is written twice")

        async def broken(_request):
            raise OSError
        self.assertEqual(asyncio.run(tc.missing_calls(broken, {"messages": []}, "Hello!", [])), [])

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

    def test_a_client_tools_answer_that_only_pretends_becomes_the_tool_call(self):
        done = {"choices": [{"message": {"role": "assistant", "content": "Notepad is open."}}]}
        call = {"choices": [{"message": {"role": "assistant", "content": None, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "terminal",
                                                          "arguments": "{\"command\": \"true\"}"}}]}}]}
        captured, out = self._run_loop(HERMES_TUI_TOOLS, "open notepad and type hello", [done, call])
        self.assertEqual(len(captured), 2)
        self.assertTrue(out.get("tool_calls"), "the client gets its own tool to run")
        hello = {"choices": [{"message": {"role": "assistant", "content": "I'm well!"}}]}
        captured, out = self._run_loop(HERMES_TUI_TOOLS, "hello how are you?", [hello])
        self.assertEqual((len(captured), out["content"]), (2, "I'm well!"))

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
