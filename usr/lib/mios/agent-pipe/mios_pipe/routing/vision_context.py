# AI-hint: Client-tools CONTEXT BUDGET -- tiered pruning that fits a caller's messages + tools[] into the tool backend's window (stale results, prior-turn tool collapse, compaction, schema budget, live n_ctx probe, truncation) -- plus the vision lane's HTML media-URL resolver, both split out of vision.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, usr/lib/mios/agent-pipe/mios_pipe/context/compact.py, usr/lib/mios/agent-pipe/test_mios_vision.py, tests/test_adversarial_gateway_stress.py
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import json
import logging
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import re
from typing import Optional

import mios_tokenize  # WS-A5 tokenizer seam -- token estimate for the ctx clamp

log = logging.getLogger("mios-agent-pipe")

_ELIDED_TOOL_RESULT = "[tool result elided to fit context budget]"
_ELIDED_IMAGE = "[image omitted to fit context budget]"
_TRUNC_MARKER = "\n[...truncated to fit context budget...]"
_DEFAULT_TOOL_CTX = 32768
_BACKEND_CTX_CACHE: dict[str, int] = {}
_CTX_OVERFLOW_RE = re.compile(
    r"request\s*\(\s*(\d+)\s*tokens?\s*\)\s*exceeds\s*(?:the\s*)?available\s*context\s*size\s*\(\s*(\d+)\s*tokens?\s*\)",
    re.I,
)
_CTX_LIMIT_RE = re.compile(
    r"(?:maximum\s*context\s*length\s*is|context\s*(?:size|window|length)\s*(?:is|of|:)?)\s*(\d+)\s*tokens?",
    re.I,
)


def _norm_url(url: str) -> str:
    return str(url or "").strip().rstrip("/").lower()


def record_backend_ctx(url: str, n_ctx: int) -> None:
    """Cache the observed n_ctx of a tool backend URL so future turns prune accurately."""
    key = _norm_url(url)
    try:
        val = int(n_ctx)
    except (TypeError, ValueError):
        return
    if key and val >= 2048:
        prev = _BACKEND_CTX_CACHE.get(key)
        if prev != val:
            log.info("context budget: recorded live backend n_ctx=%d for %s", val, key)
        _BACKEND_CTX_CACHE[key] = val


def parse_ctx_overflow_error(text: str) -> tuple[int, int] | None:
    """Extract (request_tokens, max_ctx) from a backend context-overflow HTTP 400 body."""
    s = str(text or "")
    m = _CTX_OVERFLOW_RE.search(s)
    if m:
        return int(m.group(1)), int(m.group(2))
    m2 = _CTX_LIMIT_RE.search(s)
    if m2:
        lim = int(m2.group(1))
        return lim + 1024, lim
    return None


def _tool_ctx() -> int:
    """Context window for the client-tools lane (env MIOS_AGENT_PIPE_TOOL_CTX).
    An unparsable or non-positive value falls back to the default instead of
    raising out of the degrade path."""
    try:
        val = int(env_str("MIOS_AGENT_PIPE_TOOL_CTX", "") or _DEFAULT_TOOL_CTX)
        return val if val > 0 else _DEFAULT_TOOL_CTX
    except (TypeError, ValueError):
        return _DEFAULT_TOOL_CTX


def _ssot_tool_ctx() -> int | None:
    """Read layered SSOT [llamacpp].heavy_context and [memory].n_ctx (>= 16384)."""
    cands: list[int] = []
    mem_env = env_str("MIOS_MEMORY_N_CTX", "")
    if mem_env:
        try:
            v = int(mem_env)
            if v >= 8192:
                cands.append(v)
        except (TypeError, ValueError):
            pass
    try:
        from mios_config import _toml_section
        lcfg = _toml_section("llamacpp") or {}
        hc = int(lcfg.get("heavy_context") or 0)
        if 4096 <= hc <= 65536:
            cands.append(hc)
        mcfg = _toml_section("memory") or {}
        mc = int(mcfg.get("n_ctx") or 0)
        if mc >= 16384:
            cands.append(mc)
    except Exception:  # noqa: BLE001 -- degrade-open
        pass
    return min(cands) if cands else None


