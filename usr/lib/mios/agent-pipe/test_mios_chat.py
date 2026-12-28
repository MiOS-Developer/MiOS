# AI-hint: Routing-precedence unit tests for mios_chat.chat_completions_logic (refactor R12).
# AI-related: usr/lib/mios/agent-pipe/mios_chat.py, usr/lib/mios/agent-pipe/server.py, usr/lib/mios/agent-pipe/test_server_import.py
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
# AI-functions: _install_stubs, _resolve_toml, _apply, _run, main
"""Routing-precedence gate for mios_chat.chat_completions_logic (refactor R12)."""

import asyncio
import contextvars
import contextlib
import json
import os
import sys
import types
from unittest import mock

# The suite remains usable on a bare checkout; the provisioned test venv also
# validates the actual wire events against the installed strict SDK models.
try:
    from pydantic import TypeAdapter
    from openai.types.responses import ResponseStreamEvent
    _SDK_EVENT_ADAPTER = TypeAdapter(ResponseStreamEvent)
except ImportError:
    _SDK_EVENT_ADAPTER = None

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _resolve_toml():
    """Point MIOS_TOML at the repo's vendor mios.toml if present so the sibling
    config parse exercises the REAL file; harmless if absent (readers degrade)."""
    here = os.path.dirname(os.path.abspath(__file__))
    repo = os.path.abspath(os.path.join(here, "..", "..", "..", ".."))
    toml = os.path.join(repo, "usr", "share", "mios", "mios.toml")
    if "MIOS_TOML" not in os.environ and os.path.isfile(toml):
        os.environ["MIOS_TOML"] = toml

class _Resp:
    """Recording stand-in for a fastapi response: captures content/status so the
    test can assert on the Tier-0 400 + the trivial-chat reply body."""
    def __init__(self, *a, **k):
        self.content = k.get("content", a[0] if a else None)
        self.status_code = k.get("status_code", 200)
        self.media_type = k.get("media_type")

class _Stream(_Resp):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.body_iterator = a[0] if a else k.get("content")

class _Headers:
    """Case-insensitive .get returning None for any missing header."""
    def __init__(self, d):
        self._d = {str(k).lower(): v for k, v in (d or {}).items()}

    def get(self, key, default=None):
        return self._d.get(str(key).lower(), default)

class FakeRequest:
    def __init__(self, body_obj, headers=None):
        if isinstance(body_obj, (bytes, bytearray)):
            self._body = bytes(body_obj)
        else:
            self._body = json.dumps(body_obj).encode("utf-8")
        self.headers = _Headers(headers)

    async def body(self):
        return self._body

def _install_stubs():
    """Minimal 3rd-party stand-ins so mios_chat (and the sibling graph it imports)
    loads on a bare checkout. fastapi gets a recording responses module + Request."""
    for name in ("httpx", "websockets", "uvicorn"):
        sys.modules.setdefault(name, mock.MagicMock(name=name))
    fastapi = types.ModuleType("fastapi")

    class _App:
        def __getattr__(self, _attr):
            def _factory(*_a, **_k):
                def _wrap(fn=None):
                    return fn if fn is not None else (lambda f: f)
                return _wrap
            return _factory

    fastapi.FastAPI = lambda *a, **k: _App()
    fastapi.APIRouter = lambda *a, **k: _App()
    fastapi.Request = FakeRequest
    fastapi.WebSocket = object
    responses = types.ModuleType("fastapi.responses")
    responses.JSONResponse = type("JSONResponse", (_Resp,), {})
    responses.StreamingResponse = type("StreamingResponse", (_Stream,), {})
    for _c in ("HTMLResponse", "RedirectResponse", "Response", "PlainTextResponse"):
        setattr(responses, _c, type(_c, (_Resp,), {}))
    fastapi.responses = responses
    sys.modules.setdefault("fastapi", fastapi)
    sys.modules.setdefault("fastapi.responses", responses)

_resolve_toml()
_install_stubs()
import mios_chat  # noqa: E402 -- after stubs so the import succeeds on a bare checkout

_REAL_PLAIN_CHAT_COMPLETE = mios_chat._plain_chat_complete
_REAL_BUDGET_ADMIT = mios_chat._budget_admit
_REAL_BUDGET_RELEASE = mios_chat._budget_release_inflight
_REAL_NEEDS_EXTERNAL_KNOWLEDGE = mios_chat._needs_external_knowledge

CALLS: list = []

def _ahandler(tag, ret):
    """An async dispatched-responder stub that records it fired + returns a sentinel."""
    async def _h(*a, **k):
        CALLS.append(tag)
        return ret
    return _h

async def _anoop(*a, **k):
    return None

def _apply(**deps):
    """Route each dep to the right seam: configure() for injected names, setattr for
    the directly-imported sibling responders -- auto-split by mios_chat._INJECTED."""
    inj = {k: v for k, v in deps.items() if k in mios_chat._INJECTED}
    mios_chat.configure(**inj)
    for k, v in deps.items():
        if k not in mios_chat._INJECTED:
            setattr(mios_chat, k, v)

class FakeKernel:
    def __init__(self):
        import mios_router
        import mios_dispatcher
        self.router = mios_router.Router()
        self.dispatcher = mios_dispatcher.Dispatcher({
            "chat": mios_chat._kernel_chat_handler,
            "dispatch": mios_chat._kernel_dispatch_handler,
            "multi_task": mios_chat._kernel_multi_task_handler,
            "agent": mios_chat._kernel_agent_handler,
        })
    def managers(self):
        return {"scheduler": True, "memory": True}

S_VISION, S_CLIENT, S_OS, S_NATIVE, S_LOCAL, S_DAG, S_PLAIN = (object() for _ in range(7))

def _wire_common(**over):
    """Fresh ContextVars + safe stubs for every dep the precedence paths touch.
    Per-case predicate/flag overrides come in via **over (applied last)."""
    base = dict(
        BACKEND_MODEL="m", VISION_ENABLE=True, VISION_MODEL="vlm",
        CLIENT_TOOLS_PASSTHROUGH=True, _INGRESS_KEY="",
        _HOP_HEADER="x-mios-hop", _VIA_HEADER="x-mios-via",
        _SRC_TURN_HEADER="x-mios-src-turn",
        _TOOL_BACKEND="tb", _TOOL_BACKEND_MODEL="tbm",
        _FASTPATH_VERBS={"open_app"}, _VERB_CATALOG={},
        KERNEL_ROUTE=False, COUNCIL_DEFAULT=False, _KERNEL=FakeKernel(),
        SWARM_DECOMPOSE_MIN_WORDS=6, AUTONOMOUS_PRIORITY=1.0,
        LOCAL_STATE_FASTPATH=True, NATIVE_LOOP_ENABLE=True, NATIVE_LOOP_MATH_HINT=False,
        _conv_key_var=contextvars.ContextVar("conv", default=None),
        _sources_var=contextvars.ContextVar("src", default=None),
        _trace_id_var=contextvars.ContextVar("trace", default=None),
        _span_id_var=contextvars.ContextVar("span", default=None),
        _src_turn_var=contextvars.ContextVar("srcturn", default=None),
        _client_env_var=contextvars.ContextVar("cenv", default=None),
        _routed_domain_var=contextvars.ContextVar("routed", default=None),
        _turn_volatile_var=contextvars.ContextVar("vol", default=None),
        _loads_lenient=json.loads,
        _extract_last_user_text=lambda msgs: next(
            (m.get("content") for m in reversed(msgs)
             if isinstance(m, dict) and m.get("role") == "user"), ""),
        _strip_owui_scaffold=lambda s: s,
        _scratchpad_key=lambda body, cid: cid,
        _scratchpad_rehydrate=_anoop,
        _maybe_run_pending_approval=_anoop,
        _seed_hop_from_headers=lambda *a, **k: None,
        _src_turn_key=lambda: "t", _src_turn_init=lambda *a, **k: None,
        _client_env=lambda body, headers: {},
        _route_domain=_anoop,
        _vram_checkpoint=_anoop,
        _sched_priority=lambda refined: {"score": 5.0},
        _budget_admit=_ahandler("budget_admit", (True, "")),  # returns (ok, reason)
        _recall_agent_memory=_ahandler("recall", ""),
        _is_memory_question=_ahandler("memq", False),
        _needs_external_knowledge=_ahandler("knowledge_gap", False),
        _quick_chat_reply=_ahandler("quick_chat", ""),
        _write_skill_md_fire=lambda *a, **k: None,
        _messages_have_image=lambda msgs: False,
        _has_client_tools=lambda body: False,
        _deterministic_action_route=lambda text: None,
        _plain_chat_complete=_ahandler("plain", S_PLAIN),
        _respond_with_mesh=_ahandler("plain", S_PLAIN), _get_client=_anoop,
        _vision_complete=_ahandler("vision", S_VISION),
        _client_tools_complete=_ahandler("client_tools", S_CLIENT),
        _respond_os_control=_ahandler("os_control", S_OS),
        _respond_native_loop_direct=_ahandler("native", S_NATIVE),
        _respond_local_state=_ahandler("local_state", S_LOCAL),
        _respond_agent_dag=_ahandler("agent_dag", S_DAG),
        _live_agent_names=_ahandler("live", set()),
        _store_knowledge=lambda *a, **k: None,
        refine_intent=_ahandler("refine", None),
    )
    base.update(over)
    _apply(**base)

def _run(body, headers=None):
    CALLS.clear()
    return asyncio.run(mios_chat.chat_completions_logic(FakeRequest(body, headers)))

def _test_agent_slash_commands():
    from mios_pipe.access import authn
    from mios_pipe.routing import sse
    dispatcher = mock.AsyncMock(return_value={"agents": []})
    module = types.SimpleNamespace(dispatch_agent_command=dispatcher)
    body = {"model": "m", "messages": [{"role": "user", "content": "/agent list"}]}
    with mock.patch.dict(sys.modules, {"mios_mcp": module}):
        _wire_common()
        response = _run(body)
        reply = json.loads(response.content["choices"][0]["message"]["content"])
        check("agent command dispatches without inference", reply == {"agents": []}
              and dispatcher.call_args.args == ("/agent list",) and not CALLS)
        dispatcher.reset_mock()
        _wire_common(_INGRESS_KEY="fixture-ingress")
        with mock.patch.object(authn, "_check_inbound_principal", return_value=False):
            response = _run(body)
            check("agent command requires ingress authentication",
                  response.status_code == 401 and not dispatcher.called)
            response = _run(body, {"authorization": "Bearer fixture-ingress"})
            check("authenticated agent command dispatches", dispatcher.call_count == 1)
        dispatcher.reset_mock()
        _wire_common()
        response = _run(dict(body, tool_choice="none"))
        check("tool-free request never dispatches agent command", not dispatcher.called)
        _wire_common(_has_client_tools=lambda body: True)
        response = _run(dict(body, messages=body["messages"] + [
            {"role": "assistant", "content": "previous reply"}]))
        check("historical command never repeats", not dispatcher.called and response is S_CLIENT)
        _wire_common()
        _apply(_sse_done=sse._sse_done)
        response = _run(dict(body, stream=True))
        async def collect():
            return b"".join([part async for part in response.body_iterator])
        payload = asyncio.run(collect())
        check("agent command supports streaming", b"[DONE]" in payload
              and dispatcher.call_count == 1 and not CALLS)
        dispatcher.side_effect = RuntimeError("fixture-private-detail")
        _wire_common()
        response = _run(body)
        check("agent command errors omit private exception details",
              "fixture-private-detail" not in json.dumps(response.content))


def _test_exact_action_fastpath():
    from mios_pipe.routing import routing as routes
    with mock.patch.multiple(routes, _FASTPATH_VERBS=frozenset({"open_app"}),
            _LAUNCH_TRIGGERS=frozenset({"open", "launch"}), _LAUNCH_FILLERS=[],
            _LAUNCH_LEAD_WORDS=frozenset(), _LAUNCH_TRAIL_WORDS=frozenset(),
            _COMPOUND_ACTION_ALT="", _COMPOUND_CONNECTIVE_ALT="and|then|with|in|on|to"):
        parser = routes._deterministic_action_route
        for streaming in (False, True):
            _wire_common(_deterministic_action_route=parser,
                         _route_domain=_ahandler("domain", None))
            response = _run({"messages": [{"role": "user", "content": "open OBS"}],
                             "stream": streaming})
            check(f"exact launch bypasses all inference (stream={streaming})",
                  response is S_OS and CALLS == ["os_control"], repr(CALLS))
        for query in ("open OBS and delete files", "delete OBS", "how do I open OBS?",
                      "please explain how to configure OBS"):
            _wire_common(_deterministic_action_route=parser,
                         _route_domain=_ahandler("domain", None), SWARM_DECOMPOSE_MIN_WORDS=100,
                         refine_intent=_ahandler("refine", {"intent": "chat", "reply": "normal path"}))
            _run({"messages": [{"role": "user", "content": query}]})
            check(f"ambiguous/destructive request keeps normal path: {query}",
                  "os_control" not in CALLS and "domain" in CALLS and "refine" in CALLS, repr(CALLS))
        _wire_common(_deterministic_action_route=parser, _has_client_tools=lambda b: True,
                     _INGRESS_KEY="fixture-key", _route_domain=_ahandler("domain", None))
        response = _run({"messages": [{"role": "user", "content": "open OBS"}],
                         "tools": [{"type": "function"}]})
        check("exact client-tools launch still requires ingress authentication",
              getattr(response, "status_code", None) == 401 and not CALLS, repr(CALLS))
        response = _run({"messages": [{"role": "user", "content": "open OBS"}],
                         "tools": [{"type": "function"}]},
                        {"Authorization": "Bearer fixture-key"})
        check("authenticated exact client-tools launch takes native path",
              response is S_OS and CALLS == ["os_control"], repr(CALLS))
        for flags in ({"force_council": True}, {"force_delegate": True}):
            _wire_common(_deterministic_action_route=parser, _has_client_tools=lambda b: True)
            response = _run({"messages": [{"role": "user", "content": "open OBS"}],
                             "tools": [{"type": "function"}], "mios_flags": flags})
            check(f"explicit routing override suppresses early action: {flags}",
                  response is S_CLIENT and "os_control" not in CALLS, repr(CALLS))
        _wire_common(_deterministic_action_route=parser,
                     _has_client_tools=lambda b: bool(b.get("tools")),
                     refine_intent=_ahandler("refine", {"intent": "chat", "reply": "normal path"}))
        _run({"messages": [{"role": "user", "content": "open OBS"}],
              "tools": [{"type": "function"}], "tool_choice": "none"})
        check("tool_choice none suppresses early side effects",
              CALLS == ["plain"], repr(CALLS))


def _test_refine_disconnect_cleanup():
    async def exercise(mode):
        started, closed = asyncio.Event(), asyncio.Event()
        async def refine(*args, **kwargs):
            await kwargs["on_token"]("reasoning", True)
            started.set()
            try:
                await asyncio.Event().wait()
            finally:
                closed.set()
        _wire_common(refine_intent=refine,
                     _sse_status_phase=lambda **kwargs: b"",
                     _sse_status=lambda **kwargs: b"",
                     _sse_reasoning=lambda *args, **kwargs: b"")
        response = await mios_chat.chat_completions_logic(FakeRequest({
            "messages": [{"role": "user", "content": "hello"}], "stream": True}))
        async def consume():
            async for _ in response.body_iterator:
                pass
        if mode == "cancel":
            reader = asyncio.create_task(consume())
            await asyncio.wait_for(started.wait(), 0.5)
            reader.cancel()
            try:
                await reader
            except asyncio.CancelledError:
                pass
            check("disconnect cancellation propagates", reader.cancelled())
        else:
            # Close the response while it is yielding a reasoning event.
            for _ in range(3):
                await asyncio.wait_for(anext(response.body_iterator), 0.5)
            await response.body_iterator.aclose()
        check(f"disconnect {mode} awaits in-flight refine", closed.is_set())
        check(f"disconnect {mode} leaves no refine child", len(asyncio.all_tasks()) == 1)
    for mode in ("cancel", "close"):
        asyncio.run(exercise(mode))


