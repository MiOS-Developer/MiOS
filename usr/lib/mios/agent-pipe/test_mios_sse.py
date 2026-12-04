#!/usr/bin/env python3
# AI-hint: SSE primitive and real-ASGI deferred-stream tests; no live model or database.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_sse (refactor R2)."""

import asyncio
import json
import os
import sys
import tempfile

import mios_sse as e

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _decode(b):
    """`data: {json}\\n\\n` -> the parsed chunk dict."""
    s = b.decode("utf-8")
    assert s.startswith("data: ") and s.endswith("\n\n"), s
    return json.loads(s[len("data: "):].strip())

def t_chunk():
    c = _decode(e._sse_chunk("hello", chat_id="cid", model="m", role="assistant"))
    check("chunk: object type", c["object"] == "chat.completion.chunk")
    check("chunk: id+model", c["id"] == "cid" and c["model"] == "m")
    check("chunk: content delta", c["choices"][0]["delta"]["content"] == "hello")
    check("chunk: role", c["choices"][0]["delta"]["role"] == "assistant")
    r = _decode(e._sse_chunk(None, chat_id="cid", model="m", reasoning="thinking"))
    d = r["choices"][0]["delta"]
    check("chunk: dual reasoning fields", d.get("reasoning_content") == "thinking" and d.get("reasoning") == "thinking")
    check("chunk: mios_status passthrough",
          _decode(e._sse_chunk("", chat_id="c", model="m", mios_status={"emoji": "x"})).get("mios_status") == {"emoji": "x"})

def t_done():
    check("done: [DONE] sentinel", e._sse_done() == b"data: [DONE]\n\n")

def t_status():
    b = e._sse_status(chat_id="c", model="m", emoji="🔎", label="search", detail="cats")
    c = _decode(b)
    st = c["mios_status"]
    check("status: payload emoji/label/done", st["emoji"] == "🔎" and st["done"] is False)
    check("status: detail appended to label", "cats" in st["label"] and st.get("detail") == "cats")
    if e.STATUS_AS_REASONING:
        check("status: persists reasoning when content", c["choices"][0]["delta"].get("reasoning_content"))
    bare = _decode(e._sse_status(chat_id="c", model="m", emoji="👂", label="", detail=None))
    check("status: bare marker no reasoning", not bare["choices"][0]["delta"].get("reasoning_content"))
    check("status: bare marker still a pill", bare.get("mios_status", {}).get("emoji") == "👂")

def t_status_stays_out_of_the_answer():
    saved = e._SURFACE_DEFAULT, e._DEBUG_ENABLE
    try:
        for surface, channel in (("clean", "reasoning_content"), ("inline", "content")):
            e.configure(debug_enable=True, surface_default=surface)
            delta = _decode(e._sse_status(chat_id="c", model="m", emoji="x", label="Refining"))["choices"][0]["delta"]
            check(f"status: {surface} surface uses {channel}",
                  delta.get(channel) and (channel == "content" or "content" not in delta), repr(delta))
        e.configure(debug_enable=True, surface_default="clean")
        delta = _decode(e._sse_reasoning("thought", chat_id="c", model="m", reasoning_ok=False))["choices"][0]["delta"]
        check("thinking: never in the answer of a program that shows only the answer",
              "content" not in delta and delta["reasoning_content"] == "thought", repr(delta))
    finally:
        e.configure(debug_enable=saved[1], surface_default=saved[0])

def t_status_phase():
    c = _decode(e._sse_status_phase(chat_id="c", model="m", phase="tool"))
    check("phase: known phase emoji from _HUMAN_LABELS", c["mios_status"]["emoji"] == e._HUMAN_LABELS["tool"][0])
    c2 = _decode(e._sse_status_phase(chat_id="c", model="m", phase="nope"))
    check("phase: unknown -> fallback glyph", c2["mios_status"]["emoji"] == "·")

def t_stream_answer():
    os.environ["MIOS_ANSWER_CHUNK_CHARS"] = "4"
    out = []
    async def run():
        async for b in e._stream_answer("abcdefgh", chat_id="c", model="m"):
            out.append(_decode(b)["choices"][0]["delta"]["content"])
    asyncio.run(run())
    check("stream: char-exact reassembly", "".join(out) == "abcdefgh", "".join(out))
    check("stream: chunked by size", out == ["abcd", "efgh"], str(out))
    empty = []
    async def run2():
        async for b in e._stream_answer("", chat_id="c", model="m"):
            empty.append(b)
    asyncio.run(run2())
    check("stream: empty -> nothing", empty == [])

def t_tail():
    fd, path = tempfile.mkstemp(suffix=".json")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump({"events": [{"ts": 10, "kind": "tool_call", "detail": "ran X"},
                                  {"ts": 20, "kind": "subagent_done", "detail": "done Y"}]}, fh)
        e._HERMES_TAIL_PATH = path  # point at the fixture
        chunk, new_ts = e._tail_latest_status(0.0, chat_id="c", model="m")
        check("tail: advances to newest ts", new_ts == 20)
        st = _decode(chunk)["mios_status"]
        check("tail: emoji from kind map", st["emoji"] == e._TAIL_KIND_EMOJI["subagent_done"])
        check("tail: detail carried", st.get("detail") == "done Y")
        none_chunk, ts2 = e._tail_latest_status(20.0, chat_id="c", model="m")
        check("tail: nothing newer -> (None, ts)", none_chunk is None and ts2 == 20.0)
    finally:
        os.unlink(path)

def t_iter_chunks():
    check("iter: size<=0 -> one chunk", list(e._iter_answer_chunks("hello world", 0)) == ["hello world"])
    check("iter: text<=size -> one chunk", list(e._iter_answer_chunks("hi", 8)) == ["hi"])
    out = list(e._iter_answer_chunks("alpha beta gamma delta", 8))
    check("iter: lossless reassembly", "".join(out) == "alpha beta gamma delta", str(out))
    check("iter: word-boundary chunks (whitespace kept)",
          out == ["alpha ", "beta ", "gamma ", "delta"], str(out))
    big = list(e._iter_answer_chunks("supercalifragilistic", 5))
    check("iter: oversize token emitted whole", big == ["supercalifragilistic"], str(big))
    check("iter: empty text -> ['']", list(e._iter_answer_chunks("", 4)) == [""])

def main():
    t_chunk()
    t_done()
    t_status()
    t_status_stays_out_of_the_answer()
    t_status_phase()
    t_stream_answer()
    t_tail()
    t_iter_chunks()
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0



# ==============================================================================
# mios_pipe.streaming via configure() fakes; task_1006 had folded only a placeholder here.
# ==============================================================================
from mios_pipe import streaming as _streaming


def _streaming_wire(calls, *, shed=False, inner_error=None):
    class Shed(Exception):
        pass

    def gate(kind):
        class _Gate:
            def __init__(self, key):
                self.key = key

            async def __aenter__(self):
                calls.append(("enter", kind, self.key))

            async def __aexit__(self, *exc):
                calls.append(("exit", kind, self.key))
                return False
        return _Gate

    async def admit(ep, model, lane, prio, est, foreground):
        calls.append(("admit", ep, model, lane, prio, est, foreground))
        if shed:
            raise Shed()

    async def model_active(ep, model, delta, est):
        calls.append(("active", delta))

    async def inner(name, cfg, body, headers, client, q, prefer_cpu):
        calls.append(("inner", name, prefer_cpu))
        if inner_error is not None:
            raise inner_error
        return name, "<chrome>answer</chrome>"

    _streaming.configure(
        _agent_offload_engine=lambda cfg: "cpu-engine",
        _agent_binding=lambda cfg, engine: ("http://ep", f"model@{engine}"),
        _dispatch_priority=lambda cfg: 5,
        _opt_int_mb=lambda v: int(v) if v is not None else None,
        _admit=admit, _SloShed=Shed,
        _priority_gate=gate("priority"), _endpoint_sem=gate("endpoint"),
        _lane_sem=gate("lane"), _lane_sem_key=lambda cfg: "lane-key",
        _model_active=model_active, _call_agent_stream_inner=inner,
        _strip_agent_chrome=lambda t: t.replace("<chrome>", "").replace("</chrome>", ""),
    )