def effective_tool_ctx(url: str = "") -> int:
    """Actual n_ctx to target for `url`: honors explicit env, live probed backend
    `meta.n_ctx`, layered SSOT `[llamacpp].heavy_context`/`[memory].n_ctx`, then default."""
    key = _norm_url(url)
    cached = _BACKEND_CTX_CACHE.get(key) if key else None
    if env_str("MIOS_AGENT_PIPE_TOOL_CTX"):
        base = _tool_ctx()
        return min(base, cached) if (cached and cached >= 2048) else base
    if cached and cached >= 2048:
        return cached
    ssot = _ssot_tool_ctx()
    if ssot and ssot >= 2048:
        return ssot
    return _tool_ctx()


async def probe_backend_ctx(url: str, client=None) -> int:
    """Query `{url}/models` once per backend URL to learn its exact `meta.n_ctx`."""
    key = _norm_url(url)
    if not key:
        return _tool_ctx()
    if key in _BACKEND_CTX_CACHE:
        return effective_tool_ctx(url)
    if client is None or ".invalid" in key or not hasattr(client, "get"):
        return effective_tool_ctx(url)
    try:
        r = await client.get(f"{url.rstrip('/')}/models", timeout=2.0)
        if r.status_code == 200:
            data = (r.json() or {}).get("data") or []
            for item in data:
                if not isinstance(item, dict):
                    continue
                meta = item.get("meta") if isinstance(item.get("meta"), dict) else {}
                ctx = meta.get("n_ctx") or item.get("context_length") or item.get("context_window")
                if ctx:
                    record_backend_ctx(url, int(ctx))
                    break
    except Exception:  # noqa: BLE001 -- best-effort probe only
        pass
    return effective_tool_ctx(url)


def _call_ids(msg) -> list:
    if not isinstance(msg, dict) or msg.get("role") != "assistant":
        return []
    return [c.get("id") for c in (msg.get("tool_calls") or [])
            if isinstance(c, dict) and c.get("id")]


def _repair_message_shape(messages: list) -> list:
    """Restore an OpenAI-valid sequence after messages were dropped.

    * every assistant tool_call keeps a matching tool result (unanswered calls
      are removed from the assistant message);
    * every tool result answers a tool_call of the nearest preceding assistant
      turn (orphans are dropped);
    * the first non-system turn is a user turn;
    * consecutive plain user/assistant turns are merged so roles alternate.
    """
    msgs = [m for m in messages if isinstance(m, dict)]
    answered = {m.get("tool_call_id") for m in msgs if m.get("role") == "tool"}
    fixed: list = []
    open_ids: set = set()
    for m in msgs:
        role = m.get("role")
        if role == "assistant" and m.get("tool_calls"):
            calls = [c for c in m["tool_calls"]
                     if isinstance(c, dict) and c.get("id") in answered]
            m = {**m}
            if calls:
                m["tool_calls"] = calls
            else:
                m.pop("tool_calls", None)
                if not m.get("content"):
                    open_ids = set()
                    continue
            open_ids = {c.get("id") for c in calls}
        elif role == "tool":
            if m.get("tool_call_id") not in open_ids:
                continue
        elif role in ("user", "system", "developer"):
            open_ids = set()
        fixed.append(m)
    head = [m for m in fixed if m.get("role") in ("system", "developer")]
    body = [m for m in fixed if m.get("role") not in ("system", "developer")]
    while body and body[0].get("role") != "user":
        body.pop(0)
    merged: list = []
    for m in body:
        prev = merged[-1] if merged else None
        plain = m.get("role") in ("user", "assistant") and not m.get("tool_calls")
        if (prev is not None and plain and prev.get("role") == m.get("role")
                and not prev.get("tool_calls")):
            a, b = prev.get("content"), m.get("content")
            if isinstance(a, list) or isinstance(b, list):
                la = a if isinstance(a, list) else ([{"type": "text", "text": a}] if a else [])
                lb = b if isinstance(b, list) else ([{"type": "text", "text": b}] if b else [])
                merged[-1] = {**prev, "content": la + lb}
            else:
                merged[-1] = {**prev, "content": "\n\n".join(x for x in (a, b) if x)}
            continue
        merged.append(m)
    return head + merged


