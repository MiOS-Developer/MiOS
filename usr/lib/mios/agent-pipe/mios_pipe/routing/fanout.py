# AI-hint: Council/swarm fan-out SELECTION (refactor R3 wave; de-hardcoded per operator "the scoring IS a hardcode in and of itself").
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import mios_lanes_resolver as _lanes
from mios_lanes_resolver import _pick_inference_backend, _inference_headers

import json
import asyncio
import inspect
import uuid
import logging
import re
from contextlib import aclosing
from typing import Optional

import httpx

from mios_pipe.routing.sse import (ParticipantStream, ChatStreamError, emit_stream_event,
    drain_stream_task, collect_chat_stream, _sse_participant, _sse_chunk,
    visible_thinking_payload, target_thinking_config, bounded_response_body)
from mios_pipe.routing.participant_display import label

from mios_config import _MICRO_MODEL, _MICRO_ENDPOINT, _DISPATCH_TOML, _cfg_num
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
# each node's fragments as reasoning_content (the sse.py Thinking-pane contract)
# while the tool model's response streams live (mesh_answer.with_mesh). Dispatch rides streaming.call_agent_stream, so
# admission, priority and the per-endpoint / per-lane semaphores govern it.
_TC: dict = {"enabled": True, "live": None, "stream": None, "client": None,
             "tool_backend": None, "inner": None, "loop": None, "sse": None,
             "wrap": None, "inject_identity": None, "prune": None, "tool_ctx": None,
             "binding": None, "timeout_s": 8.0, "settle_s": 1.0, "max_tokens": 96, "thinking_max_tokens": 0, "read_tools": None,
             "record_contributions": None,
             "quiet_s": 0.0, "talk_max_s": 0.0,
             "beside": True}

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
    # 127.0.0.1 and localhost are one lane: the answer's lane must never also be asked to think along.
    return str(ep or "").strip().rstrip("/").removesuffix("/v1").lower().replace("://127.0.0.1", "://localhost")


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


def _tc_read_tools() -> list:
    """The read-only tools every thinking lane may call ([dispatch].council_tools); none when off."""
    source = _TC.get("read_tools")
    if not callable(source):
        return []
    try:
        return [tool for tool in (source() or []) if isinstance(tool, dict)]
    except Exception as e:  # noqa: BLE001 -- degrade-open: the lanes think without tools
        log.warning("tools-council: read tools unavailable: %s", type(e).__name__)
        return []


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


async def council_lanes(writer=None) -> list:
    """Every live lane of every machine, except the one that writes the answer.

    `writer` is (endpoint, model) of the lane that writes it when the caller already chose one: a lane with one
    slot that also thinks along keeps the answer waiting behind its own thinking."""
    if not _TC["enabled"] or not _TC["live"]:
        return []
    live, exclude, endpoint = set(await _TC["live"]() or ()), set(), ""
    if writer:
        endpoint = str(writer[0] or "")
        exclude.update({(_tc_ep_key(endpoint), str(writer[1] or "")), _tc_ep_key(endpoint)})
    elif callable(_TC["tool_backend"]):
        endpoint, model = await _TC["tool_backend"]()
        exclude.add((_tc_ep_key(endpoint), str(model or "")))
    members = _tools_council_members(live, exclude)
    if _TC["beside"]:
        return members

    # The processor that writes the answer, or feeds the card that does, has no time for a second thought.
    def machine(address):
        row = next((cfg for cfg in _AGENT_REGISTRY.values() if isinstance(cfg, dict)
                    and cfg.get("blade") and _tc_ep_key(cfg.get("endpoint")) == _tc_ep_key(address)), {})
        return row.get("blade") if _lanes._is_remote_endpoint(address) else "localhost"

    return [(name, cfg) for name, cfg in members
            if cfg.get("lane") not in ("cpu", "igpu") or machine(cfg["endpoint"]) != machine(endpoint)]


