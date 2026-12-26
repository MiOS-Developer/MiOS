#!/usr/bin/env python3
# AI-hint: Offline unit tests for mios_dag_exec (refactor R8 DAG execution wave).
# AI-related: usr/lib/mios/agent-pipe/mios_dag_exec.py
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Offline assert-script for mios_dag_exec. Run: python test_mios_dag_exec.py"""
import asyncio

import mios_dag_exec as M
_REAL_EXECUTE_DAG_NODE = M._execute_dag_node

def _configure_common():
    """Inject lightweight stubs for the deps both node kinds touch."""
    M.configure(
        agent_contract=lambda: "",                       # falsy -> skip env_grounding
        role_system=lambda name: "",
        scratchpad_render=lambda: "",
        agent_lane=lambda cfg: "gpu",                    # not in SLOW_LANES (empty)
        slow_lanes=set(),
        worker_tools_enable=False,
        kv_fork_enable=False,
        planner_reflexion_cap=2,
        dag_node_retry=1,
        dag_node_deadline_s=30.0,
        dag_node_deadline_slow_s=60.0,
        dag_node_max_tokens=128,
        dag_node_slow_max_tokens=64,
    )

def test_verb_node_dispatches_via_broker():
    _configure_common()
    seen = {"calls": []}

    async def _fake_dispatch(tool, args, *, session_id=None):
        seen["calls"].append((tool, dict(args), session_id))
        return {"success": True, "output": "broker-ran", "latency_ms": 3}

    M.configure(dispatch_mios_verb=_fake_dispatch)

    node = {"id": "v1", "tool": "web_search", "args": {"q": "hello"}}
    res = asyncio.run(
        M._execute_dag_node(node, {}, {}, "summary", "sess-1", object()))

    assert res["tool"] == "web_search", res
    assert res["success"] is True, res
    assert res["output"] == "broker-ran", res
    assert res["node_id"] == "v1", res
    assert res["args"] == {"q": "hello"}, res
    assert "_act" in res, res
    assert seen["calls"] == [("web_search", {"q": "hello"}, "sess-1")], seen
    print("[PASS] verb node dispatches via broker (dispatch_mios_verb)")

def test_agent_node_dispatches_via_agent_call():
    _configure_common()
    captured = {"name": None, "body": None}

    async def _fake_complete(name, cfg, body, headers, client, *,
                             prefer_cpu=True, priority=None):
        captured["name"] = name
        captured["body"] = body
        return (name, "AGENT-ANSWER")

    async def _boom(tool, args, *, session_id=None):
        raise AssertionError("agent node must NOT dispatch a verb")

    M.configure(dispatch_mios_verb=_boom)
    M._call_agent_complete = _fake_complete   # imported sibling -> module-attr stub

    node = {"id": "a1", "agent": "researcher", "prompt": "investigate X"}
    res = asyncio.run(
        M._execute_dag_node(node, {}, {}, "summary", "sess-2", object()))

    assert res["tool"] == "agent:researcher", res
    assert res["success"] is True, res
    assert res["output"] == "AGENT-ANSWER", res
    assert res["node_id"] == "a1", res
    assert captured["name"] == "researcher", captured
    msgs = captured["body"]["messages"]
    assert any(m.get("content") == "investigate X" for m in msgs), msgs
    print("[PASS] agent node dispatches via agent-call (not the broker)")

def test_dag_levels_topo_order():
    nodes = [
        {"id": "A"},
        {"id": "B", "deps": ["A"]},
        {"id": "C", "deps": ["B"]},
    ]
    levels = M._dag_levels(nodes)
    ids = [[str(n["id"]) for n in lvl] for lvl in levels]
    assert ids == [["A"], ["B"], ["C"]], ids
    nodes2 = [{"id": "X"}, {"id": "Y"}, {"id": "Z", "deps": ["X", "Y"]}]
    lv2 = M._dag_levels(nodes2)
    ids2 = [sorted(str(n["id"]) for n in lvl) for lvl in lv2]
    assert ids2 == [["X", "Y"], ["Z"]], ids2
    print("[PASS] _dag_levels topological layering (dependent after dependency)")

def test_execute_dag_runs_in_dep_order():
    _configure_common()
    M.RUN_TEMPLATE_ENABLE = False          # skip the run-template capture path
    M.configure(swarm_saturate=False)      # level-barrier path

    order = []

    async def _fake_node(node, results_by_id, seen_actions, summary,
                         session_id, client, frag_q=None):
        nid = str(node.get("id"))
        order.append(nid)
        return {"success": True, "output": "ok", "node_id": nid,
                "tool": str(node.get("tool") or "verb"), "args": {},
                "_act": f"act-{nid}"}

    async def _fake_client():
        return object()

    M._execute_dag_node = _fake_node
    M._record_dag_node_row = lambda res, sid: None
    M.configure(get_client=_fake_client, scratchpad_note=lambda *a, **k: None)

    dag = {"summary": "s", "nodes": [
        {"id": "A", "tool": "t1", "args": {}},
        {"id": "B", "tool": "t2", "args": {}, "deps": ["A"]},
        {"id": "C", "tool": "t3", "args": {}, "deps": ["B"]},
    ]}
    result = asyncio.run(M.execute_dag(dag, session_id=None))

    assert result["success"] is True, result
    assert result["nodes_executed"] == 3, result
    assert order.index("A") < order.index("B") < order.index("C"), order
    print("[PASS] execute_dag executes nodes in dependency order")

def test_smart_extract_resolves_field_ndjson_plain():
    """_smart_extract_from_jsonish (moved home): named-field preference, NDJSON
    first-object, plain-text first-line. Synthetic tokens (no dictionary words);
    the JSON keys are the module's own structural extraction contract."""
    M.configure(sanitize_tool_text=lambda s: s)   # identity sanitizer for the test
    assert M._smart_extract_from_jsonish('{"id": "zqxw0", "name": "vlkn7"}') == "vlkn7"
    assert M._smart_extract_from_jsonish('{"name": "alfa9"}\n{"name": "bra8"}') == "alfa9"
    assert M._smart_extract_from_jsonish("plain-tok-42\nsecond-tok") == "plain-tok-42"
    print("[PASS] _smart_extract_from_jsonish field/NDJSON/plain resolution")

