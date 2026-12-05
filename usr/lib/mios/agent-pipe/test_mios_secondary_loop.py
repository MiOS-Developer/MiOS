#!/usr/bin/env python3
# AI-hint: Stdlib assert-script for mios_secondary_loop (the /v1 sub-agent tool-loop + its
# AI-related: ./mios_secondary_loop.py, ./mios_toolexec.py
# AI-functions: (test script)
"""Offline unit test for mios_secondary_loop. Run: python test_mios_secondary_loop.py"""

import asyncio
import json
import sys

import mios_toolexec
import mios_secondary_loop as M

def _apply_outbound_auth(hdrs, ep):
    return None

def _endpoint_supports_parallel_tools(ep):
    return False

class _Resp:
    def __init__(self, payload):
        self.status_code = 200
        self._payload = payload
        self.text = json.dumps(payload)

    def json(self):
        return self._payload

class _FakeClient:
    """Returns one scripted assistant message per POST, in order."""
    def __init__(self, scripted_messages):
        self._q = list(scripted_messages)
        self.calls = 0

    async def post(self, url, content=None, headers=None, timeout=None):
        self.calls += 1
        msg = self._q.pop(0) if self._q else {"content": "done."}
        return _Resp({"choices": [{"message": msg,
            "finish_reason": "tool_calls" if msg.get("tool_calls") else "stop"}]})

def _msg(content="", tool_calls=None):
    m = {"content": content}
    if tool_calls is not None:
        m["tool_calls"] = tool_calls
    return m

_orig_toolexec_exec = getattr(mios_toolexec, "_exec_tool_calls", None)
_orig_m_exec = getattr(M, "_exec_tool_calls", None)
_orig_rescue = getattr(M, "_rescue_tool_calls", None)

def tearDownModule():
    if _orig_toolexec_exec is not None:
        mios_toolexec._exec_tool_calls = _orig_toolexec_exec
    if _orig_m_exec is not None:
        M._exec_tool_calls = _orig_m_exec
    if _orig_rescue is not None:
        M._rescue_tool_calls = _orig_rescue
    if _orig_mios_config is not None:
        sys.modules["mios_config"] = _orig_mios_config
    else:
        sys.modules.pop("mios_config", None)

def _wire(*, exec_result):
    """Inject stubs. exec_result is the (tmsgs, ran_read) the executor returns."""
    async def _fake_exec(tcs, push, allow_write=False):
        return exec_result
    mios_toolexec._exec_tool_calls = _fake_exec  # noqa: SLF001
    M._exec_tool_calls = _fake_exec             # the loop binds the name at import
    M._rescue_tool_calls = lambda content, tools=None: []
    M.configure(
        secondary_tool_max_iters=4,
        secondary_replan_max=1,
        daemon_diagnose_model="stub",
        daemon_diagnose_endpoint="http://stub/v1",
        daemon_diagnose_enable=False,   # degrade-open -> generic nudge, no extra net call
        apply_outbound_auth=_apply_outbound_auth,
        endpoint_supports_parallel_tools=_endpoint_supports_parallel_tools,
    )

def _run(scripted, exec_result=([], False)):
    _wire(exec_result=exec_result)
    nudges = []
    client = _FakeClient(scripted)
    tools = [{"function": {"name": "web_search"}}]
    msgs = [{"role": "user", "content": "what's the latest news?"}]
    out = asyncio.run(M._v1_secondary_tool_loop(
        client, "http://ep/v1", "m", {}, msgs, tools, None,
        nudges.append))
    return out, nudges, client

out, nudges, client = _run([
    _msg(content="I looked it up: nothing new."),                                                        # only pretends
    _msg(tool_calls=[{"id": "1", "function": {"name": "web_search", "arguments": "{}"}}]),                # when asked
    _msg(content="The latest news is X."),
], exec_result=([{"role": "tool", "tool_call_id": "1", "content": "X"}], True))
assert any(m.get("content") == "X" for m in out), "the tool did not run"
assert client.calls == 4, f"answer, check, answer, check: {client.calls} calls"
print("TEST 1 PASS: an answer that only pretends is followed by the tool call that it lacks")

fail_tmsgs = [{"role": "tool", "content": json.dumps({"success": False})}]
_wire(exec_result=(fail_tmsgs, True))
M._rescue_tool_calls = lambda content, tools=None: []
nudges = []
client = _FakeClient([
    _msg(tool_calls=[{"id": "1", "function": {"name": "web_search",
                                              "arguments": "{}"}}]),
    _msg(content="I'll stop here."),   # give-up, not a disclaimer
    _msg(content="Re-attempted; here is the answer."),
])
out = asyncio.run(M._v1_secondary_tool_loop(
    client, "http://ep/v1", "m", {}, [{"role": "user", "content": "go"}],
    [{"function": {"name": "web_search"}}], None, nudges.append))