async def tools_council(messages: list, emit=None, *, followup: bool = False,
                        emit_node=None, emit_event=None, turn_id="", caller_template=None,
                        answered=None, writer=None) -> list:
    options = dict(followup=followup, emit_node=emit_node, writer=writer,
        emit_event=emit_event, turn_id=turn_id, caller_template=caller_template, answered=answered)
    if emit_event is None:
        return await _tools_council(messages, emit, **options)
    # One budget for the whole council, measured from here: the members' own deadline. The council then
    # closes every member (done, or error with its reason) itself; this outer guard allows that closing
    # [dispatch].council_settle_s more and only fires when a stopped output sink keeps it from finishing.
    # A member that is still talking may go on to [dispatch].council_talk_max_s; the guard allows that too.
    budget = max(0.5, float(_TC["timeout_s"]))
    talk = max(budget, float(_TC["talk_max_s"]))
    now = asyncio.get_running_loop().time()
    state = {"deadline": now + budget, "talk_end": now + talk}
    deadline = asyncio.timeout(talk + max(0.0, float(_TC["settle_s"])))
    try:
        async with deadline:
            return await _tools_council(messages, emit, _state=state, **options)
    except TimeoutError:
        if not deadline.expired():
            raise
        return state.get("completed", [])


async def _tools_council(messages: list, emit=None, *, followup: bool = False,
                        emit_node=None, emit_event=None, turn_id="", caller_template=None,
                        answered=None, _state=None, writer=None) -> list:
    """Run the bounded mesh council; `emit(text)` receives coherent Thinking live.
    Returns [(node_name, perspective)]."""
    if not _TC["enabled"] or not all((_TC["live"], _TC["stream"], _TC["client"])):
        return []
    history = _tc_followup_history(messages) if followup else _tc_history(messages)
    if not history or history[-1]["role"] != "user":
        return []
    import asyncio
    _emit = emit if callable(emit) else (lambda _t: None)
    try:
        members = await council_lanes(writer)
    except Exception as e:  # noqa: BLE001 -- degrade-open: no council, turn proceeds
        log.warning("tools-council: membership unavailable: %s", type(e).__name__)
        return []
    if not members:
        return []
    limit = max(1, int(_TC["max_tokens"]))
    _tc_sys = _tc_system_prompt(followup=followup)
    fail_adv = _tc_failed_calls_advisory(messages) if followup else None
    if fail_adv:
        _tc_sys = _tc_sys + " " + fail_adv
    timeout_s = max(0.5, float(_TC["timeout_s"]))
    turn_id = turn_id or uuid.uuid4().hex
    participants = {n: ParticipantStream(turn_id, n, model=c["model"],
        lane=str(c.get("sub_lane") or c.get("lane") or "backend"), stage="council", endpoint=c["endpoint"])
        for n, c in members}
    labels = {n: label({**vars(p), **p.hardware}) for n, p in participants.items()}
    closed, started, partial, headings, heard = set(), set(), {}, set(), {}
    if emit_event is None:
        await emit_stream_event(_emit, f"Mesh council: {len(members)} node(s) in parallel -- "
                                + ", ".join(labels.values()) + "\n")
    q: "asyncio.Queue" = asyncio.Queue(maxsize=1)
    client = await _TC["client"]()

    async def _run_member(name: str, cfg: dict, body: dict):
        return await _TC["stream"](
            name, cfg, body, {"Content-Type": "application/json"}, client, q, prefer_cpu=False)

    async def _deliver(name, kind, *, text=None, model=None, error=None, finish_reason=None, buffered=False):
        if name in closed:
            return
        event = participants[name].event(kind, text=text, model=model,
                    error=error, finish_reason=finish_reason)
        if buffered:
            event["buffered"] = True
        await emit_stream_event(emit_event, event)
        if kind in ("done", "error"):
            closed.add(name)

    async def _consume(item):
        if not (isinstance(item, tuple) and len(item) == 3):
            return
        kind, name, value = item
        if name not in participants or kind not in ("SS", "SF", "SE"):
            return  # Generated progress is status, never model reasoning.
        value = value if isinstance(value, dict) else {"kind": "content", "text": str(value)}
        channel = value.get("kind")
        if name not in started:
            started.add(name)
            await _deliver(name, "start", model=value.get("model"))
        if kind == "SF" and channel in ("content", "reasoning"):
            text = value.get("text")
            if not isinstance(text, str) or not text:
                return
            heard[name] = asyncio.get_running_loop().time()
            # Only actual content may enter the later combined input. Reasoning
            # remains a visible attributed channel, never a fabricated answer.
            if channel == "content":
                partial.setdefault(name, []).append(text)
            await _deliver(name, channel, text=text, model=value.get("model"), buffered=value.get("buffered") is True)
            if emit_event is None:
                text = _tc_sanitize_identity(text)
                if callable(emit_node):
                    result = emit_node(name, text)
                    import inspect
                    if inspect.isawaitable(result):
                        await result
                else:
                    prefix = f"\n\n**{labels[name]}**\n" if name not in headings else ""
                    headings.add(name)
                    await emit_stream_event(_emit, prefix + text)
        elif kind == "SE":
            await _deliver(name, "error" if channel == "error" else "done",
                error=value.get("error") if channel == "error" else None,
                model=value.get("model"), finish_reason=value.get("finish_reason"))

    tasks = []
    read_tools = _tc_read_tools()
    for name, cfg in members:
        payload = {"model": cfg.get("model"), "messages": [{"role": "system", "content": _tc_sys}]
                + history, "max_tokens": limit, "stream": True, "tool_choice": "none",
                "store": False, "chat_template_kwargs": dict(cfg.get("chat_template_kwargs") or {})}
        if read_tools:
            # Every lane may look things up; only the lane that writes the answer may change anything.
            payload.update(tools=read_tools, tool_choice="auto", _keep_thinking=True)
        if emit_event is not None:
            payload = visible_thinking_payload(payload, model_config=cfg, caller_template=caller_template)
        if (payload.get("chat_template_kwargs") or {}).get("enable_thinking") is not False:
            # Thinking counts against max_tokens: without room of its own it stops mid-thought.
            payload["max_tokens"] = limit + max(0, int(_TC["thinking_max_tokens"]))
        tasks.append(asyncio.create_task(_run_member(name, cfg, payload)))
    loop = asyncio.get_running_loop()
    deadline = (_state or {}).get("deadline") or loop.time() + timeout_s
    talk_end = (_state or {}).get("talk_end") or loop.time() + max(timeout_s, float(_TC["talk_max_s"]))
    quiet_s = max(0.0, float(_TC["quiet_s"]))
    try:
        while True:
            if answered is not None and answered.is_set():
                # The answer is complete: the others may finish a thought, nobody waits for more.
                deadline, answered = min(deadline, loop.time() + float(_TC["settle_s"])), None
            now = loop.time()
            remaining = deadline - now
            if all(t.done() for t in tasks) and q.empty():
                break
            if remaining <= 0:
                # A member that is still talking is never cut off mid-thought; a silent one closes now.
                talking = {n for n in participants if n not in closed and now - heard.get(n, float("-inf")) < quiet_s}
                if not talking or now >= talk_end:
                    break
                for (n, _c), t in zip(members, tasks):
                    if n not in talking and not t.done():
                        t.cancel()
                remaining = min(quiet_s, talk_end - now)
            try:
                item = await asyncio.wait_for(q.get(), timeout=min(0.02, remaining))
            except (asyncio.TimeoutError, TimeoutError):
                continue
            await _consume(item)
    finally:
        # No sentinel writes: a disconnect must reap producers even when their
        # bounded output queue is full. Shared client/foreign tasks stay owned.
        for task in tasks:
            if not task.done():
                task.cancel()
        results = await asyncio.gather(*tasks, return_exceptions=True)
        if _state is not None:
            # Retain genuinely completed findings when a stopped output sink
            # consumes the remaining budget. No late callback or partial success.
            _state["completed"] = [(r[0], _tc_sanitize_identity(r[1].strip())) for r in results
                if isinstance(r, tuple) and len(r)==2 and isinstance(r[1], str) and r[1].strip()]
    while not q.empty():
        await _consume(q.get_nowait())
    out, completed = [], []
    for (name, _cfg), result in zip(members, results):
        complete = isinstance(result, tuple) and len(result) == 2 and isinstance(result[1], str) and result[1].strip()
        if complete:
            text = _tc_sanitize_identity(result[1].strip())
            out.append((name, text))
            completed.append((name, text))
            await _deliver(name, "done", finish_reason="stop")
            status = "returned"
        else:
            status = ("cancelled at the council deadline" if isinstance(result, asyncio.CancelledError)
                      else f"failed ({type(result).__name__})" if isinstance(result, BaseException)
                      else "unavailable or empty")
            await _deliver(name, "error", error=("council_timeout" if isinstance(result, asyncio.CancelledError)
                                                else "council_failed"))
            text = _tc_sanitize_identity("".join(partial.get(name, ())).strip())
            out.append((name, text + f" [partial: {status}]" if text
                        else f"[council status: {status}; no model text received]"))
        if emit_event is None and callable(emit_node):
            result = emit_node(name, f"\n[council status: {status}]\n")
            if inspect.isawaitable(result):
                await result
    if completed and callable(_TC["record_contributions"]):
        try:
            recorded = _TC["record_contributions"](turn_id, completed)
            if inspect.isawaitable(recorded):
                await recorded
        except Exception as exc:  # noqa: BLE001 -- reputation cannot fail a completed answer
            log.warning("tools-council reputation update failed: %s", type(exc).__name__)
    silent = [labels[n] for n, _ in members if n not in started]
    if silent and emit_event is None:
        await emit_stream_event(_emit, f"\n\n_No reply within {timeout_s:g}s: {', '.join(silent)}_" )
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


