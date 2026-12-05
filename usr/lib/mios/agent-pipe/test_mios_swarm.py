# AI-hint: stdlib assert-script gate for mios_swarm (the SWARM brain). Drives the
# AI-related: ./mios_swarm.py, ./server.py
# AI-functions: _stub_deps, _run, main
import asyncio
import ast
import contextvars
import json
import logging
import os
from pathlib import Path

import mios_swarm

class _FakeResp:
    """Minimal stand-in for the JSONResponse the native-loop fallback decodes."""
    def __init__(self, payload: dict):
        self.body = json.dumps(payload).encode("utf-8")

def _stub_deps(*, polish_holder, dag_result, native_payload=None,
               native_calls=None):
    """Inject pure in-process stubs (no network/DB) for every server-side dep
    _respond_agent_dag touches on the non-streaming path."""
    async def _exec_dag_bounded(*a, **k):
        return dag_result

    async def _polish(synth_in, refined, **kw):
        polish_holder.append(synth_in)
        return "[POLISHED] " + (synth_in[:40] if synth_in else "")

    async def _read_enrich(*a, **k):
        return ""

    async def _web_enrich(*a, **k):
        return ""

    async def _live_names():
        return set()

    async def _native(*a, **k):
        if native_calls is not None:
            native_calls.append(1)
        if native_payload is None:
            return None
        return _FakeResp(native_payload)

    rdv = contextvars.ContextVar("routed_domain", default=None)

    mios_swarm.configure(
        swarm_max_width=6, swarm_max_cpu_nodes=2, swarm_deepen_enabled=False,
        slow_lane_block_chars=1500, dag_replan_max=1,
        dag_empty_native_fallback=True, slow_lanes=set(),
        agent_registry={}, verb_catalog={}, routed_domain_var=rdv,
        pick_agent=lambda r: ("a", {}),
        dedup_pool_by_target=lambda p: p,
        is_slow_lane_ep=lambda ep: False,
        agent_lane=lambda c: "light",
        live_agent_names=_live_names,
        read_tool_enrich=_read_enrich,
        respond_native_loop_direct=_native,
        strip_think_tags=lambda t: t,
        filter_relevant_sources=lambda refs, *t: [],
        sources_markdown=lambda refs: "",
        sources_annotations=lambda refs, t: [],
        sources_metadata=lambda refs: [],
        src_collected=lambda: [],
        src_record_from_text=lambda t: None,
        usage_estimate=lambda p, c: {},
    )
    mios_swarm._web_research_enrich = _web_enrich
    mios_swarm._execute_dag_bounded = _exec_dag_bounded
    mios_swarm.polish_response = _polish

def _call(refined, dag_result, **kw):
    dag = {"summary": "s", "nodes": [
        {"id": "t1", "agent": "a", "prompt": "do it", "title": "facet one"}]}
    resp = asyncio.run(
        mios_swarm._respond_agent_dag(
            dag, refined, streaming=False, chat_id="c1", model="m",
            session_id=None, last_user_text="what is happening",
            persona_system="", request=None))
    return resp

def test_punt_drop():
    """A punting sibling is dropped from synthesis; the grounded node is kept."""
    PUNT = "I cannot provide any specific information about that right now."
    GOOD = ("The summit concluded on March 4 2026 with a signed accord [1]. "
            "Delegates from 14 nations ratified the framework, allocating "
            "4200 units across three phases, with the first phase opening in "
            "April 2026 and the review scheduled for 2027. The accord text "
            "lists concrete commitments, funding figures, and named annexes "
            "that run well past the length threshold so the synthesis treats "
            "this as a real grounded answer rather than a marker-only punt. "
            "Additional detail [1] keeps the body fact-dense and long.")
    dag_result = {
        "summary": "s", "nodes_total": 2, "nodes_executed": 2, "success": True,
        "node_results": [
            {"tool": "agent:a", "node_id": "t1", "success": True,
             "satisfied": False, "output": PUNT, "latency_ms": 1},  # what the judge, a model, said
            {"tool": "agent:b", "node_id": "t2", "success": True,
             "satisfied": True, "output": GOOD, "latency_ms": 1},
        ],
    }
    holder = []
    _stub_deps(polish_holder=holder, dag_result=dag_result)
    _call({"web": False, "refined_text": "q"}, dag_result)
    assert holder, "polish_response was never called"
    synth_in = holder[-1]
    assert "signed accord" in synth_in, "grounded node dropped from synthesis"
    assert PUNT not in synth_in, "punt node was NOT dropped from synthesis"
    print("test_punt_drop: PASS")

