# AI-hint: Council/swarm fan-out SELECTION (refactor R3 wave; de-hardcoded per operator "the scoring IS a hardcode in and of itself").
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

from mios_lanes_resolver import _pick_inference_backend, _inference_headers

import json
import logging
import re
from typing import Optional

import httpx

from mios_config import _MICRO_MODEL, _MICRO_ENDPOINT
from mios_jsonsalvage import loads_lenient as _loads_lenient

log = logging.getLogger("mios-agent-pipe")

_AGENT_REGISTRY: dict = {}
_DISPATCH_CFG: dict = {}
_depth_exhausted = None
_dispatch_depth = None
_lane_sem_key = None
_dedup_pool_by_target = None
_over_global_ceiling = None
_agent_lane = None
_agent_skill_tags = None
MAX_DISPATCH_DEPTH = 2
COUNCIL_MAX_DEFAULT = 4
ADMIT_ENABLE = False
ROUTE_ON_CARD_SKILLS = False
_db_create = None
_db_post = None
_db_fire = None

def configure(*, agent_registry=None, dispatch_cfg=None, depth_exhausted=None,
              dispatch_depth=None, lane_sem_key=None, dedup_pool_by_target=None,
              over_global_ceiling=None, agent_lane=None, agent_skill_tags=None,
              max_dispatch_depth=None, council_max_default=None,
              admit_enable=None, route_on_card_skills=None,
              db_create=None, db_post=None, db_fire=None) -> None:
    global _AGENT_REGISTRY, _DISPATCH_CFG, _depth_exhausted, _dispatch_depth
    global _lane_sem_key, _dedup_pool_by_target, _over_global_ceiling
    global _agent_lane, _agent_skill_tags, MAX_DISPATCH_DEPTH
    global COUNCIL_MAX_DEFAULT, ADMIT_ENABLE, ROUTE_ON_CARD_SKILLS
    global _db_create, _db_post, _db_fire
    if agent_registry is not None:
        _AGENT_REGISTRY = agent_registry
    if dispatch_cfg is not None:
        _DISPATCH_CFG = dispatch_cfg
    if depth_exhausted is not None:
        _depth_exhausted = depth_exhausted
    if dispatch_depth is not None:
        _dispatch_depth = dispatch_depth
    if lane_sem_key is not None:
        _lane_sem_key = lane_sem_key
    if dedup_pool_by_target is not None:
        _dedup_pool_by_target = dedup_pool_by_target
    if over_global_ceiling is not None:
        _over_global_ceiling = over_global_ceiling
    if agent_lane is not None:
        _agent_lane = agent_lane
    if agent_skill_tags is not None:
        _agent_skill_tags = agent_skill_tags
    if max_dispatch_depth is not None:
        MAX_DISPATCH_DEPTH = max_dispatch_depth
    if council_max_default is not None:
        COUNCIL_MAX_DEFAULT = council_max_default
    if admit_enable is not None:
        ADMIT_ENABLE = admit_enable
    if route_on_card_skills is not None:
        ROUTE_ON_CARD_SKILLS = route_on_card_skills
    if db_create is not None:
        _db_create = db_create
    if db_post is not None:
        _db_post = db_post
    if db_fire is not None:
        _db_fire = db_fire

def _opted_out(c: dict) -> bool:
    """Explicit fan-out opt-out. The telemetry daemon-agent sets this: it ignores
    the prompt and always returns a system digest, so it would flood synthesis."""
    return c.get("fanout") is False or \
        str(c.get("fanout", "")).lower() in {"false", "no", "0"}

def _eligible_candidates(primary_name: str, live_agents: Optional[set],
                         include_research: bool) -> list:
    out = []
    for name, cfg in _AGENT_REGISTRY.items():
        if name == primary_name or _opted_out(cfg):
            continue
        if live_agents is not None and name not in live_agents:   # OUTAGE prune
            continue
        if not include_research and cfg.get("research_only"):
            continue
        out.append((name, cfg))
    return out

def _council_fallback(primary_name: str, candidates: list, want: int) -> list:
    primary_lane = _lane_sem_key(_AGENT_REGISTRY.get(primary_name) or {})
    pool = sorted(candidates, key=lambda nc: (
        0 if _lane_sem_key(nc[1]) != primary_lane else 1, nc[0]))
    keep = set(_dedup_pool_by_target([n for n, _c in pool]))
    pool = [(n, c) for (n, c) in pool if n in keep]
    return pool if want <= 0 else pool[:want]