def t_streaming_admits_gates_and_accounts_in_order():
    calls = []
    _streaming_wire(calls)
    got = asyncio.run(_streaming.call_agent_stream("peer", {"vram_mb": "512"}, {}, {}, None, None))
    check("streaming: returns (name, chrome-stripped text)", got == ("peer", "answer"), str(got))
    check("streaming: admission precedes every gate, on the offload engine's lane",
          calls[0] == ("admit", "http://ep", "model@cpu-engine", "cpu-engine", 5, 512, False), str(calls[0]))
    order = [c[:2] for c in calls[1:]]
    check("streaming: gates nest priority > endpoint > lane, the call runs inside all three",
          order == [("enter", "priority"), ("enter", "endpoint"), ("enter", "lane"), ("active", 1),
                    ("inner", "peer"), ("active", -1), ("exit", "lane"), ("exit", "endpoint"),
                    ("exit", "priority")], str(order))


def t_streaming_priority_and_lane_selection():
    calls = []
    _streaming_wire(calls)
    asyncio.run(_streaming.call_agent_stream("p", {}, {}, {}, None, None, priority=9))
    check("streaming: an explicit priority overrides the dispatch default",
          calls[0][4] == 9 and ("enter", "priority", 9) in calls, str(calls[:2]))
    calls.clear()
    asyncio.run(_streaming.call_agent_stream("p", {}, {}, {}, None, None, prefer_cpu=False))
    check("streaming: prefer_cpu=False binds no engine and admits on the lane key",
          calls[0][2] == "model@None" and calls[0][3] == "lane-key"
          and ("enter", "lane", "lane-key") in calls and ("inner", "p", False) in calls, str(calls))


def t_streaming_slo_shed_runs_nothing():
    calls = []
    _streaming_wire(calls, shed=True)
    got = asyncio.run(_streaming.call_agent_stream("p", {}, {}, {}, None, None))
    check("streaming: an SLO shed returns (name, '')", got == ("p", ""), str(got))
    check("streaming: a shed request enters no gate and never calls the model",
          [c[0] for c in calls] == ["admit"], str(calls))


def t_streaming_failure_still_releases_accounting():
    calls = []
    _streaming_wire(calls, inner_error=RuntimeError("upstream reset"))
    try:
        asyncio.run(_streaming.call_agent_stream("p", {}, {}, {}, None, None))
        raised = False
    except RuntimeError:
        raised = True
    check("streaming: an upstream failure propagates", raised)
    check("streaming: the active-model count is released on failure",
          ("active", 1) in calls and ("active", -1) in calls, str(calls))
    check("streaming: every gate is exited on failure",
          [c[1] for c in calls if c[0] == "exit"] == ["lane", "endpoint", "priority"], str(calls))


def _run_extra_streaming():
    before = _fails
    for t in (t_streaming_admits_gates_and_accounts_in_order,
              t_streaming_priority_and_lane_selection,
              t_streaming_slo_shed_runs_nothing,
              t_streaming_failure_still_releases_accounting):
        t()
    return 1 if _fails > before else 0