def _collapse_prior_tool_turns(messages: list) -> list:
    """Collapse intermediate assistant tool_calls + tool outputs from PRIOR user
    turns (strictly before the latest user message) so multi-step tool loops from
    earlier turns do not accumulate and overflow n_ctx on later turns."""
    last_user = max((i for i, m in enumerate(messages)
                     if isinstance(m, dict) and m.get("role") == "user"), default=-1)
    if last_user <= 0:
        return messages
    prior = messages[:last_user]
    current = messages[last_user:]
    out: list = []
    pending_tools: list[str] = []
    for m in prior:
        if not isinstance(m, dict):
            continue
        role = m.get("role")
        if role == "assistant" and m.get("tool_calls"):
            for tc in m.get("tool_calls") or []:
                if isinstance(tc, dict):
                    fn = (tc.get("function") or {}).get("name") or tc.get("name") or ""
                    if fn and fn not in pending_tools:
                        pending_tools.append(str(fn))
            prose = str(m.get("content") or "").strip()
            if prose:
                out.append({"role": "assistant", "content": prose})
            continue
        if role in ("tool", "function"):
            tname = str(m.get("name") or "").strip()
            if tname and tname not in pending_tools:
                pending_tools.append(tname)
            continue
        if pending_tools and role == "assistant":
            tag = f"[Prior tools used: {', '.join(pending_tools[:6])}]\n"
            pending_tools.clear()
            c = m.get("content")
            if isinstance(c, str):
                m = {**m, "content": tag + c}
        elif pending_tools and role == "user":
            out.append({"role": "assistant", "content": f"[Tools executed: {', '.join(pending_tools[:6])}]"})
            pending_tools.clear()
        out.append(m)
    if pending_tools:
        out.append({"role": "assistant", "content": f"[Tools executed: {', '.join(pending_tools[:6])}]"})
    return _repair_message_shape(out + current)


def _drop_stale_tool_results(messages: list, ttl_turns: int = 1) -> list:
    """Elide tool results older than ttl_turns assistant turns.

    The result message is kept with placeholder content so every assistant
    tool_call still has its answer (dropping it would make the request invalid).
    """
    out = []
    assistant_count = 0
    for msg in reversed(messages):
        if isinstance(msg, dict):
            role = msg.get("role")
            if role == "assistant":
                assistant_count += 1
            if role in ("tool", "function") and assistant_count > ttl_turns:
                msg = {**msg, "content": _ELIDED_TOOL_RESULT}
        out.append(msg)
    return list(reversed(out))


def _content_tokens(content) -> int:
    if isinstance(content, list):
        total = 0
        for part in content:
            if isinstance(part, dict) and part.get("type") == "text":
                total += mios_tokenize.count_text(str(part.get("text") or ""))
            elif isinstance(part, dict):
                total += mios_tokenize.count_text(json.dumps(part))
        return total
    return mios_tokenize.count_text(str(content or ""))


def _truncate_text(text: str, max_tok: int) -> str:
    if mios_tokenize.count_text(text) <= max_tok:
        return text
    keep = max(10, max_tok - mios_tokenize.count_text(_TRUNC_MARKER))
    return mios_tokenize.truncate_to_tokens(text, keep) + _TRUNC_MARKER


def _truncate_content(content, max_tok: int):
    """Truncate content to about max_tok tokens, preserving its type.

    Strings are cut with a marker. OpenAI content-part lists stay lists: image
    parts become a text placeholder, then the largest text parts are cut.
    """
    if not isinstance(content, list):
        return _truncate_text(str(content or ""), max_tok)
    parts = []
    for part in content:
        if isinstance(part, dict) and part.get("type") not in (None, "text"):
            parts.append({"type": "text", "text": _ELIDED_IMAGE})
        elif isinstance(part, dict):
            parts.append(dict(part))
    while _content_tokens(parts) > max_tok:
        texts = [(mios_tokenize.count_text(str(p.get("text") or "")), i)
                 for i, p in enumerate(parts) if p.get("type") == "text"]
        if not texts:
            break
        tok, idx = max(texts)
        excess = _content_tokens(parts) - max_tok
        if tok <= 20:
            break
        parts[idx] = {**parts[idx],
                      "text": _truncate_text(str(parts[idx].get("text") or ""), max(10, tok - excess))}
        if mios_tokenize.count_text(str(parts[idx]["text"])) >= tok:
            break
    return parts


def _compact_tool_schema(tool: dict) -> dict:
    """Shrink a tool definition without changing its call signature: trim the
    function description and drop nested property descriptions/examples."""
    if not isinstance(tool, dict):
        return tool

    def _strip(node):
        if isinstance(node, dict):
            return {k: _strip(v) for k, v in node.items()
                    if k not in ("description", "examples", "example", "title")}
        if isinstance(node, list):
            return [_strip(v) for v in node]
        return node

    out = dict(tool)
    fn = dict(out.get("function") or {})
    if fn:
        if fn.get("description"):
            fn["description"] = _truncate_text(str(fn["description"]), 48)
        if isinstance(fn.get("parameters"), dict):
            fn["parameters"] = _strip(fn["parameters"])
        out["function"] = fn
    return out