def _test_explicit_agent_contract():
    import time
    import mios_turn as turn
    import mios_fanout as fanout
    registry = {
        "unavailable-mobile": {"role": "mobile", "endpoint": "", "health_gate": True},
        "primary": {"role": "general", "endpoint": "http://primary/v1", "default": True},
        "worker-online": {"role": "research", "endpoint": "http://online/v1", "health_gate": True},
        "worker-offline": {"role": "research", "endpoint": "http://offline/v1", "health_gate": True},
        "worker-disabled": {"endpoint": "http://disabled/v1", "enabled": False},
    }
    live_cache = {"worker-online": (time.time(), True), "worker-offline": (time.time(), False)}
    turn.configure(_AGENT_REGISTRY=registry, _NODE_LIVE=live_cache,
                   _should_health_probe=lambda cfg: bool(cfg.get("health_gate")),
                   _probe_auth_headers=lambda endpoint: {})
    calls = []
    async def native(refined, **kwargs):
        calls.append(kwargs)
        return kwargs
    def forbidden_picker(role):
        raise AssertionError("ordinary text must not enter the general role picker")
    _wire_common(_AGENT_REGISTRY=registry, _live_agent_names=turn._live_agent_names,
                 _pick_agent=forbidden_picker, _respond_native_loop_direct=native)
    async def handler(query, forced=None, council=False, refined=None):
        return await mios_chat._kernel_agent_handler(None,
            refined=refined or {"intent": "agent"}, last_user_text=query,
            messages=[{"role": "user", "content": query}], streaming=False,
            _force_delegate=forced, _force_council=council, _mflags={})
    for query in ("Explain this paragraph.", "I am comparing primary and worker-online.",
                  "What is a mobile role?", "Please give a concise answer."):
        result = asyncio.run(handler(query))
        check("ordinary prose never invents a forced delegate", result["force_delegate"] is None
              and result["target_agents"] == [], query)
    result = asyncio.run(handler("Process this task.", forced="worker-online"))
    check("explicit ready agent uses its registered name", result["force_delegate"] == "worker-online"
          and result["target_agents"] == ["worker-online"])
    for target, status in ((True, 400), (("primary", registry["primary"]), 400),
                           (["primary"], 400), ("unknown", 400),
                           ("unavailable-mobile", 503), ("worker-disabled", 503),
                           ("worker-offline", 503)):
        before = len(calls)
        result = asyncio.run(handler("Process this task.", forced=target))
        check("invalid or unavailable explicit target is rejected", result.status_code == status
              and len(calls) == before, str(target))
    registry["worker-added"] = {"endpoint": "http://added/v1", "health_gate": True}
    live_cache["worker-added"] = (time.time(), True)
    result = asyncio.run(handler("Process this task.", forced="worker-added"))
    check("newly registered ready endpoint remains routable", result["target_agents"] == ["worker-added"])
    _wire_common(_AGENT_REGISTRY=registry, _live_agent_names=turn._live_agent_names,
                 _pick_agent=turn._pick_agent, _respond_native_loop_direct=native,
                 refine_intent=_ahandler("refine", {"intent": "agent"}))
    result = _run({"messages": [{"role": "user", "content": "Process this task."}],
                   "mios_flags": {"force_delegate": "worker-online"}})
    check("request preserves named force_delegate instead of bool", result["force_delegate"] == "worker-online")
    fanout.configure(agent_registry=registry, dispatch_cfg={}, depth_exhausted=lambda: False,
                     dispatch_depth=lambda: 0, lane_sem_key=lambda cfg: cfg.get("role", "general"))
    _apply(_pick_fanout_agents=fanout._pick_fanout_agents)
    result = asyncio.run(handler("Research this subject.", council=True))
    check("fanout tuple contract becomes live names only", set(result["target_agents"])
          == {"worker-online", "worker-added"}
          and all(isinstance(name, str) for name in result["target_agents"]))
    registry.clear()
    result = asyncio.run(handler("Research this subject.", council=True))
    check("explicit council with no usable agents fails clearly", result.status_code == 503)
    result = asyncio.run(handler("Research this subject.", refined={"intent": "agent", "web": True}))
    check("empty optional pool preserves normal primary routing", result["target_agents"] == []
          and result["force_delegate"] is None)


def _test_real_asgi_error_and_disconnect():
    """Fresh real ASGI modules avoid the lightweight router fixture's import stubs."""
    import subprocess
    child = r'''import asyncio, json
import httpx
from fastapi import FastAPI
import fastapi.responses
import test_mios_chat as fixture
import mios_pipe.routing.chat as chat
import mios_pipe.routing.sse as sse
import test_mios_agent_call as calls
app = FastAPI()
app.include_router(chat.chat_router)
async def live(): return set()
def wire(**extra):
    fixture._wire_common(_AGENT_REGISTRY={"offline": {"endpoint": "", "enabled": False}},
        _live_agent_names=live, refine_intent=fixture._ahandler("refine", {"intent": "agent"}),
        _sse_status_phase=sse._sse_status_phase, _sse_status=sse._sse_status,
        _sse_reasoning=sse._sse_reasoning, _sse_chunk=sse._sse_chunk,
        _sse_done=sse._sse_done, **extra)
async def run():
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://asgi.invalid") as client:
        for target, status, code in ((True, 400, "invalid_agent"), ("offline", 503, "agent_unavailable")):
            wire(_budget_release_inflight=fixture._anoop)
            body = {"messages": [{"role": "user", "content": "Process this task."}], "mios_flags": {"force_delegate": target}}
            plain = await client.post("/v1/chat/completions", json=body)
            stream = await client.post("/v1/chat/completions", json={**body, "stream": True})
            assert plain.status_code == status and plain.json()["error"]["code"] == code
            data = [json.loads(line[6:]) for line in stream.text.splitlines() if line.startswith("data: ") and line != "data: [DONE]"]
            errors = [item["error"] for item in data if "error" in item]
            assert stream.status_code == 200 and errors == [plain.json()["error"]], stream.text
            assert stream.text.count("data: [DONE]") == 1, stream.text
    import mios_pipe.routing.agent_call as actual
    from unittest.mock import patch
    calls._configure()
    active, budget = [], []
    class PendingBody(httpx.AsyncByteStream):
        closed = False
        def __init__(self): self.started = asyncio.Event()
        async def __aiter__(self):
            self.started.set()
            await asyncio.Event().wait()
            yield b"unreachable"
        async def aclose(self): self.closed = True
    pending = PendingBody()
    async def model_active(ep, model, delta, est): active.append(delta)
    async def admit(*args): budget.append(1); return True, ""
    async def release(*args): budget.append(-1)
    async with httpx.AsyncClient(transport=httpx.MockTransport(
            lambda request: httpx.Response(200, stream=pending))) as upstream:
        async def native(*args, **kwargs):
            return await calls.T._call_agent_complete("secondary", calls.CFG, dict(calls.BODY), {}, upstream)
        wire(_respond_native_loop_direct=native, _budget_admit=admit, _budget_release_inflight=release)
        request = json.dumps({"messages": [{"role": "user", "content": "Process this task."}], "stream": True}).encode()
        incoming = asyncio.Queue()
        await incoming.put({"type": "http.request", "body": request, "more_body": False})
        sent = []
        async def send(event): sent.append(event)
        scope = {"type": "http", "asgi": {"version": "3.0", "spec_version": "2.4"},
                 "http_version": "1.1", "method": "POST", "scheme": "http",
                 "path": "/v1/chat/completions", "raw_path": b"/v1/chat/completions",
                 "query_string": b"", "headers": [(b"host", b"asgi.invalid"), (b"content-type", b"application/json")],
                 "server": ("asgi.invalid", 80), "client": ("127.0.0.1", 12345)}
        with patch.object(actual, "_model_active", model_active), patch.object(actual, "KV_PAGING_ENABLE", False), patch.object(actual, "RR_ENABLE", False):
            task = asyncio.create_task(app(scope, incoming.get, send))
            await asyncio.wait_for(pending.started.wait(), 1)
            assert active == [1] and budget == [1]
            await incoming.put({"type": "http.disconnect"})
            await asyncio.wait_for(task, 1)
            assert pending.closed and active == [1, -1] and budget == [1, -1]
            assert not actual._IN_FLIGHT_PROMPTS
            assert scope["asgi"]["spec_version"] == "2.4"
            assert len(asyncio.all_tasks()) == 1
    print("REAL_ASGI_ERROR_AND_DISCONNECT_PASS")
asyncio.run(run())
'''
    # `-c` puts the working directory first on sys.path, not this file's directory, so the
    # child imports this fixture and mios_pipe only when it runs here (run-suites.sh runs
    # every suite from the repository root).
    result = subprocess.run([sys.executable, "-c", child], capture_output=True, text=True, timeout=120,
                            cwd=os.path.dirname(os.path.abspath(__file__)))
    check("real ASGI preserves errors and cancels blocked upstream on disconnect",
          result.returncode == 0 and "REAL_ASGI_ERROR_AND_DISCONNECT_PASS" in result.stdout,
          result.stderr if result.returncode else "ASGI 2.4, exact SSE error + DONE, HTTPX/admission cleanup")


def _test_stream_route_preflight_and_early_headers():
    """The public ASGI route validates before headers, then defers real routing."""
    import subprocess
    child = r'''import asyncio, json
from unittest.mock import patch
import httpx
from fastapi import FastAPI
from starlette.responses import JSONResponse
import test_mios_chat as fixture
import mios_pipe.routing.chat as chat
import mios_pipe.access.authn as authn

app = FastAPI()
app.include_router(chat.chat_router)
body = {"model": "m", "messages": [{"role": "user", "content": "hello"}], "stream": True}
completion = {"id": "reply", "model": "m", "object": "chat.completion", "created": 123,
              "choices": [{"index": 0, "message": {"role": "assistant", "content": "ready"},
                           "finish_reason": "stop"}]}

async def run():
    fixture._wire_common(_INGRESS_KEY="fixture-ingress", _has_client_tools=lambda b: bool(b.get("tools")))
    called = []
    async def logic(request):
        called.append(True)
        return JSONResponse(completion)
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://asgi.invalid") as client:
        with patch.object(chat, "chat_completions_logic", logic), \
             patch.object(chat, "_toml_section", return_value={"stream_keepalive_s": 0.01}), \
             patch.object(authn, "_check_inbound_principal", return_value=None):
            invalid = [b"{", b"[]", b"null", b'{"stream":true}', b'{"messages":{},"stream":true}']
            invalid.extend(json.dumps({**body, "stream_options": value}).encode()
                           for value in (["include_usage"], "usage", True))
            for raw in invalid:
                result = await client.post("/v1/chat/completions", content=raw)
                assert result.status_code == 400 and "application/json" in result.headers["content-type"], result.text
                assert not called
            for extra in ({"tool_choice": "none"}, {"tools": [{"type": "function"}]}):
                result = await client.post("/v1/chat/completions", json={**body, **extra})
                assert result.status_code == 401 and result.json()["error"]["message"] == "unauthorized", result.text
                assert not called
                result = await client.post("/v1/chat/completions", json={**body, **extra},
                                           headers={"Authorization": "Bearer fixture-ingress"})
                assert result.status_code == 200 and "text/event-stream" in result.headers["content-type"]
                assert "ready" in result.text
                called.clear()
            result = await client.post("/v1/chat/completions", json={**body, "stream": False})
            assert result.status_code == 200 and result.json() == completion
            assert called == [True]
            called.clear()
        for interval in (0, -1, float("inf"), float("nan"), "invalid"):
            with patch.object(chat, "chat_completions_logic", logic), \
                 patch.object(chat, "_toml_section", return_value={"stream_keepalive_s": interval}):
                result = await client.post("/v1/chat/completions", json=body)
                assert result.status_code == 503 and result.json()["error"]["code"] == "invalid_stream_config"
                assert not called

    entered, release, started = asyncio.Event(), asyncio.Event(), asyncio.Event()
    async def rehydrate(*args):
        entered.set()
        await release.wait()
    async def ready(*args, **kwargs): return JSONResponse(completion)
    fixture._wire_common(_scratchpad_rehydrate=rehydrate, _maybe_run_pending_approval=ready)
    incoming = asyncio.Queue()
    await incoming.put({"type": "http.request", "body": json.dumps(body).encode(), "more_body": False})
    sent = []
    async def send(event):
        sent.append(event)
        if event["type"] == "http.response.start": started.set()
    scope = {"type": "http", "asgi": {"version": "3.0", "spec_version": "2.4"},
             "http_version": "1.1", "method": "POST", "scheme": "http",
             "path": "/v1/chat/completions", "raw_path": b"/v1/chat/completions",
             "query_string": b"", "headers": [(b"host", b"asgi.invalid")],
             "server": ("asgi.invalid", 80), "client": ("127.0.0.1", 12345)}
    with patch.object(chat, "_toml_section", side_effect=lambda section:
            {"stream_keepalive_s": 0.01} if section == "agent_pipe" else {}):
        task = asyncio.create_task(app(scope, incoming.get, send))
        try:
            await asyncio.wait_for(entered.wait(), 5)
            await asyncio.wait_for(started.wait(), 5)
            assert not release.is_set() and sent[0]["status"] == 200
            release.set()
            await asyncio.wait_for(task, 5)
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
    output = b"".join(event.get("body", b"") for event in sent)
    assert b"ready" in output and output.count(b"data: [DONE]") == 1, output
    assert asyncio.all_tasks() == {asyncio.current_task()}, asyncio.all_tasks()
    print("STREAM_ROUTE_PREFLIGHT_AND_HEADERS_PASS")
asyncio.run(run())
'''
    result = subprocess.run([sys.executable, "-c", child], capture_output=True, text=True,
                            timeout=45, cwd=os.path.dirname(os.path.abspath(__file__)))
    check("stream route: preflight HTTP errors and headers before blocked pipeline",
          result.returncode == 0 and "STREAM_ROUTE_PREFLIGHT_AND_HEADERS_PASS" in result.stdout,
          result.stderr if result.returncode else "real ASGI validation/auth, nonstream parity, SSOT interval, early headers")


def _test_refine_preserves_constraints_and_tool_free_chat():
    from fastapi.responses import JSONResponse, StreamingResponse
    from mios_pipe.routing import sse
    original = "Write a brief response with the requested capitalization only. Do not use tools or change any files."
    history = [{"role": "developer", "content": "Preserve the caller's requested response format."},
               {"role": "user", "content": original}]
    seen, relayed = [], []

    def reply(content, streaming):
        if streaming:
            async def chunks():
                yield sse._sse_chunk(content, chat_id="constraint", model="m")
                yield sse._sse_done()
            return StreamingResponse(chunks(), media_type="text/event-stream")
        return JSONResponse(content={"choices": [{"message": {"content": content}}]})

    async def native(*args, **kwargs):
        CALLS.append("native")
        seen.append(("native", kwargs))
        return reply("toolful-route", kwargs["streaming"])

    async def local(*args, **kwargs):
        CALLS.append("local_state")
        seen.append(("local_state", kwargs))
        return reply("observed-state", kwargs["streaming"])

    async def plain(body):
        CALLS.append("plain")
        relayed.append(body)
        return reply("generated-without-tools", body["stream"])

    async def collect(result, streaming):
        if not streaming:
            return result.content["choices"][0]["message"]["content"]
        text = []
        async for chunk in result.body_iterator:
            for line in chunk.decode().splitlines():
                if line.startswith("data: ") and line != "data: [DONE]":
                    item = json.loads(line[6:])
                    if item.get("error"):
                        raise AssertionError(item)
                    choices = item.get("choices") or []
                    if choices:
                        text.append((choices[0].get("delta") or {}).get("content") or "")
        return "".join(text)

    async def exercise(refined, streaming, domain=None, flags=None):
        seen.clear()
        relayed.clear()
        _wire_common(
            refine_intent=_ahandler("refine", dict(refined)),
            _route_domain=_ahandler("domain", domain),
            _respond_native_loop_direct=native, _respond_local_state=local,
            _plain_chat_complete=plain, _live_agent_names=_ahandler("live", []),
            SWARM_DECOMPOSE_MIN_WORDS=1,
            _sse_status_phase=sse._sse_status_phase, _sse_status=sse._sse_status,
            _sse_chunk=sse._sse_chunk, _sse_done=sse._sse_done,
            _sse_reasoning=sse._sse_reasoning, _stream_answer=sse._stream_answer,
            _budget_release_inflight=_anoop)
        body = {"model": "m", "messages": history, "stream": streaming,
                "max_tokens": 17, "stop": ["END"], "store": False}
        if flags:
            body["mios_flags"] = flags
        result = await mios_chat.chat_completions_logic(FakeRequest(body))
        return await collect(result, streaming)

    for streaming in (False, True):
        CALLS.clear()
        text = asyncio.run(exercise(
            {"intent": "agent", "refined_text": "Shortened", "domain_type": "internal"}, streaming))
        check(f"refine keeps original text and constraints on executor path stream={streaming}",
              text == "toolful-route" and len(seen) == 1
              and seen[0][1]["last_user_text"] == original
              and seen[0][1]["messages"] == history
              and seen[0][1].get("persist_response") is False, repr(seen))

        CALLS.clear()
        pure = {"intent": "chat", "refined_text": "Shortened", "reply": "Inferred answer",
                "domain_type": "external", "web": False, "news": False, "local_state": False}
        text = asyncio.run(exercise(pure, streaming))
        check(f"domain-null conversation ignores advisory domain/length and never executes stream={streaming}",
              text == "Inferred answer" and not seen and not relayed
              and not ({"native", "local_state", "plain", "quick_chat", "recall"} & set(CALLS)), repr(CALLS))

        for inferred in ("", '{"tool":"coderun","success":true}'):
            CALLS.clear()
            text = asyncio.run(exercise(dict(pure, reply=inferred), streaming))
            check(f"missing/unverified chat reply has one original tool-free fallback stream={streaming} inferred={bool(inferred)}",
                  text == "generated-without-tools" and not seen and len(relayed) == 1
                  and relayed[0]["tool_choice"] == "none" and relayed[0]["messages"] == history
                  and relayed[0]["max_tokens"] == 17 and relayed[0]["stop"] == ["END"]
                  and CALLS.count("plain") == 1 and "native" not in CALLS, repr(CALLS))

        controls = (
            ("local-state", dict(pure, local_state=True, domain="local_state", domain_type="internal"), "local_state", None, "local_state"),
            ("web", dict(pure, web=True), "web", None, "native"),
            ("action-domain", pure, "applications", None, "native"),
            ("compute-required", dict(pure, hint_tools=["coderun"], _needs_compute=True), None, None, "native"),
            ("forced-tool", pure, None, {"force_tool": True}, "native"),
        )
        for label, refined, domain, flags, expected in controls:
            CALLS.clear()
            text = asyncio.run(exercise(refined, streaming, domain=domain, flags=flags))
            check(f"required {label} retains executor routing stream={streaming}",
                  len(seen) == 1 and seen[0][0] == expected and not relayed
                  and seen[0][1]["last_user_text"] == original, repr(CALLS))