def test_substitute_ek_refs_field_bare_passthrough():
    """_substitute_ek_refs (moved home): #E<id>.<field>, bare #E<id> smart-extract,
    and non-ref passthrough -- all via the native regexes + smart-extractor."""
    M.configure(sanitize_tool_text=lambda s: s)
    results = {"n1": {"output": '{"launch": "exec-tok9"}'}}
    assert M._substitute_ek_refs({"cmd": "#En1.launch"}, results)["cmd"] == "exec-tok9"
    assert M._substitute_ek_refs({"cmd": "#En1"}, results)["cmd"] == "exec-tok9"
    assert M._substitute_ek_refs({"k": "no-ref-tok"}, results) == {"k": "no-ref-tok"}
    print("[PASS] _substitute_ek_refs field/bare/passthrough resolution")

def test_fit_context_degrade_and_slow_pin():
    """_fit_context (moved home): CTX_FIT off -> want_ctx verbatim (degrade-open);
    on + slow lane -> pinned at want_ctx."""
    M.configure(ctx_fit=False, slow_lanes=set(), worker_tool_ctx_max=24576)
    assert M._fit_context([], [], "gpu", 4096) == 4096
    M.configure(ctx_fit=True, slow_lanes={"cpu"})
    assert M._fit_context([{"role": "user", "content": "x"}], [], "cpu", 4096) == 4096
    print("[PASS] _fit_context degrade-open + slow-lane pin")

def test_node_deepens_fast_lane_only():
    """_node_deepens (moved home): only a fast (DEEPEN_LANES) agent node deepens;
    no-agent and slow-lane nodes never do."""
    M.configure(deepen_lanes={"gpu"}, agent_lane=lambda cfg: "gpu",
                agent_registry={"a1": {}})
    assert M._node_deepens({"agent": "a1"}) is True
    assert M._node_deepens({"tool": "t"}) is False
    M.configure(agent_lane=lambda cfg: "cpu")
    assert M._node_deepens({"agent": "a1"}) is False
    print("[PASS] _node_deepens fast-lane-only gate")

def test_reap_cpu_lane_disabled_noop():
    """_reap_cpu_lane (moved home): no-op when RUNAWAY_REAP_ENABLE is off (never
    raises, never touches the network)."""
    M.configure(runaway_reap_enable=False)
    asyncio.run(M._reap_cpu_lane("test"))   # must return without error / no I/O
    print("[PASS] _reap_cpu_lane disabled no-op")