assert any(m.get("role") == "user"
           and str(m.get("content") or "").startswith(M._REPLAN_NUDGE)
           for m in out), "REPLAN_NUDGE not injected after a failed tool batch + give-up"
print("TEST 2 PASS: failed tool batch + give-up triggers _REPLAN_NUDGE closed loop")

out, nudges, client = _run([
    _msg(content="Here is a plain final answer."),
])
assert client.calls == 2, f"a clean answer is checked once, got {client.calls}"
assert len(out) == 1, "the check leaves nothing in the conversation"
assert not any(str(m.get("content") or "").startswith(M._REPLAN_NUDGE)
               for m in out), "no replan on a clean answer"
print("TEST 3 PASS: clean final answer needs no second one")

for reason in (None, "length", "content_filter", "tool_calls"):
    _wire(exec_result=([], False))
    class IncompleteClient(_FakeClient):
        async def post(self, *args, **kwargs):
            self.calls += 1
            return _Resp({"choices": [{"message": {"content": "Partial answer"},
                "finish_reason": reason}]})
    client = IncompleteClient([])
    terminal = {}
    asyncio.run(M._v1_secondary_tool_loop(
        client, "http://ep/v1", "m", {}, [{"role": "user", "content": "go"}],
        [], None, lambda *args: None, terminal_response=terminal))
    assert client.calls == 1
    assert terminal.get("_backend_failed") and terminal.get("_incomplete"), terminal
    assert not terminal.get("content"), terminal
print("Incomplete or mismatched completion acknowledgements fail without repeated inference: OK")

M.configure(daemon_diagnose_enable=False)
diag = asyncio.run(M._daemon_diagnose(_FakeClient([]), "it failed", "the goal"))
assert diag == "", f"disabled daemon-diagnose must return '', got {diag!r}"
print("TEST 4 PASS: _daemon_diagnose degrade-open when disabled")

sig_a = M._tool_call_sig({"function": {"name": "web_search",
                                       "arguments": {"q": "x", "n": 3}}})
sig_b = M._tool_call_sig({"function": {"name": "web_search",
                                       "arguments": {"n": 3, "q": "x"}}})
sig_c = M._tool_call_sig({"function": {"name": "web_search",
                                       "arguments": '{"q": "x", "n": 3}'}})  # JSON str
assert sig_a == sig_b == sig_c, "tool_call_sig must be stable + arg-order independent"
assert M._tool_call_sig({"function": {"name": "open_url"}}) != sig_a, \
    "different verbs must produce different signatures"
assert M._tmsgs_indicate_failure(
    [{"role": "tool", "content": json.dumps({"success": False})}])
assert M._tmsgs_indicate_failure(
    [{"role": "tool", "content": "dispatch error: text_not_delivered"}])
assert not M._tmsgs_indicate_failure(
    [{"role": "tool", "content": json.dumps({"success": True, "data": []})}])
assert not M._tmsgs_indicate_failure([{"role": "tool", "content": ""}])
print("TEST 6 PASS: _tool_call_sig / _tmsgs_indicate_failure")

_wire(exec_result=([], True))
nudges = []
client = _FakeClient([
    _msg(tool_calls=[{"id": "t1", "function": {"name": "web_search", "arguments": '{"q": "1"}'}}]),
    _msg(tool_calls=[{"id": "t2", "function": {"name": "web_search", "arguments": '{"q": "2"}'}}]),
    _msg(tool_calls=[{"id": "t3", "function": {"name": "web_search", "arguments": '{"q": "2"}'}}]),
])
sys_agent_cfg = {"no_progress_window": 2}
_orig_mios_config = sys.modules.get("mios_config")
class FakeConfig:
    @staticmethod
    def _toml_section(sec):
        return sys_agent_cfg if sec == "agent_pipe" else {}
    def __getattr__(self, name):
        if _orig_mios_config is not None:
            return getattr(_orig_mios_config, name)
        raise AttributeError(name)
sys.modules["mios_config"] = FakeConfig()

out = asyncio.run(M._v1_secondary_tool_loop(
    client, "http://ep/v1", "m", {}, [{"role": "user", "content": "go"}],
    [{"function": {"name": "web_search"}}], None, nudges.append))