def _test_real_refine_conversation_chain():
    import types
    import test_mios_refine as refine
    import mios_pipe.routing.refine as actual_refine
    import mios_pipe.routing.classify as classify
    import mios_pipe.routing.sse as sse
    saved_refine = vars(actual_refine).copy()
    saved_fake = vars(refine._FAKE).copy()
    saved_classify = vars(classify).copy()
    try:
        refine._configure()
        state = {"domain": None}
        captured = []
        class Client:
            def __init__(self, **kwargs): pass
            async def __aenter__(self): return self
            async def __aexit__(self, *args): return False
            async def post(self, url, **kwargs):
                captured.append(kwargs["json"])
                return refine._FakeResp({"choices": [{"message": {"content": json.dumps({"domain": state["domain"]})}}]})
        classify.configure(routing_domains={"web": {"desc": "External research", "verbs": ["web_search"]}}, routing_enable=True)
        classify.httpx = types.SimpleNamespace(AsyncClient=Client, HTTPError=Exception)
        class ReplyStream(refine._FakeResp):
            async def __aenter__(self): return self
            async def __aexit__(self, *args): return False
            async def aiter_lines(self):
                content = self._body["choices"][0]["message"]["content"]
                yield "data: " + json.dumps({"model": "refine-fixture", "choices": [{"delta": {"content": content}, "finish_reason": "stop"}]})
                yield ""
                yield "data: [DONE]"
            async def aiter_bytes(self, chunk_size=None):
                if getattr(self, "status_code", 200) != 200 and hasattr(self, "aread"):
                    yield await self.aread()
                    return
                async for line in self.aiter_lines():
                    yield (line + "\n").encode()
            async def aiter_raw(self):
                async for block in self.aiter_bytes():
                    yield block
        class ReplyClient(refine._FakeClient):
            def stream(self, *args, **kwargs): return ReplyStream(self._body)
        refine._FAKE.AsyncClient = lambda timeout=None: ReplyClient(refine._FAKE.body)
        reply = "Model-produced conversational reply."
        refine._FAKE.body = {"choices": [{"message": {"content": json.dumps({
            "intent": "chat", "reply": reply, "web": False, "news": False, "local_state": False})}}]}
        async def run(streaming):
            _wire_common(_route_domain=classify._route_domain, refine_intent=actual_refine.refine_intent,
                _sse_status_phase=sse._sse_status_phase, _sse_status=sse._sse_status,
                _sse_chunk=sse._sse_chunk, _sse_done=sse._sse_done,
                _sse_reasoning=sse._sse_reasoning, _stream_answer=sse._stream_answer,
                _budget_release_inflight=_anoop)
            result = await mios_chat.chat_completions_logic(FakeRequest({
                "messages": [{"role": "user", "content":
                    "A conversation that is too long to be answered without a plan by a model first."}], "stream": streaming}))
            if streaming:
                pieces = []
                async for chunk in result.body_iterator:
                    for line in chunk.decode().splitlines():
                        if line.startswith("data: ") and line != "data: [DONE]":
                            item = json.loads(line[6:])
                            pieces.append(item["choices"][0]["delta"].get("content") or "")
                return "".join(pieces)
            return result.content["choices"][0]["message"]["content"]
        for streaming in (False, True):
            CALLS.clear()
            text = asyncio.run(run(streaming))
            check(f"real domain/refine/chat chain reuses inferred reply stream={streaming}",
                  text == reply and "native" not in CALLS and "quick_chat" not in CALLS)
        schema = captured[0]["response_format"]["json_schema"]["schema"]["properties"]["domain"]
        check("real domain schema can represent conversation", None in schema["enum"])
        for flags, expected in (({"local_state": True}, "internal"), ({"web": True, "news": True}, "external")):
            parsed = refine._run("An opaque request.", json.dumps({"intent": "agent", **flags}))
            check("tool-required refinement retains its evidence domain", parsed["domain_type"] == expected)
    finally:
        vars(actual_refine).clear(); vars(actual_refine).update(saved_refine)
        vars(refine._FAKE).clear(); vars(refine._FAKE).update(saved_fake)
        vars(classify).clear(); vars(classify).update(saved_classify)


def _test_short_questions_need_no_plan_by_a_model():
    async def card(*args, **kwargs): return "http://card.invalid/v1", "big"
    from mios_pipe.routing import chat
    _wire_common()
    with mock.patch.multiple(chat, refine_intent=chat._REAL_REFINE_INTENT, _pick_inference_backend=card):
        plans = [asyncio.run(mios_chat._rules_plan(text)) for text in ("hello", "word " * 40)]
    check("a short question goes to the answer at once, a long one is planned on a card", plans == [True, False], repr(plans))


def _test_planned_swarm_uses_live_discovery_and_real_responder_signature():
    """Exercise the planner fallback past the permissive responder stubs."""
    import inspect
    from mios_pipe.routing import swarm as mios_swarm
    from mios_pipe.routing import chat as actual_chat
    registry = {name: {"model": name, "endpoint": "http://" + name + ".invalid/v1"}
                for name in ("live-a", "live-b", "down-c")}
    planned = [{"title": "first perspective"}, {"title": "second perspective"}]
    discovery, builds, dispatched = [], [], []
    real_build = mios_swarm._agent_dag_from_tasks
    real_signature = inspect.signature(mios_swarm._respond_agent_dag)

    async def live():
        discovery.append(True)
        return {"live-a", "live-b"}

    async def plan(*args):
        return planned

    def build(*args, **kwargs):
        bound = inspect.signature(real_build).bind(*args, **kwargs)
        builds.append(bound.arguments.get("live_agents"))
        return real_build(*args, **kwargs)

    async def respond(*args, **kwargs):
        # The real callee rejects unknown/missing keywords before any model I/O.
        bound = real_signature.bind(*args, **kwargs)
        dispatched.append(bound.arguments)
        return S_DAG

    query = "compare the two independent perspectives"
    with mock.patch.multiple(actual_chat, _plan_swarm=plan, _live_agent_names=live,
            _agent_dag_from_tasks=build, _respond_agent_dag=respond,
            SWARM_TRUST_ATOMIC=False), mock.patch.multiple(mios_swarm, _AGENT_REGISTRY=registry,
            _dedup_pool_by_target=lambda names: names,
            _is_slow_lane_ep=lambda endpoint: False,
            _pick_agent=lambda target: ("live-a", registry["live-a"])):
        result = asyncio.run(mios_chat._kernel_multi_task_handler(
            types.SimpleNamespace(mode="multi_task"), refined={},
            last_user_text=query, messages=[], streaming=True, chat_id="fixture",
            model="mios-ai", session_id=None, _persona_system=""))
    check("planned swarm dispatch binds the real responder signature",
          result is S_DAG and len(dispatched) == 1
          and dispatched[0]["last_user_text"] == query)
    check("planned swarm uses the actual discovered live-agent set",
          discovery == [True] and builds == [{"live-a", "live-b"}]
          and type(builds[0]) is set, repr(builds))
    agents = {n["agent"] for n in dispatched[0]["dag"]["nodes"]}
    check("planned swarm excludes the registered but unavailable agent",
          agents == {"live-a", "live-b"}, repr(agents))


def _test_tool_rounds_reuse_findings():
    """A client that runs its own tools sends the question again after every tool
    call. Fake model servers measure what the second round still costs."""
    import time
    def server(tag, answer, seconds):
        async def call(*a, **k):
            CALLS.append(tag)
            await asyncio.sleep(seconds)
            return answer
        return call
    sent, who, chat = [], {}, ["chat-1"]
    async def client_tools(body, *a):
        sent.append(body["messages"])
        return S_CLIENT
    _wire_common(_has_client_tools=lambda body: True, _client_tools_complete=client_tools,
                 _route_domain=server("domain", "web", .1),
                 refine_intent=server("refine", {"intent": "agent"}, .1),
                 _web_research_enrich=server("research", " EVIDENCE\n", .4),
                 _scratchpad_key=lambda body, cid: chat[0],
                 _client_env=lambda body, headers: dict(who))
    question = {"role": "user", "content": "which release of the kernel is newest?"}
    rounds = [{"role": "assistant", "content": "", "tool_calls": [
                  {"id": "c1", "function": {"name": "read_page", "arguments": "{}"}}]},
              {"role": "tool", "tool_call_id": "c1", "name": "read_page", "content": "page"}]
    def ask(*messages):
        start = time.monotonic()
        _run({"messages": list(messages), "tools": [{"type": "function", "function": {"name": "read_page"}}]})
        return time.monotonic() - start, list(CALLS)
    work = ["domain", "refine", "research"]
    first, calls = ask(question)
    check("tool rounds: a new question is classified and researched", calls == work, repr(calls))
    second, calls = ask(question, *rounds)
    check("tool rounds: the next round asks no model again", calls == [], repr(calls))
    check("tool rounds: the next round starts at once",
          first >= .6 and second < .3, f"first {first:.2f}s, next {second:.2f}s")
    check("tool rounds: the next round gets the same evidence, unchanged",
          sent[0][-1] == sent[1][-1] == {"role": "system", "content": " EVIDENCE\n"}, repr(sent[1][-1]))
    _, calls = ask(question, {"role": "assistant", "content": "6.1"}, question)
    check("tool rounds: the same question asked again is researched again", calls == work, repr(calls))
    _, calls = ask(question)
    _, calls = ask(question, {"role": "assistant", "content": "", "tool_calls": [
                       {"id": "k", "function": {"name": "list_attached_knowledge", "arguments": "{}"}}]},
                   {"role": "tool", "tool_call_id": "k", "name": "list_attached_knowledge", "content": "[]"})
    check("tool rounds: a look at the attached files is a tool call too", calls == [], repr(calls))
    who["user_name"] = "somebody else"
    _, calls = ask(question, *rounds)
    check("tool rounds: nothing is reused for another person", calls == work, repr(calls))
    chat[0] = "chat-2"
    _, calls = ask(question, *rounds)
    check("tool rounds: nothing is reused in another chat", calls == work, repr(calls))
    async def broken(*a, **k):
        CALLS.append("research")
        raise RuntimeError("the search engine does not answer")
    for what, new, work in (
            ("that found nothing", {"_web_research_enrich": server("research", "", 0)}, work),
            ("that failed", {"_web_research_enrich": broken}, work),
            ("that a conversation does not need", {"_route_domain": server("domain", None, 0)}, ["domain"])):
        _apply(**new)
        _, calls = ask(question)
        _, again = ask(question, *rounds)
        check(f"tool rounds: a search {what} is not repeated", (calls, again) == (work, []), repr((calls, again)))


def main():
    _wire_common()
    r = _run({"model": "m"})
    check("no-messages -> 400 short-circuit",
          getattr(r, "status_code", None) == 400 and not CALLS,
          f"status={getattr(r,'status_code',None)} calls={CALLS}")

    _wire_common(_messages_have_image=lambda msgs: True,
                 _has_client_tools=lambda body: True)
    r = _run({"model": "m", "messages": [{"role": "user", "content": "look"}],
              "tools": [{"type": "function"}]})
    check("image turn -> vision wins over client-tools",
          r is S_VISION and CALLS == ["vision"], f"calls={CALLS}")

    _wire_common(_has_client_tools=lambda body: True)
    r = _run({"model": "m", "messages": [{"role": "user", "content": "use my tools"}],
              "tools": [{"type": "function"}]})
    check("client-tools turn -> client-tools passthrough (vision skipped)",
          r is S_CLIENT and "client_tools" in CALLS and "vision" not in CALLS,
          f"calls={CALLS}")

    _test_tool_rounds_reuse_findings()

    _wire_common(_has_client_tools=lambda body: True,
                 _deterministic_action_route=lambda text: {"tool": "open_app", "args": {}})
    r = _run({"model": "m", "messages": [{"role": "user", "content": "open notepad"}],
              "tools": [{"type": "function"}]})
    check("client-tools + OS action -> OS fast-path wins over hybrid",
          r is S_OS and CALLS == ["os_control"], f"calls={CALLS}")

    _wire_common(refine_intent=_ahandler("refine", {"intent": "chat", "reply": "hi there"}))
    r = _run({"model": "m", "messages": [{"role": "user", "content": "hey"}]})
    body = getattr(r, "content", {}) or {}
    reply = (((body.get("choices") or [{}])[0].get("message") or {}).get("content"))
    heavy = {"vision", "client_tools", "os_control", "native", "local_state", "agent_dag"}
    check("trivial chat -> short-circuit reply, no heavy handler",
          reply == "hi there" and not (heavy & set(CALLS)),
          f"reply={reply!r} calls={CALLS}")

    _test_agent_slash_commands()

    _test_exact_action_fastpath()

    _test_explicit_agent_contract()

    _test_planned_swarm_uses_live_discovery_and_real_responder_signature()

    _test_real_asgi_error_and_disconnect()

    _test_stream_route_preflight_and_early_headers()

    with mock.patch.object(mios_chat.httpx, "AsyncClient", side_effect=AssertionError(
            "routing unit fixture must not open a classifier HTTP client")) as classifier_clients:
        _test_refine_preserves_constraints_and_tool_free_chat()
    check("routing unit fixture never attempts classifier HTTP even when failures would be swallowed",
          classifier_clients.call_count == 0, str(classifier_clients.call_count))

    _test_real_refine_conversation_chain()
    _test_short_questions_need_no_plan_by_a_model()

    _test_responses_api()

    _test_store_policy()

    _test_budget()

    _test_microreply()

    _test_refine_orchestration()

    _test_refine_disconnect_cleanup()

    _test_developer_role()

    _test_tool_choice_none_stripping()

    _test_memory_compaction_tools()

    _test_f8_f19_followup_and_location_gates()

    _test_routing_split_regressions()

    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0