def test_honest_when_empty():
    """A web turn with EMPTY raw research never fabricates: it routes to the
    native-loop fallback and the polish input carries the honest-empty rule."""
    PUNT = "I do not have enough information; would you like me to search again?"
    dag_result = {
        "summary": "s", "nodes_total": 1, "nodes_executed": 1, "success": False,
        "node_results": [
            {"tool": "agent:a", "node_id": "t1", "success": True,
             "satisfied": True, "output": PUNT, "latency_ms": 1},
        ],
    }
    holder = []
    calls = []
    _stub_deps(polish_holder=holder, dag_result=dag_result,
               native_payload={"choices": [{"message": {
                   "content": "I couldn't find specific live results for today."}}],
                   "mios_sources": []},
               native_calls=calls)
    resp = _call({"web": True, "refined_text": "world news today"}, dag_result)
    synth_in = holder[-1]
    assert "couldn't find specific results from live sources" in synth_in, \
        "honest-when-empty grounding rule missing from synthesis input"
    assert calls, "ungrounded web turn did NOT engage the native-loop fallback"
    body = json.loads(bytes(resp.body).decode("utf-8"))
    main = body["choices"][0]["message"]["content"]
    assert "couldn't find specific live results" in main, \
        "fallback honest answer not adopted"
    print("test_honest_when_empty: PASS")

def test_boundary_and_surface():
    assert hasattr(mios_swarm, "_agent_dag_from_tasks")
    assert hasattr(mios_swarm, "_respond_agent_dag")
    assert hasattr(mios_swarm, "_plan_swarm")
    assert hasattr(mios_swarm, "_expand_facets")
    script_dir = os.path.dirname(os.path.abspath(__file__))
    src = open(os.path.join(script_dir, "mios_swarm.py"), encoding="utf-8").read()
    for bad in ("import server", "from server "):
        assert bad not in src, f"boundary violation: {bad!r} in mios_swarm.py"
    print("test_boundary_and_surface: PASS")

class _FakePlannerResp:
    """Stand-in for the httpx response the planner reads (.status_code/.json())."""
    def __init__(self, status_code, body):
        self.status_code = status_code
        self._body = body

    def json(self):
        return self._body

def _fake_httpx(*, status=200, body=None):
    """A fake `httpx` whose AsyncClient.post returns a fixed response -- the
    decomposer pair calls `httpx.AsyncClient(...)` directly, so swapping the
    module attribute keeps the test fully in-process (no network)."""
    resp = _FakePlannerResp(status, body or {})

    class _Client:
        def __init__(self, *a, **k):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *exc):
            return False

        async def post(self, *a, **k):
            return resp

    ns = type("httpx", (), {})()
    ns.AsyncClient = _Client
    ns.HTTPError = type("HTTPError", (Exception,), {})
    return ns

async def _live_none():
    return set()

def _stub_planner(*, depth_exhausted=None):
    """Inject ONLY the deps the decomposer pair reads + monkeypatch the
    module-level config / sibling import so no SSOT or network is required."""
    mios_swarm.configure(
        max_dispatch_depth=2, swarm_model="test-model",
        swarm_system_head="SWARM HEAD\n", agent_catalog_rendered="ROSTER",
        depth_exhausted=(depth_exhausted or (lambda: False)),
        dispatch_depth=lambda: 2,
        render_agent_catalog=lambda reg: "RENDERED",
        agent_registry={"a": {}, "b": {}},
        live_agent_names=_live_none,
    )
    mios_swarm._env_grounding = lambda: "ENV"
    mios_swarm.PLANNER_ENABLED = True
    mios_swarm.PLANNER_ENDPOINT = "http://test/v1"
    mios_swarm.PLANNER_TIMEOUT_S = 5
    mios_swarm.PLANNER_MAX_TOKENS = 256

def _content_body(text):
    """Shape a chat-completion body carrying `text` as message.content."""
    return {"choices": [{"message": {"content": text}}]}

