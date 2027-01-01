#!/usr/bin/env python3
# AI-hint: Stdlib unit tests for mios_fanout (model-driven council and swarm selection).
# AI-related: usr/lib/mios/agent-pipe/mios_fanout.py
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_fanout (model-driven selection + deterministic bounds)."""

import asyncio
import json
import time
import sys
import types

import mios_fanout as f
from mios_pipe.routing import participant_display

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
    participant_display.configure(TC_REG, {}, {}, "", debug_headings="on")
    f._TC["binding"] = None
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
    check("tools-council: nodes only, tool backend + opt-out excluded, distinct targets retained",
          sel == ["node:b550-cpu", "node:local-cpu", "node:local-swap"], str(sel))
    sel2 = [n for n, _ in f._tools_council_members({"node:local-cpu"}, set())]
    check("tools-council: outage prune (only live nodes)", sel2 == ["node:local-cpu"], str(sel2))
    shared = {f"node:{name}": {"lane": "cpu", "endpoint": "http://shared.invalid/v1", "model": model}
              for name, model in (("a", "model-a"), ("b", "model-b"), ("alias", "friendly-a"))}
    shared["node:embedding"] = {"endpoint": "http://embed.invalid/v1", "model": "embedding", "model_kind": "embedding"}
    f.configure(agent_registry=shared)
    f.configure_tools_council(binding=lambda cfg, engine: (
        cfg["endpoint"], "model-a" if cfg["model"] == "friendly-a" else cfg["model"]))
    try:
        selected = f._tools_council_members(set(shared), set())
        check("two actual models sharing one endpoint and lane remain selected, verified aliases deduplicate",
              [(n, cfg["model"]) for n, cfg in selected] == [("node:a", "model-a"), ("node:b", "model-b")], str(selected))
        excluded = f._tools_council_members(set(shared), {("http://shared.invalid", "model-a")})
        check("excluding the tool model preserves another model on the same backend endpoint",
              [n for n, _ in excluded] == ["node:b"], str(excluded))
    finally:
        f._TC["binding"] = None

def t_tools_council_stream():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:local-cpu":
            await asyncio.sleep(30)                       # negative control: misses the deadline
            return name, "late"
        for frag in ("fact one. ", "verify two."):
            await q.put(("SF", name, frag))
            await asyncio.sleep(0.01)
        check("tools-council: no executor tools / model thinking defaults preserved",
              body.get("tool_choice") == "none" and "tools" not in body
              and body["chat_template_kwargs"] == {})
        return name, "fact one. verify two."
    tc_setup(stream, timeout_s=0.6)
    seen = []
    out = asyncio.run(f.tools_council([{"role": "user", "content": "daily report"}], seen.append))
    text = "".join(seen)
    check("tools-council: answering remote node returned", dict(out).get("node:b550-cpu") == "fact one. verify two.", str(out))
    check("tools-council: missing node has explicit cancellation evidence",
          "cancelled" in dict(out).get("node:local-cpu", ""), str(out))
    check("tools-council: fragments streamed to Thinking with node label",
          "CPU · mios-4ae60 · b550-cpu · council" in text and "fact one." in text, text[:200])
    check("tools-council: late node cancelled and reported silent", "No reply within" in text and "local-cpu" in text)
    out2 = asyncio.run(f.tools_council([{"role": "assistant", "content": "x"}], seen.append))
    check("tools-council: no council when the last turn is not a user message", out2 == [])

def t_tools_council_ends_with_last_answer():
    import time
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        await q.put(("SF", name, "answer"))
        await asyncio.sleep(0.01)                         # a server closes its reply after the last word
        return name, "answer"
    tc_setup(stream)
    def once():
        start = time.monotonic()
        asyncio.run(f.tools_council([{"role": "user", "content": "q"}], None))
        return time.monotonic() - start
    took = min(once() for _ in range(3))
    check("tools-council: ends when the last node has answered", took < 0.15, f"{took:.3f}s")

def t_tools_council_partial():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:b550-cpu":
            await q.put(("SF", name, "slow but useful"))
            await asyncio.sleep(30)                       # streams, then misses the deadline
        return name, ""
    tc_setup(stream, timeout_s=0.5)
    out = asyncio.run(f.tools_council([{"role": "user", "content": "q"}], None))
    check("tools-council: a node cut off mid-stream contributes its partial text, marked",
          "slow but useful" in dict(out).get("node:b550-cpu", "")
          and "partial" in dict(out).get("node:b550-cpu", ""), str(out))

def t_tools_council_closes_every_member_after_slow_setup():
    """Finding the members takes time (their /models checks). The council still closes each one itself:
    the answering node is done, the silent one fails with its reason, and none is left open for the
    caller to mark incomplete."""
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:local-cpu":
            await asyncio.sleep(30)                       # never answers
        await q.put(("SF", name, "fact."))
        return name, "fact."
    tc_setup(stream, live={"node:b550-cpu", "node:local-cpu"}, timeout_s=0.6)
    live = f._TC["live"]
    async def slow_live():
        await asyncio.sleep(0.3)                          # membership checks eat into the budget
        return await live()
    f._TC["live"] = slow_live
    settle = f._TC["settle_s"]
    f._TC["settle_s"] = 0.15                              # [dispatch].council_settle_s: room to close after the budget
    events = []
    async def collect(event):
        events.append(event)
    try:
        out = asyncio.run(f.tools_council([{"role": "user", "content": "q"}], emit_event=collect))
    finally:
        f._TC["live"], f._TC["settle_s"] = live, settle
    last = {}
    for event in events:
        last[event.get("agent")] = event.get("kind")
    check("tools-council: slow setup still closes every member (done / error), none left open",
          last == {"node:b550-cpu": "done", "node:local-cpu": "error"}, str(last))
    check("tools-council: slow setup keeps the answering node's finding", dict(out).get("node:b550-cpu") == "fact.", str(out))

def t_tools_council_never_cuts_a_member_that_is_still_talking():
    """Past the council window a member that keeps saying words thinks on to the end; a silent one closes at
    the window ([dispatch].council_quiet_s / council_talk_max_s)."""
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        if name == "node:local-cpu":
            await asyncio.sleep(30)                       # never answers
        words = ["a", "long", "thought", "to", "its", "end."]
        for word in words:
            await q.put(("SF", name, {"kind": "reasoning", "text": word + " "}))
            await asyncio.sleep(0.1)                      # 0.6 s of talking: past the 0.3 s window
        await q.put(("SF", name, {"kind": "content", "text": "fact."}))
        return name, "fact."
    tc_setup(stream, live={"node:b550-cpu", "node:local-cpu"}, timeout_s=0.3)
    saved = {k: f._TC[k] for k in ("settle_s", "quiet_s", "talk_max_s")}
    f._TC.update(settle_s=0.1, quiet_s=0.25, talk_max_s=5.0)
    events = []
    async def collect(event):
        events.append(event)
    try:
        out = asyncio.run(f.tools_council([{"role": "user", "content": "q"}], emit_event=collect))
    finally:
        f._TC.update(saved)
    said = "".join(e.get("text") or "" for e in events
                   if e.get("agent") == "node:b550-cpu" and e.get("kind") == "reasoning")
    last = {}
    for event in events:
        last[event.get("agent")] = event.get("kind")
    check("tools-council: a member still talking past the window thinks to the end",
          said == "a long thought to its end. ", repr(said))
    check("tools-council: the talking member is done, the silent one closed at the window",
          last == {"node:b550-cpu": "done", "node:local-cpu": "error"}, str(last))
    check("tools-council: the talking member's finding is kept", dict(out).get("node:b550-cpu") == "fact.", str(out))

def t_tools_council_talking_stops_at_talk_max():
    """[dispatch].council_talk_max_s still bounds a member that never stops talking."""
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        while True:
            await q.put(("SF", name, {"kind": "reasoning", "text": "more "}))
            await asyncio.sleep(0.05)
    tc_setup(stream, live={"node:b550-cpu"}, timeout_s=0.2)
    saved = {k: f._TC[k] for k in ("settle_s", "quiet_s", "talk_max_s")}
    f._TC.update(settle_s=0.1, quiet_s=0.25, talk_max_s=0.6)
    events = []
    async def collect(event):
        events.append(event)
    t0 = time.monotonic()
    try:
        asyncio.run(f.tools_council([{"role": "user", "content": "q"}], emit_event=collect))
    finally:
        f._TC.update(saved)
    took = time.monotonic() - t0
    last = [e.get("kind") for e in events if e.get("agent") == "node:b550-cpu"][-1:]
    check("tools-council: an endless talker stops at council_talk_max_s and is closed",
          0.5 <= took < 1.5 and last == ["error"], f"took={took:.2f} last={last}")

def t_tools_council_complete():
    async def stream(name, cfg, body, headers, client, q, prefer_cpu=True):
        await q.put(("SF", name, "insight"))
        return name, "insight"
    tc_setup(stream)
    calls = {"inner": 0, "loop": None}
    async def inner(body, streaming, chat_id, model):
        calls["inner"] += 1
        return "STOCK"
    async def loop(body, names, chat_id):
        await asyncio.sleep(0.05)
        return calls["reply"]
    calls["reply"] = {"role": "assistant", "tool_calls": [{"function": {"name": "web_search", "arguments": "{}"}}]}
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
    check("tools-council: a tool call goes out at once, with its id", msg["tool_calls"][0]["id"] == "call_c2_0")
    calls["reply"] = {"role": "assistant", "content": "answer"}
    r2 = asyncio.run(f.tools_council_complete(
        {"messages": [{"role": "user", "content": "q"}], "tools": tools}, False, "c2", "MiOS AI"))
    msg = json.loads(r2.body)["choices"][0]["message"]
    check("tools-council: an answer carries what the other lanes thought",
          msg["content"] == "answer" and "insight" in msg.get("reasoning_content", ""), str(msg))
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
        async def aiter_bytes(self, chunk_size=None):
            if getattr(self, "status_code", 200) != 200 and hasattr(self, "aread"):
                yield await self.aread()
                return
            async for line in self.aiter_lines():
                yield (line + "\n").encode()
        async def aiter_raw(self):
            async for block in self.aiter_bytes():
                yield block

    class _FakeClient:
        def stream(self, method, url, content=b"", headers=None, timeout=None):
            payload = json.loads(content.decode("utf-8"))
            attempts.append(payload)
            if len(attempts) == 1:
                return _FakeResp(
                    400,
                    err_text='{"error":{"message":"request (25892 tokens) exceeds the available context size (24576 tokens)"}}',
                )
            ev = {"choices": [{"index": 0, "delta": {"content": "Browser opened."}, "finish_reason": "stop"}]}
            return _FakeResp(200, body_lines=["data: " + json.dumps(ev), "data: [DONE]"])

    async def stream_ok(name, cfg, body, headers, client, q, prefer_cpu=True):
        await q.put(("SF", name, f"ok from {name}"))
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
          '"stage": "council"' in sse_out and "b550-light" in sse_out and "local-light" in sse_out,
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
    stale_day = "2023-12-01"
    scrub_d = f._tc_sanitize_identity(f"Latest JDM Cars Research as of {stale_day} (1998 Skyline R34)")
    check("council temporal scrub rewrites stale 'as of 2023' to current year",
          cur_yr in scrub_d and stale_day not in scrub_d and "1998 Skyline R34" in scrub_d,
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
            await q.put(("SF", name, f"{name}-line-{i}\n"))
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
        [{"role": "user", "content": "latest JDM cars"}], seen_gpu.append))
    txt_gpu = "".join(seen_gpu)
    names_gpu = {n for n, _ in out_gpu}
    check("tools-council: every lane thinks along except the one that writes the answer",
          names_gpu == {"node:b550-light", "node:x570-cpu"}, str(names_gpu))
    check("sticky-speaker streaming emits each node heading ONCE (zero newline ping-pong)",
          txt_gpu.count("node:b550-light**\n") == 1
          and txt_gpu.count("node:x570-cpu**\n") == 1,
          txt_gpu)


def t_council_goal_and_failure_policy():
    from mios_pipe.routing import fanout_guards as guards
    greeting = {"role": "user", "content": "hey there lil guy! what's up today? what's new!?"}
    original = {"messages": [{"role": "system", "content": "identity"}, greeting], "tools": []}
    check("without failed calls the request stays as it is", f._tc_advise(original) is original)
    failed = _failed_history(1)
    advised = f._tc_advise({"messages": failed})["messages"]
    check("failed calls are named before the user's message, which stays the last task",
          "ALREADY FAILED" in advised[0]["content"] and advised[1:] == failed, str(advised)[:300])
    check("council prompts do not mandate a search or endless query refinement for a greeting",
          "does not require a news search" in guards._TC_SYSTEM
          and "do not keep retrying" in guards._TC_FOLLOWUP_SYSTEM)
    preturn = [greeting,
        {"role": "assistant", "tool_calls": [{"id": "m", "function": {"name": "recall_memories"}}]},
        {"role": "tool", "tool_call_id": "m", "content": "context"}]
    check("hidden memory context remains the initial user leg", guards._tc_is_first_leg(preturn))

    messages = _failed_history(3)
    tools = [{"type": "function", "function": {"name": "web_search"}}]
    limited = guards._tc_budget_failed_tools({"messages": messages, "tools": tools})
    check("client-owned distinct failed queries exhaust the existing SSOT failure bound",
          limited.get("tool_choice") == "none" and limited.get("tools") == [])
    records = guards._tc_failed_records(messages)
    call = {"function": {"name": "web_search", "arguments": json.dumps({"__labels__": {"running": "changed"}, "query": "query-0"})}}
    kept, blocked = guards._tc_filter_calls([call], {"messages": messages, "tools": tools})
    check("failed-call signatures ignore display labels and JSON formatting", blocked and not kept and len(records) == 3)
    succeeded = _failed_history(1)
    succeeded[-1] = {**succeeded[-1], "content": '{"success":true,"content":"a page mentioning HTTP 404 and success:false"}'}
    check("successful evidence containing error prose is not classified as tool failure",
          guards._tc_failed_records(succeeded) == [])
    check("a fresh user turn resets the failure budget",
          guards._tc_failed_records(messages + [{"role": "user", "content": "new task"}]) == [])
    recovered = messages + [
        {"role": "assistant", "tool_calls": [{"id": "recovered", "function": {
            "name": "web_search", "arguments": '{"query":"query-2"}'}}]},
        {"role": "tool", "tool_call_id": "recovered", "content": '{"success":true,"raw":"evidence"}'}]
    check("a typed successful outcome resets consecutive failure admission",
          guards._tc_budget_failed_tools({"messages": recovered, "tools": tools}).get("tools") == tools
          and len(guards._tc_failed_records(recovered)) == 2)


def _failed_history(count):
    history = [{"role": "user", "content": "Hello there, how are you?"}]
    for i in range(count):
        history.extend([
            {"role": "assistant", "tool_calls": [{"id": str(i), "type": "function",
             "function": {"name": "web_search", "arguments": json.dumps({"query": f"query-{i}"})}}]},
            {"role": "tool", "tool_call_id": str(i), "name": "web_search",
             "content": '{"success":false,"raw":"","stderr":"broker returned empty reply"}'}])
    return history


class _CouncilStreamClient:
    def __init__(self, responses):
        self.responses = responses
        self.requests = []

    def stream(self, method, url, content, headers=None, timeout=None):
        self.requests.append(json.loads(content))
        events = self.responses[min(len(self.requests) - 1, len(self.responses) - 1)]
        class Response:
            status_code = 200
            async def __aenter__(self): return self
            async def __aexit__(self, *args): return False
            async def aiter_lines(self):
                for event in events:
                    if isinstance(event, Exception):
                        raise event
                    yield "data: " + json.dumps({"choices": [{"index": 0, **event}]})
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
        return Response()


def _tool_event(arguments='{"query":"query-0"}'):
    return {"delta": {"tool_calls": [{"index": 0, "id": "repeated", "type": "function",
             "function": {"name": "web_search", "arguments": arguments}}]}, "finish_reason": "tool_calls"}


def t_council_stream_failure_guard():
    async def run(history, responses):
        client = _CouncilStreamClient(responses)
        async def get_client(): return client
        async def backend(): return "http://guard.invalid/v1", "tool-model"
        f.configure_tools_council(client=get_client, tool_backend=backend)
        f._TC["prune"] = None
        body = {"messages": history, "tools": [{"type": "function", "function": {"name": "web_search"}}]}
        output = [chunk async for chunk in f._tc_stream_backend(body, "guard", "MiOS AI")]
        return client.requests, b"".join(output).decode()

    final = [{"delta": {"content": "Hello friend!"}, "finish_reason": "stop"}]
    requests, output = asyncio.run(run(_failed_history(1), [[_tool_event()], final]))
    check("streamed harness never exposes an identical failed call for client execution",
          '"tool_calls"' not in output and "Hello friend!" in output, output)
    check("a blocked streamed call has exactly one tool-free final retry preserving the user",
          len(requests) == 2 and requests[1].get("tools") == []
          and requests[1].get("tool_choice") == "none"
          and requests[1]["messages"][0]["content"] == "Hello there, how are you?")
    requests, output = asyncio.run(run(_failed_history(3), [final]))
    check("failure budget prevents a fourth client call before inference, even with new arguments",
          len(requests) == 1 and requests[0].get("tools") == [] and "Hello friend!" in output)
    requests, output = asyncio.run(run(_failed_history(1), [[_tool_event()], [_tool_event()]]))
    check("a backend ignoring tool_choice cannot create an infinite guarded retry loop",
          len(requests) == 2 and '"tool_calls"' not in output and "blocked before execution" in output)


def t_tool_backend_that_never_speaks_gives_way():
    """A tool backend still reading a long prompt (a processor) says nothing; past the deadline the next lane answers."""
    import functools
    from mios_pipe.routing import fanout as real, sse

    class Silent(_CouncilStreamClient):
        def __init__(self):
            super().__init__([[{"delta": {"content": "From the card."}, "finish_reason": "stop"}]])
            self.urls = []

        def stream(self, method, url, content, headers=None, timeout=None):
            self.urls.append(url)
            if "cpu.invalid" in url:
                self.requests.append(json.loads(content))
                class Hang:
                    status_code = 200
                    async def __aenter__(self): return self
                    async def __aexit__(self, *args): return False
                    async def aiter_raw(self):
                        await asyncio.sleep(3600)
                        yield b""
                    aiter_bytes = aiter_lines = aiter_raw
                return Hang()
            return super().stream(method, url, content, headers, timeout)

    async def run():
        client = Silent()
        async def get_client(): return client
        async def backend(): return "http://cpu.invalid/v1", "small"
        async def alternative(tried): return ("http://card.invalid/v1", "big") if len(tried) == 1 else None
        f.configure_tools_council(client=get_client, tool_backend=backend)
        f._TC["prune"] = None
        saved = (real.TOOL_FIRST_WORD_S, real.drain_stream_task, real._lanes._pick_tool_backend_alternative)
        real.TOOL_FIRST_WORD_S = 0.2
        real.drain_stream_task = functools.partial(sse.drain_stream_task, keepalive_s=0.05)
        real._lanes._pick_tool_backend_alternative = alternative
        try:
            body = {"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "web_search"}}]}
            out = await asyncio.wait_for(_collect(f._tc_stream_backend(body, "c", "MiOS AI")), 10)
        finally:
            real.TOOL_FIRST_WORD_S, real.drain_stream_task, real._lanes._pick_tool_backend_alternative = saved
        return client, out

    async def _collect(gen):
        return b"".join([chunk async for chunk in gen]).decode()
    try:
        client, out = asyncio.run(run())
    except Exception as e:  # noqa: BLE001
        check("a tool backend that never speaks gives way to the next lane", False, repr(e))
        return
    check("a tool backend that never speaks gives way to the next lane",
          "From the card." in out and [u.split("/")[2] for u in client.urls] == ["cpu.invalid", "card.invalid"],
          (client.urls, out[-300:]))


def t_council_live_node_deltas():
    async def scenario():
        registry = {
            "node:a": {"lane": "cpu", "sub_lane": "a", "endpoint": "http://a.invalid/v1", "model": "a"},
            "node:b": {"lane": "cpu", "sub_lane": "b", "endpoint": "http://b.invalid/v1", "model": "b",
                       "chat_template_kwargs": {"enable_thinking": True}},
            "node:embed": {"lane": "cpu", "sub_lane": "e", "endpoint": "http://e.invalid/v1", "model": "e", "kind": "embedding"}}
        release = asyncio.Event()
        starts = set()
        seen = []
        advice = "complete available advice " * 100 + "TAIL-SENTINEL"
        async def stream(name, cfg, body, headers, client, q, prefer_cpu=False):
            starts.add(name)
            check("configured council token budget is honored beyond the old hidden caps", body["max_tokens"] == 512)
            if name == "node:a":
                await q.put(("SF", name, "A begins "))
                await release.wait()
                await q.put(("SF", name, "A ends"))
                return name, "A begins A ends"
            check("configured model thinking is honored", body["chat_template_kwargs"] == {"enable_thinking": True})
            await q.put(("SF", name, advice))
            return name, advice
        def emit_node(name, text):
            seen.append((name, text))
            if name == "node:b" and "TAIL-SENTINEL" in text:
                release.set()
        f.configure(agent_registry=registry, council_max_default=0, lane_sem_key=lambda c: c["sub_lane"])
        async def live(): return set(registry)
        async def client(): return object()
        async def backend(): return "http://tool.invalid/v1", "tool"
        f.configure_tools_council(enabled=True, live=live, client=client, tool_backend=backend,
                                  stream=stream, timeout_s=0.6, max_tokens=512)
        notes = await f.tools_council([{"role": "user", "content": "hello"}], emit_node=emit_node)
        return starts, seen, dict(notes), advice
    starts, seen, notes, advice = asyncio.run(scenario())
    check("text models start concurrently and non-generative models are excluded", starts == {"node:a", "node:b"})
    check("a second model's live delta is visible before the first model finishes",
          next(i for i, x in enumerate(seen) if x[0] == "node:b" and "TAIL-SENTINEL" in x[1])
          < next(i for i, x in enumerate(seen) if x[0] == "node:a" and "A ends" in x[1]))
    check("all actual received advice reaches synthesis without excerpt clipping", notes["node:b"] == advice)


def t_council_configured_deadline_and_failure_status():
    import tomllib
    from pathlib import Path
    with open(Path(__file__).parents[3] / "share/mios/mios.toml", "rb") as handle:
        wait = tomllib.load(handle)["dispatch"]["council_review_timeout_s"]
    async def scenario():
        from types import SimpleNamespace
        original_loop = asyncio.get_running_loop
        real_loop = original_loop()
        advance = [0]
        ready = asyncio.Event()
        async def stream(name, cfg, body, headers, client, q, prefer_cpu=False):
            if name == "node:local-cpu":
                await q.put(("SF", name, "before deadline"))
                await ready.wait()
                await q.put(("SF", name, " after fourteen seconds"))
                return name, "before deadline after fourteen seconds"
            await q.put(("SF", name, "useful text before failure"))
            raise RuntimeError("fake provider disconnected")
        def emit(name, text):
            if name == "node:local-cpu" and "before deadline" in text:
                advance[0] = 14.5
                ready.set()
        tc_setup(stream, timeout_s=wait)
        asyncio.get_running_loop = lambda: SimpleNamespace(time=lambda: real_loop.time() + advance[0])
        try:
            notes = await f.tools_council(_failed_history(1), followup=True, emit_node=emit)
        finally:
            asyncio.get_running_loop = original_loop
        return dict(notes)
    notes = asyncio.run(scenario())
    check("followup council honors the configured fifteen-second budget instead of a hidden fourteen-second cap",
          notes["node:local-cpu"] == "before deadline after fourteen seconds", str(notes))
    check("partial provider failure remains useful evidence with its real failure state",
          "useful text before failure" in notes["node:b550-cpu"]
          and "failed (RuntimeError)" in notes["node:b550-cpu"]
          and "deadline" not in notes["node:b550-cpu"], str(notes))


def t_council_buffered_failure_guard():
    async def scenario():
        requests = []
        async def loop(body, names, chat_id):
            requests.append(body)
            return {"role": "assistant", "tool_calls": [{"id": "retry", "function": {
                "name": "web_search", "arguments": '{"query":"query-0"}'}}]}
        f.configure_tools_council(loop=loop)
        message = await f._tc_guarded_complete({"messages": _failed_history(1), "tools": [
            {"type": "function", "function": {"name": "web_search"}}]}, {"web_search"}, "buffered")
        return requests, message
    requests, message = asyncio.run(scenario())
    check("buffered client path also bounds failed calls and never exposes them to execution",
          len(requests) == 2 and requests[1]["tool_choice"] == "none"
          and not message.get("tool_calls") and "blocked before execution" in message["content"])


def t_council_interrupted_stream_no_replay():
    async def scenario():
        client = _CouncilStreamClient([[_tool_event('{"query":"new valid query"}'),
                                       RuntimeError("fake stream reset")]])
        async def get_client(): return client
        async def backend(): return "http://guard.invalid/v1", "tool"
        async def live(): return set()
        replay = []
        async def loop(body, names, chat_id):
            replay.append(True)
            return {"role": "assistant", "content": "replayed"}
        f.configure_tools_council(enabled=True, client=get_client, tool_backend=backend, live=live, loop=loop)
        f._TC["prune"] = None
        body = {"messages": _failed_history(1), "tools": [
            {"type": "function", "function": {"name": "web_search"}}]}
        response = await f.tools_council_complete(body, True, "interrupted", "MiOS AI")
        output = b"".join([chunk async for chunk in response.body_iterator]).decode()
        return client.requests, replay, output
    requests, replay, output = asyncio.run(scenario())
    check("an unacknowledged tool call is neither exposed nor replayed after a disconnect",
          len(requests) == 1 and not replay and output.count('"arguments"') == 0
          and "stream ended" in output and output.endswith("data: [DONE]\n\n"), output)


def t_council_disconnect_cleanup():
    async def scenario():
        cancelled = asyncio.Event()
        async def stream(name, cfg, body, headers, client, q, prefer_cpu=False):
            try:
                await q.put(("SF", name, "model started"))
                await asyncio.sleep(30)
            finally:
                cancelled.set()
        tc_setup(stream, timeout_s=2)
        async def loop(body, names, chat_id): await asyncio.sleep(30)
        f.configure_tools_council(loop=loop)
        response = await f.tools_council_complete({"messages": [{"role": "user", "content": "hello"}],
            "tools": [{"type": "function", "function": {"name": "web_search"}}]}, True, "disconnect", "MiOS AI")
        iterator = response.body_iterator
        models = []
        async for chunk in iterator:
            event = json.loads(chunk.decode().removeprefix("data: ").strip())
            if (event.get("mios_participant") or {}).get("kind") in ("content", "reasoning"):
                assert event["model"] == "MiOS AI"
                models.append(event["mios_participant"]["agent"])
                break
        await iterator.aclose()
        return models, cancelled.is_set()
    models, cancelled = asyncio.run(scenario())
    check("reasoning chunks retain canonical identity and expose participant metadata", bool(models))
    check("disconnect cancels admitted child streams rather than leaving detached inference", cancelled)



def t_real_frontend_council_and_combined_stream():
    """Actual HTTPX SSE adapters, including the default OpenWebUI tool path."""
    import httpx
    from unittest import mock
    from mios_pipe.routing import agent_call, mesh_answer, vision_context
    import test_mios_agent_call as fixture
    async def run(mode):
        fixture._configure()
        registry = {"node:" + name: {"endpoint": f"https://{name}.invalid/v1", "model": name,
            "lane": "cpu", "sub_lane": name} for name in ("a", "b")}
        f.configure(agent_registry=registry, council_max_default=4)
        gates = {name: asyncio.Event() for name in ("a", "b", "final")}
        started, completed, closed, early = set(), set(), set(), set()
        final_ready = asyncio.Event()
        requests, wire, events, added = [], [], [], []
        class Stream(httpx.AsyncByteStream):
            def __init__(self, name): self.name = name
            async def __aiter__(self):
                name = self.name
                started.add(name)
                yield ("data: " + json.dumps({"model": "served-" + name, "choices": [{"index": 0, "delta": {
                    "reasoning_content": name + " genuine reason", "content": name + " actual content"}}]}) + "\n\n").encode()
                await gates[name].wait()
                if mode == "partial-error" and name == "b":
                    raise OSError("private upstream details must not be public")
                if mode == "tool-call" and name == "final":
                    yield b'data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"frontend-read","type":"function","function":{"name":"system_status","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}\n\n'
                else:
                    yield b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
                completed.add(name)
                yield b"data: [DONE]\n\n"
            async def aclose(self): closed.add(self.name)
        async def respond(request):
            payload = json.loads(request.content)
            if "response_format" in payload:
                added.append(payload)
                return httpx.Response(200, json={"choices": [{"message": {
                    "content": json.dumps({"gap": True, "addition": "and one more fact"})}}]})
            assert payload["chat_template_kwargs"]["enable_thinking"] is (mode != "opt-out"), payload
            name = request.url.host.split(".")[0]
            requests.append((name, payload))
            return httpx.Response(200, stream=Stream(name))
        async def live(): return set(registry)
        async def backend(): return "https://final.invalid/v1", "final"
        async def unused(*args): raise AssertionError("no buffered replay")
        async def ctx(*args): return 65536
        async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as client:
            async def get_client(): return client
            f._TC["prune"] = None
            f._TC["inject_identity"] = None
            f._TC["binding"] = None
            f.configure_tools_council(enabled=True, live=live, stream=agent_call._call_agent_stream_inner_orig,
                client=get_client, tool_backend=backend, loop=unused, inner=unused, timeout_s=5, max_tokens=31)
            tools = [{"type": "function", "function": {"name": "system_status" if i == 0 else f"tool_{i}"}} for i in range(16)]
            body = {"messages": [{"role": "user", "content": "Check actual state."}], "tools": tools, "max_tokens": 19}
            if mode=="opt-out":body["chat_template_kwargs"]={"enable_thinking":False}
            with mock.patch.object(vision_context, "probe_backend_ctx", ctx), \
                    mock.patch.object(mesh_answer, "_fastest", backend):
                response = await f.tools_council_complete(body, True, "frontend-" + mode, "mios-ai")
                async def consume():
                    try:
                        async for block in response.body_iterator:
                            wire.append(block)
                            for line in block.decode().splitlines():
                                if not line.startswith("data: ") or line == "data: [DONE]": continue
                                event = json.loads(line[6:]);events.append(event)
                                part = event.get("mios_participant") or {}
                                if part.get("kind") in ("content", "reasoning") and part.get("stage") == "council":
                                    early.add((part["agent"], part["kind"]))
                                elif part.get("kind") == "content": final_ready.set()
                    finally:
                        await response.body_iterator.aclose()
                owner = asyncio.create_task(consume())
                foreign = asyncio.create_task(asyncio.Event().wait())
                try:
                    # The answer starts while the others are still thinking.
                    await asyncio.wait_for(final_ready.wait(), 2)
                    while len(started) < 3: await asyncio.sleep(0.01)
                    assert not completed and not owner.done()
                    assert not any(b"[DONE]" in block for block in wire)
                    if mode == "disconnect":
                        owner.cancel();await asyncio.gather(owner, return_exceptions=True)
                        assert closed == started == {"a", "b", "final"} and not foreign.done() and not client.is_closed
                        return
                    before = set(early)
                    gates["a"].set();gates["b"].set()
                    while not {"a", "b"} <= closed: await asyncio.sleep(0.01)
                    assert early == before, "no thinking text between two words of the answer"
                    assert not any(c.get("finish_reason") for e in events for c in e.get("choices", []))
                    gates["final"].set();await asyncio.wait_for(owner, 2)
                    assert closed == started and not foreign.done() and not client.is_closed
                    final_payload = next(p for name, p in requests if name == "final")
                    assert "actual content" not in json.dumps(final_payload["messages"])
                    assert final_payload["tools"] == tools and final_payload["max_tokens"] == 19
                    assert sum(block.count(b"data: [DONE]") for block in wire) == 1
                    finishes = [c["finish_reason"] for e in events for c in e.get("choices", []) if c.get("finish_reason")]
                    assert finishes == (["tool_calls"] if mode == "tool-call" else ["stop"]), finishes
                    answer = "".join(c["delta"].get("content") or "" for e in events for c in e.get("choices", []))
                    if mode == "tool-call":
                        calls = [call for e in events for c in e.get("choices", []) for call in c.get("delta", {}).get("tool_calls", [])]
                        assert len(calls) == 1 and calls[0]["id"] == "frontend-read" and not added
                    else:
                        assert answer == "final actual content\n\nand one more fact", answer
                        others = json.loads(added[0]["messages"][-1]["content"])["others"]
                        assert others == (["a actual content"] if mode == "partial-error"
                                          else ["a actual content", "b actual content"]), others
                        assert early == {(n, k) for n in ("node:a", "node:b") for k in ("content", "reasoning")}, early
                    assert all(e.get("model", "mios-ai") == "mios-ai" for e in events)
                    assert "private upstream details" not in b"".join(wire).decode()
                finally:
                    if not owner.done(): owner.cancel()
                    await asyncio.gather(owner, return_exceptions=True)
                    foreign.cancel();await asyncio.gather(foreign, return_exceptions=True)
    for mode in ("normal", "partial-error", "disconnect", "tool-call", "opt-out"):
        asyncio.run(run(mode))
    check("the answer starts at once, the other lanes think along, and what is missing follows it", True)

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
    t_tools_council_ends_with_last_answer()
    t_tools_council_partial()
    t_tools_council_closes_every_member_after_slow_setup()
    t_tools_council_never_cuts_a_member_that_is_still_talking()
    t_tools_council_talking_stops_at_talk_max()
    t_tools_council_complete()
    t_tools_council_followup_and_selfheal()
    t_tools_council_parallel_gpu_sticky_and_guards()
    t_council_goal_and_failure_policy()
    t_council_stream_failure_guard()
    t_tool_backend_that_never_speaks_gives_way()
    t_council_live_node_deltas()
    t_council_configured_deadline_and_failure_status()
    t_council_buffered_failure_guard()
    t_council_interrupted_stream_no_replay()
    t_council_disconnect_cleanup()
    t_real_frontend_council_and_combined_stream()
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