def t_deferred_chat_response_asgi():
    """Real ASGI events prove header timing, context propagation and cleanup."""
    import subprocess
    child = r'''import asyncio, contextvars, json
from starlette.background import BackgroundTask
from starlette.responses import JSONResponse, StreamingResponse
from mios_pipe.routing.sse import deferred_chat_response

SCOPE = {"type": "http", "asgi": {"version": "3.0", "spec_version": "2.4"},
         "http_version": "1.1", "method": "POST", "scheme": "http",
         "path": "/v1/chat/completions", "raw_path": b"/v1/chat/completions",
         "query_string": b"", "headers": [], "server": ("asgi.invalid", 80),
         "client": ("127.0.0.1", 12345)}
KEEPALIVE = b": keepalive\n\n"

class Exchange:
    def __init__(self, factory, *, include_usage=False):
        self.received = asyncio.Queue()
        self.events = asyncio.Queue()
        self.sent = []
        response = deferred_chat_response(factory, keepalive_s=0.01,
                                          model="requested", include_usage=include_usage)
        self.task = asyncio.create_task(response(SCOPE, self.received.get, self.send))

    async def send(self, event):
        self.sent.append(event)
        await self.events.put(event)

    async def next(self):
        return await asyncio.wait_for(self.events.get(), 5)

    async def body(self):
        while True:
            event = await self.next()
            if event["type"] == "http.response.body" and event.get("body"):
                return event["body"]

    async def finish(self):
        await asyncio.wait_for(self.task, 5)
        return b"".join(e.get("body", b"") for e in self.sent)

    async def disconnect(self):
        await self.received.put({"type": "http.disconnect"})
        return await self.finish()

def events(raw):
    return [json.loads(line[6:]) for line in raw.decode().splitlines()
            if line.startswith("data: ") and line != "data: [DONE]"]

def no_orphans():
    assert asyncio.all_tasks() == {asyncio.current_task()}, asyncio.all_tasks()

async def timing_context_and_passthrough():
    context = contextvars.ContextVar("request-context", default="outer")
    entered, release_factory, body_waiting, release_body = (asyncio.Event() for _ in range(4))
    closed, background = [], []
    first, last = b'data: {"delta":"first"}\n\n', b'data: [DONE]\n\n'

    async def factory():
        context.set("inside-request")
        entered.set()
        await release_factory.wait()
        async def chunks():
            try:
                assert context.get() == "inside-request", context.get()
                yield first
                body_waiting.set()
                await release_body.wait()
                assert context.get() == "inside-request"
                yield last
            finally:
                closed.append(context.get())
        async def cleanup(): background.append(context.get())
        return StreamingResponse(chunks(), background=BackgroundTask(cleanup),
                                 media_type="text/event-stream")

    exchange = Exchange(factory)
    start = await exchange.next()
    assert start["type"] == "http.response.start" and start["status"] == 200, start
    assert dict(start["headers"])[b"content-type"].startswith(b"text/event-stream")
    await asyncio.wait_for(entered.wait(), 5)
    assert not release_factory.is_set()
    assert await exchange.body() == KEEPALIVE
    assert await exchange.body() == KEEPALIVE
    release_factory.set()
    while await exchange.body() != first:
        pass
    await asyncio.wait_for(body_waiting.wait(), 5)
    assert await exchange.body() == KEEPALIVE
    assert await exchange.body() == KEEPALIVE
    release_body.set()
    raw = await exchange.finish()
    assert raw.replace(KEEPALIVE, b"") == first + last, raw
    assert closed == ["inside-request"] and background == ["inside-request"]
    assert context.get() == "outer"
    no_orphans()

async def cancellation_during_planning():
    entered, cancelled = asyncio.Event(), asyncio.Event()
    async def factory():
        try:
            entered.set()
            await asyncio.Event().wait()
        finally:
            cancelled.set()
    exchange = Exchange(factory)
    await asyncio.wait_for(entered.wait(), 5)
    assert await exchange.body() == KEEPALIVE
    raw = await exchange.disconnect()
    assert cancelled.is_set()
    assert b"data:" not in raw, raw
    no_orphans()

async def cancellation_during_iteration():
    waiting = asyncio.Event()
    closed, background = [], []
    async def chunks():
        try:
            yield b'data: {"delta":"one"}\n\n'
            waiting.set()
            await asyncio.Event().wait()
        finally:
            closed.append(True)
    async def cleanup(): background.append(True)
    async def factory():
        return StreamingResponse(chunks(), background=BackgroundTask(cleanup))
    exchange = Exchange(factory)
    await asyncio.wait_for(waiting.wait(), 5)
    raw = await exchange.disconnect()
    assert closed == [True] and background == [True], (closed, background)
    assert b'"error"' not in raw and b"[DONE]" not in raw, raw
    no_orphans()

async def cleanup_failure_preserves_completed_wire():
    cleaned = []
    content = b'data: {"delta":"complete"}\n\ndata: [DONE]\n\n'
    async def chunks(): yield content
    async def cleanup():
        cleaned.append(True)
        raise RuntimeError("private cleanup diagnostic")
    async def factory():
        return StreamingResponse(chunks(), background=BackgroundTask(cleanup))
    exchange = Exchange(factory)
    raw = await exchange.finish()
    assert raw.replace(KEEPALIVE, b"") == content, raw
    assert cleaned == [True]
    no_orphans()

async def conversion_and_errors():
    message = {"role": "assistant", "content": None,
               "tool_calls": [{"id": "call-a", "type": "function",
                               "function": {"name": "lookup", "arguments": "{}"}}],
               "function_call": {"name": "legacy", "arguments": "{}"},
               "refusal": "not available", "reasoning_content": "trace", "reasoning": "trace"}
    completion = {"id": "completion-a", "object": "chat.completion", "created": 123,
                  "model": "selected", "system_fingerprint": "fp-local",
                  "choices": [{"index": 2, "message": message, "finish_reason": "tool_calls"},
                              {"index": 4, "message": {"role": "assistant", "content": "second"},
                               "finish_reason": "length"}],
                  "usage": {"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9}}
    for as_response in (False, True):
        for include_usage in (False, True):
            async def factory():
                return JSONResponse(completion) if as_response else completion
            exchange = Exchange(factory, include_usage=include_usage)
            raw = await exchange.finish()
            parsed = events(raw)
            assert raw.count(b"data: [DONE]") == 1, raw
            choices = [choice for event in parsed for choice in event.get("choices", [])]
            for expected in completion["choices"]:
                matching = [c for c in choices if c["index"] == expected["index"]]
                assert matching, (expected, parsed)
                combined = {}
                for choice in matching: combined.update(choice.get("delta", {}))
                for key, value in expected["message"].items():
                    if key == "tool_calls":
                        actual = combined[key]
                        assert len(actual) == len(value)
                        for index, (got, want) in enumerate(zip(actual, value)):
                            assert got.get("index") == index, got
                            assert all(got[k] == v for k, v in want.items()), got
                    else:
                        assert combined.get(key) == value, (key, combined)
                assert matching[-1]["finish_reason"] == expected["finish_reason"], matching
            for event in parsed:
                assert event["id"] == "completion-a" and event["model"] == "selected"
                assert event["created"] == 123 and event["object"] == "chat.completion.chunk"
            usage_events = [event for event in parsed if event.get("usage")]
            if include_usage:
                assert len(usage_events) == 1 and usage_events[0]["usage"] == completion["usage"]
            else:
                assert not usage_events, usage_events
            no_orphans()

    error = {"message": "capacity reached", "type": "rate_limit_error",
             "param": None, "code": "budget_exhausted"}
    async def rejected(): return JSONResponse({"error": error}, status_code=429)
    exchange = Exchange(rejected)
    raw = await exchange.finish()
    assert events(raw) == [{"error": error}] and raw.count(b"data: [DONE]") == 1, raw
    no_orphans()
    async def failed(): raise RuntimeError("private upstream diagnostic")
    exchange = Exchange(failed)
    raw = await exchange.finish()
    assert len(events(raw)) == 1 and isinstance(events(raw)[0].get("error"), dict), raw
    assert b"private upstream diagnostic" not in raw and raw.count(b"data: [DONE]") == 1
    no_orphans()

async def main():
    await timing_context_and_passthrough()
    await cancellation_during_planning()
    await cancellation_during_iteration()
    await cleanup_failure_preserves_completed_wire()
    await conversion_and_errors()
    print("DEFERRED_CHAT_ASGI_PASS")
asyncio.run(main())
'''
    result = subprocess.run([sys.executable, "-c", child], capture_output=True, text=True,
                            timeout=45, cwd=os.path.dirname(os.path.abspath(__file__)))
    check("deferred chat: early ASGI headers, keepalives, context, conversion and cancellation",
          result.returncode == 0 and "DEFERRED_CHAT_ASGI_PASS" in result.stdout,
          result.stderr if result.returncode else "real ASGI 2.4, blocked planner and iterator, no orphan tasks")



def t_real_stream_deltas_backpressure_and_partial_failure():
    import httpx

    async def scenario(mode):
        release, closed = asyncio.Event(), asyncio.Event()
        frames = []
        class Controlled(httpx.AsyncByteStream):
            async def __aiter__(self):
                frames.append("first")
                yield ('data: ' + json.dumps({"model": "actual-model", "choices": [{"index": 0,
                    "delta": {"reasoning_content": "actual reason", "content": "actual draft"}}]}) + '\n\n').encode()
                await release.wait()
                if mode == "partial-error":
                    raise OSError("private transport diagnostic")
                frames.append("stop")
                yield b'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
            async def aclose(self):
                closed.set()
        queue = asyncio.Queue(maxsize=1)
        async with httpx.AsyncClient(transport=httpx.MockTransport(
                lambda request: httpx.Response(200, stream=Controlled()))) as client:
            task = asyncio.create_task(e.collect_chat_stream(client, "https://fixture.invalid/v1/chat/completions",
                {"model": "requested", "messages": []}, headers={}, timeout=5, on_delta=queue.put))
            foreign = asyncio.create_task(asyncio.Event().wait())
            try:
                # The reader cannot advance beyond the first model frame while
                # its second genuine delta waits behind a full bounded queue.
                for _ in range(20):
                    if queue.full(): break
                    await asyncio.sleep(0)
                assert queue.full() and frames == ["first"] and not task.done()
                first = await asyncio.wait_for(queue.get(), 1)
                second = await asyncio.wait_for(queue.get(), 1)
                assert [first["kind"], second["kind"]] == ["reasoning", "content"]
                assert first["text"] == "actual reason" and second["text"] == "actual draft"
                assert first["model"] == second["model"] == "actual-model"
                assert not task.done() and not release.is_set(), "deltas were buffered until completion"
                if mode == "cancel":
                    task.cancel()
                    await asyncio.gather(task, return_exceptions=True)
                    assert task.cancelled() and closed.is_set() and not foreign.done()
                else:
                    release.set()
                    if mode == "partial-error":
                        try: await task
                        except OSError: pass
                        else: raise AssertionError("partial failed stream was accepted")
                    else:
                        response = await task
                        assert response["choices"][0]["message"]["content"] == "actual draft"
                        assert response["choices"][0]["message"]["reasoning_content"] == "actual reason"
                    assert closed.is_set() and not foreign.done() and not client.is_closed
            finally:
                for owned in (task, foreign):
                    if not owned.done(): owned.cancel()
                await asyncio.gather(task, foreign, return_exceptions=True)
    for mode in ("normal", "partial-error", "cancel"):
        asyncio.run(scenario(mode))
    participant = e.ParticipantStream("turn", "critic", model="actual-model", lane="cpu", stage="council")
    events = [participant.event("start"), participant.event("content", text="real draft"),
              participant.event("done", finish_reason="stop")]
    wire = [_decode(e._sse_participant(v, chat_id="turn", model="mios-ai")) for v in events]
    assert all(v["model"] == "mios-ai" and v["choices"][0]["finish_reason"] is None for v in wire)
    assert all("content" not in v["choices"][0]["delta"] for v in wire)
    assert wire[1]["choices"][0]["delta"]["reasoning_content"].endswith("real draft")
    assert wire[1]["mios_participant"]["model"] == "actual-model"
    assert [v["mios_participant"]["sequence"] for v in wire] == [0, 1, 2]
    assert len({v["mios_participant"]["id"] for v in wire}) == 1
    assert not any(b'[DONE]' in e._sse_participant(v, chat_id="turn", model="mios-ai") for v in events)
    check("participant streams: real incremental channels, bounded backpressure, own cleanup and aggregate isolation", True)

    async def parser_controls():
        seen=[]
        async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(200,json={
                "model":"actual","choices":[{"message":{"content":"actual completion"},"finish_reason":"stop"}]}))) as client:
            result=await e.collect_chat_stream(client,"https://fixture.invalid/v1/chat/completions",{},
                headers={},timeout=1,on_delta=seen.append)
        assert result["buffered"] is True and seen==[{
            "kind":"content","text":"actual completion","model":"actual","buffered":True}]
        parts=[
            {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"sta","arguments":'{"x":'}},
                {"index":1,"id":"call_b","function":{"name":"clock","arguments":"{}"}}]}}]},
            {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"tus","arguments":"1}"}}]}}]},
            {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}]
        body="".join("data: "+json.dumps(v)+"\n\n" for v in parts)+"data: [DONE]\n\n"
        async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(200,text=body))) as client:
            result=await e.collect_chat_stream(client,"https://fixture.invalid/v1/chat/completions",{},headers={},timeout=1,on_delta=None)
        calls=result["choices"][0]["message"]["tool_calls"]
        assert [v["id"] for v in calls]==["call_a","call_b"]
        assert [v["function"]["name"] for v in calls]==["status","clock"]
        assert json.loads(calls[0]["function"]["arguments"])=={"x":1}
        for text in ['data: {"choices":[{"delta":{"content":"partial"}}]}\n\ndata: [DONE]\n\n',
                     'data: private-invalid-json\n\n',
                     'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: {"choices":[{"delta":{"content":"late"}}]}\n\n']:
            async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(200,text=text))) as client:
                try:await e.collect_chat_stream(client,"https://fixture.invalid/v1/chat/completions",{},headers={},timeout=1,on_delta=None)
                except e.ChatStreamError as exc:assert "private" not in str(exc)
                else:raise AssertionError("malformed/unacknowledged stream accepted")
    asyncio.run(parser_controls())
    check("stream parser: real tool fragments, explicit buffered fallback and incomplete/error rejection",True)