def test_plan_swarm_gates():
    """Every early-return gate yields [] -- BEFORE any model call (a fake model
    that WOULD split is installed, so a gate that failed to fire would leak it)."""
    try:
        _stub_planner()
        mios_swarm.httpx = _fake_httpx(body=_content_body(
            '{"subtasks":[{"agent":"a","task":"leak","query":"leak"}]}'))
        mios_swarm.PLANNER_ENABLED = False
        assert asyncio.run(mios_swarm._plan_swarm("a real splittable ask")) == [], \
            "disabled planner must return []"
        mios_swarm.PLANNER_ENABLED = True
        assert asyncio.run(mios_swarm._plan_swarm("   ")) == [], \
            "blank ask must return []"
        _stub_planner(depth_exhausted=lambda: True)
        mios_swarm.httpx = _fake_httpx(body=_content_body(
            '{"subtasks":[{"agent":"a","task":"leak","query":"leak"}]}'))
        assert asyncio.run(mios_swarm._plan_swarm("a real splittable ask")) == [], \
            "recursion-depth-exhausted must degrade closed to []"
        print("test_plan_swarm_gates: PASS")
    finally:
        if _orig_swarm_httpx is not None:
            mios_swarm.httpx = _orig_swarm_httpx

def test_plan_swarm_splits():
    """A splittable ask + a stubbed model returns >=2 shaped sub-tasks."""
    try:
        _stub_planner()
        mios_swarm.httpx = _fake_httpx(body=_content_body(
            '{"subtasks":['
            '{"agent":"a","task":"research the economy angle","query":"economy news"},'
            '{"agent":"b","task":"research the technology angle","query":"tech news"}'
            ']}'))
        tasks = asyncio.run(mios_swarm._plan_swarm("what is happening in the world"))
        assert len(tasks) >= 2, f"expected >=2 sub-tasks, got {tasks!r}"
        for t in tasks:
            assert t.get("refined_text"), f"sub-task missing refined_text: {t!r}"
            assert "target_agent" in t and "title" in t
        assert tasks[0]["target_agent"] == "a"
        print("test_plan_swarm_splits: PASS")
    finally:
        if _orig_swarm_httpx is not None:
            mios_swarm.httpx = _orig_swarm_httpx

def test_expand_facets_gate():
    """need <= 0 (target already met) returns [] BEFORE the model call (a fake
    model that WOULD return facets is installed to prove the short-circuit)."""
    try:
        _stub_planner()
        mios_swarm.httpx = _fake_httpx(body=_content_body('{"facets":["unused"]}'))
        out = asyncio.run(mios_swarm._expand_facets("ask", ["x", "y", "z"], 2))
        assert out == [], f"need<=0 must return [] (gate before model call), got {out!r}"
        print("test_expand_facets_gate: PASS")
    finally:
        if _orig_swarm_httpx is not None:
            mios_swarm.httpx = _orig_swarm_httpx

def test_expand_facets_positive():
    """New, deduped facets are returned: existing ones filtered, capped to need."""
    try:
        _stub_planner()
        mios_swarm.httpx = _fake_httpx(body=_content_body(
            '{"facets":["renewable energy adoption","ev battery supply chain","a"]}'))
        out = asyncio.run(mios_swarm._expand_facets("clean energy", ["a"], 3))
        assert "a" not in out, "existing facet must be deduped out"
        assert len(out) == 2, f"expected need=2 new facets, got {out!r}"
        assert "renewable energy adoption" in out
        print("test_expand_facets_positive: PASS")
    finally:
        if _orig_swarm_httpx is not None:
            mios_swarm.httpx = _orig_swarm_httpx

_orig_swarm_httpx = getattr(mios_swarm, "httpx", None)

def tearDownModule():
    if _orig_swarm_httpx is not None:
        mios_swarm.httpx = _orig_swarm_httpx