# A tool backend that says no word this long after the question gives way to the next lane (as mesh_answer's lanes do).
TOOL_FIRST_WORD_S = _cfg_num(_DISPATCH_TOML, "MIOS_DISPATCH_ANSWER_FIRST_WORD_S", "answer_first_word_s", 90.0, cast=float)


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
    req = visible_thinking_payload(req, model_config=target_thinking_config(
        url, mdl, _AGENT_REGISTRY, _tc_binding))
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

    import asyncio

    class ContextOverflow(Exception):
        def __init__(self, sizes):
            self.sizes = sizes

    class NoFirstWord(Exception):
        pass

    overflow_retried = False
    final_retry = False
    tried = [(url, mdl)]
    for attempt in range(4):  # one context repair, one tool-free final attempt, one lane that gave way
        participant = ParticipantStream(chat_id, f"tool-model:{attempt}", model=mdl,
            lane="tool-backend", stage="final", endpoint=url)
        yield _sse_participant(participant.event("start"), chat_id=chat_id, model=model)
        q = asyncio.Queue(maxsize=1)

        async def check_http_error(response):
            if response.status_code == 400 and not overflow_retried and callable(_TC["prune"]):
                raw = (await bounded_response_body(response)).decode("utf-8", errors="replace")
                sizes = parse_ctx_overflow_error(raw)
                if sizes is not None:
                    raise ContextOverflow(sizes)

        task = asyncio.create_task(collect_chat_stream(client, f"{url}/chat/completions", req,
            headers={"content-type": "application/json"}, timeout=None, on_delta=q.put,
            on_http_error=check_http_error))
        asked_at, spoke = asyncio.get_running_loop().time(), False
        try:
            async for value in drain_stream_task(task, q):
                if value is None:
                    # A lane still reading a long tool prompt (a processor) says nothing: past the deadline it gives way.
                    if not spoke and asyncio.get_running_loop().time() - asked_at > TOOL_FIRST_WORD_S:
                        raise NoFirstWord()
                    yield b": keepalive\n\n"
                    continue
                spoke = True
                event = participant.event(value["kind"], text=value["text"], model=value.get("model"))
                if value.get("buffered"):
                    event["buffered"] = True
                if value["kind"] == "content":
                    yield _sse_chunk(value["text"], chat_id=chat_id, model=model, participant=event)
                else:
                    yield _sse_participant(event, chat_id=chat_id, model=model)
            result = task.result()
        except NoFirstWord:
            yield _sse_participant({**participant.event("error", error="no_first_word"), "retryable": True},
                                   chat_id=chat_id, model=model)
            alternative = await _lanes._pick_tool_backend_alternative(tried)
            if alternative is None:
                raise ChatStreamError("upstream_incomplete") from None
            log.warning("tool backend %s said no word in %g s: %s goes on", url, TOOL_FIRST_WORD_S, alternative[0])
            url, mdl = alternative
            tried.append(alternative)
            req["model"] = mdl
            try:
                max_ctx = await probe_backend_ctx(url, client)
            except Exception:  # noqa: BLE001
                max_ctx = effective_tool_ctx(url)
            if callable(_TC["prune"]):
                req = _TC["prune"](req, max_ctx=max_ctx)
            continue
        except ContextOverflow as error:
            yield _sse_participant({**participant.event("error", error="context_overflow"), "retryable": True}, chat_id=chat_id, model=model)
            req_tok, srv_ctx = error.sizes
            record_backend_ctx(url, srv_ctx)
            req = _TC["prune"](req, max_ctx=srv_ctx, extra_overhead=max(1024, req_tok - srv_ctx + 1536))
            overflow_retried = True
            continue
        except asyncio.CancelledError:
            raise
        except Exception:
            yield _sse_participant(participant.event("error", error="upstream_incomplete"), chat_id=chat_id, model=model)
            raise ChatStreamError("upstream_incomplete") from None
        finally:
            if not task.done():
                task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        choice = result["choices"][0]
        message = choice["message"]
        if not str(message.get("content") or "").strip() and not message.get("tool_calls"):
            yield _sse_participant(participant.event("error", error="empty_final"), chat_id=chat_id, model=model)
            raise ChatStreamError("empty_final")
        calls = []
        for call in message.get("tool_calls") or []:
            fn = call["function"]
            calls.append({**call, "function": {**fn, "arguments": _tc_rewrite_tool_args(
                fn["name"], fn["arguments"], _tc_extract_user_texts(body.get("messages") or []))}})
        kept, blocked = _tc_filter_calls(calls, policy_body)
        if blocked and not kept:
            yield _sse_participant({**participant.event("error", error="repeated_tool_blocked"), "retryable": True}, chat_id=chat_id, model=model)
            if not final_retry:
                policy_body = _tc_final_request(policy_body)
                req = _tc_final_request(req)
                final_retry = True
                if callable(_TC["prune"]):
                    req = _TC["prune"](req, max_ctx=max_ctx)
                continue
            yield _sse_chunk(_tc_guard_notice()["content"], chat_id=chat_id, model=model)
            finish = "stop"
        else:
            for index, call in enumerate(kept):
                # The frontend owns tool execution. Emit only a fully validated,
                # policy-checked call after genuine upstream acknowledgement.
                event = {"id": chat_id, "model": model, "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": {"tool_calls": [{**call, "index": index}]},
                                 "finish_reason": None}]}
                yield ("data: " + json.dumps(event) + "\n\n").encode()
            finish = "tool_calls" if kept else choice["finish_reason"]
            yield _sse_participant(participant.event("done", finish_reason=finish), chat_id=chat_id, model=model)
        yield _sse_chunk("", chat_id=chat_id, model=model, finish_reason=finish)
        yield b"data: [DONE]\n\n"
        return
    raise ChatStreamError("bounded_context_retries_exhausted")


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

    from mios_pipe.routing import mesh_answer
    messages = body.get("messages") or []
    body = _tc_advise(body)
    if not streaming:
        trace: list = []
        answered = asyncio.Event()
        others = asyncio.create_task(tools_council(messages, trace.append, followup=not first_leg, answered=answered))
        try:
            msg = _ids(await _tc_guarded_complete(body, names, chat_id))
            answered.set()
            if not msg.get("tool_calls"):
                await others
        except Exception as e:  # noqa: BLE001 -- degrade-open to the stock path
            log.warning("tools-council (json) failed (%s) -> stock client-tools", e)
            if failed_followup:
                return JSONResponse(content=_TC["wrap"](_tc_guard_notice(), chat_id, model))
            return await inner(body, streaming, chat_id, model)
        finally:
            others.cancel()
            await asyncio.gather(others, return_exceptions=True)
        if trace:
            msg = {**msg, "reasoning_content": "".join(trace)}
        return JSONResponse(content=_TC["wrap"](msg, chat_id, model))

    async def _answer():
        if is_harness or is_stream_followup:
            async with aclosing(_tc_stream_backend(body, chat_id, model)) as stream:
                async for b in stream:
                    yield b
            return
        try:
            msg = _ids(await _tc_guarded_complete(body, names, chat_id))
        except Exception as e:  # noqa: BLE001 -- headers are sent; finish the stream cleanly
            log.warning("tools-council tool loop failed: %s", e)
            msg = {"role": "assistant", "content":
                   "The tool model could not complete this turn; please ask again."}
        async for b in _TC["sse"](msg, chat_id, model):
            yield b

    async def _gen():
        yield ("data: " + json.dumps({"id": chat_id, "object": "chat.completion.chunk",
            "created": int(_time.time()), "model": model, "choices": [
                {"index": 0, "delta": {"role": "assistant"}, "finish_reason": None}]}) + "\n\n").encode("utf-8")
        try:
            async with aclosing(mesh_answer.with_mesh(
                    _answer(), messages, await _TC["client"](), chat_id=chat_id, model=model,
                    template=body.get("chat_template_kwargs"), followup=not first_leg)) as stream:
                async for b in stream:
                    yield b
        except Exception:  # No lost-response replay of a tool-capable request.
            yield ("data: " + json.dumps({"error": {"type": "upstream_error", "code": "incomplete_stream",
                "message": "The model stream ended before this turn completed."}}) + "\n\n").encode()
            yield b"data: [DONE]\n\n"

    return StreamingResponse(_gen(), media_type="text/event-stream")