def t_raw_byte_bounds_literal_tool_fragments_and_pipe_fallback():
    import ast, copy, pathlib, types, httpx
    payload={"max_tokens":23,"model":"same","chat_template_kwargs":{"operator_option":"keep"}}
    registry={"a":{"endpoint":"https://same.invalid/v1","model":"same","chat_template_kwargs":{"enable_thinking":True}},
              "b":{"endpoint":"https://same.invalid/v1","model":"same","chat_template_kwargs":{"enable_thinking":False}}}
    policy=e.target_thinking_config("https://same.invalid/v1","same",registry)
    actual=e.visible_thinking_payload(payload,model_config=policy,caller_template={"enable_thinking":True})
    assert actual["chat_template_kwargs"]=={"operator_option":"keep","enable_thinking":False} and actual["max_tokens"]==23
    assert e.target_thinking_config("https://other.invalid/v1","same",registry)=={}
    assert e.visible_thinking_payload(payload,caller_template={"enable_thinking":False})["chat_template_kwargs"]["enable_thinking"] is False
    async def bounds(error_body=False):
        class LongLine(httpx.AsyncByteStream):
            consumed = 0
            closed = False
            async def __aiter__(self):
                for _ in range(192):
                    self.consumed += 65536
                    yield b"x" * 65536
                await asyncio.Event().wait()
            async def aclose(self): self.closed = True
        stream = LongLine()
        async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(400 if error_body else 200,stream=stream))) as client:
            async def collect():
                if error_body:
                    async with client.stream("GET", "https://fixture.invalid/") as response:
                        return await e.bounded_response_body(response)
                return await e.collect_chat_stream(client,"https://fixture.invalid/",{},headers={},timeout=None,on_delta=None)
            try:
                await asyncio.wait_for(collect(), .5)
            except e.ChatStreamError as error:
                assert str(error)=="stream_size_limit"
            else: raise AssertionError("unterminated/error body exceeded bound")
            assert stream.consumed <= 8*1024*1024+65536 and stream.closed and not client.is_closed
    asyncio.run(bounds());asyncio.run(bounds(True))
    async def fragments():
        rows=[{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x","function":{"name":"read","arguments":"{"}}]}}]},
              {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"read","arguments":"}"}}]},"finish_reason":"tool_calls"}]}]
        text="".join("data: "+json.dumps(row)+"\n\n" for row in rows)+"data: [DONE]\n\n"
        async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(200,text=text))) as client:
            result=await e.collect_chat_stream(client,"https://fixture.invalid/",{},headers={},timeout=1,on_delta=None)
        assert result["choices"][0]["message"]["tool_calls"][0]["function"]["name"]=="readread"
    asyncio.run(fragments())
    source=pathlib.Path(__file__).resolve().parents[3]/"share/mios/owui/pipes/mios_agent_pipe.py"
    tree=ast.parse(source.read_bytes())
    pipe=next(node for node in ast.walk(tree) if isinstance(node,ast.AsyncFunctionDef) and node.name=="pipe")
    close=next(node for node in ast.walk(pipe) if isinstance(node,ast.FunctionDef) and node.name=="_think_close")
    loop=next(node for node in ast.walk(pipe) if isinstance(node,ast.AsyncFor) and isinstance(node.target,ast.Name) and node.target.id=="raw_line")
    wrapper=ast.parse("async def consume(resp,self,__event_emitter__=None):\n _think_open=False\n _answer_started=False\n raw_buffer=''\n reasoning_buffer=''\n any_text=False\n _stream_error=False\n _aggregate_finish=None\n _tool_handoff=False\n _stream_bytes=0\n _draft_open=False\n").body[0]
    wrapper.body += [copy.deepcopy(close),copy.deepcopy(loop)]
    wrapper.body += ast.parse("if _think_open:\n yield _think_close()\nif _aggregate_finish == 'stop' and not _stream_error:\n yield raw_buffer\n").body
    ns={"json":json};exec(compile(ast.fix_missing_locations(ast.Module(body=[wrapper],type_ignores=[])),str(source),"exec"),ns)
    a=e.ParticipantStream("ui","node:a",model="actual-a",lane="cpu",stage="council")
    b=e.ParticipantStream("ui","node:b",model="actual-b",lane="gpu",stage="dag")
    blocks=[e._sse_participant(a.event("reasoning",text="A reason one"),chat_id="ui",model="mios-ai"),
            e._sse_participant(b.event("content",text="B actual draft"),chat_id="ui",model="mios-ai"),
            e._sse_participant(a.event("reasoning",text="A reason two"),chat_id="ui",model="mios-ai"),
            e._sse_chunk("One final answer.",chat_id="ui",model="mios-ai"),
            e._sse_chunk("",chat_id="ui",model="mios-ai",finish_reason="stop"),e._sse_done()]
    async def managed():
        for block in blocks: yield block
    from starlette.responses import StreamingResponse
    async def lines():
        response=e.disconnect_aware_response(StreamingResponse(managed()))
        async for block in response.body_iterator:
            if b"[DONE]" not in block:
                body=json.loads(block.decode()[6:]);body.pop("mios_participant",None);body.pop("mios_status",None)
                block=("data: "+json.dumps(body)+"\n\n").encode()
            yield block
    async def emit(*args,**kwargs): pass
    async def render():return "".join([text async for text in ns["consume"](types.SimpleNamespace(content=lines()),types.SimpleNamespace(_emit=emit))])
    from mios_pipe.routing import participant_display as display
    display.in_full=True
    try:rendered=asyncio.run(render())
    finally:display.in_full=False
    assert rendered.count("<think>")==rendered.count("</think>")==1
    assert all(text in rendered for text in ("actual-a","cpu","council","actual-b","gpu","dag","A reason one","A reason two","B actual draft"))
    assert rendered.split("</think>",1)[1].strip()=="One final answer."
    check("byte bounds precede line/error buffering; literal fragments; actual maintained Pipe renders interleaved labels without metadata",True)