def test_stream_grounding_owns_cleanup_and_preserves_output():
    """Run the actual stream generator with isolated grounding/DAG seams."""
    source = Path(__file__).parent / "mios_pipe/routing/swarm.py"
    tree = ast.parse(source.read_text())
    responder = next(n for n in tree.body if isinstance(n, ast.AsyncFunctionDef)
                     and n.name == "_respond_agent_dag")
    generator_node = next(n for n in ast.walk(responder)
                          if isinstance(n, ast.AsyncFunctionDef) and n.name == "_gen")

    async def case(cancel):
        started, release = asyncio.Event(), asyncio.Event()
        ground_tasks = []
        async def ground(**kwargs):
            ground_tasks.append(asyncio.current_task())
            started.set()
            await release.wait()
        async def execute(*args, **kwargs):
            yield "result", {"success": True}
        async def synthesise(result, **kwargs):
            return "audit", "final answer", False
        async def answer(text, **kwargs):
            yield ("answer:" + text).encode()
        namespace = dict(asyncio=asyncio, log=logging.getLogger("swarm-fixture"),
            _dag_deep=False, _dag_has_local=False,
            _ground_facets=ground, _ground_shared=ground,
            _sse_status_phase=lambda **kwargs: b"status",
            _sse_status=lambda **kwargs: b"status",
            _sse_reasoning=lambda *args, **kwargs: b"reasoning",
            _sse_chunk=lambda text, **kwargs: b"finish" if kwargs.get("finish_reason") else b"role",
            _sse_done=lambda: b"done", _stream_answer=answer,
            _execute_dag_emitting=execute, _synthesise=synthesise,
            ParticipantStream=mios_swarm.ParticipantStream,
            drain_stream_task=mios_swarm.drain_stream_task,
            _sse_participant=mios_swarm._sse_participant,
            _src_record_from_text=lambda text: None, _src_collected=lambda: [],
            _filter_relevant_sources=lambda *args: [],
            DAG_EMPTY_NATIVE_FALLBACK=False, SWARM_DEEPEN_ENABLED=False,
            dag={"nodes": []}, session_id=None, chat_id="fixture",
            model="mios-ai", last_user_text="fixture query")
        future = ast.ImportFrom(module="__future__", names=[ast.alias(name="annotations")], level=0)
        exec(compile(ast.fix_missing_locations(ast.Module(body=[future, generator_node], type_ignores=[])),
                     str(source), "exec"), namespace)
        stream = namespace["_gen"]()
        owner = foreign = None
        try:
            assert await stream.__anext__() == b"status"
            assert await stream.__anext__() == b"status"
            owner = asyncio.create_task(stream.__anext__())
            foreign = asyncio.create_task(asyncio.Event().wait())
            await asyncio.wait_for(started.wait(), timeout=1)
            if cancel:
                owner.cancel()
                await asyncio.gather(owner, return_exceptions=True)
                assert len(ground_tasks) == 1 and ground_tasks[0].cancelled(), \
                    "disconnect left its grounding task alive"
                assert not foreign.done(), "cleanup touched another request's task"
            else:
                release.set()
                output = [await owner]
                output.extend([chunk async for chunk in stream])
                assert output.count(b"answer:final answer") == 1
                assert output[-2:] == [b"finish", b"done"]
                assert len(ground_tasks) == 1 and ground_tasks[0].done()
                assert not ground_tasks[0].cancelled()
                assert not foreign.done()
        finally:
            for task in [owner, foreign, *ground_tasks]:
                if task is not None and not task.done():
                    task.cancel()
            await asyncio.gather(*(t for t in [owner, foreign, *ground_tasks] if t is not None),
                                 return_exceptions=True)
            await stream.aclose()
    asyncio.run(case(cancel=True))
    asyncio.run(case(cancel=False))
    print("test_stream_grounding_owns_cleanup_and_preserves_output: PASS")

