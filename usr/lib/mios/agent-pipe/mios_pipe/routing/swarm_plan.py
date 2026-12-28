# AI-hint: Swarm DAG construction, dead-node rerouting, and facet planning extracted from swarm.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/swarm.py
from __future__ import annotations
from typing import Optional
import asyncio
import json
import re
from . import swarm as _p

def _reroute_dead_nodes(dag: dict, live: set) -> list:
    if not live:
        return []
    nodes = [n for n in (dag.get("nodes") or []) if n.get("agent")]
    if not nodes:
        return []
    used = [n.get("agent") for n in nodes
            if n.get("agent") in live]      # live agents already in the plan
    live_pool = [a for a in _p._AGENT_REGISTRY.keys() if a in live]
    moved: list = []
    for n in nodes:
        ag = str(n.get("agent") or "")
        if ag in live:
            continue
        alt = next((a for a in live_pool if a not in used), None)
        if not alt:                          # all live agents already in use
            alt = next((a for a in live_pool), None) or _p._pick_agent("")[0]
        used.append(alt)
        moved.append((n.get("id"), ag, alt))
        n["agent"] = alt
    return moved

def _agent_dag_from_tasks(tasks: list, live_agents: Optional[set] = None,
                          include_research: bool = False) -> dict:
    nodes: list = []
    if isinstance(tasks, list) and tasks:
        _seen_f: set = set()
        _uniq: list = []
        for _t in tasks:
            if not isinstance(_t, dict):
                continue
            _fk = str(_t.get("refined_text") or _t.get("title") or "").strip().lower()[:80]
            if _fk and _fk in _seen_f:
                continue
            if _fk:
                _seen_f.add(_fk)
            _uniq.append(_t)
        tasks = _uniq[:_p.SWARM_MAX_WIDTH] if _p.SWARM_MAX_WIDTH > 0 else _uniq
    def _eligible(a: str) -> bool:
        c = _p._AGENT_REGISTRY.get(a) or {}
        if c.get("fanout") is False or \
                str(c.get("fanout", "")).strip().lower() in {"false", "no", "0"}:
            return False
        return include_research or not c.get("research_only")
    pool = ([a for a in _p._AGENT_REGISTRY.keys()
             if a in live_agents and _eligible(a)]
            if live_agents is not None
            else [a for a in _p._AGENT_REGISTRY.keys() if _eligible(a)])
    if not pool:
        pool = [a for a in _p._AGENT_REGISTRY.keys() if _eligible(a)]
    pool = _p._dedup_pool_by_target(pool)
    used: list = []
    for i, t in enumerate(tasks):
        if not isinstance(t, dict):
            continue
        prompt = str(t.get("refined_text") or t.get("title") or "").strip()
        if not prompt:
            continue
        _ls = t.get("local_state"); _wb = t.get("web"); _nw = t.get("news")
        _is_local = _ls is True or (isinstance(_ls, str) and _ls.strip().lower() in {"true", "1", "yes"})
        _is_web = (_wb is True or (isinstance(_wb, str) and _wb.strip().lower() in {"true", "1", "yes"})
                   or _nw is True or (isinstance(_nw, str) and _nw.strip().lower() in {"true", "1", "yes"}))
        if _is_local:
            prompt = ("Use your LOCAL system tools (system_status, mios_apps, "
                      "process_list, system_logs as needed) to read THIS computer's "
                      "REAL current state -- never guess or web-search. Task: " + prompt)
        elif _is_web:
            prompt = ("Use your WEB tools (web_search / web_extract) to fetch CURRENT "
                      "external information -- never answer from memory. Task: " + prompt)
        tgt = str(t.get("target_agent") or "").strip()
        aname = (tgt if tgt in _p._AGENT_REGISTRY
                 else (_p._pick_agent(tgt)[0] if tgt else ""))
        if aname and aname not in pool and not _eligible(aname):
            alt = next((a for a in pool if a not in used), None) \
                or (pool[0] if pool else "")
            if alt:
                aname = alt
        if (not aname) or (aname in used and len(used) < len(pool)):
            alt = next((a for a in pool if a not in used), None)
            if alt:
                aname = alt
        if not aname:
            aname = _p._pick_agent("")[0]
        used.append(aname)
        nodes.append({"id": f"t{i + 1}", "agent": aname, "prompt": prompt,
                      "title": (str(t.get("title") or prompt)[:72]), "deps": [],
                      "local_state": _is_local, "web": _is_web,
                      "inventory_filter": t.get("inventory_filter")})
    if live_agents is not None and nodes:
        _base = list(nodes)
        _bi = 0
        def _node_slow(n: dict) -> bool:
            return _p._is_slow_lane_ep(str(
                (_p._AGENT_REGISTRY.get(n.get("agent")) or {}).get("endpoint") or ""))
        _slow_n = sum(1 for n in nodes if _node_slow(n))
        for a in pool:
            if a in used:
                continue
            _a_slow = _p._is_slow_lane_ep(str(
                (_p._AGENT_REGISTRY.get(a) or {}).get("endpoint") or ""))
            if _a_slow and _p.SWARM_MAX_CPU_NODES > 0 and _slow_n >= _p.SWARM_MAX_CPU_NODES:
                continue            # slow-lane ceiling hit -- don't backfill more
            if _a_slow:
                _slow_n += 1
            src = _base[_bi % len(_base)]
            _bi += 1
            nodes.append({"id": f"t{len(nodes) + 1}", "agent": a,
                          "prompt": src["prompt"], "title": src["title"],
                          "deps": [], "local_state": src.get("local_state"),
                          "web": src.get("web"),
                          "inventory_filter": src.get("inventory_filter")})
            used.append(a)
    has_web = any(n.get("web") for n in nodes)
    has_local = any(n.get("local_state") for n in nodes)
    if has_web and has_local:
        web_ids = [n["id"] for n in nodes if n.get("web")]
        for n in nodes:
            if n.get("local_state"):
                n["deps"] = list(web_ids)

    summary = "; ".join(str(t.get("title") or "")[:60]
                        for t in tasks if isinstance(t, dict))[:200]
    return {"summary": summary, "nodes": nodes}