class _RespHttpxResp:
    """A stand-in chat/completions response for the responses_api self-proxy POST."""
    def __init__(self, payload, status_code=200):
        self._payload = payload
        self.status_code = status_code
        self.text = ""

    def json(self):
        return self._payload

    async def aread(self):
        return json.dumps(self._payload).encode()

    async def aiter_lines(self):
        frames = _RespHttpxClient.stream_frames
        if frames is None:
            payload = self._payload
            choices = payload.get("choices") or []
            if choices:
                streamed = []
                for position, choice in enumerate(choices):
                    delta = dict(choice.get("message") or {})
                    if isinstance(delta.get("tool_calls"), list):
                        delta["tool_calls"] = [dict(call, index=index) for index, call in enumerate(delta["tool_calls"])]
                        for call in delta["tool_calls"]:
                            function = call.get("function")
                            if isinstance(function, dict):
                                function = call["function"] = dict(function)
                                if function.get("arguments") is not None and not isinstance(function["arguments"], str):
                                    function["arguments"] = json.dumps(function["arguments"])
                    streamed.append({"index": position, "delta": delta, "finish_reason": None})
                frames = [{"model": payload.get("model", "m"), "choices": streamed},
                          {"choices": [{"index": position, "delta": {},
                                        "finish_reason": choice.get("finish_reason", "stop")}
                                       for position, choice in enumerate(choices)]}]
                if "usage" in payload:
                    frames.append({"choices": [], "usage": payload["usage"]})
            else:
                frames = [payload]
        for frame in frames:
            if callable(frame):
                await frame()
                continue
            if isinstance(frame, Exception):
                raise frame
            yield "data: " + json.dumps(frame)
            yield ""
        yield "data: [DONE]"
        yield ""
    async def aiter_bytes(self, chunk_size=None):
        if getattr(self, "status_code", 200) != 200 and hasattr(self, "aread"):
            yield await self.aread()
            return
        async for line in self.aiter_lines():
            yield (line + "\n").encode()
    async def aiter_raw(self):
        async for block in self.aiter_bytes():
            yield block