def test_deepen_early_exit():
    """A8: _deepen_until_barrier early-exits on a SATISFIED node only when the SSOT
    flag is on; degrade-open -> a judge error/timeout falls through to the
    deadline-bound loop (never under-computes). Four scenarios, observed via the
    number of (stubbed) agent coverage passes."""
    _BOUND = 4
    calls = {"agent": 0, "judge": 0}

    async def _fake_complete(name, cfg, body, headers, client, *,
                             prefer_cpu=False, priority=None):
        calls["agent"] += 1
        return (name, f"distinct coverage point {calls['agent']}")

    M._call_agent_complete = _fake_complete
    M.configure(
        deepen_fetch=False,
        deepen_max_iters=_BOUND,
        deepen_deadline_s=30.0,
        deepen_web_timeout_s=1.0,
        dag_node_max_tokens=64,
        agent_registry={"facet": {"model": "m"}},
        deepen_judge_timeout_s=5.0,
    )
    node = {"agent": "facet", "_base_query": "what is the status of X", "title": "X"}
    base_res = {"output": "a concrete primary answer", "success": True}

    def _run():
        return asyncio.run(M._deepen_until_barrier(
            dict(node), dict(base_res), asyncio.Event(), "sess", object()))

    calls["agent"] = 0
    M.configure(deepen_early_exit=False, judge_answer_satisfied=None)
    r = _run()
    assert calls["agent"] == _BOUND, calls
    assert r.get("deepened") == _BOUND, r

    calls["agent"] = 0
    calls["judge"] = 0

    async def _judge_yes(q, a):
        calls["judge"] += 1
        return True

    M.configure(deepen_early_exit=True, judge_answer_satisfied=_judge_yes)
    r = _run()
    assert calls["agent"] == 0, calls          # satisfied -> zero extra passes
    assert calls["judge"] >= 1, calls          # the judge WAS consulted

    calls["agent"] = 0

    async def _judge_no(q, a):
        return False

    M.configure(deepen_early_exit=True, judge_answer_satisfied=_judge_no)
    r = _run()
    assert calls["agent"] == _BOUND, calls
    assert r.get("deepened") == _BOUND, r

    calls["agent"] = 0

    async def _judge_boom(q, a):
        raise RuntimeError("judge backend down")

    M.configure(deepen_early_exit=True, judge_answer_satisfied=_judge_boom)
    r = _run()
    assert calls["agent"] == _BOUND, calls
    assert r.get("deepened") == _BOUND, r

    print("[PASS] deepen early-exit: disabled / satisfied / unsatisfied / judge-error")



# ==============================================================================
# Consolidated from test_mios_dag_validate.py (task_1006)
# ==============================================================================
# AI-hint: Unit test suite for pre-execution DAG validator dag_validate.py.
# AI-related: mios_pipe/routing/dag_validate.py
"""Unit tests for mios_pipe.routing.dag_validate."""

import unittest
import sys
import os

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))
from mios_pipe.routing.dag_validate import validate_dag, DAGValidationVerdict