assert [call["id"] for m in out for call in m.get("tool_calls") or []] == ["t1", "t2"], out
assert client.calls == 3, "the same call again ends the loop"
print("TEST 7 PASS: a tool may be called again for something else, but not with the same arguments")

from types import ModuleType
fake_reflect_mod = ModuleType("mios_reflect")
async def dummy_reflect(*args, **kwargs):
    return {"tool": "web_search", "args": {"q": "new_query"}, "rationale": "try another query"}
fake_reflect_mod.reflect_on_step_failure = dummy_reflect
sys.modules["mios_reflect"] = fake_reflect_mod

fail_tmsgs = [{"role": "tool", "tool_call_id": "t1", "content": json.dumps({"success": False})}]
_wire(exec_result=(fail_tmsgs, True))
client = _FakeClient([
    _msg(tool_calls=[{"id": "t1", "function": {"name": "web_search", "arguments": '{"q": "fail"}'}}]),
    _msg(tool_calls=[
        {"id": "t2", "function": {"name": "web_search", "arguments": '{"q": "fail"}'}},
        {"id": "t3", "function": {"name": "web_search", "arguments": '{"q": "new_query"}'}}
    ]),
    _msg(content="stopping"),
])
sys_agent_cfg = {"no_progress_window": 5, "max_consecutive_failures": 5}
execution_calls = []
async def mock_exec(tcs, push, allow_write=False):
    execution_calls.append(tcs)
    return fail_tmsgs, True
_orig_exec = M._exec_tool_calls
M._exec_tool_calls = mock_exec

out = asyncio.run(M._v1_secondary_tool_loop(
    client, "http://ep/v1", "m", {}, [{"role": "user", "content": "go"}],
    [{"function": {"name": "web_search"}}], None, nudges.append))
M._exec_tool_calls = _orig_exec
assert len(execution_calls) == 2, f"expected 2 execution calls, got {len(execution_calls)}"
assert any(tc.get("id") == "t1" for tc in execution_calls[0]), "first call should execute t1"
assert any(tc.get("id") == "t3" for tc in execution_calls[1]), "second call should execute t3"
assert not any(tc.get("id") == "t2" for tc in execution_calls[1]), "t2 should be blacklisted and not executed"
assert "tool_execution_failed: This exact tool call previously failed" in str(out), "blacklist intercept prompt not found"
print("TEST 8 PASS: identical failed tool call is blacklisted and intercepted")

print("ALL TESTS PASSED")
tearDownModule()


def _test_literal_tool_examples_do_not_execute():
    from mios_pipe.routing import secondary_loop as actual
    from mios_pipe.routing import toolexec as executor
    from unittest import mock
    raw = '<tool_call>{"name":"web_search","arguments":{"query":"facts"}}</tool_call>'
    async def scenario(literal):
        _wire(exec_result=([], True))
        calls, terminal = [], {}
        async def execute(tcs, push, allow_write=False):
            calls.extend(tcs)
            return [{"role": "tool", "content": "verified evidence"}], True
        text = "Literal syntax: " + chr(96) + raw + chr(96) if literal else raw
        client = _FakeClient([_msg(text), _msg("Verified answer.")])
        with mock.patch.object(actual, "_rescue_tool_calls", executor._rescue_tool_calls),              mock.patch.object(actual, "_exec_tool_calls", execute),              mock.patch.object(executor, "_VERB_CATALOG", {"web_search": {"permission": "read"}}):
            await actual._v1_secondary_tool_loop(
                client, "http://ep/v1", "m", {}, [{"role": "user", "content": "A request"}],
                [{"function": {"name": "web_search"}}], None, lambda text: None,
                terminal_response=terminal)
        assert len(calls) == (0 if literal else 1), calls
        assert terminal["content"] == (text if literal else "Verified answer."), terminal
    asyncio.run(scenario(True))
    asyncio.run(scenario(False))
    tearDownModule()
    print("actual tool loop preserves inline examples without executing them; bare request still rescues once: OK")

_test_literal_tool_examples_do_not_execute()