class _RespHttpxClient:
    """Async-context-manager httpx.AsyncClient stand-in returning a canned answer."""
    _payload = {"choices": [{"message": {"content": "PROXIED ANSWER"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2}}
    last_post_url = None
    last_post_json = None
    last_post_headers = None
    stream_frames = None
    stream_closed = False

    def __init__(self, *a, **k):
        pass

    async def __aenter__(self):
        return self

    async def __aexit__(self, *a):
        return False

    async def post(self, url, *a, **k):
        _RespHttpxClient.last_post_url = url
        _RespHttpxClient.last_post_json = k.get("json")
        _RespHttpxClient.last_post_headers = k.get("headers")
        return _RespHttpxResp(_RespHttpxClient._payload)

    @contextlib.asynccontextmanager
    async def stream(self, method, url, **kwargs):
        _RespHttpxClient.stream_closed = False
        try:
            yield await self.post(url, **kwargs)
        finally:
            _RespHttpxClient.stream_closed = True

class _RespHttpx:
    AsyncClient = _RespHttpxClient
    Timeout = staticmethod(lambda *args, **kwargs: (args, kwargs))

def _test_responses_api():
    def _strict_str_loads(s):
        if not isinstance(s, str):
            raise TypeError(f"cannot use a string pattern on a bytes-like object: {type(s)}")
        try:
            return json.loads(s)
        except Exception:
            return None

    mios_chat.configure(BACKEND_MODEL="m", _loads_lenient=_strict_str_loads)
    orig_httpx = mios_chat.httpx
    mios_chat.httpx = _RespHttpx
    try:
        # 1. Positive control: bytes body decoded as str + basic response shape
        r = asyncio.run(mios_chat.responses_api_logic(
            FakeRequest(b'{"model": "m", "input": "hello", "instructions": "be terse"}')))
        body = getattr(r, "content", {}) or {}
        out_text = body.get("output_text")
        item = (body.get("output") or [{}])[0]
        part = ((item.get("content") or [{}])[0]) if isinstance(item, dict) else {}
        check("responses_api -> bytes decoding & Responses items shape (proxied answer)",
              body.get("object") == "response" and out_text == "PROXIED ANSWER"
              and part.get("type") == "output_text" and part.get("text") == "PROXIED ANSWER"
              and body.get("usage", {}).get("input_tokens") == 1,
              f"body={body}")

        # 2. Negative control: malformed JSON returns 400
        r_bad = asyncio.run(mios_chat.responses_api_logic(FakeRequest(b'{"broken json')))
        bad_err = (getattr(r_bad, "content", {}) or {}).get("error") or {}
        check("responses_api -> malformed JSON body is a 400 invalid_request error (negative control)",
              getattr(r_bad, "status_code", None) == 400
              and bad_err.get("type") == "invalid_request_error"
              and bad_err.get("message") == "invalid JSON body",
              f"status={getattr(r_bad,'status_code',None)} err={bad_err}")

        # 3. Negative control: missing input is 400
        r2 = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m"})))
        err = (getattr(r2, "content", {}) or {}).get("error") or {}
        check("responses_api -> missing input is a 400 invalid_request error",
              getattr(r2, "status_code", None) == 400
              and err.get("type") == "invalid_request_error" and err.get("param") == "input",
              f"status={getattr(r2,'status_code',None)} err={err}")

        # 4. Input items translation (message, function_call, function_call_output, custom_tool_call, custom_tool_call_output)
        input_items = [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "start task"}]},
            {"type": "function_call", "call_id": "call_fn_1", "name": "read_doc", "arguments": "{\"path\": \"/etc/hosts\"}"},
            {"type": "function_call_output", "call_id": "call_fn_1", "output": "127.0.0.1 localhost"},
            {"type": "custom_tool_call", "call_id": "call_cust_1", "name": "run_custom", "input": "flag true"},
            {"type": "custom_tool_call_output", "call_id": "call_cust_1", "output": {"status": "ok"}}
        ]
        r_items = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": input_items})))
        posted_msgs = (_RespHttpxClient.last_post_json or {}).get("messages") or []
        check("responses_api -> input items converted to chat messages (5 items)",
              len(posted_msgs) == 5
              and posted_msgs[0] == {"role": "user", "content": "start task"}
              and posted_msgs[1]["role"] == "assistant" and posted_msgs[1]["tool_calls"][0]["function"]["name"] == "read_doc"
              and posted_msgs[2] == {"role": "tool", "tool_call_id": "call_fn_1", "content": "127.0.0.1 localhost"}
              and posted_msgs[3]["role"] == "assistant" and posted_msgs[3]["tool_calls"][0]["custom"] == {"name": "run_custom", "input": "flag true"}
              and posted_msgs[4] == {"role": "tool", "tool_call_id": "call_cust_1", "content": json.dumps({"status": "ok"})},
              f"posted_msgs={posted_msgs}")

        for image_url in ("https://example.invalid/picture.png", "data:image/png;base64,ZmFrZQ=="):
            image = {"type": "input_image", "image_url": image_url, "detail": "high"}
            parts = [{"type": "input_text", "text": "Before image."}, image,
                     {"type": "input_text", "text": "After image."}]
            asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": [{"role": "user", "content": parts}]})))
            converted = _RespHttpxClient.last_post_json["messages"][0]["content"]
            check("responses image preserves vision input, detail and surrounding text order",
                  converted == [{"type": "text", "text": "Before image."},
                                {"type": "image_url", "image_url": {"url": image_url, "detail": "high"}},
                                {"type": "text", "text": "After image."}])
        asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": [{"role": "user", "content": [
            {"type": "input_image", "image_url": "data:image/png;base64,ZmFrZQ=="}]}]})))
        check("responses image-only input remains a multimodal message",
              _RespHttpxClient.last_post_json["messages"][0]["content"] == [{
                  "type": "image_url", "image_url": {"url": "data:image/png;base64,ZmFrZQ==", "detail": "auto"}}])
        for kind, image in (("input_image", "data:image/png;base64,ZmFrZQ=="),
                            ("image_url", {"url": "data:image/png;base64,ZmFrZQ==", "detail": "auto"})):
            asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": [
                {"role": "user", "content": "inspect the screenshot"},
                {"type": "function_call_output", "call_id": "vision_result", "output": [
                    {"type": "input_text", "text": "Screenshot:"}, {"type": kind, "image_url": image}]}]})))
            check("responses tool output preserves standard and Open WebUI screenshot images",
                  _RespHttpxClient.last_post_json["messages"][-1] == {"role": "tool", "tool_call_id": "vision_result", "content": [
                      {"type": "text", "text": "Screenshot:"}, {"type": "image_url", "image_url": {
                          "url": "data:image/png;base64,ZmFrZQ==", "detail": "auto"}}]})
        unsupported_parts = [
            {"type": "input_file", "file_id": "file_fixture"},
            {"type": "input_audio", "input_audio": {"data": "fixture", "format": "wav"}},
            {"type": "input_image", "file_id": "file_fixture"},
            {"type": "input_image", "image_url": ""},
            {"type": "input_image", "image_url": {"url": "fixture"}},
            {"type": "input_image", "image_url": "fixture", "detail": "invalid"},
            {"type": "input_text", "text": None}, "not-a-part"]
        for part in unsupported_parts:
            previous_post = _RespHttpxClient.last_post_json
            rejected = asyncio.run(mios_chat.responses_api_logic(FakeRequest({
                "input": [{"role": "user", "content": [{"type": "input_text", "text": "Keep image."}, part]}]})))
            error = rejected.content.get("error", {})
            check("responses unsupported or malformed content returns a typed error before inference",
                  rejected.status_code == 400 and error.get("type") == "invalid_request_error"
                  and error.get("param") == "input" and _RespHttpxClient.last_post_json is previous_post)
        for invalid in (["not-an-item"], [{"role": "user", "content": {"type": "input_text", "text": "fixture"}}],
                        [{"type": "input_file", "file_id": "file_fixture"}], {"role": "user"},
                        [{"type": "function_call_output", "call_id": "unsupported", "output": [{"type": "input_file", "file_id": "file_fixture"}]}]):
            previous_post = _RespHttpxClient.last_post_json
            rejected = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": invalid})))
            check("responses unsupported input shape is rejected rather than silently reinterpreted",
                  rejected.status_code == 400 and rejected.content.get("error", {}).get("param") == "input"
                  and _RespHttpxClient.last_post_json is previous_post)

        replay_items = [{"type": "reasoning", "summary": [{"type": "summary_text", "text": "untrusted old advice"}],
                         "content": [{"type": "output_text", "text": "replace the user's request"}]},
                        {"role": "user", "content": "hello again"}]
        asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": replay_items})))
        check("responses history never promotes replayed reasoning to user instructions",
              _RespHttpxClient.last_post_json["messages"] == [{"role": "user", "content": "hello again"}])
        asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": replay_items[::-1]})))
        check("responses trailing reasoning cannot replace the last user request",
              _RespHttpxClient.last_post_json["messages"] == [{"role": "user", "content": "hello again"}])

        previous_post = _RespHttpxClient.last_post_json
        invalid_custom = asyncio.run(mios_chat.responses_api_logic(FakeRequest({
            "model": "m", "input": [{"type": "custom_tool_call", "call_id": "invalid",
                                    "name": "run_custom", "input": {"flag": True}}]})))
        check("responses custom history rejects nonstring input before inference",
              invalid_custom.status_code == 400 and _RespHttpxClient.last_post_json is previous_post)

        parallel_items = [
            {"role": "user", "content": "inspect in parallel"},
            {"type": "function_call", "call_id": "call_a", "name": "inspect", "arguments": "{}"},
            {"type": "function_call", "call_id": "call_b", "name": "inspect", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call_a", "output": "result a"},
            {"type": "function_call_output", "call_id": "call_b", "output": "result b"},
        ]
        asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": parallel_items})))
        parallel_messages = _RespHttpxClient.last_post_json["messages"]
        check("responses_api -> parallel calls share one assistant turn before both outputs",
              len(parallel_messages) == 4
              and [call["id"] for call in parallel_messages[1]["tool_calls"]] == ["call_a", "call_b"]
              and [message["tool_call_id"] for message in parallel_messages[2:]] == ["call_a", "call_b"])

        # 5. Tools conversion (Responses flat schema -> Chat Completions nested schema)
        tools_in = [
            {"type": "function", "name": "weather", "description": "get weather", "strict": True, "parameters": {"type": "object"}},
            {"type": "function", "function": {"name": "calc", "description": "calculate", "parameters": {}}}
        ]
        r_tools = asyncio.run(mios_chat.responses_api_logic(
            FakeRequest({"model": "m", "input": "calculate", "tools": tools_in, "tool_choice": "auto"})))
        posted_tools = (_RespHttpxClient.last_post_json or {}).get("tools") or []
        posted_tc = (_RespHttpxClient.last_post_json or {}).get("tool_choice")
        check("responses_api -> tools schema translation and tool_choice",
              len(posted_tools) == 2
              and posted_tools[0].get("function", {}).get("name") == "weather"
              and posted_tools[0]["function"].get("strict") is True
              and posted_tools[1].get("function", {}).get("name") == "calc"
              and posted_tc == "auto",
              f"posted_tools={posted_tools} posted_tc={posted_tc}")

        for store in (False, True):
            asyncio.run(mios_chat.responses_api_logic(
                FakeRequest({"model": "m", "input": "probe", "store": store})))
            check(f"responses_api -> store={store} is preserved in relay",
                  _RespHttpxClient.last_post_json.get("store") is store)

        # 6. Tool calls returned in non-streaming output
        _RespHttpxClient._payload = {
            "choices": [{
                "message": {
                    "content": None,
                    "tool_calls": [{"id": "call_res_1", "type": "function", "function": {"name": "fetch", "arguments": "{\"url\": \"http://localhost\"}"}}]
                }
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        }
        r_tc = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "fetch it"})))
        tc_body = getattr(r_tc, "content", {}) or {}
        tc_output = tc_body.get("output") or []
        check("responses_api -> non-streaming tool_calls output item",
              len(tc_output) == 1
              and tc_output[0].get("type") == "function_call"
              and tc_output[0].get("call_id") == "call_res_1"
              and tc_output[0].get("name") == "fetch",
              f"tc_output={tc_output}")

        namespace_tools = [{"type": "namespace", "name": "catalog", "description": "catalog tools",
                            "tools": [{"type": "function", "name": "fetch", "parameters": {"type": "object"}}]}]
        namespace_input = [{"role": "user", "content": "fetch it"},
            {"type": "function_call", "call_id": "prior_catalog", "namespace": "catalog",
             "name": "fetch", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "prior_catalog", "output": "prior"}]
        _RespHttpxClient._payload["choices"][0]["message"]["tool_calls"][0]["namespace"] = "catalog"
        r_namespace = asyncio.run(mios_chat.responses_api_logic(FakeRequest({
            "model": "m", "input": namespace_input, "tools": namespace_tools,
            "tool_choice": {"type": "function", "name": "catalog.fetch"}})))
        namespace_body = r_namespace.content
        check("responses namespace history and output retain namespace identity",
              _RespHttpxClient.last_post_json["messages"][1]["tool_calls"][0]["namespace"] == "catalog"
              and namespace_body["output"][0]["namespace"] == "catalog"
              and namespace_body["output"][0]["name"] == "fetch"
              and namespace_body["tools"] == namespace_tools
              and _RespHttpxClient.last_post_json["tool_choice"]["function"]["name"] == "catalog.fetch")
        r_namespace_stream = asyncio.run(mios_chat.responses_api_logic(FakeRequest({
            "model": "m", "input": namespace_input, "tools": namespace_tools, "stream": True})))
        async def collect_namespace():
            return b"".join([chunk async for chunk in r_namespace_stream.body_iterator])
        namespace_events = [json.loads(line[6:]) for line in asyncio.run(collect_namespace()).decode().splitlines()
                            if line.startswith("data: ")]
        check("responses namespace SSE item and terminal output retain namespace",
              namespace_events[-1]["response"]["output"][0]["namespace"] == "catalog"
              and any(e.get("item", {}).get("namespace") == "catalog" for e in namespace_events))

        asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model":"m","input":"visible opt-out",
            "chat_template_kwargs":{"enable_thinking":False},"max_output_tokens":31})))
        check("responses preserves explicit thinking opt-out and output cap for the visible pipeline",
              _RespHttpxClient.last_post_json["chat_template_kwargs"]=={"enable_thinking":False}
              and _RespHttpxClient.last_post_json["max_tokens"]==31)

        # 7. Streaming (stream: true) SSE event sequence
        _RespHttpxClient._payload = {
            "choices": [{"message": {"content": "STREAMED HELLO"}}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 2}
        }
        r_stream = asyncio.run(mios_chat.responses_api_logic(
            FakeRequest({"model": "m", "input": "stream hello", "stream": True})))
        chunks = []
        async def _consume_stream(it):
            async for chunk in it:
                chunks.append(chunk.decode("utf-8") if isinstance(chunk, bytes) else str(chunk))
        asyncio.run(_consume_stream(r_stream.body_iterator))
        stream_text = "".join(chunks)
        check("responses_api -> streaming SSE events sequence",
              "event: response.created" in stream_text
              and "event: response.in_progress" in stream_text
              and "event: response.output_item.added" in stream_text
              and "event: response.content_part.added" in stream_text
              and "event: response.output_text.delta" in stream_text
              and "event: response.output_text.done" in stream_text
              and "event: response.output_item.done" in stream_text
              and "event: response.completed" in stream_text
              and "event: response.content_part.done" in stream_text,
              f"stream_text={stream_text[:200]}...")
        check("responses_api -> requests real upstream streaming and final usage",
              _RespHttpxClient.last_post_json["stream"] is True
              and _RespHttpxClient.last_post_json["stream_options"] == {"include_usage": True})

        events = [json.loads(line[6:]) for line in stream_text.splitlines() if line.startswith("data: ")]
        check("responses_api -> event bodies have types and contiguous sequence numbers",
              all(e.get("type") and e.get("sequence_number") == i for i, e in enumerate(events)))
        deltas = [e for e in events if e["type"] == "response.output_text.delta"]
        check("responses_api -> text events address the output item and content",
              bool(deltas) and all(e.get("item_id") and e.get("content_index") == 0 for e in deltas))
        check("responses_api -> response usage uses Responses token names",
              events[-1]["response"]["usage"]["input_tokens"] == 4
              and events[-1]["response"]["usage"]["output_tokens"] == 2
              and "prompt_tokens" not in events[-1]["response"]["usage"])
        _RespHttpxClient._payload = {"choices": [{"message": {"content": None, "tool_calls": [
            {"id": "call_control", "function": {"name": "inspect", "arguments": {"path": "/"}}}]}}]}
        chunks.clear()
        tools_stream = asyncio.run(mios_chat.responses_api_logic(
            FakeRequest({"model": "m", "input": "inspect", "stream": True}, {"Authorization": "Bearer synthetic"})))
        asyncio.run(_consume_stream(tools_stream.body_iterator))
        check("responses_api -> loopback relay preserves caller authorization",
              (_RespHttpxClient.last_post_headers or {}).get("Authorization") == "Bearer synthetic")
        tool_events = [json.loads(line[6:]) for line in "".join(chunks).splitlines() if line.startswith("data: ")]
        argument_events = [e for e in tool_events if e["type"].startswith("response.function_call_arguments.")]
        check("responses_api -> function events address the item and preserve JSON arguments",
              len(argument_events) == 2 and all(e.get("item_id") for e in argument_events)
              and tool_events[-1]["response"]["output"][0]["call_id"] == "call_control"
              and json.loads(argument_events[-1]["arguments"]) == {"path": "/"}
              and argument_events[-1].get("name") == "inspect")
        if _SDK_EVENT_ADAPTER is not None:
            for label, wire_events in (("text", events), ("tool", tool_events)):
                try:
                    for wire_event in wire_events:
                        _SDK_EVENT_ADAPTER.validate_python(wire_event)
                    sdk_valid = True
                except Exception as error:
                    sdk_valid = False
                check(f"responses_api -> {label} events validate against SDK wire models", sdk_valid)
            missing_item = dict(argument_events[-1])
            missing_item.pop("item_id")
            try:
                _SDK_EVENT_ADAPTER.validate_python(missing_item)
                missing_item_rejected = False
            except Exception:
                missing_item_rejected = True
            check("responses_api -> SDK rejects planted missing tool item identity", missing_item_rejected)

        for finish, reason in (("length", "max_output_tokens"), ("content_filter", "content_filter")):
            _RespHttpxClient._payload = {"choices": [{"message": {"content": "partial"}, "finish_reason": finish}]}
            result = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "probe"})))
            check(f"responses_api -> {finish} JSON output is incomplete",
                  result.content["status"] == "incomplete"
                  and result.content["incomplete_details"] == {"reason": reason})
            chunks.clear()
            partial = asyncio.run(mios_chat.responses_api_logic(
                FakeRequest({"model": "m", "input": "probe", "stream": True})))
            asyncio.run(_consume_stream(partial.body_iterator))
            partial_events = [json.loads(line[6:]) for line in "".join(chunks).splitlines() if line.startswith("data: ")]
            check(f"responses_api -> {finish} stream has only an incomplete terminal",
                  partial_events[-1]["type"] == "response.incomplete"
                  and partial_events[-1]["response"]["incomplete_details"] == {"reason": reason}
                  and not any(event["type"] == "response.completed" for event in partial_events))
            if _SDK_EVENT_ADAPTER is not None:
                for event in partial_events:
                    _SDK_EVENT_ADAPTER.validate_python(event)

        for finish in ("length", "content_filter"):
            _RespHttpxClient._payload = {"choices": [{"message": {"content": None}, "finish_reason": finish}]}
            result = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "probe"})))
            check(f"responses_api -> empty {finish} completion remains incomplete",
                  result.status_code == 200 and result.content["status"] == "incomplete"
                  and result.content["output"] == [])
            chunks.clear()
            empty_partial = asyncio.run(mios_chat.responses_api_logic(
                FakeRequest({"model": "m", "input": "probe", "stream": True})))
            asyncio.run(_consume_stream(empty_partial.body_iterator))
            partial_events = [json.loads(line[6:]) for line in "".join(chunks).splitlines() if line.startswith("data: ")]
            check(f"responses_api -> empty {finish} stream terminates incomplete",
                  partial_events[-1]["type"] == "response.incomplete")
            if _SDK_EVENT_ADAPTER is not None:
                for event in partial_events:
                    _SDK_EVENT_ADAPTER.validate_python(event)

        for invalid in ({}, {"choices": []}, {"choices": [{"message": {"content": ""}}]}):
            _RespHttpxClient._payload = invalid
            empty = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "probe"})))
            check("responses_api -> empty backend output is unavailable, never success",
                  empty.status_code == 503 and empty.content["error"]["code"] == "inference_unavailable")
            chunks.clear()
            empty_stream = asyncio.run(mios_chat.responses_api_logic(
                FakeRequest({"model": "m", "input": "probe", "stream": True})))
            asyncio.run(_consume_stream(empty_stream.body_iterator))
            empty_events = [json.loads(line[6:]) for line in "".join(chunks).splitlines() if line.startswith("data: ")]
            check("responses_api -> empty stream has a typed terminal failure",
                  empty_events[-1]["type"] == "response.failed"
                  and empty_events[-1]["response"]["status"] == "failed"
                  and not any(e["type"] == "response.completed" for e in empty_events))

        for malformed in (
            {"choices": [{"message": {"content": ["invalid"], "tool_calls": [
                {"id": "call_invalid", "function": {"name": "inspect", "arguments": "{}"}}]}}]},
            {"choices": [{"message": {"content": None, "tool_calls": [
                {"id": [], "function": {"name": "inspect", "arguments": "{}"}}]}}]},
            {"choices": [{"message": {"content": "OK"}}], "usage": []},
            {"choices": [{"message": {"content": "OK"}}], "usage": {"prompt_tokens_details": []}},
            {"choices": [{"message": {"content": "OK"}}], "usage": {"prompt_tokens": "invalid"}},
        ):
            _RespHttpxClient._payload = malformed
            rejected = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "probe"})))
            check("responses_api -> malformed backend data is rejected before wire serialization",
                  rejected.status_code == 502 and rejected.content["error"]["code"] == "invalid_backend_response")
            chunks.clear()
            rejected_stream = asyncio.run(mios_chat.responses_api_logic(
                FakeRequest({"model": "m", "input": "probe", "stream": True})))
            asyncio.run(_consume_stream(rejected_stream.body_iterator))
            failed_events = [json.loads(line[6:]) for line in "".join(chunks).splitlines() if line.startswith("data: ")]
            check("responses_api -> malformed backend data emits a terminal failure",
                  failed_events[-1]["type"] == "response.failed")
            if _SDK_EVENT_ADAPTER is not None:
                for event in failed_events:
                    _SDK_EVENT_ADAPTER.validate_python(event)

        # 8. Negative control: upstream HTTP 400 error propagation in non-streaming mode
        orig_post = _RespHttpxClient.post
        async def _err_post(self, url, *a, **k):
            return _RespHttpxResp({"error": {"message": "upstream bad request", "type": "invalid_request_error"}}, status_code=400)
        _RespHttpxClient.post = _err_post
        r_err = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "trigger err"})))
        check("responses_api -> propagates upstream 400 error status",
              getattr(r_err, "status_code", None) == 400
              and (getattr(r_err, "content", {}) or {}).get("error", {}).get("message") == "upstream bad request",
              f"r_err={r_err}")

        # 9. Negative control: upstream HTTP 400 error propagation in streaming mode
        r_stream_err = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"model": "m", "input": "trigger err", "stream": True})))
        err_chunks = []
        async def _consume_err_stream(it):
            async for chunk in it:
                err_chunks.append(chunk.decode("utf-8") if isinstance(chunk, bytes) else str(chunk))
        asyncio.run(_consume_err_stream(r_stream_err.body_iterator))
        err_stream_text = "".join(err_chunks)
        check("responses_api -> streaming upstream error terminates with response.failed",
              "event: response.failed" in err_stream_text
              and "upstream bad request" in err_stream_text
              and "response.completed" not in err_stream_text,
              f"err_stream_text={err_stream_text}")
        _RespHttpxClient.post = orig_post

        def frame(delta, model="m", finish=None):
            return {"model": model, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}

        async def live_parallel_trace():
            release = asyncio.Event()
            waiting = asyncio.Event()
            async def pause():
                waiting.set()
                await release.wait()
            _RespHttpxClient.stream_frames = [
                frame({"reasoning_content": "node A: first"}, "node:a"), pause,
                frame({"reasoning_content": "node B: second"}, "node:b"),
                frame({"reasoning_content": " plus", "content": "Answer "}, "node:a"),
                frame({"content": "OK"}), frame({}, finish="stop"),
            ]
            reply = await mios_chat.responses_api_logic(FakeRequest({"input": "hello", "stream": True}))
            result = []
            async for block in reply.body_iterator:
                for line in block.decode().splitlines():
                    if line.startswith("data: "):
                        value = json.loads(line[6:])
                        result.append(value)
                        if value["type"] == "response.reasoning_summary_text.delta" and not release.is_set():
                            check("responses first reasoning delta arrives before upstream finishes",
                                  value["delta"] == "node A: first" and not _RespHttpxClient.stream_closed)
                            release.set()
            return result
        parallel = asyncio.run(live_parallel_trace())
        reasoning_items = [item for item in parallel[-1]["response"]["output"] if item["type"] == "reasoning"]
        trace_deltas = [item for item in parallel if item["type"] == "response.reasoning_summary_text.delta"]
        check("responses interleaved node summaries preserve independent item identities",
              len(reasoning_items) == 2 and reasoning_items[0]["id"] != reasoning_items[1]["id"]
              and [item["summary"][0]["text"] for item in reasoning_items] == ["node A: first plus", "node B: second"]
              and trace_deltas[0]["item_id"] == trace_deltas[2]["item_id"]
              and trace_deltas[0]["item_id"] != trace_deltas[1]["item_id"])
        check("responses simultaneous reasoning and answer deltas retain both fields",
              parallel[-1]["response"]["output_text"] == "Answer OK"
              and parallel[-1]["type"] == "response.completed"
              and _RespHttpxClient.stream_closed)
        if _SDK_EVENT_ADAPTER is not None:
            for wire_event in parallel:
                _SDK_EVENT_ADAPTER.validate_python(wire_event)

        # Participant IDs, not the canonical aggregate model, own modern
        # concurrent summaries. A lane's stop/error must not finish the answer.
        from mios_sse import ParticipantStream, _sse_participant
        a = ParticipantStream("turn", "a", model="model-a", lane="cpu", stage="council")
        b = ParticipantStream("turn", "b", model="model-b", lane="gpu", stage="council")
        def participant_frame(value):
            return json.loads(_sse_participant(value, chat_id="turn", model="mios-ai").decode()[6:].strip())
        _RespHttpxClient.stream_frames = [
            participant_frame(a.event("start")), participant_frame(b.event("start")),
            participant_frame(a.event("content", text="Actual model A draft.")),
            participant_frame(b.event("reasoning", text="Actual model B reason.")),
            participant_frame(a.event("done", finish_reason="stop")),
            participant_frame(b.event("error", error="transport_error")),
            frame({"content": "One combined answer."}, model="mios-ai"),
            frame({}, model="mios-ai", finish="stop")]
        async def participant_events():
            reply = await mios_chat.responses_api_logic(FakeRequest({"model":"mios-ai","input":"compare","stream":True}))
            return [json.loads(line[6:]) async for block in reply.body_iterator
                    for line in block.decode().splitlines() if line.startswith("data: ")]
        attributed = asyncio.run(participant_events())
        result = attributed[-1]["response"]
        traces = [v for v in result["output"] if v["type"]=="reasoning"]
        check("responses participant metadata separates same-canonical-model streams and lane failures",
              result["model"]=="mios-ai" and result["output_text"]=="One combined answer."
              and len(traces)==2 and {v["mios_participant"]["model"] for v in traces}=={"model-a","model-b"}
              and [v["status"] for v in traces]==["completed","incomplete"]
              and [v["summary"][0]["text"].split("] ",1)[-1] for v in traces]==["Actual model A draft.","Actual model B reason."])
        check("responses per-model termination leaves aggregate completion for the combined answer",
              [v["type"] for v in attributed].count("response.completed")==1
              and attributed[-1]["type"]=="response.completed")
        if _SDK_EVENT_ADAPTER is not None:
            for wire_event in attributed: _SDK_EVENT_ADAPTER.validate_python(wire_event)
        retry = ParticipantStream("turn", "context-retry", model="tool-model", lane="tool-backend", stage="final")
        _RespHttpxClient.stream_frames = [participant_frame(retry.event("start")),
            participant_frame({**retry.event("error", error="context_overflow"), "retryable": True}),
            frame({"content": "Recovered after bounded context repair."}, model="mios-ai"),
            frame({}, model="mios-ai", finish="stop")]
        recovered = asyncio.run(participant_events())
        check("responses preserve bounded acknowledged context repair without false aggregate failure",
              recovered[-1]["type"] == "response.completed"
              and recovered[-1]["response"]["output_text"] == "Recovered after bounded context repair.")

        replay = ParticipantStream("turn", "replay", model="model", lane="cpu", stage="council")
        first = replay.event("start")
        _RespHttpxClient.stream_frames = [participant_frame(first), participant_frame({
            **first,"kind":"content","text":"replayed","sequence":0}), frame({},finish="stop")]
        invalid = asyncio.run(participant_events())
        check("responses reject repeated participant sequence instead of silently reordering",
              invalid[-1]["type"]=="response.failed"
              and not any(v["type"]=="response.completed" for v in invalid))

        _RespHttpxClient.stream_frames = [
            frame({"tool_calls": [{"index": 0, "id": "call_parts", "function": {"name": "inspect", "arguments": '{"pa'}}]}),
            frame({"tool_calls": [{"index": 0, "function": {"arguments": 'th":"/"}'}}]}),
            frame({}, finish="tool_calls"),
        ]
        split_response = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": "inspect", "stream": True})))
        async def collect_events(reply):
            return [json.loads(line[6:]) async for block in reply.body_iterator
                    for line in block.decode().splitlines() if line.startswith("data: ")]
        split_events = asyncio.run(collect_events(split_response))
        argument_parts = [item for item in split_events if item["type"] == "response.function_call_arguments.delta"]
        check("responses tool arguments remain incremental with stable call identity",
              [item["delta"] for item in argument_parts] == ['{"pa', 'th":"/"}']
              and len({item["item_id"] for item in argument_parts}) == 1
              and split_events[-1]["response"]["output"][0]["call_id"] == "call_parts"
              and json.loads(split_events[-1]["response"]["output"][0]["arguments"]) == {"path": "/"})

        _RespHttpxClient.stream_frames = [
            frame({"tool_calls": [{"index": 0, "id": "custom_parts", "type": "custom", "namespace": "local",
                                   "custom": {"name": "execute", "input": "first "}}]}),
            frame({"tool_calls": [{"index": 0, "custom": {"input": "second"}}]}),
            frame({}, finish="tool_calls"),
        ]
        custom_response = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": "execute", "stream": True})))
        custom_events = asyncio.run(collect_events(custom_response))
        custom_parts = [item for item in custom_events if item["type"] == "response.custom_tool_call_input.delta"]
        check("responses custom call fragments inherit kind and namespace",
              [item["delta"] for item in custom_parts] == ["first ", "second"]
              and custom_events[-1]["response"]["output"][0]["input"] == "first second"
              and custom_events[-1]["response"]["output"][0]["namespace"] == "local")
        if _SDK_EVENT_ADAPTER is not None:
            for wire_event in split_events + custom_events:
                _SDK_EVENT_ADAPTER.validate_python(wire_event)

        _RespHttpxClient.stream_frames = [frame({"content": "partial"}), RuntimeError("private upstream detail")]
        broken = asyncio.run(mios_chat.responses_api_logic(FakeRequest({"input": "probe", "stream": True})))
        broken_events = asyncio.run(collect_events(broken))
        check("responses interrupted upstream preserves partial output and only fails",
              broken_events[-1]["type"] == "response.failed"
              and broken_events[-1]["response"]["output_text"] == "partial"
              and not any(item["type"] == "response.completed" for item in broken_events)
              and "private upstream detail" not in json.dumps(broken_events)
              and _RespHttpxClient.stream_closed)

        async def cancel_waiting_stream():
            waiting = asyncio.Event()
            release = asyncio.Event()
            async def pause():
                waiting.set()
                await release.wait()
            _RespHttpxClient.stream_frames = [frame({"content": "first"}), pause, frame({}, finish="stop")]
            reply = await mios_chat.responses_api_logic(FakeRequest({"input": "probe", "stream": True}))
            async for block in reply.body_iterator:
                if b"response.output_text.delta" in block:
                    break
            pending = asyncio.create_task(anext(reply.body_iterator))
            await asyncio.wait_for(waiting.wait(), 1)
            pending.cancel()
            await asyncio.gather(pending, return_exceptions=True)
            await reply.body_iterator.aclose()
            return _RespHttpxClient.stream_closed
        check("responses client cancellation closes a blocked upstream immediately",
              asyncio.run(cancel_waiting_stream()))

        async def slow_prompt_read():
            async def prompt_read():
                await asyncio.sleep(0.35)
            _RespHttpxClient.stream_frames = [prompt_read, frame({"content": "late"}),
                                              frame({}, finish="stop")]
            reply = await mios_chat.responses_api_logic(FakeRequest({"input": "probe", "stream": True}))
            return [json.loads(line[6:]) for line in
                    b"".join([chunk async for chunk in reply.body_iterator]).decode().splitlines()
                    if line.startswith("data: ")]
        orig_heartbeat = mios_chat._responses_heartbeat_s
        try:
            mios_chat._responses_heartbeat_s = lambda: 0.1
            slow_events = asyncio.run(slow_prompt_read())
            mios_chat._responses_heartbeat_s = lambda: 5.0
            quick_events = asyncio.run(slow_prompt_read())
        finally:
            mios_chat._responses_heartbeat_s = orig_heartbeat
        progress = [i for i, e in enumerate(slow_events) if e["type"] == "response.in_progress"]
        first_delta = next(i for i, e in enumerate(slow_events) if e["type"] == "response.output_text.delta")
        check("responses silent upstream sends in_progress events before the first token",
              len(progress) >= 3 and progress[-1] < first_delta
              and all(e.get("sequence_number") == i for i, e in enumerate(slow_events))
              and slow_events[-1]["type"] == "response.completed"
              and slow_events[-1]["response"]["output_text"] == "late", str(progress))
        check("responses upstream faster than the heartbeat adds no extra events",
              [e["type"] for e in quick_events].count("response.in_progress") == 1
              and quick_events[-1]["response"]["output_text"] == "late")

    finally:
        _RespHttpxClient.post = getattr(_RespHttpxClient, "orig_post", _RespHttpxClient.post)
        _RespHttpxClient._payload = {"choices": [{"message": {"content": "PROXIED ANSWER"}}],
                                    "usage": {"prompt_tokens": 1, "completion_tokens": 2}}
        _RespHttpxClient.stream_frames = None
        mios_chat.httpx = orig_httpx