def _published_skill_lines(cfg: dict) -> list:
    out: list = []
    skills = cfg.get("card_skills")
    if not isinstance(skills, (list, tuple)):
        return out
    for s in skills:
        if not isinstance(s, dict):
            continue
        bits = []
        nm = str(s.get("name") or s.get("id") or "").strip()
        if nm:
            bits.append(nm)
        desc = str(s.get("description") or "").strip()
        if desc:
            bits.append(desc)
        tags = s.get("tags")
        if isinstance(tags, (list, tuple)):
            tg = ", ".join(str(t).strip() for t in tags if str(t).strip())
            if tg:
                bits.append(tg)
        if bits:
            out.append(": ".join(bits))
    return out

def _agent_card(name: str, cfg: dict) -> str:
    role = str(cfg.get("role") or cfg.get("job") or "").strip()
    strengths = cfg.get("strengths")
    if isinstance(strengths, (list, tuple)):
        strengths = ", ".join(str(s) for s in strengths)
    tags = ""
    try:
        tags = ", ".join(_agent_skill_tags(cfg) or [])
    except Exception:  # noqa: BLE001 -- card is best-effort
        pass
    parts = [p for p in (role, str(strengths or "").strip(), tags) if p]
    if ROUTE_ON_CARD_SKILLS:
        parts.extend(_published_skill_lines(cfg))
    return f"{name} -- {' | '.join(parts)}" if parts else name

def _emit_route_event(primary_name: str, secondaries: list) -> None:
    """Best-effort: record the fan-out routing DECISION in the event table when
    card-skills routing is active (FED-G7 / task_51). No-op when the feature is off or
    the DB writers are not injected (standalone import / unit tests) -- so the
    default byte-identical path writes nothing new."""
    if not ROUTE_ON_CARD_SKILLS or _db_create is None:
        return
    try:
        summary = (primary_name + " + " + ", ".join(secondaries)) if secondaries \
            else (primary_name + " (solo)")
        _db_fire(_db_post(_db_create("event", {
            "source": "mios-agent-pipe",
            "kind": "fanout_route",
            "severity": "info",
            "summary": summary[:120],
            "payload": {"primary": primary_name, "secondaries": secondaries,
                        "route_on_card_skills": True},
        }, now_fields=("ts",))))
    except Exception as e:  # noqa: BLE001 -- telemetry is best-effort; never block routing
        log.debug("fanout route-event emit failed: %s", e)

async def _model_select(corpus: str, candidates: list, want: int) -> Optional[list]:
    mode = str(_DISPATCH_CFG.get("fanout_select_mode", "model")).strip().lower()
    if mode != "model" or not candidates or not corpus.strip():
        return None
    names = [n for n, _c in candidates]
    cards = "\n".join(f"- {_agent_card(n, c)}" for n, c in candidates)
    sys_prompt = (
        "You choose which specialist helper agents (if any) should run CONCURRENTLY "
        "with the primary agent to improve THIS task's answer. You are given the task "
        "plan and the available agents with their declared capabilities. Pick ONLY "
        "agents whose declared capabilities are genuinely relevant to the task; pick "
        "none if no specialist adds value. Do not invent names. Respond with ONLY a "
        "JSON array of the chosen agent names (a subset of the listed names), e.g. "
        '["name-a","name-b"], or [] for none.')
    user = f"TASK PLAN:\n{corpus.strip()[:2000]}\n\nAVAILABLE AGENTS:\n{cards}\n\nChosen (JSON array):"
    timeout = float(_DISPATCH_CFG.get("fanout_select_timeout_s", 8) or 8)
    endpoint, selected_model = await _pick_inference_backend(
        _MICRO_ENDPOINT, _MICRO_MODEL, endpoint_env=("MIOS_MICRO_ENDPOINT",),
        model_env=("MIOS_MICRO_MODEL",))
    base = endpoint.rstrip("/")
    url = base + ("" if base.endswith("/chat/completions") else "/chat/completions")
    body = {
        "model": selected_model,
        "messages": [{"role": "system", "content": sys_prompt},
                     {"role": "user", "content": user}],
        "temperature": 0,
        "max_tokens": 120,
        "chat_template_kwargs": {"enable_thinking": False},
    }
    try:
        async with httpx.AsyncClient(timeout=timeout) as client:
            r = await client.post(url, json=body, headers=_inference_headers(endpoint))
        if r.status_code != 200:
            return None
        content = (((r.json().get("choices") or [{}])[0].get("message") or {})
                   .get("content") or "")
        picked = _loads_lenient(content)
        if isinstance(picked, dict):   # tolerate {"agents": [...]}
            picked = picked.get("agents") or picked.get("names") or []
        if not isinstance(picked, list):
            m = re.search(r"\[.*\]", content, re.DOTALL)
            if m:
                try:
                    picked = json.loads(m.group(0))
                except (ValueError, TypeError):
                    picked = None
        if not isinstance(picked, list):
            return None
        allow = set(names)
        chosen = []
        for x in picked:
            xn = str(x).strip()
            if xn in allow and xn not in chosen:
                chosen.append(xn)
        return chosen[:want] if want > 0 else chosen
    except Exception as e:  # noqa: BLE001 -- relevance is best-effort; degrade open
        log.debug("fanout model-select failed (-> council fallback): %s", e)
        return None