def _test_a_processor_thinks_in_tool_calls():
    from mios_pipe.routing import secondary_loop as actual
    from mios_pipe.routing import lanes_resolver as lanes_mod
    from unittest import mock
    seen_payloads = []
    class CaptureClient:
        def __init__(self, scripted):
            self._q = list(scripted)
        async def post(self, url, content=None, headers=None, timeout=None):
            seen_payloads.append(json.loads(content))
            msg = self._q.pop(0)
            return _Resp({"choices": [{"message": msg,
                "finish_reason": "tool_calls" if msg.get("tool_calls") else "stop"}]})
    _wire(exec_result=([{"role": "tool", "tool_call_id": "c1", "content": '{"active": true}'}], True))
    client = CaptureClient([
        _msg(tool_calls=[{"id": "c1", "function": {"name": "service_status", "arguments": '{"service":"x"}'}}]),
        _msg(content="Service x is active."),
        _msg(content="Nothing to do."),
    ])
    terminal = {}
    with mock.patch.object(lanes_mod, "is_cpu_node_endpoint", lambda ep: "cpu" in str(ep)):
        asyncio.run(actual._v1_secondary_tool_loop(
            client, "http://cpu-lane.test/v1", "m", {},
            [{"role": "user", "content": "check x"}],
            [{"function": {"name": "service_status"}}], None, lambda s: None,
            terminal_response=terminal))
    assert len(seen_payloads) == 3, seen_payloads
    # The same tools every time, so the processor has read them; thinking would use up its tokens before it names one.
    assert all(p["tools"] == seen_payloads[0]["tools"] and p["chat_template_kwargs"] == {"enable_thinking": False}
               and p["max_tokens"] == 240 for p in seen_payloads), seen_payloads
    assert terminal.get("content") == "Service x is active.", terminal
    tearDownModule()

    # Empty tools from start (e.g. _cpu_grounded_lse) preserves caller max_tokens=300
    seen_lse = []
    class CaptureLse:
        async def post(self, url, content=None, headers=None, timeout=None):
            seen_lse.append(json.loads(content))
            return _Resp({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]})
    _wire(exec_result=([], False))
    term_lse = {}
    with mock.patch.object(lanes_mod, "is_cpu_node_endpoint", lambda ep: "cpu" in str(ep)):
        asyncio.run(actual._v1_secondary_tool_loop(
            CaptureLse(), "http://cpu-lane.test/v1", "m", {},
            [{"role": "user", "content": "status"}],
            [], None, lambda s: None, terminal_response=term_lse, max_tokens=300))
    assert seen_lse and seen_lse[0].get("max_tokens") == 300, seen_lse
    tearDownModule()
    print("a processor keeps the same tools and does not think: OK")

_test_a_processor_thinks_in_tool_calls()


def _test_real_streamed_tool_round_trip():
    """Genuine SSE fragments retain executor policy, history and caller budget."""
    import httpx
    from unittest import mock
    from mios_pipe.routing import secondary_loop as actual, lanes_resolver
    async def run():
        requests, executed, events = [], [], []
        _wire(exec_result=([], False))
        async def execute(calls, push, allow_write=False):
            executed.append((calls, allow_write))
            return [{"role": "tool", "tool_call_id": "owned-read", "content": '{"success":true,"active":true}'}], True
        def frame(delta, finish=None):
            return ("data: " + json.dumps({"model": "served-model", "choices": [{"index": 0,
                "delta": delta, "finish_reason": finish}]}) + "\n\n").encode()
        class Stream(httpx.AsyncByteStream):
            def __init__(self, n): self.n = n
            async def __aiter__(self):
                if self.n == 1:
                    yield frame({"reasoning_content": "Checking the requested service."})
                    yield frame({"tool_calls": [{"index": 0, "id": "owned-read", "type": "function", "function": {
                        "name": "service_status", "arguments": '{"service":'}}]})
                    yield frame({"tool_calls": [{"index": 0, "function": {"arguments": '"x"}'}}]}, "tool_calls")
                else:
                    yield frame({"reasoning_content": "The actual tool result is positive.", "content": "Service x "})
                    assert events[-1]["text"] == "Service x "  # callback ran before the next read
                    yield frame({"content": "is active."}, "stop")
                yield b"data: [DONE]\n\n"
        async def respond(request):
            requests.append(json.loads(request.content))
            return httpx.Response(200, stream=Stream(len(requests)))
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            terminal = {}
            with mock.patch.object(actual, "_exec_tool_calls", execute), mock.patch.object(lanes_resolver, "is_cpu_node_endpoint", lambda ep: False):
                messages = await actual._v1_secondary_tool_loop(client, "https://owned.invalid/v1", "m", {},
                    [{"role": "user", "content": "check x"}], [{"type": "function", "function": {"name": "service_status"}}],
                    None, lambda status: None, terminal_response=terminal, max_tokens=17, on_delta=events.append)
            assert not client.is_closed
        assert [r["stream"] for r in requests] == [True, True, False], "the check of the answer is not for the person"
        assert all(r["max_tokens"] == 17 for r in requests)
        assert len(executed) == 1 and executed[0][1] is False
        assert executed[0][0] == [{"id": "owned-read", "type": "function", "function": {
            "name": "service_status", "arguments": '{"service":"x"}'}}]
        assert any(m.get("role") == "tool" and m.get("tool_call_id") == "owned-read" for m in requests[1]["messages"])
        assert terminal["content"] == "Service x is active." and terminal["_finish_reason"] == "stop"
        assert {(v["round"], v["kind"]) for v in events} == {(0, "reasoning"), (1, "reasoning"), (1, "content")}
    try:
        asyncio.run(run())
    finally:
        tearDownModule()
    print("REAL STREAMED TOOL LOOP PASS: fragments, one executor call, preserved budget/history")