async def _plan_swarm(user_text: str, history: list = None) -> list:
    if not _p.PLANNER_ENABLED or not user_text or not user_text.strip():
        return []
    if _p._depth_exhausted():
        _p.log.info("plan_swarm: dispatch depth %d >= %d -> no decomposition "
                 "(degrade-closed)", _p._dispatch_depth(), _p.MAX_DISPATCH_DEPTH)
        return []
    _base = (_p.PLANNER_ENDPOINT[:-3].rstrip("/")
             if _p.PLANNER_ENDPOINT.endswith("/v1") else _p.PLANNER_ENDPOINT)
    _reg: dict = {}
    try:
        _live = await _p._live_agent_names()
        _reg = {n: c for n, c in _p._AGENT_REGISTRY.items() if n in _live}
    except Exception:  # noqa: BLE001
        _reg = {}
    _roster = _p._render_agent_catalog(_reg) if _reg else _p._AGENT_CATALOG_RENDERED
    _n = len(_reg) if _reg else len(_p._AGENT_REGISTRY)
    _sys = (_p._env_grounding() + "\n" + _p._SWARM_SYSTEM_HEAD + _roster
            + f"\n\n{_n} agents are available and the dispatcher SPREADS your "
              f"facets across ALL of them (reusing your facets when you give "
              f"fewer than {_n}). So emit the REAL distinct facets of the "
              f"request -- do NOT pad up to {_n} with unrelated filler.")
    _msgs = [{"role": "system", "content": _sys}]
    if history:
        for h in history[-4:]:
            if isinstance(h, dict) and h.get("role") in ("user", "assistant"):
                _cap = 500 if h["role"] == "user" else 220
                _c = str(h.get("content", "")).strip()
                if _c:
                    _msgs.append({"role": h["role"], "content": _c[:_cap]})
    _msgs.append({"role": "user", "content": user_text[:4000] + " /no_think"})
    _ep, _mod = await _p._pick_inference_backend(
        _p.PLANNER_ENDPOINT, _p.SWARM_MODEL,
        endpoint_env=("MIOS_AGENT_PIPE_PLANNER_ENDPOINT",),
        model_env=("MIOS_AGENT_PIPE_SWARM_MODEL",))
    payload = {
        "model": _mod,
        "messages": _msgs,
        "stream": False,
        "temperature": 0.0,
        "max_tokens": _p.PLANNER_MAX_TOKENS,
        "chat_template_kwargs": {"enable_thinking": False},
    }
    try:
        async with _p.httpx.AsyncClient(timeout=_p.PLANNER_TIMEOUT_S) as s:
            r = await s.post(f"{_ep.rstrip('/')}/chat/completions", json=payload,
                             headers=_p._inference_headers(_ep))
            if r.status_code != 200:
                return []
            body = r.json()
    except (_p.httpx.HTTPError, asyncio.TimeoutError):
        return []
    except Exception as e:
        _p.log.warning("swarm planner error: %s", e)
        return []
    _pm = (((body.get("choices") or [{}])[0]).get("message") or {})
    content = (_pm.get("content") or _pm.get("reasoning_content") or "").strip()
    _p.log.debug("swarm planner raw (len=%d): %.400s", len(content), content)
    if not content:
        return []
    content = re.sub(r"<think>.*?</think>\s*", "", content,
                     flags=re.DOTALL | re.IGNORECASE)
    content = re.sub(r"^\s*```(?:json)?\s*\n?", "", content)
    content = re.sub(r"\n?```\s*$", "", content)
    try:
        parsed = _p._loads_lenient(content)
    except (json.JSONDecodeError, ValueError):
        parsed = _p._loads_lenient(content)
    subs = parsed.get("subtasks") if isinstance(parsed, dict) else None
    if not isinstance(subs, list):
        return []
    tasks: list = []
    for s in subs:
        if not isinstance(s, dict):
            continue
        task = str(s.get("task") or "").strip()
        agent = str(s.get("agent") or "").strip()
        query = str(s.get("query") or "").strip()
        if not task:
            continue
        tasks.append({"target_agent": agent, "refined_text": task,
                      "title": (query or task)[:72]})
    return tasks