def t_stage_callback_deadlines_reap_only_owned_work():
    import types
    from unittest import mock
    from mios_pipe.routing import refine, native_loop, fanout
    from mios_pipe.lifecycle import verity
    async def refine_case(result_mode):
        q=asyncio.Queue(maxsize=1);closed=asyncio.Event()
        async def inner(user,history,on_token,on_event=None,**kwargs):
            try:
                await on_event({"kind":"start","model":"fixture"})
                if result_mode=="stall":await asyncio.Event().wait()
                return {"intent":"chat"} if result_mode=="done" else None
            finally:closed.set()
        foreign=asyncio.create_task(asyncio.Event().wait())
        try:
            with mock.patch.multiple(refine,_refine_intent=inner,REFINE_TIMEOUT_S=.01,log=types.SimpleNamespace(warning=lambda *args:None)):
                assert await asyncio.wait_for(refine.refine_intent("q",on_event=q.put),.2) is None
            assert closed.is_set() and not foreign.done()
        finally:foreign.cancel();await asyncio.gather(foreign,return_exceptions=True)
    async def polish_case(mode):
        q=asyncio.Queue(maxsize=1);closed=asyncio.Event()
        async def inner(*args,on_delta=None,**kwargs):
            try:
                await on_delta({"kind":"start","model":"fixture"})
                if mode=="stall":await asyncio.Event().wait()
                await on_delta({"kind":mode,"model":"fixture"})
                return "complete"
            finally:closed.set()
        with mock.patch.multiple(verity,_polish_response=inner,POLISH_TIMEOUT_S=.01):
            assert await asyncio.wait_for(verity.polish_response("raw",{},on_delta=q.put),.2) is None
        assert closed.is_set()
    async def reviewers():
        outer=asyncio.Queue(maxsize=1);closed=asyncio.Event()
        cfg={"model":"fixture","endpoint":"https://review.invalid/v1","lane":"cpu"}
        async def engine(name,cfg,body,headers,client,q,**kwargs):
            try:
                await q.put(("SF",name,{"kind":"content","text":"actual"}))
                await asyncio.Event().wait()
            finally:closed.set()
        async def live():return {"node:x"}
        async def client():return object()
        with mock.patch.multiple(native_loop,COUNCIL_REVIEW_TIMEOUT_S=.01,COUNCIL_REVIEW_MAX_TOKENS=8,
                _get_agent_registry=lambda:{"node:x":cfg},_live_agent_names=live,_get_client=client,
                _call_agent_stream=engine,_call_agent_complete=engine,_agent_lane=lambda cfg:"cpu"):
            await asyncio.wait_for(native_loop._selected_council_reviews(["node:x"],"q","https://main.invalid/v1",on_event=outer.put),.2)
        assert closed.is_set()
        closed.clear();outer=asyncio.Queue(maxsize=1)
        with mock.patch.object(fanout,"_AGENT_REGISTRY",{"node:x":cfg}),mock.patch.dict(fanout._TC,{
                "enabled":True,"live":live,"client":client,"stream":engine,"tool_backend":None,
                "binding":None,"timeout_s":.5,"max_tokens":8}):
            assert await asyncio.wait_for(fanout.tools_council([{"role":"user","content":"q"}],emit_event=outer.put),.75)==[]
        assert closed.is_set()
        closed.clear();outer=asyncio.Queue(maxsize=1)
        async def complete_or_wait(name,*args,**kwargs):
            if name=="node:done":return name,"Completed finding before the deadline."
            return await engine(name,*args,**kwargs)
        async def live_two():return {"node:x","node:done"}
        registry={"node:x":cfg,"node:done":{**cfg,"endpoint":"https://completed.invalid/v1"}}
        with mock.patch.object(fanout,"_AGENT_REGISTRY",registry),mock.patch.dict(fanout._TC,{
                "enabled":True,"live":live_two,"client":client,"stream":complete_or_wait,"tool_backend":None,
                "binding":None,"timeout_s":.5,"max_tokens":8}):
            notes=await asyncio.wait_for(fanout.tools_council([{"role":"user","content":"q"}],emit_event=outer.put),.75)
        assert dict(notes)=={"node:done":"Completed finding before the deadline."} and closed.is_set()
    for mode in ("stall","done","error"):asyncio.run(refine_case(mode))
    for mode in ("stall","done","error"):asyncio.run(polish_case(mode))
    asyncio.run(reviewers())
    check("stopped callback consumers cannot extend refine/polish/native/frontend stage deadlines or leak owned engines",True)


def t_actual_pipe_final_ack_and_error_contract():
    """Execute the maintained Pipe's actual main try/finally consumer body."""
    import ast,copy,pathlib,types
    source=pathlib.Path(__file__).resolve().parents[3]/"share/mios/owui/pipes/mios_agent_pipe.py"
    tree=ast.parse(source.read_bytes())
    pipe=next(n for n in ast.walk(tree) if isinstance(n,ast.AsyncFunctionDef) and n.name=="pipe")
    close=next(n for n in ast.walk(pipe) if isinstance(n,ast.FunctionDef) and n.name=="_think_close")
    main=next(n for n in pipe.body if isinstance(n,ast.Try) and any(isinstance(v,ast.AsyncWith) and "ClientSession" in ast.dump(v) for v in n.body))
    wrapper=ast.parse("async def consume(self,frames):\n raw_buffer=''\n reasoning_buffer=''\n any_text=False\n _think_open=False\n _answer_started=False\n _stream_error=False\n _aggregate_finish=None\n _tool_handoff=False\n _stream_bytes=0\n _draft_open=False\n __event_emitter__=None\n __event_call__=None\n body={}\n messages=[]\n url='https://fixture.invalid/'\n headers={}\n timeout=None\n _dispatch_ts=0\n stop_tail=asyncio.Event()\n async def tail():\n  await stop_tail.wait()\n tail_task=asyncio.create_task(tail())\n").body[0]
    wrapper.body += [copy.deepcopy(close),copy.deepcopy(main)]
    async def case(mode):
        calls=[];emitted=[];closed=[]
        reason=e._sse_participant(e.ParticipantStream("x","review",model="actual-review",lane="cpu",stage="council").event("reasoning",text="Advisory only"),chat_id="x",model="mios-ai")
        partial=e._sse_chunk("Unacknowledged partial",chat_id="x",model="mios-ai")
        final=e._sse_chunk("Acknowledged ",chat_id="x",model="mios-ai")
        final_tail=e._sse_chunk("final.",chat_id="x",model="mios-ai")
        finish=e._sse_chunk("",chat_id="x",model="mios-ai",finish_reason="stop")
        error=b'data: {"error":{"message":"private diagnostic"}}\n\n'
        tool=b'data: {"choices":[{"delta":{"tool_calls":[{"id":"read","function":{"name":"system_status","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}\n\n'
        frames={"advisory-error":[reason,error],"partial-error":[partial,error],"unack-eof":[partial],
            "late-error":[partial,finish,error],"normal":[reason,final,final_tail,finish,e._sse_done()],
            "normal-interleaved":[final,reason,final_tail,finish,e._sse_done()],
            "tool-ack":[tool,e._sse_done()]}[mode]
        async def lines():
            for frame in frames:yield frame
        class Response:
            status=200
            def __init__(self):self.content=lines()
            async def __aenter__(self):return self
            async def __aexit__(self,*args):closed.append(True)
        class Session:
            async def __aenter__(self):return self
            async def __aexit__(self,*args):pass
            def post(self,*args,**kwargs):return Response()
        async def emit(*args,**kwargs):emitted.append(args[-1])
        async def polish(*args,**kwargs):calls.append(("polish",args));return "polished"
        async def confirm(*args,**kwargs):
            calls.append(("confirm",args))
            if False:yield ""
        ns={"asyncio":asyncio,"json":json,"aiohttp":types.SimpleNamespace(ClientSession=lambda **kwargs:Session())}
        exec(compile(ast.fix_missing_locations(ast.Module(body=[copy.deepcopy(wrapper)],type_ignores=[])),str(source),"exec"),ns)
        instance=types.SimpleNamespace(valves=types.SimpleNamespace(POLISH_ENABLED=not mode.startswith("normal"),TIMEOUT_S=0),
            _emit=emit,_polish_via_cpu=polish,_confirm_and_followup=confirm)
        before=set(asyncio.all_tasks())
        output="".join([text async for text in ns["consume"](instance,frames)])
        assert closed and set(asyncio.all_tasks())==before
        assert "private diagnostic" not in output
        outside=output.rsplit("</think>",1)[-1]
        if mode.startswith("normal"):
            assert outside.strip()=="Acknowledged final." and len(calls)==1 and calls[0][0]=="confirm"
            assert calls[0][1][0]=="Acknowledged final." and "Advisory" not in calls[0][1][0]
            assert output.count("[Unconfirmed final draft]") == (2 if mode=="normal-interleaved" else 1)
        elif mode=="tool-ack":
            assert "Tool handoff acknowledged" in output and not calls and "Inference unfinished" not in emitted
        else:
            assert not calls and "unfinished" in outside and "Unacknowledged partial" not in outside
            assert not any(value=="✅" for value in emitted)
    for mode in ("advisory-error","partial-error","unack-eof","late-error","normal","normal-interleaved","tool-ack"):
        asyncio.run(case(mode))
    check("actual Pipe rejects advisory/error and unacknowledged partial finals before polish/storage; normal final/tool ack and own cleanup remain honest",True)