def _tool_name(tool) -> str:
    if not isinstance(tool, dict):
        return ""
    return str((tool.get("function") or {}).get("name") or tool.get("name") or "")


def _forced_tool_name(tool_choice) -> str:
    if isinstance(tool_choice, dict):
        return str((tool_choice.get("function") or {}).get("name") or tool_choice.get("name") or "")
    return ""


def _budget_tools(tools: list, budget: int, forced: str) -> list:
    """Keep tools in caller order (forced tool first) while they fit `budget`."""
    ordered = sorted(tools, key=lambda t: 0 if forced and _tool_name(t) == forced else 1)
    kept, used = [], 0
    for t in ordered:
        cost = mios_tokenize.count_messages([], tools=[t])
        if kept and used + cost > budget and _tool_name(t) != forced:
            continue
        kept.append(t)
        used += cost
    return kept


def _estimate_request_tokens(messages: list, tools: list | None, extra_overhead: int = 0) -> int:
    """Conservative prompt token estimate accounting for tool_calls JSON,
    per-message chat template framing, and Jinja tool-schema expansion."""
    msg_tok = mios_tokenize.count_messages(messages, tools=None)
    tool_tok = mios_tokenize.count_messages([], tools=tools) if tools else 0
    # Chat-template tool definitions expand ~15% beyond compact JSON.
    jinja_tool_tok = int(tool_tok * 1.15) if tool_tok else 0
    frame_tok = len(messages) * 6 if messages else 0
    return msg_tok + jinja_tool_tok + frame_tok + max(0, int(extra_overhead or 0))