async def _expand_facets(user_text: str, existing: list, target_n: int,
                         history: Optional[list] = None) -> list:
    need = target_n - len(existing)
    if need <= 0 or not _p.PLANNER_ENABLED or not (user_text or "").strip():
        return []
    _base = (_p.PLANNER_ENDPOINT[:-3].rstrip("/")
             if _p.PLANNER_ENDPOINT.endswith("/v1") else _p.PLANNER_ENDPOINT)
    _sys = (_p._env_grounding() + "\n"
            + "You expand a request into MORE distinct PARALLEL research facets so "
            "every worker covers a DIFFERENT angle. Given the request and the facets "
            "ALREADY chosen, propose up to N ADDITIONAL facets that:\n"
            "- are DIRECTLY about the request (a real sub-topic / angle / sector / "
            "region / dimension), never filler or a meta-task;\n"
            "- do NOT overlap or restate any existing facet;\n"
            "- are each a CLEAN web-search phrase -- the TOPIC a person would type, "
            "NOT an imperative (never begin with Summarize/List/Find/Research/Get); "
            "disambiguate vague words; anchor anything time-sensitive to the date "
            "above.\n"
            "If the request genuinely has no more real angles, return FEWER or an "
            "empty list -- NEVER pad with filler.\n"
            'JSON only: {"facets":["<phrase>", ...]}')
    _msgs = [{"role": "system", "content": _sys}]
    if history:
        for h in history[-2:]:
            if isinstance(h, dict) and h.get("role") in ("user", "assistant"):
                _c = str(h.get("content", "")).strip()
                if _c:
                    _msgs.append({"role": h["role"], "content": _c[:300]})
    _msgs.append({"role": "user", "content":
                  "Request: " + user_text[:1500] + "\n\nExisting facets:\n"
                  + "\n".join("- " + str(e) for e in existing if e)
                  + "\n\nN = " + str(need)})
    _msgs[-1]["content"] += " /no_think"
    _ep, _mod = await _p._pick_inference_backend(
        _p.PLANNER_ENDPOINT, _p.SWARM_MODEL,
        endpoint_env=("MIOS_AGENT_PIPE_PLANNER_ENDPOINT",),
        model_env=("MIOS_AGENT_PIPE_SWARM_MODEL",))
    payload = {
        "model": _mod, "messages": _msgs,
        "temperature": 0.3, "max_tokens": _p.PLANNER_MAX_TOKENS, "stream": False,
    }
    try:
        async with _p.httpx.AsyncClient(timeout=_p.PLANNER_TIMEOUT_S) as s:
            r = await s.post(f"{_ep.rstrip('/')}/chat/completions", json=payload,
                             headers=_p._inference_headers(_ep))
            if r.status_code != 200:
                return []
            body = r.json()
    except (_p.httpx.HTTPError, asyncio.TimeoutError):
        return []
    except Exception as e:  # noqa: BLE001
        _p.log.warning("facet-expand error: %s", e)
        return []
    _fm = ((body.get("choices") or [{}])[0]).get("message") or {}
    content = (_fm.get("content") or _fm.get("reasoning_content") or "").strip()
    if not content:
        return []
    content = re.sub(r"<think>.*?</think>\s*", "", content,
                     flags=re.DOTALL | re.IGNORECASE)
    content = re.sub(r"^\s*```(?:json)?\s*\n?", "", content)
    content = re.sub(r"\n?```\s*$", "", content)
    try:
        parsed = _p._loads_lenient(content)
    except (json.JSONDecodeError, ValueError):
        parsed = _p._loads_lenient(content)
    facets = (parsed or {}).get("facets") if isinstance(parsed, dict) else None
    if not isinstance(facets, list):
        return []
    _seen = {str(e or "").strip().lower()[:60] for e in existing}
    out: list = []
    for f in facets:
        s = str(f or "").strip()
        if not s:
            continue
        k = s.lower()[:60]
        if k in _seen:
            continue
        _seen.add(k)
        out.append(s[:160])
        if len(out) >= need:
            break
    return out