def test_live_combined_synthesis_preserves_verified_final_and_cleanup():
    import types
    import httpx
    from unittest import mock
    from mios_pipe.routing import swarm as actual
    from mios_pipe.lifecycle import verity
    async def scenario(mode):
        release, seen_live, closed = asyncio.Event(), asyncio.Event(), asyncio.Event()
        sent, wire = [], []
        findings = [{"node_id":"a","tool":"agent:a","success":True,"output":"First actual model finding."},
                    {"node_id":"b","tool":"agent:b","success":True,"output":"Second actual model finding."}]
        result = {"success":True,"nodes_total":2,"nodes_executed":2,"node_results":findings}
        _stub_deps(polish_holder=[],dag_result=result)
        async def execute(*args, **kwargs): yield "result", result
        async def empty(*args, **kwargs): return []
        async def blank(*args, **kwargs): return ""
        async def backend(*args, **kwargs): return "https://synthesis.invalid/v1","served-synthesis"
        class Stream(httpx.AsyncByteStream):
            async def __aiter__(self):
                yield b'data: {"model":"served-synthesis","choices":[{"delta":{"reasoning_content":"Actual combined reasoning.","content":"Validated combined answer."}}]}\n\n'
                await release.wait()
                if mode == "partial-error": raise OSError("private synthesis diagnostic")
                yield b'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
            async def aclose(self): closed.set()
        def transport(request):
            body=json.loads(request.content);sent.append(body)
            assert body["model"]=="served-synthesis" and body["stream"] is True
            assert body["chat_template_kwargs"]["enable_thinking"] is (mode != "opt-out")
            merged=json.dumps(body["messages"])
            assert "First actual model finding." in merged and "Second actual model finding." in merged
            assert "AGENTS' FINDINGS" in merged and "User's ORIGINAL message" in merged
            return httpx.Response(200,stream=Stream())
        factory=lambda **kwargs:httpx.AsyncClient(transport=httpx.MockTransport(transport),**kwargs)
        async def collect():
            response=await actual._respond_agent_dag({"nodes":[]}, {"intent":"agent"},streaming=True,
                chat_id="synthesis-"+mode,model="mios-ai",session_id=None,last_user_text="Compare findings",persona_system="",
                chat_template_kwargs={"enable_thinking":False} if mode=="opt-out" else None)
            async for block in response.body_iterator:
                wire.append(block)
                for line in block.decode().splitlines():
                    if line.startswith("data: ") and line[6:]!="[DONE]":
                        event=json.loads(line[6:]);p=event.get("mios_participant") or {}
                        if p.get("stage")=="synthesis" and p.get("kind")=="content": seen_live.set()
        with mock.patch.multiple(actual,_execute_dag_emitting=execute,polish_response=verity.polish_response,
                COUNCIL_DIVERSITY_GATE=False,COUNCIL_AGGREGATOR_BYPASS=False), \
             mock.patch.multiple(verity,POLISH_ENABLED=True,POLISH_TIMEOUT_S=5.0,
                _recent_tool_history=empty,_recent_satisfaction_verdicts=empty,
                _format_tool_history=lambda rows:"",_format_satisfaction_block=lambda rows:"",
                _env_grounding=lambda:"",_verity_factcheck=blank,_pick_inference_backend=backend,
                _polish_post=lambda endpoint,model,messages,limit:(endpoint+"/v1/chat/completions",
                    {"model":model,"messages":messages,"max_tokens":limit,"stream":False}),
                _inference_headers=lambda endpoint:{},_store_knowledge=lambda **kwargs:None,
                _write_skill_md_fire=lambda **kwargs:None,ASK_CLARIFY_JUDGE_ENABLE=False,
                httpx=types.SimpleNamespace(AsyncClient=factory,HTTPError=httpx.HTTPError)):
            owner=asyncio.create_task(collect());foreign=asyncio.create_task(asyncio.Event().wait())
            try:
                await asyncio.wait_for(seen_live.wait(),2)
                assert len(sent)==1 and not owner.done() and not release.is_set()
                assert not any(b'"finish_reason": "stop"' in block or b'[DONE]' in block for block in wire)
                before=[json.loads(line[6:]) for block in wire for line in block.decode().splitlines()
                        if line.startswith("data: ") and line[6:]!="[DONE]"]
                assert not any(c.get("delta",{}).get("content") for e in before for c in e.get("choices",[]))
                if mode=="disconnect":
                    owner.cancel();await asyncio.gather(owner,return_exceptions=True)
                    assert closed.is_set() and not foreign.done()
                    return
                release.set();await asyncio.wait_for(owner,2)
                events=[json.loads(line[6:]) for block in wire for line in block.decode().splitlines()
                        if line.startswith("data: ") and line[6:]!="[DONE]"]
                answer="".join(str(c.get("delta",{}).get("content") or "") for e in events for c in e.get("choices",[]))
                assert (answer=="Validated combined answer.") is (mode in ("normal","opt-out")),answer
                if mode=="partial-error":
                    assert "Validated combined answer." not in answer
                    assert "First actual model finding." in answer and "Second actual model finding." in answer
                errors=[e["mios_participant"] for e in events if (e.get("mios_participant") or {}).get("kind")=="error"]
                assert bool(errors) is (mode=="partial-error")
                assert b"private synthesis diagnostic" not in b"".join(wire)
                assert sum(c.get("finish_reason")=="stop" for e in events for c in e.get("choices",[]))==1
                assert b"".join(wire).count(b"data: [DONE]")==1 and closed.is_set() and not foreign.done()
            finally:
                for task in (owner,foreign):
                    if not task.done():task.cancel()
                await asyncio.gather(owner,foreign,return_exceptions=True)
    for mode in ("normal","partial-error","disconnect","opt-out"):
        asyncio.run(scenario(mode))
    print("test_live_combined_synthesis_preserves_verified_final_and_cleanup: PASS")

def main():
    try:
        test_boundary_and_surface()
        test_punt_drop()
        test_honest_when_empty()
        test_plan_swarm_gates()
        test_plan_swarm_splits()
        test_expand_facets_gate()
        test_expand_facets_positive()
        test_stream_grounding_owns_cleanup_and_preserves_output()
        test_live_combined_synthesis_preserves_verified_final_and_cleanup()
        print("ALL mios_swarm TESTS PASSED")
    finally:
        tearDownModule()

if __name__ == "__main__":
    main()