def t_request_local_participant_headings_asgi():
    """Real aggregate output orders sibling producers and isolates same-chat turns."""
    from starlette.responses import StreamingResponse

    scope={"type":"http","asgi":{"version":"3.0","spec_version":"2.4"},
        "method":"POST","path":"/v1/chat/completions","headers":[]}

    class Exchange:
        def __init__(self, chunks):
            self.sent=[];self.received=asyncio.Queue();self.first=asyncio.Event()
            async def send(message):
                self.sent.append(message)
                if b"first" in message.get("body",b""):self.first.set()
            response=e.disconnect_aware_response(StreamingResponse(chunks))
            self.task=asyncio.create_task(response(scope,self.received.get,send))
        async def finish(self):
            await asyncio.wait_for(self.task,1)
            return [message["body"] for message in self.sent if message.get("body")]

    async def scenario():
        before=set(asyncio.all_tasks());release=asyncio.Event();closed=[]
        expected=[]
        def chunks(request):
            # Both overlapping requests deliberately use the SAME chat and IDs.
            a=e.ParticipantStream("same","a",model="model-a",lane="cpu",stage="council")
            b=e.ParticipantStream("same","b",model="model-b",lane="gpu",stage="dag")
            events=[a.event("start"),a.event("reasoning",text=""),
                a.event("reasoning",text="first"),a.event("reasoning",text=" second"),
                b.event("reasoning",text="other"),a.event("reasoning",text="return"),
                a.event("content",text="channel"),
                {**a.event("content",text="stage"),"stage":"refine"},
                {**a.event("content",text="model",model="model-new"),"stage":"refine"},
                {**a.event("content",text="lane"),"stage":"refine","lane":"gpu"}]
            expected.append([ {key:value for key,value in event.items() if key!="text"} for event in events])
            # B is serialized BEFORE A, but queued AFTER A's adjacent pieces.
            other=e._sse_participant(events[4],chat_id="same",model="mios-ai")
            raw=[e._sse_participant(event,chat_id="same",model="mios-ai") for event in events]
            async def stream():
                queue=asyncio.Queue(maxsize=1);second=asyncio.Event();other_queued=asyncio.Event()
                async def producer_a():
                    for frame in raw[:3]:await queue.put(frame)
                    await release.wait()
                    await queue.put(e._sse_chunk(None,chat_id="same",model="mios-ai",
                        mios_status={"label":"metadata only","done":False}))
                    await queue.put(raw[3]);second.set()
                    await other_queued.wait()
                    for frame in raw[5:]:await queue.put(frame)
                    await queue.put(None)
                async def producer_b():
                    await second.wait()
                    await queue.put(other);other_queued.set()
                tasks=[asyncio.create_task(producer_a()),asyncio.create_task(producer_b())]
                try:
                    while True:
                        frame=await queue.get()
                        if frame is None:break
                        yield frame
                    await asyncio.gather(*tasks)
                    yield e._sse_chunk("Clean final.",chat_id="same",model="mios-ai")
                    yield e._sse_chunk("",chat_id="same",model="mios-ai",finish_reason="stop")
                    yield e._sse_done()
                finally:
                    for task in tasks:
                        if not task.done():task.cancel()
                    await asyncio.gather(*tasks,return_exceptions=True)
                    closed.append(request)
            return stream()
        exchanges=[Exchange(chunks(name)) for name in ("one","two")]
        try:
            await asyncio.wait_for(asyncio.gather(*(exchange.first.wait() for exchange in exchanges)),1)
            assert not release.is_set() and not any(exchange.task.done() for exchange in exchanges)
            release.set()
            for exchange,metadata in zip(exchanges,expected):
                frames=await exchange.finish()
                rows=[_decode(frame) for frame in frames if frame!=e._sse_done()]
                participants=[row for row in rows if "mios_participant" in row]
                assert [row["mios_participant"] for row in participants]==metadata
                deltas=[row["choices"][0]["delta"] for row in participants]
                texts=[delta.get("reasoning_content") for delta in deltas]
                assert texts[:2]==[None,""] and texts[3]==" second",texts
                for index,word in ((2,"first"),(4,"other"),(5,"return"),(6,"channel"),(7,"stage"),(8,"model"),(9,"lane")):
                    assert texts[index].startswith("\n[") and texts[index].endswith(word),texts
                assert "[CPU · cpu · council · model-a · a · content]" in texts[6]
                assert "[CPU · cpu · refine · model-a · a · content]" in texts[7]
                assert "[CPU · cpu · refine · model-new · a · content]" in texts[8]
                assert "[CPU · gpu · refine · model-new · a · content]" in texts[9]
                assert all(delta.get("reasoning")==delta.get("reasoning_content") for delta in deltas)
                assert rows[-2]["choices"][0]["delta"]=={"content":"Clean final."}
                assert rows[-1]["choices"][0]["finish_reason"]=="stop" and frames.count(e._sse_done())==1
            assert sorted(closed)==["one","two"] and set(asyncio.all_tasks())==before
        finally:
            for exchange in exchanges:
                if not exchange.task.done():exchange.task.cancel()
            await asyncio.gather(*(exchange.task for exchange in exchanges),return_exceptions=True)

    async def cancel_and_reuse():
        before=set(asyncio.all_tasks());closed=[];foreign=asyncio.create_task(asyncio.Event().wait())
        async def stream(block):
            participant=e.ParticipantStream("same","a",model="model-a",lane="cpu",stage="council")
            try:
                yield e._sse_participant(participant.event("reasoning",text="first"),chat_id="same",model="mios-ai")
                if block:await asyncio.Event().wait()
                else:raise RuntimeError("owned producer failed")
            finally:closed.append(block)
        async def factory():return StreamingResponse(stream(False))
        exchange=Exchange(stream(True))
        try:
            await asyncio.wait_for(exchange.first.wait(),1)
            await exchange.received.put({"type":"http.disconnect"})
            cancelled=await exchange.finish()
            assert b"[DONE]" not in b"".join(cancelled) and closed==[True]
            # Deferred error framing stays honest; a prior cancelled same-chat
            # request must not suppress this new invocation's first heading.
            response=e.deferred_chat_response(factory,keepalive_s=.01,model="mios-ai")
            sent=[];receive=asyncio.Queue()
            async def send(message):sent.append(message)
            await asyncio.wait_for(response(scope,receive.get,send),1)
            frames=[m["body"] for m in sent if m.get("body",b"").startswith(b"data: ")]
            assert _decode(frames[0])["choices"][0]["delta"]["reasoning_content"].startswith("\n[CPU · cpu · council · model-a")
            assert "error" in _decode(frames[1]) and frames[-1]==e._sse_done()
            assert not foreign.done() and closed==[True,False]
        finally:
            if not exchange.task.done():exchange.task.cancel()
            foreign.cancel();await asyncio.gather(exchange.task,foreign,return_exceptions=True)
        assert set(asyncio.all_tasks())==before

    async def aclose_and_passthrough():
        from starlette.background import BackgroundTask
        before=set(asyncio.all_tasks());closed=[];background=[]
        async def chunks():
            try:
                participant=e.ParticipantStream("same","a",model="model-a",lane="cpu",stage="council")
                yield e._sse_participant(participant.event("reasoning",text="first"),chat_id="same",model="mios-ai")
                await asyncio.Event().wait()
            finally:closed.append(True)
        async def cleanup():background.append(True)
        async def factory():return StreamingResponse(chunks(),background=BackgroundTask(cleanup))
        response=e.deferred_chat_response(factory,keepalive_s=.01,model="mios-ai")
        iterator=response.body_iterator;seen=[]
        try:
            while True:
                frame=await asyncio.wait_for(anext(iterator),1);seen.append(frame)
                if frame.startswith(b"data: "):break
            assert _decode(frame)["choices"][0]["delta"]["reasoning_content"].startswith("\n[CPU · cpu · council · model-a")
        finally:
            await iterator.aclose()
        assert closed==background==[True] and set(asyncio.all_tasks())==before
        assert not any(b"[DONE]" in frame or b'"finish_reason": "stop"' in frame for frame in seen)

        unknown=[b": keepalive\n\n",b'data: {"not":"a managed frame"}\n\n',
            b'data: not-json\n\n',b'data: {"choices":{"0":{}}}\n\n',
            b'event: response.created\ndata: {"type":"response.created"}\n\n',
            b'data: {"choices":[]}',b'data: {}\n\ndata: {}\n\n']
        async def passthrough():
            for frame in unknown:yield frame
        wrapped=e.disconnect_aware_response(StreamingResponse(passthrough()))
        assert [frame async for frame in wrapped.body_iterator]==unknown
        participant=e.ParticipantStream("same","a",model="model-a",lane="cpu",stage="council")
        first=e._sse_participant(participant.event("reasoning",text="first"),chat_id="same",model="mios-ai")
        returning=e._sse_participant(participant.event("reasoning",text="return"),chat_id="same",model="mios-ai")
        interrupt=e._sse_chunk(None,chat_id="same",model="mios-ai",reasoning="aggregate reason")
        async def interrupted():
            for frame in (first,interrupt,returning,unknown[-1],returning):yield frame
        wrapped=e.disconnect_aware_response(StreamingResponse(interrupted()))
        rendered=[frame async for frame in wrapped.body_iterator]
        assert rendered[1]==interrupt and rendered[3]==unknown[-1]
        assert all(_decode(rendered[index])["choices"][0]["delta"]["reasoning_content"].startswith("\n[CPU · cpu · council · model-a") for index in (0,2,4))
        assert set(asyncio.all_tasks())==before

    from mios_pipe.routing import participant_display as display
    hold,display.HOLD_S=display.HOLD_S,0  # every piece at once: this test is about the order in which they came
    display.in_full=True
    try:
        asyncio.run(scenario());asyncio.run(cancel_and_reuse());asyncio.run(aclose_and_passthrough())
    finally:display.HOLD_S,display.in_full=hold,False
    check("aggregate headings follow emitted participant/stage/channel transitions; concurrent same-chat requests and cancel/error reuse stay isolated",True)