_test_real_streamed_tool_round_trip()


def _test_stream_error_callbacks_share_loop_deadline():
    """The full loop must return even when terminal delivery cannot fit Q1."""
    import httpx,types
    from unittest import mock
    from mios_pipe.routing import secondary_loop as actual,lanes_resolver
    async def case(mode):
        _wire(exec_result=([],False))
        q=asyncio.Queue(maxsize=1);closed=asyncio.Event();terminal={};requests=[]
        class Raw(httpx.AsyncByteStream):
            async def __aiter__(self):
                yield b'data: {"choices":[{"delta":{"content":"Real first delta"}}]}\n\n'
                if mode=="error":raise OSError("private transport diagnosis")
                await asyncio.Event().wait()
            async def aclose(self):closed.set()
        def respond(request):requests.append(json.loads(request.content));return httpx.Response(200,stream=Raw())
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            foreign=asyncio.create_task(asyncio.Event().wait())
            task=None
            try:
                with mock.patch.dict(sys.modules,{"mios_config":types.SimpleNamespace(_toml_section=lambda section:{"wall_clock_budget_s":.01})}), \
                     mock.patch.object(lanes_resolver,"is_cpu_node_endpoint",lambda endpoint:False):
                    task=asyncio.create_task(actual._v1_secondary_tool_loop(client,"https://budget.invalid/v1","m",{},
                        [{"role":"user","content":"fixture"}],[],None,lambda value:None,
                        terminal_response=terminal,max_tokens=4,on_delta=q.put))
                    await asyncio.wait_for(task,.2)
                assert task.done() and closed.is_set() and q.qsize()==1 and terminal["_backend_failed"] is True
                assert len(requests)==1 and not foreign.done() and not client.is_closed
            finally:
                if task is not None and not task.done():task.cancel()
                if task is not None:await asyncio.gather(task,return_exceptions=True)
                foreign.cancel();await asyncio.gather(foreign,return_exceptions=True)
    try:
        for mode in ("stall","error"):asyncio.run(case(mode))
    finally:tearDownModule()
    print("STREAM ERROR DEADLINE PASS: real Q1 stall/error closes own response and returns within original budget")

_test_stream_error_callbacks_share_loop_deadline()


def _test_the_strongest_engine_checks_the_answer():
    """The answer of a small lane is checked by the strongest engine of the mesh: a small model calls tools for talk."""
    from mios_pipe.routing import secondary_loop as actual
    from mios_pipe.routing import mesh_answer
    from unittest import mock
    asked = []

    class Lanes:
        async def post(self, url, content=None, headers=None, timeout=None):
            asked.append((url, json.loads(content)["model"]))
            return _Resp({"choices": [{"message": {"content": "Hello!" if len(asked) == 1 else "Nothing to do."},
                                       "finish_reason": "stop"}]})

    async def strongest():
        return "http://strong.invalid/v1", "big"
    _wire(exec_result=([], False))
    terminal = {}
    try:
        with mock.patch.object(mesh_answer, "_voice", strongest):
            asyncio.run(actual._v1_secondary_tool_loop(
                Lanes(), "http://small.invalid/v1", "small", {}, [{"role": "user", "content": "hi"}],
                [{"function": {"name": "web_search"}}], None, lambda text: None, terminal_response=terminal))
    finally:
        tearDownModule()
    assert asked == [("http://small.invalid/v1/chat/completions", "small"),
                     ("http://strong.invalid/v1/chat/completions", "big")], asked
    assert terminal["content"] == "Hello!", terminal
    print("ANSWER CHECK PASS: the strongest engine checks what a small lane answered")

_test_the_strongest_engine_checks_the_answer()