async def _pick_fanout_agents(primary_name: str,
                              refined: Optional[dict],
                              *, force_council: bool = False,
                              live_agents: Optional[set] = None,
                              include_research: bool = False) -> list:

    if _depth_exhausted():
        log.info("fanout: dispatch depth %d >= %d -> single-agent (degrade-closed)",
                 _dispatch_depth(), MAX_DISPATCH_DEPTH)
        return []

    candidates = _eligible_candidates(primary_name, live_agents, include_research)

    if force_council:
        primary_lane = _lane_sem_key(_AGENT_REGISTRY.get(primary_name) or {})
        return sorted(candidates, key=lambda nc: (
            0 if _lane_sem_key(nc[1]) != primary_lane else 1, nc[0]))

    if not _DISPATCH_CFG.get("enable") or _DISPATCH_CFG.get("fanout_max", 1) <= 1:
        return []
    want = _DISPATCH_CFG["fanout_max"] - 1

    if _DISPATCH_CFG.get("mode") == "council":
        sel = _council_fallback(primary_name, candidates, COUNCIL_MAX_DEFAULT)
        if ADMIT_ENABLE and COUNCIL_MAX_DEFAULT != 1 and _over_global_ceiling():
            _cmax = max(1, (COUNCIL_MAX_DEFAULT if COUNCIL_MAX_DEFAULT > 0
                            else len(sel)) // 2)
            sel = sel[:_cmax]
        return sel

    corpus = ""
    if isinstance(refined, dict):
        corpus = " ".join(str(refined.get(k, "")) for k in
                          ("intended_outcome", "refined_text", "target_agent"))
        for k in ("hint_tools", "hint_skills"):
            v = refined.get(k)
            if isinstance(v, list):
                corpus += " " + " ".join(str(x) for x in v)
    if not candidates or not corpus.strip():
        return []

    chosen_names = await _model_select(corpus, candidates, want)
    if chosen_names is None:
        sel = _council_fallback(primary_name, candidates, want)
        _emit_route_event(primary_name, [n for n, _c in sel])
        return sel
    by_name = dict(candidates)
    sel = [(n, by_name[n]) for n in chosen_names if n in by_name]
    _emit_route_event(primary_name, [n for n, _c in sel])
    return sel


# ── Client-tools mesh council (Open WebUI / tool-harness turns) ──────────────
# A tool-harness turn (Open WebUI posts its native tools) takes the client-tools
# passthrough, which bypassed BOTH the per-turn council and every Thinking emit:
# one model answered, the rest of the mesh sat idle and the Thinking pane stayed
# empty. This runs the SAME bounded council the native loop runs
# ([dispatch] council_default / council_max / council_review_timeout_s /
# council_review_max_tokens) across every live [nodes.*] inference endpoint --
# local lanes AND other Blades' tailnet nodes -- except the tool backend, streams
# each node's fragments as reasoning_content (the sse.py Thinking-pane contract),
# then streams the tool model's response live with the completed perspectives as
# untrusted advisory data. Dispatch rides streaming.call_agent_stream, so
# admission, priority and the per-endpoint / per-lane semaphores govern it.
_TC: dict = {"enabled": True, "live": None, "stream": None, "client": None,
             "tool_backend": None, "inner": None, "loop": None, "sse": None,
             "wrap": None, "inject_identity": None, "prune": None, "tool_ctx": None,
             "binding": None, "timeout_s": 8.0, "max_tokens": 96}

from mios_pipe.routing.fanout_guards import (  # noqa: E402 -- re-exported
    _TC_SYSTEM, _TC_FOLLOWUP_SYSTEM, _TC_IDENTITY_SCRUB,
    _tc_system_prompt, _tc_sanitize_identity, _tc_extract_user_texts,
    _tc_failed_calls, _tc_failed_calls_advisory, _tc_rewrite_tool_args,
    _TC_PRETURN_TOOLS, _tc_history, _tc_followup_history, _tc_advise, _tc_is_first_leg,
    _tc_failed_records, _tc_budget_failed_tools, _tc_filter_calls, _tc_final_request,
)


def configure_tools_council(**kw) -> None:
    """Inject the server-owned callables (no import cycle) and SSOT bounds."""
    for k, v in kw.items():
        if k in _TC and v is not None:
            _TC[k] = v


def _tc_ep_key(ep) -> str:
    return str(ep or "").strip().rstrip("/").removesuffix("/v1").lower()


def _tc_text_capable(cfg: dict) -> bool:
    # `kind` also describes transports (node/local-http), so only explicit
    # non-generative model kinds exclude a node from this text completion path.
    kind = str(cfg.get("model_kind") or cfg.get("kind") or "chat").strip().lower()
    return kind not in {"embedding", "embeddings", "embed", "asr", "stt", "tts",
                        "speech", "audio", "rerank", "reranker"}


def _tc_binding(cfg: dict) -> tuple[str, str]:
    if callable(_TC["binding"]):
        return _TC["binding"](cfg, None)
    return str(cfg.get("endpoint") or ""), str(cfg.get("model") or "")


def _tools_council_members(live: set, exclude_targets: set) -> list:
    """Live text models, deduplicated by resolved endpoint/model, within SSOT cap.
    Lane and endpoint semaphores still decide actual execution capacity; selection
    does not claim that a single-slot backend can compute two requests at once.
    """
    seen, out = set(), []
    for name in sorted(_AGENT_REGISTRY):
        cfg = _AGENT_REGISTRY.get(name)
        if (not str(name).startswith("node:") or not isinstance(cfg, dict)
                or name not in live or _opted_out(cfg) or cfg.get("enabled") is False
                or not _tc_text_capable(cfg)
                or not str(cfg.get("model") or "").strip()):
            continue
        ep, model = _tc_binding(cfg)
        key = (_tc_ep_key(ep), str(model or ""))
        if not key[0] or key in seen or key in exclude_targets or key[0] in exclude_targets:
            continue
        seen.add(key)
        out.append((name, {**cfg, "endpoint": ep, "model": model}))
    return out if COUNCIL_MAX_DEFAULT <= 0 else out[:COUNCIL_MAX_DEFAULT]


def _tc_label(name: str, cfg: dict) -> str:
    bits = [b for b in (str(cfg.get("blade") or "").strip(),
                        str(cfg.get("sub_lane") or cfg.get("lane") or "").strip(),
                        str(cfg.get("model") or "").strip()) if b]
    return f"{name.removeprefix('node:')} ({' · '.join(bits)})" if bits else name


async def tools_council(messages: list, emit=None, *, followup: bool = False,
                        include_gpu: bool = False, emit_node=None) -> list:
    """Run the bounded mesh council; `emit(text)` receives coherent Thinking live.
    When `include_gpu=True`, the live GPU node joins in parallel at t=0 so all
    hardware across every Blade runs concurrently. Returns [(node_name, perspective)]."""
    if not _TC["enabled"] or not all((_TC["live"], _TC["stream"], _TC["client"])):
        return []
    history = _tc_followup_history(messages) if followup else _tc_history(messages)
    if not history or history[-1]["role"] != "user":
        return []
    import asyncio
    _emit = emit if callable(emit) else (lambda _t: None)
    try:
        live = set(await _TC["live"]() or ())
        exclude = set()
        tb_ep = ""
        tb_model = ""
        if callable(_TC["tool_backend"]):
            _ep, tb_model = await _TC["tool_backend"]()
            tb_ep = _tc_ep_key(_ep)
            exclude.add((tb_ep, str(tb_model or "")))
    except Exception as e:  # noqa: BLE001 -- degrade-open: no council, turn proceeds
        log.warning("tools-council: membership unavailable: %s", type(e).__name__)
        return []
    members = _tools_council_members(live, exclude)
    if include_gpu and tb_ep:
        for gname in sorted(_AGENT_REGISTRY):
            gcfg = _AGENT_REGISTRY.get(gname)
            if (str(gname).startswith("node:") and isinstance(gcfg, dict)
                    and gname in live and not _opted_out(gcfg)
                    and gcfg.get("enabled") is not False
                    and _tc_text_capable(gcfg)
                    and str(gcfg.get("lane") or "").strip().lower() == "gpu"
                    and (_tc_ep_key(_tc_binding(gcfg)[0]), _tc_binding(gcfg)[1]) == (tb_ep, tb_model)
                    and str(gcfg.get("model") or "").strip()):
                ep, model = _tc_binding(gcfg)
                members = [(gname, {**gcfg, "endpoint": ep, "model": model})] + members
                if COUNCIL_MAX_DEFAULT > 0:
                    members = members[:COUNCIL_MAX_DEFAULT]
                break
    if not members:
        return []
    limit = max(1, int(_TC["max_tokens"]))
    _tc_sys = _tc_system_prompt(followup=followup)
    fail_adv = _tc_failed_calls_advisory(messages) if followup else None
    if fail_adv:
        _tc_sys = _tc_sys + " " + fail_adv
    timeout_s = max(0.5, float(_TC["timeout_s"]))
    labels = {n: _tc_label(n, c) for n, c in members}
    hdr = "Mesh council (tool/synthesis review)" if followup else "Mesh council"
    _emit(f"{hdr}: {len(members)} node(s) in parallel -- "
          + ", ".join(labels.values()) + "\n")
    q: "asyncio.Queue" = asyncio.Queue()
    client = await _TC["client"]()

    async def _run_member(name: str, cfg: dict, body: dict):
        try:
            return await _TC["stream"](
                name, cfg, body, {"Content-Type": "application/json"}, client, q, prefer_cpu=False)
        finally:
            q.put_nowait(("__DONE__", name, None))

    tasks = []
    for name, cfg in members:
        body = {"model": cfg.get("model"), "messages": [{"role": "system", "content": _tc_sys}]
                + history, "max_tokens": limit, "stream": True, "tool_choice": "none",
                "store": False, "chat_template_kwargs": dict(cfg.get("chat_template_kwargs") or {})}
        tasks.append(asyncio.create_task(_run_member(name, cfg, body)))
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout_s
    started: set = set()
    done_nodes: set = set()
    partial: dict = {}
    pending: dict = {}
    last_speaker: list = [None]
    active: list = [None]
    active_last_ts: list = [loop.time()]

    def _flush_node(n: str) -> None:
        chunks = pending.pop(n, None)
        if not chunks:
            return
        text = _tc_sanitize_identity("".join(chunks))
        if not text:
            return
        prefix = f"\n\n**{labels.get(n, n)}**\n" if last_speaker[0] != n else ""
        last_speaker[0] = n
        _emit(prefix + text)

    def _pick_next_speaker() -> None:
        # Drain any completed nodes as complete contiguous blocks first.
        for n in list(pending):
            if n in done_nodes:
                _flush_node(n)
        active[0] = next((n for n in pending if pending[n]), None)
        active_last_ts[0] = loop.time()
        if active[0] is not None:
            _flush_node(active[0])

    def _flush_all() -> None:
        if active[0] and active[0] in pending:
            _flush_node(active[0])
        for n in list(pending):
            _flush_node(n)

    def _consume(item) -> None:
        if not (isinstance(item, tuple) and len(item) == 3):
            return
        kind, name, frag = item
        if kind == "__DONE__":
            done_nodes.add(name)
            if active[0] == name or active[0] is None:
                _flush_node(name)
                _pick_next_speaker()
            return
        started.add(name)
        s_frag = str(frag)
        partial.setdefault(name, []).append(s_frag)
        if callable(emit_node):
            prefix = f"\n\n**{labels.get(name, name)}**\n" if name not in pending else ""
            pending.setdefault(name, [])
            emit_node(name, prefix + _tc_sanitize_identity(s_frag))
            return
        pending.setdefault(name, []).append(s_frag)
        if active[0] is None:
            active[0] = name
        if name == active[0]:
            active_last_ts[0] = loop.time()
            if "\n" in s_frag or sum(len(x) for x in pending[name]) >= 24:
                _flush_node(name)

    try:
        while True:
            remaining = deadline - loop.time()
            if remaining <= 0 or (all(t.done() for t in tasks) and q.empty()):
                break
            try:
                item = await asyncio.wait_for(q.get(), timeout=min(0.25, remaining))
            except (asyncio.TimeoutError, TimeoutError):
                if active[0] and (loop.time() - active_last_ts[0]) >= 1.5:
                    if any(n in done_nodes and pending.get(n) for n in pending):
                        _flush_node(active[0])
                        _pick_next_speaker()
                continue
            _consume(item)
    finally:
        for t in tasks:
            if not t.done():
                t.cancel()
        results = await asyncio.gather(*tasks, return_exceptions=True)
        while not q.empty():  # Retain deltas already received at the deadline/cancellation edge.
            _consume(q.get_nowait())
        _flush_all()
    out = [(n, _tc_sanitize_identity(t.strip())) for r in results if isinstance(r, tuple) and len(r) == 2
           for n, t in [r] if isinstance(t, str) and t.strip()]
    done = {n for n, _ in out}
    for i, (n, _c) in enumerate(members):
        result = results[i]
        if isinstance(result, asyncio.CancelledError):
            status = "cancelled at the council deadline"
        elif isinstance(result, BaseException):
            status = f"failed ({type(result).__name__})"
        else:
            status = "unavailable or empty"
        text = _tc_sanitize_identity("".join(partial.get(n, ())).strip())
        if n not in done and text:
            out.append((n, text + f" [partial: {status}]"))
        elif n not in done:
            out.append((n, f"[council status: {status}; no model text received]"))
        if callable(emit_node):
            state = "returned" if n in done else status
            emit_node(n, f"\n[council status: {state}]\n")
    answered = done | started
    silent = [labels[n] for n, _ in members if n not in answered]
    if silent:
        _emit(f"\n\n_No reply within {timeout_s:g}s: {', '.join(silent)}_")
    log.info("tools-council: %d/%d node(s) contributed (%d complete) in <=%.1fs",
             len(out), len(members), len(done), timeout_s)
    return out


def _tc_applies(body: dict) -> bool:
    if not _TC["enabled"] or not _TC["loop"]:
        return False
    if str(body.get("tool_choice") or "").strip().lower() == "none":
        return False
    if any(isinstance(t, dict) and t.get("type") in ("namespace", "custom")
           for t in body.get("tools") or []):
        return False
    return _tc_is_first_leg(body.get("messages") or [])


async def _tc_stream_backend(body: dict, chat_id: str, model: str):
    """Stream the tool backend's SSE chunks live, rewriting model -> requested model."""
    url, mdl = await _TC["tool_backend"]()
    from mios_pipe.routing.chat_history import _cap_tool_outputs
    from mios_pipe.routing.vision_context import (
        effective_tool_ctx, probe_backend_ctx, record_backend_ctx, parse_ctx_overflow_error,
    )
    policy_body = _tc_budget_failed_tools(dict(body))
    req = dict(policy_body)
    if isinstance(req.get("messages"), list):
        req["messages"] = _cap_tool_outputs(req["messages"])
    req["model"] = mdl
    req["stream"] = True
    req.setdefault("parallel_tool_calls", False)
    req.setdefault("chat_template_kwargs", {})
    for _k in ("mios_flags", "_allow_write", "num_ctx"):
        req.pop(_k, None)
    if callable(_TC["inject_identity"]):
        req["messages"] = _TC["inject_identity"](list(req.get("messages") or []))
    client = await _TC["client"]()
    max_ctx = _TC["tool_ctx"]() if callable(_TC["tool_ctx"]) else 32768
    try:
        max_ctx = await probe_backend_ctx(url, client)
    except Exception:  # noqa: BLE001
        max_ctx = effective_tool_ctx(url)
    if callable(_TC["prune"]):
        try:
            req = _TC["prune"](req, max_ctx=max_ctx)
        except Exception as _e:  # noqa: BLE001
            log.warning("tools-council stream prune failed: %s", _e)

    overflow_retried = False
    final_retry = False
    for _attempt in range(3):  # one context repair and one tool-free final attempt
        blocked_call = False
        emitted_calls = 0
        async with client.stream(
                "POST", f"{url}/chat/completions",
                content=json.dumps(req).encode("utf-8"),
                headers={"content-type": "application/json"}) as resp:
            if resp.status_code == 400 and not overflow_retried and callable(_TC["prune"]):
                err_txt = (await resp.aread()).decode("utf-8", errors="replace")
                ov = parse_ctx_overflow_error(err_txt)
                if ov is not None:
                    req_tok, srv_ctx = ov
                    record_backend_ctx(url, srv_ctx)
                    extra = max(1024, req_tok - srv_ctx + 1536)
                    log.warning("tools-council stream overflow (%d > %d); re-pruning (+%d) & retrying",
                                req_tok, srv_ctx, extra)
                    req = _TC["prune"](req, max_ctx=srv_ctx, extra_overhead=extra)
                    overflow_retried = True
                    continue
                raise RuntimeError(f"tool backend HTTP 400: {err_txt[:160]}")
            if resp.status_code != 200:
                raise RuntimeError(f"tool backend HTTP {resp.status_code}")
            user_texts = _tc_extract_user_texts(body.get("messages") or [])
            tc_buf: dict = {}

            def _flush_tc_buf() -> list[bytes]:
                nonlocal blocked_call, emitted_calls
                out_b: list[bytes] = []
                for idx in sorted(tc_buf):
                    st = tc_buf[idx]
                    args_s = _tc_rewrite_tool_args(st["name"], "".join(st["args"]), user_texts)
                    call = {"id": st["id"], "type": "function",
                            "function": {"name": st["name"], "arguments": args_s}}
                    kept, blocked = _tc_filter_calls([call], policy_body)
                    blocked_call = blocked_call or blocked
                    if not kept:
                        continue
                    ev_tc = {
                        "id": chat_id, "object": "chat.completion.chunk",
                        "created": st["created"], "model": model,
                        "choices": [{"index": 0, "delta": {"tool_calls": [{
                            "index": emitted_calls, "id": st["id"], "type": "function",
                            "function": {"name": st["name"], "arguments": args_s},
                        }]}, "finish_reason": None}],
                    }
                    out_b.append(("data: " + json.dumps(ev_tc) + "\n\n").encode("utf-8"))
                    emitted_calls += 1
                tc_buf.clear()
                return out_b

            async for line in resp.aiter_lines():
                if not line or not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    for b_tc in _flush_tc_buf():
                        yield b_tc
                    break
                try:
                    # SSE frames are protocol JSON, not malformed model prose.
                    # The prose salvager lifts nested fields to the root and
                    # could leak a buffered/blocked call outside `choices`.
                    ev = json.loads(data)
                    if not isinstance(ev, dict):
                        continue
                    ev["id"] = chat_id
                    ev["model"] = model
                    ch = (ev.get("choices") or [{}])[0]
                    delta = ch.get("delta") if isinstance(ch, dict) else None
                    tcs = delta.get("tool_calls") if isinstance(delta, dict) else None
                    if isinstance(tcs, list) and tcs:
                        for tc in tcs:
                            if not isinstance(tc, dict):
                                continue
                            idx = int(tc.get("index", 0) or 0)
                            fn = tc.get("function") or {}
                            st = tc_buf.setdefault(idx, {
                                "id": tc.get("id") or f"call_{chat_id}_{idx}",
                                "name": "", "args": [],
                                "created": ev.get("created") or 0,
                            })
                            if tc.get("id"):
                                st["id"] = tc["id"]
                            if fn.get("name"):
                                st["name"] += str(fn["name"])
                            if fn.get("arguments"):
                                st["args"].append(str(fn["arguments"]))
                        if ch.get("finish_reason"):
                            for b_tc in _flush_tc_buf():
                                yield b_tc
                            ev["choices"] = [{"index": 0, "delta": {},
                                              "finish_reason": ch["finish_reason"]}]
                            if not blocked_call or emitted_calls:
                                yield ("data: " + json.dumps(ev) + "\n\n").encode("utf-8")
                        continue
                    if tc_buf and isinstance(ch, dict) and ch.get("finish_reason"):
                        for b_tc in _flush_tc_buf():
                            yield b_tc
                    if blocked_call and not emitted_calls and ch.get("finish_reason"):
                        continue
                    yield ("data: " + json.dumps(ev) + "\n\n").encode("utf-8")
                except Exception:  # noqa: BLE001
                    continue
            for b_tc in _flush_tc_buf():
                yield b_tc
        if blocked_call and not emitted_calls:
            if final_retry:
                notice = _tc_guard_notice()
                yield ("data: " + json.dumps({"id": chat_id, "model": model,
                    "object": "chat.completion.chunk", "choices": [{"index": 0,
                    "delta": {"content": notice["content"]}, "finish_reason": "stop"}]}) + "\n\n").encode()
            else:
                policy_body = _tc_final_request(policy_body)
                req = _tc_final_request(req)
                final_retry = True
                if callable(_TC["prune"]):
                    req = _TC["prune"](req, max_ctx=max_ctx)
                continue
        yield b"data: [DONE]\n\n"
        return
    raise RuntimeError("tool backend exhausted bounded context/final retries")


def _tc_guard_notice() -> dict:
    return {"role": "assistant", "content":
            "The model could not finish this request without repeating an unavailable "
            "tool call. The repeated call was blocked before execution."}


async def _tc_guarded_complete(body: dict, names: set, chat_id: str) -> dict:
    policy_body = _tc_budget_failed_tools(body)
    for _attempt in range(2):
        message = await _TC["loop"](policy_body, names, chat_id)
        calls = message.get("tool_calls") or []
        kept, blocked = _tc_filter_calls(calls, policy_body)
        if not blocked:
            return message
        if kept:
            return {**message, "tool_calls": kept}
        policy_body = _tc_final_request(policy_body)
    return _tc_guard_notice()


async def tools_council_complete(body: dict, streaming: bool, chat_id: str, model: str):
    """Council-first wrapper around the client-tools completion (see block comment)."""
    inner = _TC["inner"]
    first_leg = _tc_applies(body)
    # Full tool harnesses (e.g. Open WebUI) execute their own tools, so leg 2 can also
    # stream live tokens + a brief Thinking line instead of buffering 50s in silence.
    tools_list = body.get("tools") or []
    can_stream_backend = callable(_TC["tool_backend"]) and callable(_TC["client"])
    is_harness = len(tools_list) >= 16 and can_stream_backend
    is_stream_followup = (not first_leg and streaming and _TC["enabled"] and can_stream_backend
                          and bool(tools_list)
                          and str(body.get("tool_choice") or "").strip().lower() != "none")
    failed_followup = bool(_tc_failed_records(body.get("messages") or []))
    if not first_leg and not is_stream_followup and not failed_followup:
        return await inner(body, streaming, chat_id, model)
    import asyncio
    import time as _time
    from fastapi.responses import JSONResponse, StreamingResponse
    names = set()
    for _t in tools_list:
        if isinstance(_t, dict):
            names.add((_t.get("function") or {}).get("name") or _t.get("name"))

    def _ids(msg: dict) -> dict:
        for i, tc in enumerate(msg.get("tool_calls") or []):
            if isinstance(tc, dict) and not tc.get("id"):
                tc["id"] = f"call_{chat_id}_{i}"
        return msg

    if not streaming:
        trace: list = []
        try:
            notes = await tools_council(body.get("messages") or [], trace.append, followup=not first_leg)
            msg = _ids(await _tc_guarded_complete(_tc_advise(body, notes), names, chat_id))
        except Exception as e:  # noqa: BLE001 -- degrade-open to the stock path
            log.warning("tools-council (json) failed (%s) -> stock client-tools", e)
            if failed_followup:
                return JSONResponse(content=_TC["wrap"](_tc_guard_notice(), chat_id, model))
            return await inner(body, streaming, chat_id, model)
        if trace:
            msg = {**msg, "reasoning_content": "".join(trace)}
        return JSONResponse(content=_TC["wrap"](msg, chat_id, model))

    base = {"id": chat_id, "object": "chat.completion.chunk",
            "created": int(_time.time()), "model": model}

    def _chunk(delta: dict, node=None) -> bytes:
        return ("data: " + json.dumps({**base, "model": node or model, "choices": [
            {"index": 0, "delta": delta, "finish_reason": None}]}) + "\n\n").encode("utf-8")

    async def _gen():
        yield _chunk({"role": "assistant"})
        notes: list = []
        q: "asyncio.Queue" = asyncio.Queue()
        task = asyncio.create_task(tools_council(
            body.get("messages") or [], lambda t: q.put_nowait((None, t)),
            followup=(not first_leg), include_gpu=True,
            emit_node=lambda n, t: q.put_nowait((n, t))))
        try:
            while not (task.done() and q.empty()):
                try:
                    node, text = await asyncio.wait_for(q.get(), timeout=0.25)
                except (asyncio.TimeoutError, TimeoutError):
                    continue
                if text:
                    yield _chunk({"reasoning_content": text, "reasoning": text}, node)
        finally:
            if not task.done():
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
        try:
            notes = task.result()
        except Exception as e:  # noqa: BLE001
            log.warning("tools-council stream failed: %s", e)
            notes = []
        if notes:
            _synth = ("\n\nSynthesizing with the tool model...\n" if first_leg
                      else "\n\nContinuing synthesis with the tool model...\n")
            yield _chunk({"reasoning_content": _synth, "reasoning": _synth})
        elif not first_leg:
            yield _chunk({"reasoning_content": "Synthesizing answer from tool results...\n",
                          "reasoning": "Synthesizing answer from tool results...\n"})
        advised = _tc_advise(body, notes)
        if is_harness or is_stream_followup:
            backend_started = False
            try:
                async for b in _tc_stream_backend(advised, chat_id, model):
                    backend_started = True
                    yield b
                return
            except Exception as e:  # noqa: BLE001 -- replay only before any backend output
                log.warning("tools-council live stream failed (%s)", e)
                if backend_started:
                    # A caller may already have received a valid tool call. A
                    # fresh completion could repeat it, so do not replay a turn
                    # whose stream has already become visible.
                    yield _chunk({"content": "\nThe model stream ended before this turn completed."})
                    yield ("data: " + json.dumps({**base, "choices": [
                        {"index": 0, "delta": {}, "finish_reason": "stop"}]}) + "\n\n").encode()
                    yield b"data: [DONE]\n\n"
                    return
        try:
            msg = _ids(await _tc_guarded_complete(advised, names, chat_id))
        except Exception as e:  # noqa: BLE001 -- headers are sent; finish the stream cleanly
            log.warning("tools-council tool loop failed: %s", e)
            msg = {"role": "assistant", "content":
                   "The tool model could not complete this turn; please ask again."}
        first = True
        async for b in _TC["sse"](msg, chat_id, model):
            if first:            # the role chunk was already sent above
                first = False
                continue
            yield b

    return StreamingResponse(_gen(), media_type="text/event-stream")