def t_many_models_speak_in_turns():
    """Eight models that answer at the same time, word by word."""
    import itertools
    from mios_pipe.routing import participant_display as display
    names=[f"node-{n}" for n in range(8)]
    now=[0.0];sent={}                                   # when the server had each piece
    def frames():
        people={n:e.ParticipantStream("turn",n,model="m",lane="cpu",stage="council") for n in names}
        for n in names:yield e._sse_participant(people[n].event("start"),chat_id="c",model="mios-ai")
        for word,n in itertools.product(range(40),names):
            now[0]+=.05
            sent[n,word]=now[0]
            yield e._sse_participant(people[n].event("content",text=f"w{word} "),chat_id="c",model="mios-ai")
        for n in names:yield e._sse_participant(people[n].event("done"),chat_id="c",model="mios-ai")
        yield e._sse_chunk("The answer.",chat_id="c",model="mios-ai")
        yield e._sse_done()
    async def source():
        for frame in frames():yield frame
    async def read():
        return [(now[0],frame) async for frame in display.ParticipantDisplay(source())]
    clock,display.clock=display.clock,lambda:now[0]
    try:got=asyncio.run(read())
    finally:display.clock=clock
    rows=[(at,json.loads(frame[6:])) for at,frame in got[:-1]]
    text,order,headings,latest={n:"" for n in names},{n:[] for n in names},0,0
    for at,row in rows[:-1]:
        who=row["mios_participant"];order[who["agent"]].append((who["sequence"],who["kind"]))
        piece=row["choices"][0]["delta"].get("reasoning_content") or ""
        if piece.startswith("\n["):
            headings+=1;piece=piece.split("] ",1)[1]
        if piece:latest=max(latest,at-sent[who["agent"],int(piece[1:])])
        text[who["agent"]]+=piece
    check("many models: every piece arrives, in each model's own order",
          all(text[n].split()==[f"w{w}" for w in range(40)] for n in names)
          and all(order[n]==[(0,"start")]+[(i+1,"content") for i in range(40)]+[(41,"done")] for n in names))
    check("many models: one heading per block, not per word",headings<=8*(16/display.HOLD_S+2),f"{headings} headings, 320 words")
    check("many models: nobody waits longer than the limit",latest<=display.HOLD_S+.1,f"{latest:.2f}s")
    check("many models: the answer comes last, without a heading",
          rows[-1][1]["choices"][0]["delta"]=={"content":"The answer."} and got[-1][1]==e._sse_done())