class TestDAGValidate(unittest.TestCase):
    """Test Kahn topological classification and validation over plan nodes."""

    def test_valid_acyclic_dag(self):
        dag = {
            "nodes": [
                {"id": "1", "tool": "search", "deps": []},
                {"id": "2", "tool": "read", "deps": ["1"]},
                {"id": "3", "tool": "summarize", "deps": ["1", "2"]},
            ]
        }
        verdict = validate_dag(dag)
        self.assertTrue(verdict.is_valid)
        self.assertEqual(verdict.status, "acyclic")
        self.assertEqual(verdict.topological_order, ["1", "2", "3"])
        self.assertEqual(len(verdict.remediation_order), 3)

    def test_cycle_detection(self):
        dag = {
            "nodes": [
                {"id": "1", "tool": "node1", "deps": ["2"]},
                {"id": "2", "tool": "node2", "deps": ["1"]},
            ]
        }
        verdict = validate_dag(dag)
        self.assertFalse(verdict.is_valid)
        self.assertEqual(verdict.status, "cycle_nodes")
        self.assertEqual(sorted(verdict.cycle_nodes), ["1", "2"])
        self.assertEqual(len(verdict.remediation_order), 2)

    def test_self_loop_detection(self):
        dag = {
            "nodes": [
                {"id": "1", "tool": "self_loop", "deps": ["1"]},
            ]
        }
        verdict = validate_dag(dag)
        self.assertFalse(verdict.is_valid)
        self.assertEqual(verdict.status, "cycle_nodes")
        self.assertIn("1", verdict.cycle_nodes)
        self.assertEqual(len(verdict.remediation_order), 1)

    def test_dangling_dependency(self):
        dag = {
            "nodes": [
                {"id": "1", "tool": "node1", "deps": ["999"]},
            ]
        }
        verdict = validate_dag(dag)
        self.assertFalse(verdict.is_valid)
        self.assertEqual(verdict.status, "dangling_deps")
        self.assertIn("1", verdict.dangling_deps)
        self.assertEqual(verdict.dangling_deps["1"], ["999"])
        self.assertEqual(len(verdict.remediation_order), 1)

    def test_duplicate_node_ids(self):
        dag = {
            "nodes": [
                {"id": "1", "tool": "node1_first", "deps": []},
                {"id": "1", "tool": "node1_duplicate", "deps": []},
            ]
        }
        verdict = validate_dag(dag)
        self.assertFalse(verdict.is_valid)
        self.assertEqual(verdict.status, "duplicate_ids")
        self.assertIn("1", verdict.duplicate_ids)
        self.assertEqual(len(verdict.remediation_order), 1)

    def test_orphan_roots(self):
        nodes = [
            {"id": "a", "deps": ["b"]},
            {"id": "b", "deps": ["c"]},
            {"id": "c", "deps": ["a"]},
        ]
        verdict = validate_dag(nodes)
        self.assertFalse(verdict.is_valid)
        self.assertIn(verdict.status, ("orphan_roots", "cycle_nodes"))
        self.assertEqual(len(verdict.remediation_order), 3)


def _run_extra_dag_validate():
    import os
    _saved_env = dict(os.environ)
    try:
        import unittest
        suite = unittest.TestSuite()
        suite.addTests(unittest.defaultTestLoader.loadTestsFromTestCase(TestDAGValidate))
        res = unittest.TextTestRunner().run(suite)
        return 0 if res.wasSuccessful() else 1
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



def _run_all_folded_dag_exec_suites():
    rc = _run_extra_dag_validate()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")


def test_saturated_cancellation_drains_owned_nodes():
    from mios_pipe.routing import dag_exec as actual
    from unittest import mock
    async def scenario(cancel):
        entered, closed = set(), set()
        ready = asyncio.Event()
        async def client(): return object()
        async def node(n, *args, **kwargs):
            entered.add(n["id"])
            if len(entered) == 2: ready.set()
            if not cancel:
                return {"node_id": n["id"], "success": True, "output": "done"}
            try:
                await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0.01)
                closed.add(n["id"])
        dag = {"nodes": [{"id": "one"}, {"id": "two"}]}
        with mock.patch.object(actual, "_get_client", client),              mock.patch.object(actual, "_execute_dag_node", node),              mock.patch.object(actual, "_record_dag_node_row", lambda *args: None),              mock.patch.object(actual, "_scratchpad_note", lambda *args, **kwargs: None):
            task = asyncio.create_task(actual._execute_dag_saturated(dag, session_id=None))
            await asyncio.wait_for(ready.wait(), 0.5)
            if cancel:
                task.cancel()
                try: await task
                except asyncio.CancelledError: pass
                else: raise AssertionError("DAG caller cancellation swallowed")
                assert closed == entered, (closed, entered)
            else:
                result = await task
                assert result["success"] and result["nodes_executed"] == 2, result
    asyncio.run(scenario(False))
    asyncio.run(scenario(True))
    print("[PASS] ready-queue executes both nodes and awaits every cancelled child cleanup")


def test_bounded_cancellation_drains_disconnect_watcher():
    from mios_pipe.routing import dag_exec as actual
    from unittest import mock
    async def scenario():
        entered, closed = asyncio.Event(), set()
        async def dag(*args, **kwargs):
            entered.set()
            try: await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0.01)
                closed.add("dag")
        class Request:
            async def is_disconnected(self):
                try: await asyncio.Event().wait()
                finally:
                    await asyncio.sleep(0.01)
                    closed.add("watcher")
        with mock.patch.object(actual, "execute_dag", dag),              mock.patch.object(actual, "REQUEST_CANCEL_ENABLE", True):
            task = asyncio.create_task(actual._execute_dag_bounded(
                {"nodes": [{"id": "one"}]}, session_id=None, request=Request()))
            await entered.wait()
            await asyncio.sleep(0)
            task.cancel()
            try: await task
            except asyncio.CancelledError: pass
            else: raise AssertionError("bounded cancellation swallowed")
            assert closed == {"dag", "watcher"}, closed
    asyncio.run(scenario())
    print("[PASS] bounded DAG cancellation drains execution and disconnect watcher")


