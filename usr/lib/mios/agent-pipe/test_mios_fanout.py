#!/usr/bin/env python3
# AI-hint: Standalone assert-script unit test for mios_fanout (council/swarm fan-out SELECTION; de-hardcoded to model-driven relevance)....
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_fanout (model-driven selection + deterministic bounds)."""

import asyncio
import json
import sys
import types

import mios_fanout as f

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

REG = {
    "primary": {"lane": "gpu", "role": "general", "endpoint": "e0", "skill_tags": ["chat"]},
    "a":       {"lane": "cpu", "role": "researcher", "endpoint": "e1", "strengths": ["web research"], "skill_tags": ["web", "search"]},
    "b":       {"lane": "gpu", "role": "coder", "endpoint": "e2", "skill_tags": ["code"]},
    "c":       {"lane": "cpu", "role": "telemetry", "endpoint": "e3", "fanout": False, "skill_tags": ["system"]},
    "d":       {"lane": "cpu", "research_only": True, "endpoint": "e4", "skill_tags": ["deep"]},
}

def setup(dispatch_cfg):
    """Inject a synthetic registry + deterministic helper stubs (no server)."""
    f.configure(
        agent_registry=REG, dispatch_cfg=dispatch_cfg,
        depth_exhausted=lambda: False, dispatch_depth=lambda: 0,
        lane_sem_key=lambda cfg: (cfg or {}).get("lane", "gpu"),
        dedup_pool_by_target=lambda names: names,  # identity (distinct endpoints)
        over_global_ceiling=lambda: False,
        agent_lane=lambda cfg: (cfg or {}).get("lane", "gpu"),
        agent_skill_tags=lambda cfg: (cfg or {}).get("skill_tags", []),
        max_dispatch_depth=2, council_max_default=4, admit_enable=False)

def t_eligible():
    setup({"enable": True, "fanout_max": 3})
    names = lambda lst: sorted(n for n, _ in lst)
    check("eligible: opt-out + research-only excluded", names(f._eligible_candidates("primary", None, False)) == ["a", "b"])
    check("eligible: research turn includes research_only", names(f._eligible_candidates("primary", None, True)) == ["a", "b", "d"])
    check("eligible: outage prune by live set", names(f._eligible_candidates("primary", {"a"}, False)) == ["a"])
    check("eligible: primary itself excluded", "primary" not in names(f._eligible_candidates("primary", None, True)))

def t_council_fallback():
    setup({"enable": True, "fanout_max": 3})
    cands = f._eligible_candidates("primary", None, False)  # a(cpu), b(gpu)
    sel = f._council_fallback("primary", cands, want=2)
    check("council_fallback: lane-diverse first (cpu before gpu vs gpu primary)", [n for n, _ in sel] == ["a", "b"])
    check("council_fallback: cap honored", len(f._council_fallback("primary", cands, want=1)) == 1)

def t_force_council():
    setup({"enable": True, "fanout_max": 3})
    sel = asyncio.run(f._pick_fanout_agents("primary", {"refined_text": "x"}, force_council=True))
    check("force_council: every eligible (research-only out on non-research)", sorted(n for n, _ in sel) == ["a", "b"])
    sel_r = asyncio.run(f._pick_fanout_agents("primary", {"refined_text": "x"}, force_council=True, include_research=True))
    check("force_council: research turn adds research_only", sorted(n for n, _ in sel_r) == ["a", "b", "d"])

def t_council_mode():
    setup({"enable": True, "fanout_max": 3, "mode": "council"})
    sel = asyncio.run(f._pick_fanout_agents("primary", {"refined_text": "x"}))
    check("council mode: equal-weight eligible, capped", sorted(n for n, _ in sel) == ["a", "b"])

def t_default_model():
    setup({"enable": True, "fanout_max": 3, "mode": "relevance", "fanout_select_mode": "model"})
    orig = f._model_select
    async def _stub(corpus, candidates, want):
        return ["b"]
    f._model_select = _stub
    try:
        sel = asyncio.run(f._pick_fanout_agents("primary", {"refined_text": "write code"}))
        check("default model: honors model-chosen subset", [n for n, _ in sel] == ["b"])
    finally:
        f._model_select = orig

def t_default_degrade():
    setup({"enable": True, "fanout_max": 3, "mode": "relevance", "fanout_select_mode": "model"})
    orig = f._model_select
    async def _none(corpus, candidates, want):
        return None
    f._model_select = _none
    try:
        sel = asyncio.run(f._pick_fanout_agents("primary", {"refined_text": "anything"}))
        check("default degrade-open: council fallback engages secondaries", sorted(n for n, _ in sel) == ["a", "b"])
    finally:
        f._model_select = orig

def _fake_httpx(content, status=200):
    """A minimal httpx stand-in: AsyncClient(...).post() -> resp.json() canned."""
    class _Resp:
        status_code = status
        def json(self):
            return {"choices": [{"message": {"content": content}}]}
    class _Client:
        def __init__(self, *a, **k): pass
        async def __aenter__(self): return self
        async def __aexit__(self, *a): return False
        async def post(self, *a, **k): return _Resp()
    return types.SimpleNamespace(AsyncClient=_Client)

def t_model_select():
    setup({"enable": True, "fanout_max": 3, "mode": "relevance", "fanout_select_mode": "model"})
    cands = f._eligible_candidates("primary", None, False)  # a, b
    orig = f.httpx
    f.httpx = _fake_httpx('Here you go: ["b", "ghost"]')
    try:
        sel = asyncio.run(f._model_select("write some code", cands, want=2))
        check("model_select: validates names (ghost dropped, b kept)", sel == ["b"], str(sel))
        check("model_select: caps at want", len(asyncio.run(f._model_select("x", cands, want=1))) <= 1)
        setup({"enable": True, "fanout_max": 3, "mode": "relevance", "fanout_select_mode": "off"})
        check("model_select: off -> None", asyncio.run(f._model_select("x", cands, want=2)) is None)
        setup({"enable": True, "fanout_max": 3, "mode": "relevance", "fanout_select_mode": "model"})
        f.httpx = _fake_httpx("nope", status=503)
        check("model_select: non-200 -> None", asyncio.run(f._model_select("x", cands, want=2)) is None)
    finally:
        f.httpx = orig

_CARD_SKILL = {"id": "cr", "name": "Code Review",
               "description": "reviews source code for correctness and bugs",
               "tags": ["code-review"]}

def t_card_skills_corpus():
    setup({"enable": True, "fanout_max": 3})
    cfg = {"role": "general", "strengths": ["chat"], "skill_tags": ["chat"],
           "card_skills": [_CARD_SKILL]}
    f.ROUTE_ON_CARD_SKILLS = False
    off = f._agent_card("peer", cfg)
    check("card OFF: byte-identical (no published-skill text)",
          "code-review" not in off and "reviews source code" not in off, off)
    f.ROUTE_ON_CARD_SKILLS = True
    on = f._agent_card("peer", cfg)
    check("card ON: full published skill name/description/tags folded into corpus",
          ("code-review" in on and "Code Review" in on
           and "reviews source code" in on), on)
    check("card ON: OFF card is a strict prefix (purely additive)", on.startswith(off), on)
    f.ROUTE_ON_CARD_SKILLS = False

def _fake_httpx_cardpick(phrase):
    """A body-inspecting httpx stand-in that simulates a SEMANTIC selector: it reads
    the agent cards from the request and returns the names whose card ADVERTISES the
    phrase. So the winner is decided by what each card actually says -- proving the
    published skill (only in the corpus when ROUTE_ON_CARD_SKILLS is on) is decisive."""
    class _Resp:
        status_code = 200
        def __init__(self, names): self._names = names
        def json(self):
            return {"choices": [{"message": {"content": json.dumps(self._names)}}]}
    class _Client:
        def __init__(self, *a, **k): pass
        async def __aenter__(self): return self
        async def __aexit__(self, *a): return False
        async def post(self, url, json=None, **k):
            user = ((json or {}).get("messages") or [{}, {}])[1].get("content", "")
            picked = []
            for line in user.splitlines():
                s = line.strip()
                if s.startswith("- ") and phrase in s.lower():
                    picked.append(s[2:].split(" -- ", 1)[0].strip())
            return _Resp(picked)
    return types.SimpleNamespace(AsyncClient=_Client)

_CS_REG = {
    "primary":    {"lane": "gpu", "role": "general", "endpoint": "e0", "skill_tags": ["chat"]},
    "tokenmatch": {"lane": "gpu", "role": "general", "endpoint": "e1",
                   "strengths": ["code", "review"], "skill_tags": ["code", "review"]},
    "skillcard":  {"lane": "gpu", "role": "general", "endpoint": "e2",
                   "strengths": ["chat"], "skill_tags": ["chat"],
                   "card_skills": [_CARD_SKILL]},
}

def _cs_setup(*, db=None):
    f.configure(
        agent_registry=_CS_REG,
        dispatch_cfg={"enable": True, "fanout_max": 3, "mode": "relevance",
                      "fanout_select_mode": "model"},
        depth_exhausted=lambda: False, dispatch_depth=lambda: 0,
        lane_sem_key=lambda cfg: (cfg or {}).get("lane", "gpu"),
        dedup_pool_by_target=lambda names: names,
        over_global_ceiling=lambda: False,
        agent_lane=lambda cfg: (cfg or {}).get("lane", "gpu"),
        agent_skill_tags=lambda cfg: (cfg or {}).get("skill_tags", []),
        max_dispatch_depth=2, council_max_default=4, admit_enable=False,
        route_on_card_skills=True,
        **(db or {}))

def t_card_skills_route():
    _cs_setup()
    f.ROUTE_ON_CARD_SKILLS = True
    orig = f.httpx
    f.httpx = _fake_httpx_cardpick("code-review")
    try:
        sel = asyncio.run(f._pick_fanout_agents(
            "primary", {"refined_text": "please code-review this pull request"}))
        names = [n for n, _ in sel]
        check("card-skills ON: published-skill agent wins over strength-token proximity",
              names == ["skillcard"], str(names))
        f.ROUTE_ON_CARD_SKILLS = False
        sel_off = asyncio.run(f._pick_fanout_agents(
            "primary", {"refined_text": "please code-review this pull request"}))
        check("card-skills OFF: no code-review edge -> skillcard does NOT win",
              [n for n, _ in sel_off] != ["skillcard"], str(sel_off))
    finally:
        f.httpx = orig
        f.ROUTE_ON_CARD_SKILLS = False

def t_route_event():
    captured = []
    _cs_setup(db={
        "db_create": lambda table, fields, now_fields=None: {"table": table, "fields": fields},
        "db_post": lambda row: row,
        "db_fire": lambda row: captured.append(row)})
    f.ROUTE_ON_CARD_SKILLS = True
    orig = f.httpx
    f.httpx = _fake_httpx_cardpick("code-review")
    try:
        asyncio.run(f._pick_fanout_agents(
            "primary", {"refined_text": "please code-review this pull request"}))
        rows = [r for r in captured
                if (r.get("fields") or {}).get("kind") == "fanout_route"]
        check("route event: fan-out routing decision written to the event table", len(rows) == 1,
              str(captured))
        if rows:
            payload = (rows[0]["fields"].get("payload") or {})
            check("route event: payload carries the chosen secondaries",
                  payload.get("secondaries") == ["skillcard"], str(payload))
    finally:
        f.httpx = orig
        f.ROUTE_ON_CARD_SKILLS = False
        f._db_create = f._db_post = f._db_fire = None







# ── client-tools mesh council (tools_council / tools_council_complete) ─────────
TC_REG = {
    "node:local-cpu":  {"lane": "cpu", "endpoint": "http://localhost:8510/v1", "model": "m-cpu"},
    "node:local-swap": {"lane": "cpu", "endpoint": "http://localhost:8500/v1", "model": "m-cpu"},
    "node:local-heavy": {"lane": "gpu", "endpoint": "http://localhost:8520/v1", "model": "m-heavy"},
    "node:b550-cpu":   {"lane": "cpu", "sub_lane": "b550-cpu", "blade": "mios-4ae60",
                        "endpoint": "http://100.64.0.126:8510/v1", "model": "m-cpu"},
    "node:off":        {"lane": "igpu", "endpoint": "http://127.0.0.1:8540/v1", "model": "m-igpu", "fanout": False},
    "hermes":          {"lane": "gpu", "endpoint": "http://localhost:8720/v1", "model": "h"},
}

def tc_setup(stream, live=None, timeout_s=2.0):
    f.configure(agent_registry=TC_REG, council_max_default=4,
                lane_sem_key=lambda c: (c or {}).get("sub_lane") or (c or {}).get("lane", "gpu"))
    async def _live():
        return set(TC_REG) if live is None else live
    async def _client():
        return object()
    async def _tool_backend():
        return "http://localhost:8520/v1", "m-heavy"
    f.configure_tools_council(enabled=True, live=_live, stream=stream, client=_client,
                              tool_backend=_tool_backend, timeout_s=timeout_s, max_tokens=64)

def t_tools_council_members():
    tc_setup(stream=None)
    sel = [n for n, _ in f._tools_council_members(set(TC_REG), {"http://localhost:8520"})]
    check("tools-council: nodes only, tool backend + opt-out excluded, one per lane",
          sel == ["node:b550-cpu", "node:local-cpu"], str(sel))
    sel2 = [n for n, _ in f._tools_council_members({"node:local-cpu"}, set())]
    check("tools-council: outage prune (only live nodes)", sel2 == ["node:local-cpu"], str(sel2))

def t_tools_council_stream():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:local-cpu":
            await asyncio.sleep(30)                       # negative control: misses the deadline
            return name, "late"
        for frag in ("fact one. ", "verify two."):
            q.put_nowait(("SF", name, frag))
            await asyncio.sleep(0.01)
        check("tools-council: no tools / thinking off in node body",
              body.get("tool_choice") == "none" and "tools" not in body
              and body["chat_template_kwargs"] == {"enable_thinking": False})
        return name, "fact one. verify two."
    tc_setup(stream, timeout_s=0.6)
    seen = []
    out = asyncio.run(f.tools_council([{"role": "user", "content": "daily report"}], seen.append))
    text = "".join(seen)
    check("tools-council: answering remote node returned", out == [("node:b550-cpu", "fact one. verify two.")], str(out))
    check("tools-council: fragments streamed to Thinking with node label",
          "b550-cpu (mios-4ae60" in text and "fact one." in text, text[:200])
    check("tools-council: late node cancelled and reported silent", "No reply within" in text and "local-cpu" in text)
    out2 = asyncio.run(f.tools_council([{"role": "assistant", "content": "x"}], seen.append))
    check("tools-council: no council when the last turn is not a user message", out2 == [])

def t_tools_council_partial():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:b550-cpu":
            q.put_nowait(("SF", name, "slow but useful"))
            await asyncio.sleep(30)                       # streams, then misses the deadline
        return name, ""
    tc_setup(stream, timeout_s=0.5)
    out = asyncio.run(f.tools_council([{"role": "user", "content": "q"}], None))
    check("tools-council: a node cut off mid-stream contributes its partial text, marked",
          len(out) == 1 and out[0][0] == "node:b550-cpu" and "slow but useful" in out[0][1]
          and "partial" in out[0][1], str(out))

def t_tools_council_complete():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        q.put_nowait(("SF", name, "insight"))
        return name, "insight"
    tc_setup(stream)
    calls = {"inner": 0, "loop": None}
    async def inner(body, streaming, chat_id, model):
        calls["inner"] += 1
        return "STOCK"
    async def loop(body, names, chat_id):
        calls["loop"] = body
        return {"role": "assistant", "tool_calls": [{"function": {"name": "web_search", "arguments": "{}"}}]}
    f.configure_tools_council(inner=inner, loop=loop,
                              wrap=lambda m, c, mo: {"choices": [{"message": m}]})
    tools = [{"type": "function", "function": {"name": "web_search"}}]
    r = asyncio.run(f.tools_council_complete(
        {"messages": [{"role": "user", "content": "q"}, {"role": "tool", "content": "r"}],
         "tools": tools}, False, "c1", "MiOS AI"))
    check("tools-council: tool-result continuation skips the council (stock path)",
          r == "STOCK" and calls["inner"] == 1)
    r2 = asyncio.run(f.tools_council_complete(
        {"messages": [{"role": "user", "content": "q"}], "tools": tools}, False, "c2", "MiOS AI"))
    payload = json.loads(r2.body)
    msg = payload["choices"][0]["message"]
    adv = (calls["loop"] or {}).get("messages", [])[-1]
    check("tools-council: advisory perspectives reach the tool loop as untrusted data",
          adv.get("role") == "system" and "untrusted" in adv.get("content", "") and "insight" in adv.get("content", ""))
    check("tools-council: JSON reply carries reasoning_content + tool call id",
          "insight" in msg.get("reasoning_content", "") and msg["tool_calls"][0]["id"] == "call_c2_0")
    calls["inner"] = 0
    asyncio.run(f.tools_council_complete(
        {"messages": [{"role": "user", "content": "q"}, {"role": "system", "content": "web grounding"}],
         "tools": tools}, False, "c4", "MiOS AI"))
    check("tools-council: runs when server grounding appended a system message after the user turn",
          calls["inner"] == 0)
    calls["inner"] = 0
    asyncio.run(f.tools_council_complete(
        {"messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "fc_1", "type": "function", "function": {"name": "list_attached_knowledge", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "fc_1", "name": "list_attached_knowledge", "content": "<attached_knowledge/>"}],
         "tools": tools}, False, "c5", "MiOS AI"))
    check("tools-council: runs on OWUI leg 1 after hidden list_attached_knowledge pre-turn call",
          calls["inner"] == 0)
    f.configure_tools_council(enabled=False)
    r3 = asyncio.run(f.tools_council_complete(
        {"messages": [{"role": "user", "content": "q"}], "tools": tools}, False, "c3", "MiOS AI"))
    check("tools-council: [dispatch] council_default=false -> stock path", r3 == "STOCK")
    f.configure_tools_council(enabled=True)

def t_tools_council_followup_and_selfheal():
    # Identity + desktop control hardening check
    check("tools-council: _TC_SYSTEM affirms MiOS project identity without vendor pink-elephant and affirms GUI/Notepad tools",
          "Apache-2.0" in f._TC_SYSTEM and "IBM" not in f._TC_SYSTEM
          and "Notepad" in f._TC_SYSTEM and "open_app" in f._TC_SYSTEM)
    check("tools-council: _TC_FOLLOWUP_SYSTEM affirms MiOS identity without vendor pink-elephant",
          "Apache-2.0" in f._TC_FOLLOWUP_SYSTEM and "IBM" not in f._TC_FOLLOWUP_SYSTEM
          and "MiOS" in f._TC_FOLLOWUP_SYSTEM)
    scrubbed = f._tc_sanitize_identity(
        "I am Granite, a large language model developed by IBM (International Business Machines Corporation). I cannot open Notepad."
    )
    check("tools-council: _tc_sanitize_identity scrubs vendor/no-Notepad reflexes (positive)",
          "ibm" not in scrubbed.lower() and "cannot open notepad" not in scrubbed.lower()
          and "MiOS" in scrubbed and "open_app" in scrubbed, scrubbed)
    clean_in = "Use open_app to launch browser and verify via list_windows."
    check("tools-council: _tc_sanitize_identity leaves normal technical text untouched (negative)",
          f._tc_sanitize_identity(clean_in) == clean_in)

    # Distinct sub_lanes allow all 4 light+CPU mesh nodes in parallel
    reg4 = {
        "node:local-light": {"lane": "cpu", "sub_lane": "x570-light", "blade": "mios-1",
                             "endpoint": "http://localhost:8500/v1", "model": "lfm2:700m"},
        "node:local-cpu":   {"lane": "cpu", "sub_lane": "x570-cpu", "blade": "mios-1",
                             "endpoint": "http://localhost:8510/v1", "model": "mios-agent-cpu"},
        "node:b550-light":  {"lane": "cpu", "sub_lane": "b550-light", "blade": "mios-4ae60",
                             "endpoint": "http://100.64.0.126:8500/v1", "model": "lfm2:700m"},
        "node:b550-cpu":    {"lane": "cpu", "sub_lane": "b550-cpu", "blade": "mios-4ae60",
                             "endpoint": "http://100.64.0.126:8510/v1", "model": "mios-agent-cpu"},
        "node:local-heavy": {"lane": "gpu", "sub_lane": "x570-gpu", "blade": "mios-1",
                             "endpoint": "http://localhost:8520/v1", "model": "mios-heavy"},
    }
    f.configure(agent_registry=reg4, council_max_default=6,
                lane_sem_key=lambda c: (c or {}).get("sub_lane") or (c or {}).get("lane", "gpu"))
    sel4 = [n for n, _ in f._tools_council_members(set(reg4), {"http://localhost:8520"})]
    check("tools-council: all 4 cross-Blade light+CPU nodes join when sub_lanes are distinct",
          len(sel4) == 4 and "node:local-light" in sel4 and "node:b550-light" in sel4, str(sel4))

    # Streaming leg 2+ (tool continuation) runs parallel council AND self-heals HTTP 400 overflow
    from mios_pipe.routing import vision_context as vc
    vc._BACKEND_CTX_CACHE.clear()
    attempts = []

    class _FakeResp:
        def __init__(self, status_code, body_lines=None, err_text=""):
            self.status_code = status_code
            self._lines = body_lines or []
            self._err = err_text
        async def __aenter__(self):
            return self
        async def __aexit__(self, *a):
            return False
        async def aread(self):
            return self._err.encode("utf-8")
        async def aiter_lines(self):
            for ln in self._lines:
                yield ln

    class _FakeClient:
        def stream(self, method, url, content=b"", headers=None):
            payload = json.loads(content.decode("utf-8"))
            attempts.append(payload)
            if len(attempts) == 1:
                return _FakeResp(
                    400,
                    err_text='{"error":{"message":"request (25892 tokens) exceeds the available context size (24576 tokens)"}}',
                )
            ev = {"choices": [{"index": 0, "delta": {"content": "Browser opened."}, "finish_reason": None}]}
            return _FakeResp(200, body_lines=["data: " + json.dumps(ev), "data: [DONE]"])

    async def stream_ok(name, cfg, body, headers, client, q, prefer_cpu=True):
        q.put_nowait(("SF", name, f"ok from {name}"))
        return name, f"ok from {name}"

    async def _live4():
        return set(reg4)

    async def _client4():
        return _FakeClient()

    async def _tb():
        return "http://backend.invalid/v1", "mios-heavy"

    async def _inner_fail(*a, **k):
        return "STOCK"

    f.configure_tools_council(
        enabled=True, live=_live4, stream=stream_ok, client=_client4,
        tool_backend=_tb, inner=_inner_fail, loop=_inner_fail,
        prune=vc._prune_request_to_context_budget, tool_ctx=lambda: 32768,
        timeout_s=2.0, max_tokens=64,
    )

    async def _run_leg2():
        body = {
            "messages": [
                {"role": "user", "content": "Launch a web browser"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "open_app", "arguments": '{"name":"browser"}'}}]},
                {"role": "tool", "tool_call_id": "c1", "name": "open_app", "content": '{"ok": true, "app": "msedge"}'},
            ],
            "tools": [{"type": "function", "function": {"name": "open_app"}}],
        }
        resp = await f.tools_council_complete(body, True, "c_leg2", "MiOS AI")
        chunks = []
        async for b in resp.body_iterator:
            chunks.append(b.decode("utf-8") if isinstance(b, bytes) else str(b))
        return "".join(chunks)

    sse_out = asyncio.run(_run_leg2())
    check("tools-council leg 2+: streams parallel tool/synthesis review thinking",
          "tool/synthesis review" in sse_out and "b550-light" in sse_out and "local-light" in sse_out,
          sse_out[:300])
    check("tools-council leg 2+: self-heals HTTP 400 n_ctx overflow and delivers final answer",
          len(attempts) == 2 and "Browser opened." in sse_out
          and vc._BACKEND_CTX_CACHE.get("http://backend.invalid/v1") == 24576,
          f"attempts={len(attempts)} cache={vc._BACKEND_CTX_CACHE}")




def t_tools_council_parallel_gpu_sticky_and_guards():
    from mios_pipe.routing import fanout_guards as fg
    import datetime as _dt
    cur_yr = str(_dt.datetime.now().astimezone().year)

    # 1. Stale 'as of 2023' scrub (positive) vs historical car year preserved (negative)
    scrub_d = f._tc_sanitize_identity("Latest JDM Cars Research as of 2023-12-01 (1998 Skyline R34)")
    check("council temporal scrub rewrites stale 'as of 2023' to current year",
          cur_yr in scrub_d and "2023-12-01" not in scrub_d and "1998 Skyline R34" in scrub_d,
          scrub_d)

    # 2. web_search stale-year rewrite + bogus __labels__ strip (positive + negative)
    rw_pos = fg._tc_rewrite_tool_args(
        "web_search",
        json.dumps({"query": "latest JDM cars 2024", "__labels__": {"running": "true", "completed": "false"}}),
        ["research web for latest on JDM cars"],
    )
    rw_pos_o = json.loads(rw_pos)
    check("web_search stale-year rewrite fixes 2024->current year and drops bogus __labels__ (positive)",
          rw_pos_o.get("query") == f"latest JDM cars {cur_yr}" and "__labels__" not in rw_pos_o, rw_pos)
    rw_neg = fg._tc_rewrite_tool_args(
        "web_search",
        json.dumps({"query": "best JDM cars 2024"}),
        ["what were the best JDM cars of 2024?"],
    )
    check("web_search stale-year rewrite preserves explicit user-named 2024 (negative)",
          json.loads(rw_neg).get("query") == "best JDM cars 2024", rw_neg)

    # 3. Duplicate-failed-call guard (positive + negative)
    fail_msgs = [
        {"role": "user", "content": "research web for latest on JDM cars"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "c1", "type": "function", "function": {
                "name": "fetch_page", "arguments": '{"url": "https://example.invalid/jdm-2024"}'}}]},
        {"role": "tool", "tool_call_id": "c1", "name": "fetch_page",
         "content": '{"success": false, "stderr": "Page returned no extractable content."}'},
    ]
    adv_fail = fg._tc_failed_calls_advisory(fail_msgs)
    check("duplicate-failed-call guard flags failed fetch_page URL (positive)",
          adv_fail is not None and "DO NOT repeat" in adv_fail and "example.invalid/jdm-2024" in adv_fail,
          str(adv_fail))
    ok_msgs = [
        {"role": "user", "content": "research web for latest on JDM cars"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "c2", "type": "function", "function": {
                "name": "fetch_page", "arguments": '{"url": "https://example.invalid/ok"}'}}]},
        {"role": "tool", "tool_call_id": "c2", "name": "fetch_page",
         "content": '{"success": true, "content": "2026 Toyota GR GT3 unveiled."}'},
    ]
    check("duplicate-failed-call guard stays silent on succeeded fetch_page (negative)",
          fg._tc_failed_calls_advisory(ok_msgs) is None)

    # 4. Concurrent GPU inclusion + sticky-speaker streaming (zero newline ping-pong!)
    reg_gpu = {
        "node:local-heavy": {"lane": "gpu", "sub_lane": "x570-gpu", "blade": "mios-1",
                             "endpoint": "http://localhost:8520/v1", "model": "mios-heavy"},
        "node:b550-light":  {"lane": "cpu", "sub_lane": "b550-light", "blade": "mios-4ae60",
                             "endpoint": "http://100.64.0.126:8500/v1", "model": "lfm2:700m"},
        "node:x570-cpu":    {"lane": "cpu", "sub_lane": "x570-cpu", "blade": "mios-1",
                             "endpoint": "http://localhost:8510/v1", "model": "mios-agent-cpu"},
    }
    async def _interleaved_stream(name, cfg, body, headers, client, q, prefer_cpu=False):
        for i in range(3):
            q.put_nowait(("SF", name, f"{name}-line-{i}\n"))
            await asyncio.sleep(0.015)
        return name, f"{name}-line-0\n{name}-line-1\n{name}-line-2"

    f.configure(agent_registry=reg_gpu, council_max_default=6,
                lane_sem_key=lambda c: (c or {}).get("sub_lane") or (c or {}).get("lane", "gpu"))
    async def _live_all():
        return set(reg_gpu)
    async def _client():
        return object()
    async def _tb():
        return "http://localhost:8520/v1", "mios-heavy"
    f.configure_tools_council(enabled=True, live=_live_all, stream=_interleaved_stream,
                              client=_client, tool_backend=_tb, timeout_s=2.0, max_tokens=64)
    seen_gpu: list[str] = []
    out_gpu = asyncio.run(f.tools_council(
        [{"role": "user", "content": "latest JDM cars"}], seen_gpu.append, include_gpu=True))
    txt_gpu = "".join(seen_gpu)
    names_gpu = {n for n, _ in out_gpu}
    check("tools-council include_gpu=True fires GPU concurrently with mesh nodes",
          names_gpu == {"node:local-heavy", "node:b550-light", "node:x570-cpu"}, str(names_gpu))
    check("sticky-speaker streaming emits each node heading ONCE (zero newline ping-pong)",
          txt_gpu.count("**local-heavy (") == 1
          and txt_gpu.count("**b550-light (") == 1
          and txt_gpu.count("**x570-cpu (") == 1,
          txt_gpu)
    out_nogpu = asyncio.run(f.tools_council(
        [{"role": "user", "content": "latest JDM cars"}], None, include_gpu=False))
    check("tools-council include_gpu=False excludes GPU node (negative control)",
          "node:local-heavy" not in {n for n, _ in out_nogpu}, str(out_nogpu))


def main():
    t_eligible()
    t_council_fallback()
    t_force_council()
    t_council_mode()
    t_default_model()
    t_default_degrade()
    t_model_select()
    t_card_skills_corpus()
    t_card_skills_route()
    t_route_event()
    t_tools_council_members()
    t_tools_council_stream()
    t_tools_council_partial()
    t_tools_council_complete()
    t_tools_council_followup_and_selfheal()
    t_tools_council_parallel_gpu_sticky_and_guards()
    from mios_pipe.routing.fanout import _tc_sanitize_identity
    _bad = _tc_sanitize_identity(
        "I am Granite, a large language model developed by IBM (International Business Machines Corporation). "
        "I cannot directly open applications like Notepad."
    )
    check("identity scrub removes Granite/IBM/no-Notepad reflexes",
          "MiOS AI" in _bad and "open_app" in _bad
          and "ibm" not in _bad.lower() and "granite" not in _bad.lower()
          and "cannot directly open applications" not in _bad.lower(),
          _bad)
    _good = "MiOS AI runs on Fedora/bootc Linux and uses open_app to launch Notepad."
    check("identity scrub preserves clean MiOS text unchanged",
          _tc_sanitize_identity(_good) == _good,
          _tc_sanitize_identity(_good))
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0

if __name__ == "__main__":
    sys.exit(main())