def t_headings_name_the_processor():
    import re,tomllib
    from pathlib import Path
    from mios_pipe.routing import participant_display as display
    registry={"mios-daemon-agent":{"lane":"cpu","endpoint":"http://localhost:8520/v1"},
        "node:local-heavy":{"lane":"gpu","endpoint":"http://localhost:8520/v1"},
        "node:far-cpu":{"lane":"cpu","endpoint":"http://far:8510/v1","blade":"far"},
        "node:npu":{"lane":"npu","endpoint":"http://far:1/v1"},"node:tpu":{"lane":"tpu","endpoint":"http://far:2/v1"}}
    this={"arch":"x86_64","type":"MiOS-DEV","machine":"here"}
    others={"far":{"arch":"ARM","type":"MiOS Blade","machine":"far"}}
    def headings(role,setting):
        display.configure(registry,this,others,role,debug_headings=setting)
        people=[e.ParticipantStream("t",name,model="m",lane="backend",stage=stage,endpoint=endpoint)
            for name,stage,endpoint in (("primary","primary","http://127.0.0.1:8520/v1"),("node:far-cpu","council","http://far:8510"),
                ("node:npu","council","http://far:1/v1"),("node:tpu","council","http://far:2/v1"))]
        frames=[people[0].event("reasoning",text="a"),people[0].event("content",text="b"),
            *(p.event("content",text="c") for p in people[1:]),people[0].event("content",text="d",endpoint="http://far:8510/v1")]
        async def source():
            for event in frames:yield e._sse_participant(event,chat_id="c",model="mios-ai")
        async def read():return [_decode(frame)["choices"][0]["delta"]["reasoning_content"] async for frame in display.ParticipantDisplay(source())]
        return re.findall(r"\n\[(.*?)\]","".join(asyncio.run(read())))
    hold,display.HOLD_S=display.HOLD_S,0
    try:
        short,full=headings("blade","auto"),headings("dev","auto")
        switched=headings("dev","off")==short and headings("blade","on")==full
    finally:
        display.HOLD_S=hold
        display.configure({},{},{},"",debug_headings="off")
    check("headings: only the kind of processor, once per speaker",short==["GPU","CPU","NPU","TPU","CPU"],str(short))
    check("headings: MiOS-DEV shows everything",full[0]=="GPU · x86_64 · MiOS-DEV · here · backend · primary · m · primary · reasoning"
        and full[2]=="CPU · ARM · MiOS Blade · far · backend · council · m · node:far-cpu · content",str(full))
    check("headings: the setting wins over the kind of machine",switched)
    share=Path(__file__).parents[3]/"share/mios"
    with open(share/"mios.toml","rb") as handle:vendor=tomllib.load(handle)
    page=(share/"configurator/mios.html").read_text()
    control=re.search(r'data-key="observability.debug_headings">(.*?)</select>',page,re.S)
    check("headings: the default follows the machine and MiOS Settings can switch it",
        vendor["observability"]["debug_headings"]=="auto" and re.findall('value="(.*?)"',control[1])==["","on","off"])


def t_a_stream_is_closed_when_the_client_leaves_before_it_starts():
    from starlette.responses import StreamingResponse
    closed=[]
    class Upstream:                                     # an open connection to a model server
        def __aiter__(self):return self
        async def __anext__(self):await asyncio.Event().wait()
        async def aclose(self):closed.append(True)
    async def run():
        async def receive():return {"type":"http.disconnect"}
        async def send(message):await asyncio.Event().wait()
        await asyncio.wait_for(e.disconnect_aware_response(StreamingResponse(Upstream()))({"type":"http"},receive,send),1)
    asyncio.run(run())
    check("stream: closed when the client leaves before the first piece",closed==[True])


def t_standard_sse_line_endings_and_split_utf8():
    import httpx
    async def case(endings,width):
        answer="Actual café 🌐 final"
        content=json.dumps({"model":"actual","choices":[{"delta":{"reasoning_content":"Real pensé","content":answer}}]},ensure_ascii=False)
        finish=json.dumps({"choices":[{"delta":{},"finish_reason":"stop"}]})
        wire=("data: "+content+endings[0]+endings[0]+"data: "+finish+endings[1]+endings[1]+"data: [DONE]"+endings[2]+endings[2]).encode()
        closed=[];events=[]
        class Raw(httpx.AsyncByteStream):
            async def __aiter__(self):
                for at in range(0,len(wire),width):yield wire[at:at+width]
            async def aclose(self):closed.append(True)
        async with httpx.AsyncClient(transport=httpx.MockTransport(lambda request:httpx.Response(200,stream=Raw()))) as client:
            result=await e.collect_chat_stream(client,"https://framing.invalid/v1/chat/completions",{},headers={},timeout=1,on_delta=events.append)
            assert not client.is_closed
        assert closed and result["choices"][0]["message"]["content"]==answer
        assert result["choices"][0]["message"]["reasoning_content"]=="Real pensé"
        assert [event["kind"] for event in events]==["reasoning","content"]
    for endings in (("\r","\r","\r"),("\n","\n","\n"),("\r\n","\r\n","\r\n"),("\r","\r\n","\n")):
        for width in (1,2,7,65536):asyncio.run(case(endings,width))
    check("standard CR/LF/CRLF and mixed split delimiters preserve incremental UTF-8 streams",True)


def t_identity_encoding_rejected_before_decoder_or_body():
    import gzip,httpx
    from unittest import mock
    from httpx import _decoders
    compressed=gzip.compress(b"x"*(12*1024*1024))
    async def case(status,body_helper=False):
        observed={"body_reads":0,"decoder_calls":0,"error_callbacks":0};closed=[];seen=[]
        class Raw(httpx.AsyncByteStream):
            async def __aiter__(self):
                observed["body_reads"]+=1
                yield compressed
            async def aclose(self):closed.append(True)
        def decoder(*args,**kwargs):
            observed["decoder_calls"]+=1
            raise AssertionError("compressed decoder must not run")
        def respond(request):
            seen.append(dict(request.headers))
            return httpx.Response(status,headers={"Content-Encoding":"gzip"},stream=Raw())
        async def error(response):observed["error_callbacks"]+=1;await response.aread()
        headers={"aCcEpT-EnCoDiNg":"gzip","X-Caller":"unchanged","Authorization":"Bearer fixture"}
        original=dict(headers)
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            with mock.patch.object(_decoders.GZipDecoder,"decode",decoder):
                try:
                    if body_helper:
                        async with client.stream("GET","https://encoding.invalid/",headers={"Accept-Encoding":"identity"}) as response:
                            await e.bounded_response_body(response)
                    else:
                        await e.collect_chat_stream(client,"https://encoding.invalid/",{},headers=headers,timeout=1,on_delta=None,on_http_error=error)
                except e.ChatStreamError as exc:assert str(exc)=="unsupported_content_encoding"
                else:raise AssertionError("unexpected encoded response accepted")
            assert not client.is_closed
        assert closed and observed=={"body_reads":0,"decoder_calls":0,"error_callbacks":0},observed
        assert seen[0]["accept-encoding"]=="identity"
        assert headers==original
        if not body_helper:assert seen[0]["x-caller"]=="unchanged" and seen[0]["authorization"]=="Bearer fixture"
    for status in (200,400):asyncio.run(case(status));asyncio.run(case(status,True))
    check("identity negotiation preserves caller context and rejects encoded success/error bodies before raw reads or decompression",True)

def _run_all_folded_sse_suites():
    t_real_stream_deltas_backpressure_and_partial_failure()
    t_raw_byte_bounds_literal_tool_fragments_and_pipe_fallback()
    t_stage_callback_deadlines_reap_only_owned_work()
    t_actual_pipe_final_ack_and_error_contract()
    t_request_local_participant_headings_asgi()
    t_many_models_speak_in_turns()
    t_headings_name_the_processor()
    t_a_stream_is_closed_when_the_client_leaves_before_it_starts()
    t_standard_sse_line_endings_and_split_utf8()
    t_identity_encoding_rejected_before_decoder_or_body()
    t_deferred_chat_response_asgi()
    rc = _run_extra_streaming()
    if rc not in (None, 0) or _fails:
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")

if __name__ == "__main__":
    _rc_main = main()
    _run_all_folded_sse_suites()
    sys.exit(_rc_main)