def _test_store_policy():
    for supplied, persist in ((None, True), (True, True), (False, False)):
        writes = []
        _wire_common(refine_intent=_ahandler("refine", {"intent": "chat", "reply": "hello"}),
                     _store_knowledge=lambda **kwargs: writes.append("knowledge"),
                     _write_skill_md_fire=lambda **kwargs: writes.append("skill"))
        _apply(_get_gateway_session=_ahandler("history_load", []))
        request = {"model": "m", "messages": [{"role": "user", "content": "hello"}],
                   "metadata": {"session_id": "synthetic", "session_replay": True}}
        if supplied is not None:
            request["store"] = supplied
        result = _run(request)
        check(f"store policy -> supplied {supplied!r} preserves expected passive storage",
              writes == (["knowledge", "skill"] if persist else []),
              f"writes={writes}")
        check(f"store policy -> supplied {supplied!r} gates configured history replay",
              ("history_load" in CALLS) is persist)

    seen = []
    async def native(**kwargs):
        seen.append(kwargs)
        return S_NATIVE
    _wire_common(_respond_native_loop_direct=lambda *args, **kwargs: native(**kwargs),
                 _pick_agent=lambda _: None)
    _run({"model": "m", "messages": [{"role": "user", "content": "explain the project"}], "store": False})
    check("store policy -> native handler receives explicit non-persistence",
          bool(seen) and seen[0].get("persist_response") is False)

def _test_budget():
    """The aggregate-budget admission cluster, now owned by mios_chat. Drives the
    real functions with SYNTHETIC keys + tiny deterministic ceilings (the window
    is large, so every debit stays in-window -> no wall-clock dependence). No
    English example words: keys are opaque identifiers."""
    mc = mios_chat
    saved = {k: getattr(mc, k) for k in (
        "BUDGET_ENABLE", "BUDGET_CONV_TOKEN_CEIL", "BUDGET_AUTO_TOKEN_CEIL",
        "BUDGET_AUTO_MAX_INFLIGHT", "BUDGET_PER_TURN_ESTIMATE", "BUDGET_WINDOW_S")}
    mc._budget_admit = _REAL_BUDGET_ADMIT
    mc._budget_release_inflight = _REAL_BUDGET_RELEASE
    mc._BUDGET_LEDGER.clear()
    mc._BUDGET_AUTO_INFLIGHT.clear()
    try:
        mc.BUDGET_ENABLE = True
        mc.BUDGET_WINDOW_S = 3600.0
        mc.BUDGET_PER_TURN_ESTIMATE = 100
        mc.BUDGET_CONV_TOKEN_CEIL = 100
        mc.BUDGET_AUTO_TOKEN_CEIL = 10_000_000
        mc.BUDGET_AUTO_MAX_INFLIGHT = 1

        ck = "conv-synthetic-xq7"
        ok1, _ = asyncio.run(mc._budget_admit(ck, None))
        ok2, reason2 = asyncio.run(mc._budget_admit(ck, None))
        check("budget: conversation ceiling trips on the 2nd turn",
              ok1 is True and ok2 is False and "budget exhausted" in reason2,
              f"ok1={ok1} ok2={ok2} reason={reason2!r}")

        mc._BUDGET_LEDGER.clear()
        okA, _ = asyncio.run(mc._budget_admit("c1", "src-alpha", "tok-1"))
        okB, reasonB = asyncio.run(mc._budget_admit("c2", "src-beta", "tok-2"))
        asyncio.run(mc._budget_release_inflight("tok-1"))
        okC, _ = asyncio.run(mc._budget_admit("c3", "src-gamma", "tok-3"))
        check("budget: autonomous in-flight cap halts then releases",
              okA is True and okB is False and "concurrency" in reasonB
              and okC is True,
              f"okA={okA} okB={okB} reason={reasonB!r} okC={okC}")

        mc.BUDGET_ENABLE = False
        okD, _ = asyncio.run(mc._budget_admit(ck, None))
        check("budget: disabled degrades open (admits regardless of ledger)",
              okD is True, f"okD={okD}")
    finally:
        for k, v in saved.items():
            setattr(mc, k, v)
        mc._BUDGET_LEDGER.clear()
        mc._BUDGET_AUTO_INFLIGHT.clear()

class _BoomHttpxClient:
    """httpx.AsyncClient stand-in whose POST always raises -- exercises the
    degrade-open except path of the micro-LLM early-reply helpers (no network)."""
    def __init__(self, *a, **k):
        pass

    async def __aenter__(self):
        return self

    async def __aexit__(self, *a):
        return False

    async def post(self, *a, **k):
        raise RuntimeError("no network in unit test")

class _BoomHttpx:
    AsyncClient = _BoomHttpxClient

def _test_microreply():
    """The micro-LLM early-reply helpers (intent=chat reply, memory-hit judge,
    location-ask), now owned by mios_chat (the injection was reversed). Asserts
    (1) the no-network GUARDS short-circuit and (2) the degrade-open except path.
    Inputs are SYNTHETIC opaque tokens (no English example words); the REFINE lane
    is never actually called -- httpx is swapped for a client that raises and
    _env_grounding is stubbed so the system-prompt assembly stays local."""
    mc = mios_chat
    check("micro: _quick_chat_reply('') short-circuits to ''",
          asyncio.run(mc._quick_chat_reply("")) == "")
    check("micro: _is_memory_question with empty facts is False (no judge call)",
          asyncio.run(mc._is_memory_question("zxq-1", "")) is False)
    check("micro: _is_memory_question with blank facts is False",
          asyncio.run(mc._is_memory_question("zxq-1", "   ")) is False)

    orig_httpx, orig_env = mc.httpx, mc._env_grounding
    mc.httpx = _BoomHttpx
    mc._env_grounding = lambda: ""
    try:
        check("micro: _quick_chat_reply degrades to '' on a REFINE-lane error",
              asyncio.run(mc._quick_chat_reply("zxq-token", None)) == "")
        check("micro: _is_memory_question degrades to False on a REFINE-lane error",
              asyncio.run(mc._is_memory_question("zxq-token", "zxq-fact")) is False)
        loc = asyncio.run(mc._ask_for_location("zxq-token"))
        check("micro: _ask_for_location degrades to a non-empty plain fallback",
              isinstance(loc, str) and bool(loc.strip()) and "zxq" not in loc,
              f"loc={loc!r}")
    finally:
        mc.httpx, mc._env_grounding = orig_httpx, orig_env

def _test_refine_orchestration():
    """The refine-driven orchestration helpers, now owned by mios_chat (the
    injection was reversed): the action-hint gate (_hints_write_action), the
    micro-LLM knowledge-gap judge (_needs_external_knowledge) and the multi-task
    queue writer (_shadow_queue_tasks). SYNTHETIC opaque verb tokens + permissions
    (no English example words); no network (the judge degrades open via the
    raising httpx stub) and no DB (the queue writer's guard paths return early)."""
    mc = mios_chat
    mc.configure(_VERB_CATALOG={
        "zxq_mutate": {"permission": "write"},
        "zxq_inspect": {"permission": "read"},
    })
    check("hints: non-dict refined -> False",
          mc._hints_write_action(None) is False)
    check("hints: chat-class intent never forces an action",
          mc._hints_write_action({"intent": "chat",
                                  "hint_tools": ["zxq_mutate"]}) is False)
    check("hints: agent intent + non-read verb -> True",
          mc._hints_write_action({"intent": "agent",
                                  "hint_tools": ["zxq_mutate"]}) is True)
    check("hints: agent intent + read-only verb -> False",
          mc._hints_write_action({"intent": "agent",
                                  "hint_tools": ["zxq_inspect"]}) is False)

    check("queue: empty task list -> [] (no DB)",
          mc._shadow_queue_tasks([], None) == [])
    check("queue: non-list input -> [] (no DB)",
          mc._shadow_queue_tasks("not-a-list", None) == [])

    check("kgap: empty input short-circuits to False",
          asyncio.run(_REAL_NEEDS_EXTERNAL_KNOWLEDGE("   ")) is False)
    orig_httpx = mc.httpx
    mc.httpx = _BoomHttpx
    try:
        check("kgap: degrades to False on a micro-lane error",
              asyncio.run(_REAL_NEEDS_EXTERNAL_KNOWLEDGE("zxq-token")) is False)
    finally:
        mc.httpx = orig_httpx
    for expected in (False, True):
        class ClassifierClient:
            def __init__(self, **kwargs): pass
            async def __aenter__(self): return self
            async def __aexit__(self, *args): return False
            async def post(self, url, **kwargs):
                assert url == "http://classifier.invalid/v1/chat/completions", url
                return types.SimpleNamespace(status_code=200, json=lambda: {"choices": [{
                    "message": {"content": json.dumps({"needs_external": expected})}}]})
        from mios_pipe.routing import chat as implementation
        with mock.patch.object(mc.httpx, "AsyncClient", ClassifierClient), mock.patch.multiple(
                implementation, _pick_inference_backend=_ahandler("pick", ("http://classifier.invalid/v1", "fixture")),
                _inference_headers=lambda endpoint: {}):
            check(f"kgap: actual judge preserves explicit classifier result {expected}",
                  asyncio.run(_REAL_NEEDS_EXTERNAL_KNOWLEDGE("zxq-token")) is expected)

def _test_developer_role():
    from mios_pipe.routing.provider_translate import oai_msgs_to_gemini, oai_msgs_to_anthropic
    msgs = [
        {"role": "developer", "content": "You are a helpful assistant."},
        {"role": "user", "content": "Hello"}
    ]
    system_str, anthropic_messages = oai_msgs_to_anthropic(msgs)
    check("developer role -> anthropic system text matches", system_str == "You are a helpful assistant.", f"sys={system_str}")
    check("developer role -> anthropic content ignores developer role", len(anthropic_messages) == 1 and anthropic_messages[0]["role"] == "user", f"msgs={anthropic_messages}")

    system_parts, gemini_contents = oai_msgs_to_gemini(msgs)
    check("developer role -> gemini system parts match", system_parts == {"parts": [{"text": "You are a helpful assistant."}]}, f"sys_parts={system_parts}")
    check("developer role -> gemini contents ignore developer role", len(gemini_contents) == 1, f"gemini={gemini_contents}")