def _prune_request_to_context_budget(
    req: dict,
    max_ctx: int = _DEFAULT_TOOL_CTX,
    *,
    extra_overhead: int = 0,
) -> dict:
    """Principled multi-tier request pruning before backend dispatch so the
    payload fits the backend context instead of failing with HTTP 400.

    Strictly enforces: estimated_prompt_tokens + max_tokens <= max_ctx - 1024
    (with safe fallback only for tiny synthetic contexts).

    Tiers (each runs only while still over budget):
      1. tool_choice 'none' -> drop tools and tool_choice.
      2. Cap oversized individual tool outputs + proactive lossless schema
         compaction when verbose tool schemas consume >35% of max_ctx.
      3. Collapse intermediate tool traces from earlier user turns.
      4. Elide stale within-turn tool results (placeholder keeps tool_call pairing).
      5. Compact middle turns via plan_compaction, then repair the sequence.
      6. Budget tool definitions: compact schemas, then keep tools in caller
         order (forced tool always kept) within half the budget.
      7. Truncate each oversized message (content-part aware).
      8. Iteratively truncate the largest message (non-system first, oldest first).
    Finally repair the sequence and clamp max_tokens strictly within n_ctx - 1024.
    """
    from mios_pipe.routing.chat_history import _cap_tool_outputs

    req = dict(req)
    messages = [m for m in list(req.get("messages") or []) if isinstance(m, dict)]
    tools = [t for t in (req.get("tools") or []) if isinstance(t, dict)] \
        if isinstance(req.get("tools"), list) else None

    if str(req.get("tool_choice") or "").strip().lower() == "none":
        req.pop("tools", None)
        req.pop("tool_choice", None)
        tools = None

    def _est(msgs, tls):
        return _estimate_request_tokens(msgs, tls, extra_overhead=extra_overhead)

    req_mt_in = int(req.get("max_tokens") or 0)
    reply_reserve = min(max(1024, req_mt_in if req_mt_in > 0 else 1024), max(1024, max_ctx // 8))
    target = max(1024, max_ctx - 1024 - reply_reserve)

    # Proactive: cap huge individual tool dumps and losslessly compact bloated schemas
    # when tool definitions alone exceed 35% of max_ctx (reclaims 5k-8k tokens on Turn 1).
    messages = _cap_tool_outputs(messages, max_chars=6000)
    if tools and mios_tokenize.count_messages([], tools=tools) > int(max_ctx * 0.35):
        tools = [_compact_tool_schema(t) for t in tools]

    in_tokens = _est(messages, tools)

    # Proactively collapse stale prior-turn tool traces once context is >65% full
    # or when completed earlier turns accumulated >=3 tool messages.
    _last_u = max((i for i, m in enumerate(messages) if m.get("role") == "user"), default=-1)
    _prior_tools = sum(1 for m in messages[:_last_u] if m.get("role") in ("tool", "function")) if _last_u > 0 else 0
    if in_tokens > int(target * 0.65) or _prior_tools >= 3:
        messages = _collapse_prior_tool_turns(messages)
        in_tokens = _est(messages, tools)

    if in_tokens > target:
        messages = _drop_stale_tool_results(messages, ttl_turns=1)
        messages = _cap_tool_outputs(messages, max_chars=3000)
        in_tokens = _est(messages, tools)

    if in_tokens > target:
        from mios_pipe.context.compact import plan_compaction
        tools_tok = _est([], tools) if tools else 0
        plan = plan_compaction(messages, budget=max(512, target - tools_tok),
                               keep_recent=4, keep_system=True)
        if plan.needed and plan.to_keep:
            messages = _repair_message_shape(plan.to_keep)
            in_tokens = _est(messages, tools)

    if in_tokens > target and tools:
        tool_budget = target // 2
        if _est([], tools) > tool_budget:
            tools = [_compact_tool_schema(t) for t in tools]
        if _est([], tools) > tool_budget:
            before = len(tools)
            tools = _budget_tools(tools, tool_budget, _forced_tool_name(req.get("tool_choice")))
            log.warning("context budget: kept %d of %d caller tools", len(tools), before)
        in_tokens = _est(messages, tools)

    if in_tokens > target:
        avail = max(256, target - (_est([], tools) if tools else 0))
        messages = [{**m, "content": _truncate_content(m.get("content"), avail)}
                    if m.get("content") and _content_tokens(m.get("content")) > avail else m
                    for m in messages]
        in_tokens = _est(messages, tools)

    last_user_idx = max((i for i, m in enumerate(messages) if m.get("role") == "user"), default=-1)
    for _ in range(64):
        if in_tokens <= target or not messages:
            break
        # Prefer trimming older non-system messages before touching latest user or system prompt.
        cands = [(_content_tokens(m.get("content")), i) for i, m in enumerate(messages)
                 if m.get("role") not in ("system", "developer") and i != last_user_idx and m.get("content")]
        if not cands or max(cands)[0] < 50:
            cands = [(_content_tokens(m.get("content")), i) for i, m in enumerate(messages)
                     if m.get("role") not in ("system", "developer") and m.get("content")]
        if not cands or max(cands)[0] < 50:
            cands = [(_content_tokens(m.get("content")), i)
                     for i, m in enumerate(messages) if m.get("content")]
        if not cands:
            break
        tok, idx = max(cands)
        if tok <= 25:
            break
        excess = in_tokens - target + 64
        messages[idx] = {**messages[idx],
                         "content": _truncate_content(messages[idx]["content"], max(25, tok - excess))}
        new_tokens = _est(messages, tools)
        if new_tokens >= in_tokens:
            break
        in_tokens = new_tokens

    messages = _repair_message_shape(messages)
    req["messages"] = messages
    if tools is not None:
        if tools:
            req["tools"] = tools
        else:
            req.pop("tools", None)
            req.pop("tool_choice", None)
    in_tokens = _est(messages, tools)

    cap = max_ctx - in_tokens - 1024
    if cap < 64:
        cap = max(64, max_ctx - in_tokens - 256)
        log.warning("context budget: prompt ~%d leaves %d tokens of %d", in_tokens, cap, max_ctx)
    if req_mt_in <= 0 or req_mt_in > cap:
        req["max_tokens"] = cap
    return req


def _resolve_media_url_from_html(html: str) -> Optional[str]:
    """Resolve a media-asset URL from a page's HTML metadata -- GENERIC (JSON-LD
    contentUrl, og:image, og:video, twitter:image), no site-specific keyword, so it
    works for Tenor/Imgur/etc. First hit wins (operator rule: no hardcoded domains)."""
    m = re.search(r'"contentUrl"\s*:\s*"([^"]+\.(?:gif|mp4|webp|png|jpe?g)[^"]*)"',
                  html or "", re.I)
    if m:
        try:
            return m.group(1).encode().decode("unicode_escape")
        except Exception:  # noqa: BLE001
            return m.group(1)
    for _prop in ("og:image", "og:video:secure_url", "og:video", "twitter:image"):
        m = re.search(r'<meta[^>]+(?:property|name)=["\']' + re.escape(_prop)
                      + r'["\'][^>]+content=["\']([^"\']+)["\']', html or "", re.I)
        if m:
            return m.group(1)
    return None