def test_emitting_deadline_cancels_before_join():
    from mios_pipe.routing import dag_exec as actual
    from unittest import mock
    async def scenario():
        closed = asyncio.Event()
        async def dag(*args, **kwargs):
            try: await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0.01)
                closed.set()
        async def reap(*args): pass
        async def consume():
            return [row async for row in actual._execute_dag_emitting(
                {"nodes": [{"id": "one"}]}, session_id=None, chat_id="cleanup", model="m")]
        with mock.patch.object(actual, "execute_dag", dag),              mock.patch.object(actual, "_reap_cpu_lane", reap),              mock.patch.object(actual, "TURN_DEADLINE_S", 0.01):
            rows = await asyncio.wait_for(consume(), 1.0)
        assert closed.is_set() and rows[-1][0] == "result", rows
        assert rows[-1][1]["timed_out"] is True and not rows[-1][1]["success"], rows
        assert "cleanup" not in actual._CHAT_CANCEL
    asyncio.run(scenario())
    print("[PASS] streaming deadline cancels and drains infinite DAG before reporting timeout")



def test_disconnect_propagates_instead_of_resuming_synthesis():
    from mios_pipe.routing import dag_exec as actual
    from unittest import mock
    async def scenario():
        entered, closed = asyncio.Event(), asyncio.Event()
        async def dag(*args, **kwargs):
            entered.set()
            try: await asyncio.Event().wait()
            finally:
                await asyncio.sleep(0.01)
                closed.set()
        class Request:
            async def is_disconnected(self):
                await entered.wait()
                return True
        async def reap(*args): pass
        with mock.patch.object(actual, "execute_dag", dag),              mock.patch.object(actual, "_reap_cpu_lane", reap),              mock.patch.object(actual, "REQUEST_CANCEL_ENABLE", True):
            try:
                await actual._execute_dag_bounded({"nodes": [{"id": "one"}]},
                                                 session_id=None, request=Request())
            except asyncio.CancelledError:
                pass
            else:
                raise AssertionError("disconnect returned a result that could launch more inference")
        assert closed.is_set()
    asyncio.run(scenario())
    print("[PASS] disconnect cancels invocation instead of resuming synthesis/fallback")