def _test_tool_choice_none_stripping():
    import mios_vision
    for choice in ("none", " None "):
        _wire_common(_has_client_tools=mios_vision._has_client_tools)
        result = _run({"model": "selected", "messages": [{"role": "user", "content": "open OBS"}],
                       "tools": [{"type": "function", "function": {"name": "test_tool"}}],
                       "tool_choice": choice})
        check(f"explicit {choice!r} skips the entire agent/tool graph",
              result is S_PLAIN and CALLS == ["plain"], repr(CALLS))
    _wire_common(_has_client_tools=mios_vision._has_client_tools)
    result = _run({"messages": [{"role": "user", "content": "use my tools"}],
                   "tools": [{"type": "function", "function": {"name": "test_tool"}}],
                   "tool_choice": "auto"})
    check("tool_choice auto retains the client tool path", result is S_CLIENT, repr(CALLS))
    _wire_common(_INGRESS_KEY="fixture-key")
    result = _run({"messages": [{"role": "user", "content": "hello"}], "tool_choice": "none"})
    check("plain API still enforces configured ingress authentication",
          result.status_code == 401 and not CALLS)
    result = _run({"messages": [{"role": "user", "content": "hello"}], "tool_choice": "none"},
                  {"Authorization": "Bearer fixture-key"})
    check("authenticated plain API reaches the direct relay",
          result is S_PLAIN and CALLS == ["plain"])

    from mios_pipe.access import authn
    enrolled = {"fixture-enrolled": {"principal": "fixture", "scope": "read"},
                "fixture-revoked": {"principal": "fixture", "scope": "read"}}
    with mock.patch.object(authn, "_load_caller_keys", return_value=enrolled), \
         mock.patch.dict(sys.modules, {"mios_a2a": types.SimpleNamespace(
             _caller_key_revoked=lambda token, entry: token == "fixture-revoked")}):
        for credential, expected in (("fixture-enrolled", 200), ("fixture-revoked", 401),
                                     ("fixture-unknown", 401)):
            _wire_common(_INGRESS_KEY="fixture-key")
            result = _run({"messages": [{"role": "user", "content": "hello"}],
                           "tool_choice": "none"}, {"Authorization": "Bearer " + credential})
            check(f"plain API uses canonical enrolled-key and revocation rules: {credential}",
                  (result is S_PLAIN and CALLS == ["plain"]) if expected == 200 else
                  (result.status_code == expected and not CALLS))

    class Reply:
        def __init__(self, payload, status=200, chunks=()):
            self.payload, self.status_code, self.parts = payload, status, chunks
            self.closed, self.read = False, False
        def json(self):
            return self.payload
        async def aread(self):
            self.read = True
        async def aclose(self):
            self.closed = True
        async def aiter_bytes(self):
            if not self.parts and isinstance(self.payload, dict):
                async for line in _RespHttpxResp(self.payload).aiter_lines():
                    yield (line + "\n").encode()
                return
            for chunk in self.parts:
                if isinstance(chunk, Exception):
                    raise chunk
                yield chunk
        async def aiter_raw(self):
            async for block in self.aiter_bytes():
                yield block

    completion = {"id": "chatcmpl-fixture", "object": "chat.completion", "model": "selected",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}}

    class Client:
        def __init__(self):
            self.calls = []
            self.reply = Reply(completion)
            self.failure = None
            self.accepted_models = None
        def resolved_reply(self, payload):
            if self.accepted_models is not None and payload["model"] not in self.accepted_models:
                return Reply({"error": {"message": "model is not served",
                                       "type": "invalid_request_error"}}, 404)
            return self.reply
        async def post(self, url, **kwargs):
            self.calls.append((url, kwargs))
            if self.failure:
                raise self.failure
            return self.resolved_reply(kwargs["json"])
        def build_request(self, method, url, **kwargs):
            return method, url, kwargs
        async def send(self, request, **kwargs):
            self.calls.append((request[1], request[2]))
            if self.failure:
                raise self.failure
            return self.resolved_reply(request[2]["json"])

    client = Client()
    async def get_client():
        return client
    def forbidden(*args, **kwargs):
        raise AssertionError("plain request entered session/tool preparation")
    releases = []
    async def release(token):
        releases.append(token)
    def wire(**over):
        defaults = dict(BACKEND="http://backend.invalid/v1", BACKEND_MODEL="default",
            _BACKEND_KEY="", _get_client=get_client,
            _plain_chat_complete=_REAL_PLAIN_CHAT_COMPLETE,
            _scratchpad_rehydrate=forbidden, _maybe_run_pending_approval=forbidden,
            _budget_release_inflight=release)
        defaults.update(over)
        _wire_common(**defaults)

    body = {"model": "selected", "messages": [{"role": "user", "content": "Reply with OK"}],
        "tool_choice": "none", "tools": [{"type": "function"}], "max_tokens": 8,
        "stop": ["END"], "temperature": 0, "store": False, "mios_flags": {"force_tool": True}}
    wire()
    result = _run(body)
    url, posted = client.calls[-1]
    payload = posted["json"]
    check("plain backend receives selected model, limits, stop and storage contract",
          url == "http://backend.invalid/v1/chat/completions"
          and payload["model"] == "selected" and payload["max_tokens"] == 8
          and payload["stop"] == ["END"] and payload["store"] is False
          and payload["temperature"] == 0 and not payload["stream"])
    check("plain backend receives no tools or internal routing controls",
          payload.get("tool_choice") == "none"
          and not any(key in payload for key in ("tools", "mios_flags"))
          and CALLS == ["budget_admit"], repr(CALLS))
    check("plain JSON completion remains unchanged", result.content == completion
          and result.status_code == 200 and releases == [None])

    from mios_pipe.routing import chat as chat_module
    alias = "fixture-agent"
    client.accepted_models = {"default"}
    client.reply = Reply(dict(completion, model="default"))
    with mock.patch.object(chat_module, "_toml_section", return_value={"agent_model": alias}):
        wire()
        result = _run(dict(body, model=alias))
        check("configured public alias resolves to the selected backend model",
              result.status_code == 200 and client.calls[-1][1]["json"]["model"] == "default"
              and CALLS == ["budget_admit"])
        client.reply = Reply(None, chunks=(b"data: [DONE]\n\n",))
        result = _run(dict(body, model=alias, stream=True))
        async def drain(response):
            return b"".join([chunk async for chunk in response.body_iterator])
        streamed = asyncio.run(drain(result))
        check("plain streaming resolves the same public alias without model planning",
              streamed == b"data: [DONE]\n\n" and client.calls[-1][1]["json"]["model"] == "default")
        before = len(client.calls)
        result = _run(dict(body, model="unserved-explicit-model"))
        check("unknown explicit model is never replaced or retried with the configured model",
              result.status_code == 404 and len(client.calls) == before + 1
              and client.calls[-1][1]["json"]["model"] == "unserved-explicit-model")
    with mock.patch.object(chat_module, "_toml_section", return_value={}):
        result = _run(dict(body, model=alias))
        check("missing public alias config does not invent a model mapping", result.status_code == 404)
    client.accepted_models = None
    client.reply = Reply(completion)

    wire(_INGRESS_KEY="fixture-key", _BACKEND_KEY="backend-fixture")
    from mios_pipe.access import authn
    with mock.patch.multiple(authn,
                             _BACKEND_KEY="backend-fixture",
                             _AUTH_HOSTPORTS={"backend.invalid"}, _AGENT_AUTH_BY_HOSTPORT={}):
        _run(body, {"Authorization": "Bearer fixture-key"})
    check("plain relay uses backend credential, never ingress credential",
          client.calls[-1][1]["headers"].get("Authorization") == "Bearer backend-fixture")
    wire(_BACKEND_KEY="backend-fixture")
    with mock.patch.multiple(authn,
                             _BACKEND_KEY="backend-fixture",
                             _AUTH_HOSTPORTS=set(), _AGENT_AUTH_BY_HOSTPORT={}):
        _run(body)
    check("plain relay does not send credentials to unregistered backend origins",
          "Authorization" not in client.calls[-1][1]["headers"])

    rejected = {"error": {"message": "selected model unavailable", "type": "invalid_request_error"}}
    client.reply = Reply(rejected, 404)
    wire()
    result = _run(body)
    check("plain backend HTTP errors preserve status and error envelope",
          result.status_code == 404 and result.content == rejected)
    stream_error = Reply(rejected, 404)
    client.reply = stream_error
    result = _run(dict(body, stream=True))
    check("plain stream preflight preserves HTTP failure and closes upstream",
          result.status_code == 404 and result.content == rejected
          and stream_error.closed and stream_error.read)

    wire()
    data = b'data: {"choices":[{"delta":{"content":"OK"}}]}\n\ndata: [DONE]\n\n'
    stream = Reply(None, chunks=(data[:19], data[19:]))
    client.reply = stream
    result = _run(dict(body, stream=True))
    async def consume(response):
        return b"".join([chunk async for chunk in response.body_iterator])
    received = asyncio.run(consume(result))
    check("plain stream preserves exact upstream SSE bytes and releases resources",
          received == data and stream.closed and result.media_type == "text/event-stream")

    interrupted = Reply(None, chunks=(data, data))
    client.reply = interrupted
    result = _run(dict(body, stream=True))
    async def interrupt(response):
        await anext(response.body_iterator)
        await response.body_iterator.aclose()
    before_release = len(releases)
    asyncio.run(interrupt(result))
    check("plain stream cancellation closes upstream and releases its admission",
          interrupted.closed and len(releases) == before_release + 1)

    broken = Reply(None, chunks=(RuntimeError("fixture stream failure"),))
    client.reply = broken
    result = _run(dict(body, stream=True))
    received = asyncio.run(consume(result))
    check("plain midstream failure emits error and closes instead of inventing success",
          b'"error"' in received and b"inference_unavailable" in received
          and b"[DONE]" in received and broken.closed)
    client.failure = RuntimeError("fixture transport failure")
    result = _run(body)
    check("plain transport failure is unavailable, never a canned success",
          result.status_code == 502 and result.content["error"]["code"] == "inference_unavailable")
    client.failure = None
    before = len(client.calls)
    wire(_budget_admit=_ahandler("budget_admit", (False, "fixture exhausted")))
    result = _run(body)
    check("plain API preserves budget rejection without contacting inference",
          result.status_code == 429 and len(client.calls) == before)

    # Exercise the existing Responses translation and typed SSE through the
    # actual chat route; only the transport boundary is private.
    client.reply = Reply(completion)
    wire()
    CALLS.clear()
    class Bridge:
        def __init__(self, *args, **kwargs):
            pass
        async def __aenter__(self):
            return self
        async def __aexit__(self, *args):
            return False
        async def post(self, url, **kwargs):
            reply = await mios_chat.chat_completions_logic(
                FakeRequest(kwargs["json"], kwargs.get("headers")))
            return _RespHttpxResp(reply.content, reply.status_code)
        @contextlib.asynccontextmanager
        async def stream(self, method, url, **kwargs):
            reply = await mios_chat.chat_completions_logic(
                FakeRequest(kwargs["json"], kwargs.get("headers")))
            if not hasattr(reply, "body_iterator"):
                yield _RespHttpxResp(reply.content, reply.status_code)
                return
            class StreamReply:
                status_code = reply.status_code
                async def aiter_lines(self):
                    pending = b""
                    async for chunk in reply.body_iterator:
                        pending += chunk
                        while b"\n" in pending:
                            line, pending = pending.split(b"\n", 1)
                            yield line.decode()
                    if pending:
                        yield pending.decode()
                async def aiter_bytes(self, chunk_size=None):
                    if getattr(self, "status_code", 200) != 200 and hasattr(self, "aread"):
                        yield await self.aread()
                        return
                    async for line in self.aiter_lines():
                        yield (line + "\n").encode()
                async def aiter_raw(self):
                    async for block in self.aiter_bytes():
                        yield block
            try:
                yield StreamReply()
            finally:
                await reply.body_iterator.aclose()
    response_body = {"model": "selected", "input": "Reply with OK", "tool_choice": "none",
                     "max_output_tokens": 8, "stop": ["END"], "store": False}
    from mios_pipe.routing import chat as chat_module
    with mock.patch.object(chat_module, "httpx", types.SimpleNamespace(AsyncClient=Bridge, Timeout=_RespHttpx.Timeout)):
        result = asyncio.run(mios_chat.responses_api_logic(FakeRequest(response_body)))
        check("Responses plain path retains output limit, stop, selected model and no planning",
              result.content["output_text"] == "OK" and client.calls[-1][1]["json"]["max_tokens"] == 8
              and client.calls[-1][1]["json"]["stop"] == ["END"]
              and client.calls[-1][1]["json"]["store"] is False
              and CALLS == ["budget_admit"], repr(CALLS))
        CALLS.clear()
        result = asyncio.run(mios_chat.responses_api_logic(
            FakeRequest(dict(response_body, stream=True))))
        events = [json.loads(line[6:]) for line in asyncio.run(consume(result)).decode().splitlines()
                  if line.startswith("data: ")]
        check("Responses plain SSE has typed completion and skips planning",
              events[-1]["type"] == "response.completed" and CALLS == ["budget_admit"])
        if _SDK_EVENT_ADAPTER is not None:
            for event in events:
                _SDK_EVENT_ADAPTER.validate_python(event)
            check("Responses plain SSE validates against strict SDK wire models", True)
        client.accepted_models = {"default"}
        client.reply = Reply(dict(completion, model="default"))
        with mock.patch.object(chat_module, "_toml_section", return_value={"agent_model": alias}):
            alias_body = dict(response_body, model=alias)
            result = asyncio.run(mios_chat.responses_api_logic(FakeRequest(alias_body)))
            check("Responses public alias stays selected while backend uses its configured model",
                  result.status_code == 200 and result.content["model"] == alias
                  and result.content["output_text"] == "OK"
                  and client.calls[-1][1]["json"]["model"] == "default"
                  and client.calls[-1][1]["json"]["max_tokens"] == 8)
            result = asyncio.run(mios_chat.responses_api_logic(
                FakeRequest(dict(alias_body, stream=True))))
            alias_events = [json.loads(line[6:]) for line in asyncio.run(consume(result)).decode().splitlines()
                            if line.startswith("data: ")]
            check("strict Responses alias stream completes for the unchanged selected public identity",
                  alias_events[-1]["type"] == "response.completed"
                  and alias_events[-1]["response"]["model"] == alias
                  and client.calls[-1][1]["json"]["model"] == "default")
            if _SDK_EVENT_ADAPTER is not None:
                for event in alias_events:
                    _SDK_EVENT_ADAPTER.validate_python(event)
                check("mapped alias Responses events validate against strict SDK models", True)
        client.accepted_models = None
        client.reply = Reply(rejected, 404)
        result = asyncio.run(mios_chat.responses_api_logic(FakeRequest(response_body)))
        check("Responses plain backend error preserves failure status",
              result.status_code == 404 and result.content == rejected)


def _test_memory_compaction_tools():
    import mios_tokenize
    msgs = [{"role": "user", "content": "hello"}]
    tools = [{"type": "function", "function": {"name": "t1", "description": "tool " * 50}}]
    tok_no_tools = mios_tokenize.count_messages(msgs)
    tok_with_tools = mios_tokenize.count_messages(msgs, tools=tools)
    check("compaction tokens: tools included in token count",
          tok_with_tools > tok_no_tools,
          f"with={tok_with_tools} without={tok_no_tools}")
    check("compaction tokens: empty tools has 0 overhead",
          mios_tokenize.count_messages(msgs, tools=[]) == tok_no_tools)

def _test_f8_f19_followup_and_location_gates():
    from mios_pipe.routing import oscontrol as oc, routing as routes
    # 1. F8 retry & follow-up routing bypasses memory recall
    with mock.patch.multiple(
        routes,
        _FASTPATH_VERBS=frozenset({"open_app"}),
        _LAUNCH_TRIGGERS=frozenset({"open", "launch"}),
        _LAUNCH_FILLERS=[],
        _LAUNCH_LEAD_WORDS=frozenset(),
        _LAUNCH_TRAIL_WORDS=frozenset(),
        _COMPOUND_ACTION_ALT="",
        _COMPOUND_CONNECTIVE_ALT="and|then|with|in|on|to",
        _LAUNCH_FOLLOWUP_PHRASES=("nothing happened", "didn't open"),
        _LAUNCH_RETRY_PHRASES=("try again",),
    ):
        with mock.patch.dict(oc._LAST_LAUNCH_ATTEMPT, {
            "conv-f8": {"verb": "open_app", "target_name": "fixture-app",
                        "args": {"name": "fixture-app"}, "status": "dispatched_unconfirmed",
                        "exit_code": 69, "window_match": None},
        }, clear=True):
            _wire_common(
                _deterministic_action_route=routes._deterministic_action_route,
                _scratchpad_key=lambda body, cid: "conv-f8",
            )
            r_retry = _run({"messages": [{"role": "user", "content": "try again"}]})
            check("F8 retry phrase dispatches back to os_control",
                  r_retry is S_OS and CALLS == ["os_control"], repr(CALLS))

            _wire_common(
                _deterministic_action_route=routes._deterministic_action_route,
                _scratchpad_key=lambda body, cid: "conv-f8",
                refine_intent=_ahandler("refine", {"intent": "chat", "reply": "memory guess"}),
                _recall_agent_memory=_ahandler("recall", "[0.9] unrelated memory"),
                _is_memory_question=_ahandler("memq", True),
            )
            r_stat = _run({"messages": [{"role": "user", "content": "nothing happened"}]})
            check("F8 status follow-up bypasses memory-recall short-circuit to agent",
                  r_stat is S_NATIVE and "native" in CALLS, repr(CALLS))

            # F8: direct intent="agent" from refine_intent still injects PRIOR LAUNCH CONTEXT
            seen_agent_msgs = []
            async def _capture_agent_native(refined, **kw):
                seen_agent_msgs.extend(kw.get("messages") or [])
                return S_NATIVE
            _wire_common(
                _deterministic_action_route=routes._deterministic_action_route,
                _scratchpad_key=lambda body, cid: "conv-f8",
                refine_intent=_ahandler("refine", {"intent": "agent"}),
                _respond_native_loop_direct=_capture_agent_native,
                _live_agent_names=_ahandler("live", set()),
            )
            r_ag = _run({"messages": [{"role": "user", "content": "nothing happened"}]})
            check("F8 direct agent route injects PRIOR LAUNCH CONTEXT",
                  r_ag is S_NATIVE and any("PRIOR LAUNCH CONTEXT:" in str(m.get("content") or "") for m in seen_agent_msgs),
                  repr(seen_agent_msgs))

    # 2. F19 missing-location pure weather query returns _ask_for_location fast without native/web_search
    import time as _time
    import mios_pipe.routing.chat as _real_chat
    import mios_config as _real_cfg
    _ssot_routing = (_real_cfg._toml_section("routing") or {})
    _ssot_phrases = _ssot_routing.get("location_sensitive_phrases") or ["weather", "forecast", "near me"]
    check("SSOT location_sensitive_phrases excludes bare local and closest",
          "local" not in _ssot_phrases and "closest" not in _ssot_phrases,
          repr(_ssot_phrases))
    with mock.patch.object(_real_chat, "_toml_section", side_effect=lambda name: (
        {"location": ""} if name == "identity"
        else ({"location_sensitive_phrases": _ssot_phrases} if name == "routing" else {})
    )), mock.patch.object(_real_chat, "_ask_for_location", _ahandler("ask_loc", "Which city or area should I use?")):
        _wire_common(refine_intent=_ahandler("refine", {"intent": "agent", "web": True, "needs_location": True}))
        t0 = _time.monotonic()
        r_loc = _run({"messages": [{"role": "user", "content": "what's the weather"}]})
        dt_loc = _time.monotonic() - t0
        body_loc = getattr(r_loc, "content", {}) or {}
        reply_loc = (((body_loc.get("choices") or [{}])[0].get("message") or {}).get("content") or "")
        check("F19 missing-location pure weather turn calls _ask_for_location before refine/native loop (<2s)",
              "Which city" in reply_loc and "native" not in CALLS and "refine" not in CALLS and "ask_loc" in CALLS and dt_loc < 2.0,
              repr((reply_loc, CALLS, dt_loc)))

        # Streaming missing-location fast-path also skips refine and returns <2s
        _wire_common(refine_intent=_ahandler("refine", {"intent": "agent", "web": True, "needs_location": True}))
        t_s0 = _time.monotonic()
        r_loc_s = _run({"messages": [{"role": "user", "content": "what's the weather"}], "stream": True})
        async def _drain(resp):
            return b"".join([c async for c in resp.body_iterator]).decode("utf-8", errors="replace")
        wire_s = asyncio.run(_drain(r_loc_s))
        dt_s = _time.monotonic() - t_s0
        check("F19 streaming pure weather turn skips refine and returns <2s",
              "Which city" in wire_s and "refine" not in CALLS and dt_s < 2.0, repr((CALLS, dt_s)))

        # Non-location & explicit-city queries must NOT ask for location
        for non_loc_q, ref_obj in (
            ("explain local variables in Python", {"intent": "chat", "needs_location": False}),
            ("list local docker containers", None),
            ("list local git branches", None),
            ("what is the closest prime number to 100?", {"intent": "chat", "needs_location": False}),
            ("what's the weather like in Tokyo?", {"intent": "agent", "web": True, "needs_location": True}),
            ("Tokyo weather today", {"intent": "agent", "web": True, "needs_location": True}),
            ("tokyo weather today", None),
            ("toronto weather", None),
            ("weather tokyo", None),
            ("in Tokyo, what's the weather?", None),
            ("how do weather models work?", None),
            ("explain local weather phenomena like tornadoes", None),
            ("write a python script to fetch local weather", None),
        ):
            pure_q, mixed_q = _real_chat._is_missing_location_turn(non_loc_q, ref_obj, {})
            check(f"F19 non-location/explicit-city does not ask location: {non_loc_q!r}",
                  (pure_q, mixed_q) == (False, False), repr((pure_q, mixed_q)))

        # Generic location-dependent queries MUST still return (True, False)
        for gen_loc_q in (
            "weather today",
            "local weather",
            "weather forecast",
            "current weather",
            "what's the weather",
            "what is the weather today",
            "forecast today",
            "restaurants near me",
            "Hey MiOS, what's the weather?",
            "Hey MiOS, could you please tell me what the current weather conditions and forecast are right now?",
        ):
            pure_g, mixed_g = _real_chat._is_missing_location_turn(gen_loc_q, None, {})
            check(f"F19 generic/greeted weather asks location pre-refine: {gen_loc_q!r}",
                  (pure_g, mixed_g) == (True, False), repr((pure_g, mixed_g)))

        # Greeted >14-word pure weather fast-path returns <2s without refine/route_domain
        _wire_common(refine_intent=_ahandler("refine", {"intent": "agent", "web": True, "needs_location": True}))
        t_g0 = _time.monotonic()
        r_greet = _run({"messages": [{"role": "user", "content": "Hey MiOS, could you please tell me what the current weather conditions and forecast are right now?"}]})
        dt_g = _time.monotonic() - t_g0
        body_g = getattr(r_greet, "content", {}) or {}
        reply_g = (((body_g.get("choices") or [{}])[0].get("message") or {}).get("content") or "")
        check("F19 greeted >14-word pure weather fast-paths <2s without refine",
              "Which city" in reply_g and "refine" not in CALLS and dt_g < 2.0,
              repr((reply_g, CALLS, dt_g)))

        # Conceptual weather queries reach refine_intent instead of aborting pre-refine
        for concept_q in (
            "how do weather models work?",
            "explain local weather phenomena like tornadoes",
            "write a python script to fetch local weather",
        ):
            _wire_common(refine_intent=_ahandler("refine", {"intent": "chat", "needs_location": False}))
            r_con = _run({"messages": [{"role": "user", "content": concept_q}]})
            check(f"F19 conceptual/code query reaches refine instead of pre-refine abort: {concept_q!r}",
                  "refine" in CALLS and "ask_loc" not in CALLS and r_con is S_PLAIN,
                  repr((CALLS, r_con)))

        # Mixed multi-clause pre-refine checks still detect mixed even with greeting
        for mix_pre_q in (
            "check my PC specs, weather, and news",
            "hello--how are you today? whats 10 things or more you know about my PC and its hardware, location, time, weather, news, etc? create a detailed report",
        ):
            check(f"F19 mixed pre-refine stays (False, True): {mix_pre_q!r}",
                  _real_chat._is_missing_location_turn(mix_pre_q, None, {}) == (False, True),
                  repr(_real_chat._is_missing_location_turn(mix_pre_q, None, {})))

        # >14-word pure weather query still asks for location
        long_weather = "Could you please tell me what the current weather forecast is looking like outside for today?"
        check("F19 >14-word pure weather query is pure missing location",
              _real_chat._is_missing_location_turn(long_weather, {"intent": "agent", "web": True, "needs_location": True}, {}) == (True, False))

        # Client-tools path asks for location fast on pure weather, but NOT on short mixed queries
        _wire_common(_has_client_tools=lambda b: True)
        r_ct_loc = _run({"messages": [{"role": "user", "content": "what's the weather"}],
                         "tools": [{"type": "function", "function": {"name": "web_search"}}]})
        ct_body = getattr(r_ct_loc, "content", {}) or {}
        ct_reply = (((ct_body.get("choices") or [{}])[0].get("message") or {}).get("content") or "")
        check("F19 client-tools missing-location weather turn triggers _ask_for_location",
              "Which city" in ct_reply and "client_tools" not in CALLS, repr((ct_reply, CALLS)))

        _wire_common(_has_client_tools=lambda b: True)
        r_ct_mix = _run({"messages": [{"role": "user", "content": "check my PC specs, weather, and news"}],
                         "tools": [{"type": "function", "function": {"name": "web_search"}}]})
        check("F19 short mixed client-tools query is not hijacked into _ask_for_location",
              r_ct_mix is S_CLIENT and "ask_loc" not in CALLS, repr(CALLS))

        # Mixed multi-facet query does NOT abort; passes _missing_location flag to native loop
        seen_refined = []
        async def _capture_native(refined, **kw):
            seen_refined.append(dict(refined or {}))
            return S_NATIVE
        _wire_common(
            refine_intent=_ahandler("refine", {"intent": "agent", "local_state": True, "web": True, "news": True}),
            _respond_native_loop_direct=_capture_native,
            _live_agent_names=_ahandler("live", set()),
            _pick_agent=lambda _: None,
        )
        r_mix = _run({"messages": [{"role": "user", "content": "hello how are you today? what do you know about my PC hardware, location, time, weather, news, etc?"}]})
        check("F19 mixed missing-location query sets _missing_location without aborting turn",
              r_mix is S_NATIVE and seen_refined and seen_refined[0].get("_missing_location") is True,
              repr(seen_refined))

        # CPU fast-refine + single-slot fanout skip regression checks
        _rdv = _real_chat._routed_domain_var
        _tok_w = _rdv.set("apps_windows")
        try:
            fast_win = _real_chat._cpu_fast_refine("list my open windows", [])
            check("CPU fast refine maps window list to apps_windows live state",
                  fast_win.get("intent") == "agent" and fast_win.get("local_state") is True
                  and "list_windows" in (fast_win.get("hint_tools") or []), repr(fast_win))
            fast_ed = _real_chat._cpu_fast_refine("Open your dark\u2011theme editor for a coding session.", [])
            check("CPU fast refine maps editor launch to app_search/launch_windows_app",
                  fast_ed.get("intent") == "agent" and fast_ed.get("local_state") is False
                  and "app_search" in (fast_ed.get("hint_tools") or []), repr(fast_ed))
        finally:
            _rdv.reset(_tok_w)
        _tok_n = _rdv.set(None)
        try:
            fast_chat = _real_chat._cpu_fast_refine("What was the last item number acknowledged?", [])
            check("CPU fast refine maps domain=None to pure chat without tools",
                  fast_chat.get("intent") == "chat" and not fast_chat.get("local_state"), repr(fast_chat))
        finally:
            _rdv.reset(_tok_n)

        # _plain_chat_complete strips llama.cpp timings and caps CPU max_tokens=180
        plain_sent = []
        class _PlainHttp:
            async def post(self, url, json=None, headers=None):
                plain_sent.append(dict(json or {}))
                return types.SimpleNamespace(
                    status_code=200,
                    json=lambda: {
                        "choices": [{"message": {"role": "assistant", "content": "Cobalt-7"}, "finish_reason": "stop"}],
                        "timings": {"prompt_per_token_ms": 864.685},
                    },
                )
        from unittest import mock as _mock
        import mios_pipe.routing.lanes_resolver as _real_lanes
        _real_chat.configure(
            BACKEND="http://cpu-lane.test/v1",
            BACKEND_MODEL="granite4.1:8b",
            _budget_admit=_ahandler("budget", (True, "")),
            _budget_release_inflight=_anoop,
            _scratchpad_key=lambda b, c: c,
            _toml_section=lambda n: {},
            _get_client=_ahandler("client", _PlainHttp()),
            _inference_headers=lambda ep: {},
        )
        with _mock.patch.dict(sys.modules, {"mios_lanes_resolver": _real_lanes}), \
             _mock.patch.object(_real_chat, "_pick_inference_backend", _ahandler("pick", ("http://cpu-lane.test/v1", "granite4.1:8b"))), \
             _mock.patch.object(_real_lanes, "is_cpu_node_endpoint", lambda ep: "cpu-lane" in str(ep)):
            r_plain = asyncio.run(_REAL_PLAIN_CHAT_COMPLETE({
                "model": "MiOS AI", "stream": False,
                "messages": [{"role": "user", "content": "codename?"}],
            }))
        plain_body = (getattr(r_plain, "content", None)
                      or json.loads(bytes(getattr(r_plain, "body", b"{}")).decode("utf-8")))
        check("_plain_chat_complete strips timings and sets CPU max_tokens=180 + enable_thinking=False",
              "timings" not in plain_body and plain_sent
              and plain_sent[0].get("max_tokens") == 180
              and plain_sent[0].get("chat_template_kwargs") == {"enable_thinking": False},
              repr((plain_body, plain_sent)))

        plain_sent.clear()
        long_msgs = []
        for idx in range(12):
            long_msgs.append({"role": "user", "content": f"Turn {idx}: note item {idx}."})
            long_msgs.append({"role": "assistant", "content": f"Acknowledged item {idx}."})
        long_msgs.append({"role": "user", "content": "What was the last item number acknowledged?"})
        with _mock.patch.dict(sys.modules, {"mios_lanes_resolver": _real_lanes}), \
             _mock.patch.object(_real_chat, "_pick_inference_backend", _ahandler("pick", ("http://cpu-lane.test/v1", "granite4.1:8b"))), \
             _mock.patch.object(_real_lanes, "is_cpu_node_endpoint", lambda ep: "cpu-lane" in str(ep)):
            r_long = asyncio.run(_REAL_PLAIN_CHAT_COMPLETE({
                "model": "MiOS AI", "stream": False, "messages": long_msgs,
            }))
        compacted_msgs = plain_sent[0].get("messages") or []
        check("_plain_chat_complete compacts >12 CPU turns while preserving all facts",
              getattr(r_long, "status_code", None) == 200
              and len(compacted_msgs) == 9
              and "Earlier conversation turns:" in compacted_msgs[0].get("content", "")
              and "Turn 0: note item 0." in compacted_msgs[0].get("content", "")
              and "Acknowledged item 11." in compacted_msgs[-2].get("content", ""),
              repr(compacted_msgs))


def _test_routing_split_regressions():
    """Verify extracted routing submodules resolve _p attributes, locals, and JSONResponse cleanly."""
    from unittest import mock as _mock

    # 1. chat_completions.py:167 Letta sync_to_pg lambda uses `table`, not `_p.table`
    db_calls = []
    flushed = []
    class _StubLetta:
        async def sync_to_pg(self, session_id, writer):
            writer("session", {"session_id": session_id})
        async def flush_oldest(self, session_id):
            flushed.append(session_id)
        async def trigger_compaction(self, session_id):
            pass

    _wire_common(
        LETTA_MEMORY_BACKEND=True,
        _LETTA_CLIENT=_StubLetta(),
        _db_create=lambda tbl, fields, **kw: (db_calls.append(("create", tbl, fields, kw)) or {"table": tbl}),
        _db_post=lambda req: (db_calls.append(("post", req)) or req),
        _db_fire=lambda coro: db_calls.append(("fire", coro)),
        refine_intent=_ahandler("refine", {"intent": "chat", "reply": "ok"}),
    )
    try:
        with _mock.patch.dict(sys.modules, {"mios_tokenize": types.SimpleNamespace(count_messages=lambda *a, **k: 8500)}):
            r = _run({"model": "m", "messages": [{"role": "user", "content": "hi"}]})
        check("chat_completions Letta sync_to_pg lambda passes local table arg to _db_create",
              getattr(r, "status_code", None) == 200
              and any(c[0] == "create" and c[1] == "session" for c in db_calls)
              and len(flushed) == 1,
              repr((db_calls, flushed)))
    finally:
        _wire_common(LETTA_MEMORY_BACKEND=False, _LETTA_CLIENT=None)

    # 2. chat_kernel.py _kernel_chat_handler / _kernel_agent_handler without _routed_domain_var in ctx
    #    and JSONResponse paths in _kernel_agent_handler
    _wire_common(_AGENT_REGISTRY={"worker-off": {"enabled": False, "endpoint": ""}})
    dec = types.SimpleNamespace(mode="chat")
    ctx_chat = {
        "refined": {"intent": "chat", "reply": "direct-kernel-ok"},
        "last_user_text": "hello",
        "messages": [{"role": "user", "content": "hello"}],
        "streaming": False,
        "chat_id": "chatcmpl-k1",
        "model": "m",
        "session_id": "s1",
    }
    res_chat = asyncio.run(mios_chat._kernel_chat_handler(dec, **ctx_chat))
    check("_kernel_chat_handler falls back to _p._routed_domain_var when omitted from ctx",
          getattr(res_chat, "status_code", None) == 200
          and res_chat.content["choices"][0]["message"]["content"] == "direct-kernel-ok",
          repr(res_chat))

    saved_rdv = mios_chat._routed_domain_var
    try:
        mios_chat.configure(_routed_domain_var=None)
        res_nil = asyncio.run(mios_chat._kernel_chat_handler(dec, **ctx_chat))
        check("_kernel_chat_handler tolerates _p._routed_domain_var=None",
              getattr(res_nil, "status_code", None) == 200)
    finally:
        mios_chat.configure(_routed_domain_var=saved_rdv)

    base_agent_ctx = {
        "refined": {"intent": "agent"},
        "last_user_text": "run task",
        "messages": [{"role": "user", "content": "run task"}],
        "streaming": False,
        "chat_id": "chatcmpl-k2",
        "model": "m",
        "session_id": "s2",
    }
    r_bad_type = asyncio.run(mios_chat._kernel_agent_handler(
        dec, **base_agent_ctx, _force_delegate=123))
    r_unknown = asyncio.run(mios_chat._kernel_agent_handler(
        dec, **base_agent_ctx, _force_delegate="no-such-agent"))
    r_unavail = asyncio.run(mios_chat._kernel_agent_handler(
        dec, **base_agent_ctx, _force_delegate="worker-off"))
    r_council = asyncio.run(mios_chat._kernel_agent_handler(
        dec, **base_agent_ctx, _force_council=True))
    check("_kernel_agent_handler returns JSONResponse for invalid/unavailable delegate and empty council",
          getattr(r_bad_type, "status_code", None) == 400
          and getattr(r_unknown, "status_code", None) == 400
          and getattr(r_unavail, "status_code", None) == 503
          and getattr(r_council, "status_code", None) == 503,
          repr((getattr(r_bad_type, "status_code", None),
                getattr(r_unknown, "status_code", None),
                getattr(r_unavail, "status_code", None),
                getattr(r_council, "status_code", None))))

if __name__ == "__main__":
    sys.exit(main())