def test_real_incremental_dag_participants_and_owned_cleanup():
    import json
    import httpx
    from unittest import mock
    from mios_pipe.routing import dag_exec as actual, agent_call
    import test_mios_agent_call as agent_fixture
    async def scenario(saturated, mode):
        _configure_common();agent_fixture._configure()
        names = {"node-a", "node-b"}
        registry = {n: {"endpoint": f"https://{n}.invalid/v1", "model": "served-" + n,
                        "lane": "cpu"} for n in names}
        gates = {n: asyncio.Event() for n in names}
        started, finished, closed, visible = set(), set(), set(), set()
        ready = asyncio.Event();wire=[];result=[]
        class Stream(httpx.AsyncByteStream):
            def __init__(self, name): self.name = name
            async def __aiter__(self):
                name = self.name;started.add(name)
                yield ("data: " + json.dumps({"model": "served-" + name, "choices": [{"index": 0,
                    "delta": {"reasoning_content": name + " genuine reasoning", "content": name + " finding"}}]}) + "\n\n").encode()
                await gates[name].wait()
                if mode == "partial-error" and name == "node-b":
                    raise OSError("private diagnostic")
                finished.add(name)
                yield b'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
            async def aclose(self): closed.add(self.name)
        def transport(request):
            body=json.loads(request.content)
            assert body["stream"] is True
            assert body["chat_template_kwargs"]["enable_thinking"] is True
            return httpx.Response(200, stream=Stream(request.url.host.removesuffix(".invalid")))
        async with httpx.AsyncClient(transport=httpx.MockTransport(transport)) as client:
            async def get_client(): return client
            chat_id = f"dag-stream-{saturated}-{mode}"
            dag = {"summary": "two perspectives", "nodes": [
                {"id": "id-" + n, "agent": n, "prompt": "analyze " + n, "deps": []} for n in sorted(names)]}
            with mock.patch.multiple(actual, _AGENT_REGISTRY=registry, _get_client=get_client,
                    _execute_dag_node=_REAL_EXECUTE_DAG_NODE, _call_agent_stream=agent_call._call_agent_stream_inner,
                    _record_dag_node_row=lambda *args: None, _scratchpad_note=lambda *args, **kwargs: None,
                    _capture_run_template=lambda *args: None, _sanitize_tool_text=lambda text: text,
                    _db_read=None, SWARM_SATURATE=saturated, DAG_NODE_RETRY=0, TURN_DEADLINE_S=5.0):
                async def collect():
                    async for kind, value in actual._execute_dag_emitting(
                            dag, session_id=None, chat_id=chat_id, model="mios-ai"):
                        if kind == "result": result.append(value);continue
                        wire.append(value)
                        event=json.loads(value.decode().removeprefix("data: ").strip())
                        p=event.get("mios_participant") or {}
                        if p.get("kind") == "content":
                            visible.add(p["agent"])
                            if visible == names: ready.set()
                owner=asyncio.create_task(collect());foreign=asyncio.create_task(asyncio.Event().wait())
                try:
                    await asyncio.wait_for(ready.wait(), 2)
                    assert started == names and not finished and not owner.done()
                    if mode == "disconnect":
                        owner.cancel();await asyncio.gather(owner, return_exceptions=True)
                        assert closed == names and not result and chat_id not in actual._CHAT_CANCEL
                        assert not foreign.done() and not client.is_closed
                        return
                    for gate in gates.values(): gate.set()
                    await asyncio.wait_for(owner, 2)
                    assert len(result)==1 and result[0]["success"] is (mode != "partial-error")
                    outputs={row["node_id"]:row["output"] for row in result[0]["node_results"]}
                    assert outputs["id-node-a"] == "node-a finding"
                    assert outputs["id-node-b"] == ("" if mode == "partial-error" else "node-b finding")
                    events=[json.loads(v.decode().removeprefix("data: ").strip()) for v in wire]
                    assert all(e["model"] == "mios-ai" and not any(c.get("finish_reason") for c in e["choices"]) for e in events)
                    assert not any(b"[DONE]" in v for v in wire)
                    participants={}
                    for event in events:
                        p=event.get("mios_participant")
                        if p:participants.setdefault(p["id"],[]).append(p)
                    assert len(participants)==2
                    assert {v[0]["node_id"] for v in participants.values()} == {"id-node-a","id-node-b"}
                    for rows in participants.values():
                        assert [v["sequence"] for v in rows] == list(range(len(rows)))
                        assert rows[0]["kind"] == "start" and rows[-1]["kind"] in {"done","error"}
                        assert {v["kind"] for v in rows} >= {"reasoning","content"}
                    errors=[p for rows in participants.values() for p in rows if p["kind"]=="error"]
                    assert bool(errors) is (mode == "partial-error")
                    assert closed == names and not foreign.done() and not client.is_closed
                    assert chat_id not in actual._CHAT_CANCEL and b"private diagnostic" not in b"".join(wire)
                finally:
                    for task in (owner,foreign):
                        if not task.done():task.cancel()
                    await asyncio.gather(owner,foreign,return_exceptions=True)
    for saturated in (False,True):
        for mode in ("normal","partial-error","disconnect"):
            asyncio.run(scenario(saturated,mode))
    print("[PASS] real DAG streams before completion in both schedulers, preserve channel identity and reap only owned requests")


if __name__ == "__main__":
    _run_all_folded_dag_exec_suites()
    test_verb_node_dispatches_via_broker()
    test_agent_node_dispatches_via_agent_call()
    test_dag_levels_topo_order()
    test_execute_dag_runs_in_dep_order()
    test_smart_extract_resolves_field_ndjson_plain()
    test_substitute_ek_refs_field_bare_passthrough()
    test_fit_context_degrade_and_slow_pin()
    test_node_deepens_fast_lane_only()
    test_reap_cpu_lane_disabled_noop()
    test_deepen_early_exit()
    test_saturated_cancellation_drains_owned_nodes()
    test_bounded_cancellation_drains_disconnect_watcher()
    test_emitting_deadline_cancels_before_join()
    test_disconnect_propagates_instead_of_resuming_synthesis()
    test_real_incremental_dag_participants_and_owned_cleanup()
    print("\nok")
