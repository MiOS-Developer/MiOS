# AI-hint: The primary OWUI entry point for the MiOS-Agent, managing the proxy-to-hermes stream, real-time event tailing from mios-hermes-tail, and wrapping ...
# AI-doc: usr/share/doc/mios/manual/owui.md
"""
title: MiOS AI
author: MiOS
version: 1.2.0
description: |
  Consolidated MiOS systems agent. The canonical user-facing entry
  point in OWUI. Owns two concerns end-to-end so they always fire
  regardless of OWUI's routing decisions (the global Filter chain
  can be bypassed when a Pipe takes over):

    1. PROXY -> prefilter -> hermes ([ports] prefilter/hermes).
       Streams SSE
       chunks back to the operator as fast as they arrive. Unbounded
       sock_read so long CPU-bound tool turns don't TransferEncoding-
       Error the response.

    2. LIVE EMITS. Polls /var/lib/mios/hermes-tail/latest.json (the
       root-tail bridge populated by mios-hermes-tail.service) on a
       background task while the stream is open, and pushes each
       new event through __event_emitter__ so the operator SEES
       "calling terminal: mios-find beamng" / "max retries hit" in
       real time -- not after the chat completes.

  BACKEND_URL resolves from MIOS_AI_ENDPOINT (Law 5), so it tracks
  [ports].agent_pipe. The container-internal address
  (host.containers.internal) was a leftover from the container-era
  Quadlet -- OWUI runs as a host process now, so it never resolved.
"""

from pydantic import BaseModel, Field
import json
import os
import re
import asyncio
import time
from typing import Any, AsyncGenerator, Awaitable, Callable, Optional

import aiohttp

HERMES_TAIL_PATH = "/var/lib/mios/hermes-tail/latest.json"
TAIL_POLL_INTERVAL_S = 0.4

_TAIL_ICONS = {
    "max_retries":    "❌",
    "invalid_tool":   "⚠️",
    "retry":          "↻",
    "delegate_spawn": "🚀",
    "synthesis":      "🔀",
    "subagent_done":  "✓",
    "tool_call":      "🛠️ ",
}

import base64 as _base64
import urllib.parse as _urlparse  # noqa: F401  (reserved for record-id quoting)

# Empty by DEFAULT. These rows (session / tool_call / event) are written by
# agent-pipe, which this pipe proxies through -- the copies below survived the
# extraction and addressed the DECOMMISSIONED datastore, so they were not
# "un-mirrored writes", they were writes to nothing. Set MIOS_DB_URL to
# re-enable them against a live legacy endpoint.
_DB_URL  = os.environ.get("MIOS_DB_URL", "")
_DB_USER = os.environ.get("MIOS_DB_USER", "root")
_DB_PASS = os.environ.get("MIOS_DB_PASS", "root")
_DB_NS   = os.environ.get("MIOS_DB_NS",   "mios")
_DB_DB   = os.environ.get("MIOS_DB_DB",   "mios")
_DB_AUTH = "Basic " + _base64.b64encode(f"{_DB_USER}:{_DB_PASS}".encode()).decode()
_DB_DOWN_UNTIL: float = 0.0

async def _db_post(sql: str, *, timeout: float = 3.0) -> Optional[list]:
    """Best-effort retired database write/query. Returns the parsed list of
    per-statement results, or None on any error. A 30s backoff after
    each failure prevents per-turn retry storms when the DB is down."""
    global _DB_DOWN_UNTIL
    if not _DB_URL:
        return None
    if not sql or not sql.strip():
        return None
    if time.time() < _DB_DOWN_UNTIL:
        return None
    body = (f"USE NS {_DB_NS} DB {_DB_DB}; " + sql).encode()
    try:
        async with aiohttp.ClientSession(
            timeout=aiohttp.ClientTimeout(total=timeout),
        ) as s:
            async with s.post(
                f"{_DB_URL}/sql",
                data=body,
                headers={
                    "Authorization": _DB_AUTH,
                    "Accept": "application/json",
                },
            ) as r:
                if r.status != 200:
                    _DB_DOWN_UNTIL = time.time() + 30
                    return None
                return await r.json()
    except Exception:
        _DB_DOWN_UNTIL = time.time() + 30
        return None

def _db_create(table: str, fields: dict, *,
               now_fields: tuple = (),
               extra: str = "") -> str:
    """Build a `CREATE <table> SET ... [<extra>];` statement.

    The retired database rejected plain ISO-Z strings for fields with TYPE
    datetime ("Expected datetime but found '...'"). The canonical
    pattern is `field = time::now()` literal. now_fields lists the
    keys to assign via time::now(); all OTHER keys go through
    json.dumps which yields valid legacy-dialect literals for strings, numbers,
    bools, arrays, and nested objects (JSON-object syntax IS
    the legacy object syntax).

    extra is appended verbatim after the SET list (e.g. "RETURN id")."""
    parts = [f"{k} = time::now()" for k in now_fields]
    for k, v in fields.items():
        if k in now_fields or v is None:
            continue
        parts.append(f"{k} = {json.dumps(v, default=str)}")
    sql = f"CREATE {table} SET " + ", ".join(parts)
    if extra:
        sql += " " + extra
    return sql + ";"

def _db_fire(coro: Awaitable) -> None:
    """Schedule a DB coroutine without blocking the caller. Silently
    no-ops outside an active event loop (callers may invoke from sync
    helpers; in those cases the write is simply dropped)."""
    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        return
    loop.create_task(coro)

_ENV_SENTINELS = frozenset({"", "unknown", "none", "null", "n/a", "undefined"})

def _env_ok(v) -> bool:
    """True when v is a REAL env value (non-empty, not an absent-value sentinel)."""
    s = str(v if v is not None else "").strip()
    return bool(s) and s.lower() not in _ENV_SENTINELS

class Pipe:
    class Valves(BaseModel):
        BACKEND_URL: str = Field(
            default_factory=lambda: os.environ.get(
                "MIOS_AI_ENDPOINT", "http://127.0.0.1:8700/v1"),
            description="OpenAI-compat backend = the standalone MiOS Agent Pipe service (NOT hermes directly). Resolved from MIOS_AI_ENDPOINT, the one front door every agent and tool targets (Law 5), so the port follows [ports].agent_pipe instead of being frozen here. The router/dispatch/writes chain is extracted out of this OWUI pipe class into a gateway-agnostic FastAPI service so Hermes Discord + future Slack/Telegram/MCP gateways get the same tool-understanding parity as OWUI; agent-pipe forwards to hermes-agent itself. The former default named a RETIRED port on host.containers.internal -- an address this file's own docstring already recorded as never resolving once OWUI became a host process -- so the canonical OWUI entry point could not reach agent-pipe at all.",
        )
        BACKEND_MODEL: str = Field(
            default="hermes-agent",
            description="Model name to pass upstream. Direct dispatch to hermes uses its native model id `hermes-agent`.",
        )
        BACKEND_KEY: str = Field(
            default_factory=lambda: os.environ.get("API_SERVER_KEY") or os.environ.get("OPENAI_API_KEY") or "",
            description="Bearer key for the backend. Defaults to API_SERVER_KEY / OPENAI_API_KEY from the OWUI container env.",
        )

        REFINE_MODEL: str = Field(
            default="qwen2.5-coder:7b",
            description="Small NON-THINKING CPU model used for refinement. qwen3.x family models all emit to message.thinking with empty message.content even with /nothink directive (modelfile-level thinking-mode override). qwen2.5-coder:7b is the available non-thinking model that produces content directly. ~4.7 GB on CPU; cold load 30-90s on WSL2 disk, warm calls 3-10s. Loaded once with keep_alive=-1.",
        )
        REFINE_ENDPOINT: str = Field(
            default_factory=lambda: (
                os.environ.get("MIOS_REFINE_ENDPOINT")
                or "http://127.0.0.1:" + os.environ.get("MIOS_PORTS_LLM_LIGHT", "8500")),
            description="Refine-call endpoint -- mios-llm-light (llama.cpp behind llama-swap), resolved from MIOS_REFINE_ENDPOINT or [ports].llm_light. Hits /api/chat (NOT /v1, which drops the options field). The former default froze :8450, which under the current port scheme is [ports].k3s_api -- a refine call would have gone to the Kubernetes API server -- on a host.containers.internal address that stopped resolving when OWUI became a host process.",
        )

        DISPLAY_NAME: str = Field(
            default="",
            description="Suffix appended to the FUNCTION row name in OWUI's model dropdown. Leave empty so the dropdown shows just the function title 'MiOS AI'.",
        )
        EMIT_STATUS: bool = Field(
            default=True,
            description="Emit status events (🧠 refine, 🧠 → hermes, 🛠️ tool, 🎨 polish, ✅). Symbol+term form, locale-neutral.",
        )
        EMIT_HERMES_TAIL: bool = Field(
            default=False,
            description="Live-poll /var/lib/mios/hermes-tail/latest.json and emit each new event during the stream. DEFAULT FALSE: agent-pipe is the canonical orchestrator now and forwards Hermes's own mios_status events via SSE (with humanistic labels). Setting true ALSO emits literal 'tool: terminal' / 'tool: kanban_block' labels from the hermes-tail file, which clutters the strip + duplicates events. Set true ONLY when running OWUI without agent-pipe in front.",
        )
        TIMEOUT_S: int = Field(
            default=0,
            description="Total HTTP timeout in seconds (0 = unbounded, recommended for CPU-bound tool turns).",
        )

        AGENT_THINKING_LABEL: str = Field(
            default="🧠 MiOS-Hermes",
            description="The <summary> rendered above the collapsed reasoning block. Per-agent label so the operator can tell which agent (hermes / opencode / etc.) produced the thinking. Kept short + symbol-led so it reads the same across operator locales (a global sweep removed hardcoded English).",
        )

    class UserValves(BaseModel):
        """PER-USER MiOS AI persona -- fully CUSTOMIZABLE IN OWUI (chat
        Controls > Valves, or per-user model settings). +
        'make the MiOS AI system prompt a user-defined persona with
        user-defined fields' + 'Persona should be customizable in OWUI'. Each
        field is a USER ENTRY; its `description` is the OPERATOR HINT shown in
        the OWUI Valves form, with examples of preferred values. These ride
        ALONGSIDE OWUI's environment variables ({{USER_NAME}}, locale, date)
        and the vendor system prompt -- they don't replace them. Every field is
        OPTIONAL; empty ones drop out, so there is NO hardcoded persona prose --
        only the user's own values are ever emitted, as a thin OpenAI-standard
        system block (see _compose_persona)."""
        enabled: bool = Field(
            default=True,
            description="Master switch for your persona. OFF = plain MiOS AI with environment grounding only (no persona block added).")
        persona_name: str = Field(
            default="",
            description="What the assistant calls ITSELF. Empty = 'MiOS AI'. Examples: Atlas, Jeeves, Friday.")
        address_as: str = Field(
            default="",
            description="What the assistant should call YOU. Empty = it uses no name. Put your own preferred first name, nickname, or title here.")
        tone: str = Field(
            default="",
            description="Voice / tone to adopt. Examples: concise, warm, formal, playful, dry, encouraging. Empty = neutral.")
        verbosity: str = Field(
            default="",
            description="Preferred answer length. One of: brief | balanced | detailed. Empty = the model decides per question.")
        formatting: str = Field(
            default="",
            description="Output style. Examples: markdown, plain text, bullet points, code-first, tables-ok. Empty = adapt to the content.")
        language: str = Field(
            default="",
            description="Preferred response language. Examples: English, Espanol, Francais, Nihongo. Empty = match the language you write in.")
        units: str = Field(
            default="auto",
            description="Units in answers: auto (follow your locale) | metric | imperial.")
        expertise: str = Field(
            default="",
            description="Explain at this level. One of: beginner | intermediate | expert. Empty = adapt to the question.")
        boundaries: str = Field(
            default="",
            description="Standing do's & don'ts. Examples: 'no emojis; always cite sources; never guess prices; ask before very long answers'. Empty = none.")
        custom_instructions: str = Field(
            default="",
            description="Any other standing instructions / preferences (plain text). Your words, used verbatim.")

    def __init__(self):
        self.valves = self.Valves()
        self.name = "MiOS AI"

    @staticmethod
    def _compose_persona(__user__: Optional[dict]) -> str:
        """Build a PER-USER persona system block from the operator's
        UserValves. Emits ONLY the operator's own field values (no hardcoded
        persona text); returns '' when nothing is set or the persona is
        disabled, so the vendor system prompt + OWUI env vars stand alone.
        Tolerates OWUI handing UserValves as a pydantic model OR a dict."""
        if not isinstance(__user__, dict):
            return ""
        v = __user__.get("valves")
        if v is None:
            return ""

        def _g(name, default=""):
            if isinstance(v, dict):
                return v.get(name, default)
            return getattr(v, name, default)

        if not _g("enabled", True):
            return ""
        name = str(_g("persona_name") or "").strip()
        address_as = str(_g("address_as") or "").strip()
        tone = str(_g("tone") or "").strip()
        verbosity = str(_g("verbosity") or "").strip()
        formatting = str(_g("formatting") or "").strip()
        language = str(_g("language") or "").strip()
        units = str(_g("units") or "auto").strip()
        expertise = str(_g("expertise") or "").strip()
        boundaries = str(_g("boundaries") or "").strip()
        custom = str(_g("custom_instructions") or "").strip()
        lines = []
        if name:
            lines.append(f"You are {name}.")
        if address_as:
            lines.append(f"Address the user as {address_as}.")
        if tone:
            lines.append(f"Tone: {tone}.")
        if verbosity:
            lines.append(f"Answer length: {verbosity}.")
        if formatting:
            lines.append(f"Formatting: {formatting}.")
        if language:
            lines.append(f"Always respond in {language}.")
        if units and units.lower() != "auto":
            lines.append(f"Units: {units}.")
        if expertise:
            lines.append(f"Explain at a {expertise} level.")
        if boundaries:
            lines.append(f"Boundaries: {boundaries}.")
        if custom:
            lines.append(custom)
        if not lines:
            return ""
        return "## OPERATOR PERSONA (user-set in OWUI)\n" + "\n".join(lines)

    @staticmethod
    def _collect_env_vars(__user__: Optional[dict],
                          __metadata__: Optional[dict],
                          body: Optional[dict] = None) -> dict:
        """Resolve THIS request's OWUI environment into a {{TOKEN}}: value map.

        Single source of truth shared by _resolve_env_vars (system-prompt
        substitution) and pipe() (structural forward to agent-pipe as
        metadata.variables). Channels, in priority order: the frontend-captured
        browser variables (metadata.variables AND body.variables -- locale /
        timezone / live geolocation); the OWUI-backend-substituted location
        recovered from the system-prompt TEXT (the channel that actually carries
        the iPhone app's live geo -- see step 1.5); the host clock for any
        CURRENT_* the browser omitted; then __user__ (name / email / persisted
        profile location). Absent-value sentinels are dropped (case-insensitive,
        shared with server _ENV_SENTINELS) so a missing fact never overrides a
        real value. 'OWUI provides entire environment details
        ... USE them' + 'iPhone OWUI shares location but MiOS said it
        had none -- OWUI exposes DOZENS of env details, MiOS AI uses them'."""
        import datetime as _dt
        sub: dict = {}
        if isinstance(__metadata__, dict):
            for _k, _v in (__metadata__.get("variables") or {}).items():
                if _env_ok(_v):
                    sub[str(_k)] = str(_v).strip()
        if isinstance(body, dict):
            for _k, _v in (body.get("variables") or {}).items():
                if _env_ok(_v):
                    sub.setdefault(str(_k), str(_v).strip())
        if "{{USER_LOCATION}}" not in sub and isinstance(body, dict):
            try:
                for _m in (body.get("messages") or []):
                    if not (isinstance(_m, dict) and _m.get("role") == "system"):
                        continue
                    _sys = _m.get("content")
                    if not isinstance(_sys, str) or not _sys:
                        continue
                    _mt = re.search(
                        r"location\s*(?:is|[:=])\s*(.+?)(?:\n|\.\s|\.$|$)",
                        _sys, re.I)
                    if _mt:
                        _rec = _mt.group(1).strip().rstrip(".").strip()
                        if ("{{" not in _rec and re.search(r"[0-9A-Za-z]", _rec)
                                and _env_ok(_rec)):
                            sub.setdefault("{{USER_LOCATION}}", _rec)
                            break
            except Exception:
                pass  # recovery is best-effort; never break the turn
        _now = _dt.datetime.now().astimezone()
        sub.setdefault("{{CURRENT_DATE}}", _now.strftime("%Y-%m-%d"))
        sub.setdefault("{{CURRENT_TIME}}", _now.strftime("%I:%M:%S %p"))
        sub.setdefault("{{CURRENT_DATETIME}}",
                       _now.strftime("%Y-%m-%d %I:%M:%S %p"))
        sub.setdefault("{{CURRENT_WEEKDAY}}", _now.strftime("%A"))
        _tz = _now.tzname() or ""
        if _tz:
            sub.setdefault("{{CURRENT_TIMEZONE}}", _tz)
        if isinstance(__user__, dict):
            _nm = str(__user__.get("name") or "").strip()
            if _env_ok(_nm):
                sub.setdefault("{{USER_NAME}}", _nm)
            _em = str(__user__.get("email") or "").strip()
            if _env_ok(_em):
                sub.setdefault("{{USER_EMAIL}}", _em)
            _info = __user__.get("info")
            if isinstance(_info, dict):
                _loc = str(_info.get("location") or "").strip()
                if _env_ok(_loc):
                    sub.setdefault("{{USER_LOCATION}}", _loc)
        return sub

    @staticmethod
    def _resolve_env_vars(text: str,
                          __user__: Optional[dict],
                          __metadata__: Optional[dict]) -> str:
        """Resolve any OWUI {{...}} template token that reached the pipe
        UNRESOLVED, then STRIP whatever is still unresolved so no literal
        {{VAR}} ever survives into the model's system prompt.

        OWUI substitutes most system-prompt vars server-side before the
        pipe runs (functions.apply_system_prompt_to_body). But
        {{USER_LANGUAGE}} and {{CURRENT_TIMEZONE}} are FRONTEND-only
        variables (verified in OWUI utils/task.py: prompt_template has no
        case for either) -- they resolve ONLY when the browser sent them
        in form_data['variables'], else they leak. Direct-API callers get
        no substitution at all. So we backfill from metadata.variables
        (authoritative for locale/timezone the browser captured), the host
        clock, and __user__, then strip the remainder..

        Note: this does NOT touch the reply-language -- that mirrors the
        operator's own input per the template. These values feed
        formatting/units + grounding only."""
        if not text or "{{" not in text:
            return text
        sub = Pipe._collect_env_vars(__user__, __metadata__)
        for _k, _v in sub.items():
            if _k in text:
                text = text.replace(_k, _v)
        text = re.sub(r"\{\{[^}]+\}\}", "", text)
        return text

    def pipes(self):
        return [{"id": "mios-agent", "name": self.valves.DISPLAY_NAME}]

    async def _emit(
        self,
        emitter: Optional[Callable[..., Awaitable[None]]],
        description: str,
        done: bool = False,
    ) -> None:
        if not (self.valves.EMIT_STATUS and emitter):
            return
        try:
            await emitter({
                "type": "status",
                "data": {"description": description, "done": done},
            })
        except Exception:
            pass

    async def _tail_watcher(
        self,
        emitter: Optional[Callable[..., Awaitable[None]]],
        stop: asyncio.Event,
    ) -> None:
        """Background task: poll hermes-tail JSON, emit new events as
        they arrive. Tracks last-seen event ts per-task so we never
        re-emit.

        Operator-flagged the trace showed `⚙️ hermes:
        tool: terminal` events BEFORE the pipe's `📡 prompt` marker,
        making it look like Hermes was running first. Root cause was
        last_ts=0.0 -- the first tick on every new chat turn replayed
        EVERY historical event in the rolling latest.json buffer
        (which carries the last several minutes of hermes activity).

        Fix: initialise last_ts to NOW so the watcher only emits
        events that land AFTER this chat turn dispatched. The
        historical buffer is preserved for satisfaction_loop /
        post-hoc audit, just not replayed in the user-facing
        status pill.
        """
        if not (self.valves.EMIT_HERMES_TAIL and emitter):
            return
        last_ts = time.time()
        while not stop.is_set():
            try:
                st = os.stat(HERMES_TAIL_PATH)
                if st.st_mtime > 0:
                    with open(HERMES_TAIL_PATH) as f:
                        payload = json.load(f)
                    for ev in payload.get("events", []):
                        ev_ts = ev.get("ts", 0)
                        if ev_ts > last_ts:
                            last_ts = ev_ts
                            kind = ev.get("kind", "")
                            detail = ev.get("detail", "")
                            icon = _TAIL_ICONS.get(kind, "·")
                            await self._emit(emitter, f"{icon} {detail}")
            except (OSError, json.JSONDecodeError):
                pass
            try:
                await asyncio.wait_for(stop.wait(), timeout=TAIL_POLL_INTERVAL_S)
            except asyncio.TimeoutError:
                continue

    async def _raw_passthrough(
        self,
        body: dict,
        emitter: Optional[Callable[..., Awaitable[None]]],
    ) -> AsyncGenerator[str, None]:
        """Stream the request straight through WITHOUT refinement,
        thinking-wrap, or polish. Used for OWUI's internal task-
        generation calls (title/tags/follow-up/autocomplete/etc.) that
        expect raw JSON or short labels back.

        Operator architecture "using hermes immediately
        and not using the MiOS-Agent CPU model(s) ... MiOS-Agent is
        the agents driving the operations and retrying the sub-agents
        (MiOS-Hermes, MiOS-OpenCode, etc-etc)". Routes task-gen to
        the CPU model directly (via mios-llm-light /v1/chat/completions, which is
        OpenAI-compat), not to Hermes. Hermes is the heavy
        orchestrator -- spinning it up for trivial title/tag
        generation wastes 30-90s of CPU + delegate-spawn overhead per
        call and was the source of the "hermes immediately" behavior
        the operator flagged."""
        body = dict(body)
        body["model"] = self.valves.REFINE_MODEL
        body["stream"] = True
        body.pop("tools", None)
        body.pop("tool_choice", None)
        body.setdefault("max_tokens", 220)

        headers = {"Content-Type": "application/json"}
        url = self.valves.REFINE_ENDPOINT.rstrip("/") + "/v1/chat/completions"
        timeout = aiohttp.ClientTimeout(total=90, sock_connect=15, sock_read=None)

        try:
            async with aiohttp.ClientSession(timeout=timeout) as session:
                async with session.post(url, headers=headers,
                                        data=json.dumps(body).encode()) as resp:
                    if resp.status != 200:
                        err = (await resp.text())[:200]
                        await self._emit(emitter,
                            f"❌ task-gen backend {resp.status}", done=True)
                        yield ""    # OWUI tolerates empty for task-gen
                        return
                    async for raw_line in resp.content:
                        line = raw_line.decode("utf-8", errors="ignore").strip()
                        if not line or not line.startswith("data:"):
                            continue
                        payload = line[5:].strip()
                        if payload == "[DONE]":
                            break
                        try:
                            chunk = json.loads(payload)
                        except json.JSONDecodeError:
                            continue
                        delta = ((chunk.get("choices") or [{}])[0]
                                 .get("delta") or {})
                        piece = delta.get("content") or ""
                        if piece:
                            yield piece
            await self._emit(emitter, "✅ task-gen", done=True)
        except asyncio.TimeoutError:
            await self._emit(emitter, "⏱️ task-gen timeout", done=True)
            yield ""
        except Exception as e:
            await self._emit(emitter,
                f"❌ task-gen {type(e).__name__}: {e}", done=True)
            yield ""

    async def _confirm_and_followup(self, raw_text, body, url, headers,
                                    __event_call__, __event_emitter__):
        """GLOBAL ASK-USER native prompt ("OWUI... handle asking with
        prompts" + "for questions and clarifications too, not just coderunning"): if the
        agent emitted a mios_proposed_action (run an action) or a mios_clarification (it
        needs a detail) and OWUI gave us __event_call__, render a NATIVE dialog -- a
        CONFIRMATION for the action (run it on OK) or an INPUT prompt for the question
        (continue with the typed answer). Degrade-open -> yields nothing (the streamed
        text + the text round-trip still work for clients without __event_call__)."""
        if not __event_call__:
            return

        def _extract(marker):
            try:
                i = raw_text.find('{"' + marker + '"')
                if i >= 0:
                    obj, _ = json.JSONDecoder().raw_decode(raw_text[i:])
                    return (obj or {}).get(marker)
            except Exception:
                return None
            return None

        async def _fu_stream(user_msg):
            """Re-request the SAME chat (stable chat_id in body.metadata) with `user_msg`
            appended, and stream the result content. The server's ask-to-run / continued
            turn does the rest."""
            _fu = dict(body)
            _fu["messages"] = list(body.get("messages") or []) + [
                {"role": "assistant", "content": str(raw_text)[:4000]},
                {"role": "user", "content": user_msg}]
            _fu["stream"] = True
            async with aiohttp.ClientSession() as _s:
                async with _s.post(url, headers=headers,
                                   data=json.dumps(_fu).encode()) as _r:
                    if _r.status != 200:
                        yield f"_⚠️ follow-up failed ({_r.status})_"
                        return
                    async for _ln in _r.content:
                        _l = _ln.decode("utf-8", "ignore").strip()
                        if not _l.startswith("data:"):
                            continue
                        _p = _l[5:].strip()
                        if _p == "[DONE]":
                            break
                        try:
                            _ch = json.loads(_p)
                        except Exception:
                            continue
                        _t = ((_ch.get("choices") or [{}])[0].get("delta") or {}).get("content") or ""
                        if _t:
                            yield _t

        pa = _extract("mios_proposed_action")
        if isinstance(pa, dict) and pa.get("tool"):
            try:
                ok = await __event_call__({
                    "type": "confirmation",
                    "data": {"title": "Run this action?",
                             "message": f"MiOS proposes running `{pa.get('tool')}`. "
                                        f"Approve to run it now, or cancel to skip."}})
            except Exception:
                return
            if ok is not True:                 # Cancel / timeout-dict / False
                yield "\n\n> ⏭️ _Action skipped — not approved._"
                try:
                    await self._emit(__event_emitter__, "⏭️ skipped", done=True)
                except Exception:
                    pass
                return
            yield "\n\n"
            try:
                async for _c in _fu_stream("yes"):
                    yield _c
                await self._emit(__event_emitter__, "✅ ran", done=True)
            except Exception as _e:
                yield f"\n\n_⚠️ approval follow-up error: {type(_e).__name__}_"
            return

        cq = _extract("mios_clarification")
        if isinstance(cq, dict) and str(cq.get("question") or "").strip():
            try:
                ans = await __event_call__({
                    "type": "input",
                    "data": {"title": "MiOS needs a detail",
                             "message": str(cq.get("question")).strip(),
                             "placeholder": "Type your answer…"}})
            except Exception:
                return
            if not isinstance(ans, str) or not ans.strip():
                yield "\n\n> ⏭️ _No answer provided._"
                try:
                    await self._emit(__event_emitter__, "⏭️ skipped", done=True)
                except Exception:
                    pass
                return
            yield "\n\n"
            try:
                async for _c in _fu_stream(ans.strip()):
                    yield _c
                await self._emit(__event_emitter__, "✅", done=True)
            except Exception as _e:
                yield f"\n\n_⚠️ clarification follow-up error: {type(_e).__name__}_"
            return

    async def pipe(
        self,
        body: dict,
        __user__: Optional[dict] = None,
        __event_emitter__: Optional[Callable[..., Awaitable[None]]] = None,
        __event_call__: Optional[Callable[..., Awaitable[Any]]] = None,
        __metadata__: Optional[dict] = None,
        __task__: Optional[str] = None,
        __tools__: Optional[list] = None,
        __files__: Optional[list] = None,
    ) -> AsyncGenerator[str, None]:
        task_kind = (__task__ or "").strip().lower()
        if not task_kind and isinstance(__metadata__, dict):
            task_kind = str(__metadata__.get("task") or "").strip().lower()
        is_task_gen = task_kind in {
            "title_generation", "tags_generation", "follow_up_generation",
            "autocomplete_generation", "query_generation", "image_prompt_generation",
            "moa_response_generation", "function_calling",
        }

        if is_task_gen:
            await self._emit(__event_emitter__,
                f"⚙️ task-gen ({task_kind})")
            async for chunk in self._raw_passthrough(body, __event_emitter__):
                yield chunk
            return

        try:
            _msgs0 = body.get("messages")
            if isinstance(_msgs0, list):
                for _m in _msgs0:
                    if (isinstance(_m, dict) and _m.get("role") == "system"
                            and isinstance(_m.get("content"), str)):
                        _m["content"] = self._resolve_env_vars(
                            _m["content"], __user__, __metadata__)
        except Exception:
            pass  # env resolution is best-effort; never break the turn

        try:
            _persona = self._compose_persona(__user__)
            if _persona:
                _msgs = body.get("messages")
                if isinstance(_msgs, list):
                    _i = 0
                    while (_i < len(_msgs) and isinstance(_msgs[_i], dict)
                           and _msgs[_i].get("role") == "system"):
                        _i += 1
                    _msgs.insert(_i, {"role": "system", "content": _persona})
                    body["messages"] = _msgs
        except Exception:
            pass  # persona is best-effort; never break the turn

        _chat_id = ""
        if isinstance(__metadata__, dict):
            _chat_id = str(__metadata__.get("chat_id") or "")
        self._session_id = None
        _sess_row = {
            "platform": "owui",
            "owui_chat_id": _chat_id or None,
            "model": self.valves.BACKEND_MODEL,
        }
        try:
            _resp = await _db_post(_db_create(
                "session", _sess_row,
                now_fields=("started_at",),
                extra="RETURN id",
            ))
            if isinstance(_resp, list) and _resp:
                last = _resp[-1] or {}
                rows = last.get("result") or []
                if isinstance(rows, list) and rows:
                    rid = rows[0].get("id")
                    if rid:
                        self._session_id = str(rid)
        except Exception:
            self._session_id = None

        body = dict(body)
        body["model"] = self.valves.BACKEND_MODEL
        body["stream"] = True
        _md = dict(body.get("metadata")) if isinstance(body.get("metadata"), dict) else {}
        if _chat_id:
            _md["chat_id"] = str(_chat_id)[:512]
        if isinstance(__metadata__, dict):
            for _mk in ("message_id", "session_id"):
                _mv = __metadata__.get(_mk)
                if _mv:
                    _md[_mk] = str(_mv)[:512]
        try:
            _env_vars = self._collect_env_vars(__user__, __metadata__, body)
            if _env_vars:
                _md["variables"] = {str(_k)[:64]: str(_v)[:512]
                                    for _k, _v in _env_vars.items()}
        except Exception:
            pass  # env forwarding is best-effort; never break the turn
        try:
            _md.setdefault("variables", {})["SURFACE"] = "owui"
        except Exception:
            pass
        if _md:
            body["metadata"] = _md

        messages = body.get("messages") or []
        _last_user_text = ""
        for i in range(len(messages) - 1, -1, -1):
            if isinstance(messages[i], dict) and messages[i].get("role") == "user":
                raw = messages[i].get("content") or ""
                if isinstance(raw, list):
                    for part in raw:
                        if isinstance(part, dict) and part.get("type") == "text":
                            raw = part.get("text", "")
                            break
                if isinstance(raw, str):
                    _last_user_text = raw
                break

        headers = {"Content-Type": "application/json"}
        if self.valves.BACKEND_KEY:
            headers["Authorization"] = f"Bearer {self.valves.BACKEND_KEY}"

        try:
            _owui_cid = str((__metadata__ or {}).get("chat_id") or "") if isinstance(__metadata__, dict) else ""
            if _owui_cid:
                _bm = body.get("metadata")
                if not isinstance(_bm, dict):
                    _bm = {}
                    body["metadata"] = _bm
                _bm.setdefault("chat_id", _owui_cid)
        except Exception:
            pass

        _dispatch_ts = time.time()

        total = None if self.valves.TIMEOUT_S <= 0 else self.valves.TIMEOUT_S
        timeout = aiohttp.ClientTimeout(total=total, sock_connect=15, sock_read=None)
        url = self.valves.BACKEND_URL.rstrip("/") + "/chat/completions"

        stop_tail = asyncio.Event()
        tail_task = asyncio.create_task(self._tail_watcher(__event_emitter__, stop_tail))

        raw_buffer = ""
        reasoning_buffer = ""
        _stream_error = False
        _aggregate_finish = None
        _tool_handoff = False
        _stream_bytes = 0
        _draft_open = False
        any_text = False
        _details_opened = False

        def _open_details_chunk() -> str:
            return (
                f"<details type=\"reasoning\" done=\"true\" "
                f"data-mios-agent=\"hermes\">\n"
                f"<summary>{self.valves.AGENT_THINKING_LABEL}</summary>\n\n"
            )

        _tail_seen = _dispatch_ts
        _reasoning_open = False
        _answer_started = False
        _think_open = False

        def _think_close() -> str:
            """Close the live <think> block exactly once; '' if not open."""
            nonlocal _think_open
            if _think_open:
                _think_open = False
                return "\n</think>\n\n"
            return ""

        def _poll_tail_lines() -> str:
            nonlocal _tail_seen
            picked: list = []
            try:
                with open(HERMES_TAIL_PATH) as _tf:
                    _tp = json.load(_tf)
            except (OSError, json.JSONDecodeError):
                return ""
            for _ev in _tp.get("events", []):
                _ets = _ev.get("ts", 0)
                if _ets > _tail_seen:
                    _tail_seen = _ets
                    _detail = str(_ev.get("detail", "")).strip()
                    if _detail:
                        _icon = _TAIL_ICONS.get(_ev.get("kind", ""), "·")
                        picked.append(f"{_icon} {_detail}")
            return "\n".join(picked)

        try:
            async with aiohttp.ClientSession(timeout=timeout) as session:
                async with session.post(url, headers=headers,
                                        data=json.dumps(body).encode()) as resp:
                    if resp.status != 200:
                        err = (await resp.text())[:300]
                        await self._emit(__event_emitter__,
                                         f"❌ backend {resp.status}: {err}",
                                         done=True)
                        yield f"backend error {resp.status}: {err}"
                        return

                    async for raw_line in resp.content:
                        _stream_bytes += len(raw_line)
                        if _stream_bytes > 8 * 1024 * 1024:
                            _stream_error = True
                            break
                        line = raw_line.decode("utf-8", errors="ignore").strip()
                        if not line or not line.startswith("data:"):
                            continue
                        payload_str = line[5:].strip()
                        if payload_str == "[DONE]":
                            break
                        try:
                            chunk = json.loads(payload_str)
                        except json.JSONDecodeError:
                            continue
                        if chunk.get("error"):
                            _stream_error = True
                            break
                        _mios_status = chunk.get("mios_status")
                        if isinstance(_mios_status, dict):
                            emoji = str(_mios_status.get("emoji", ""))
                            label = str(_mios_status.get("label", ""))
                            done  = bool(_mios_status.get("done", False))
                            description = (
                                f"{emoji} {label}".strip() if (emoji or label)
                                else ""
                            )
                            if description:
                                await self._emit(__event_emitter__,
                                                 description, done=done)
                        _sources = chunk.get("mios_sources")
                        if isinstance(_sources, list) and _sources:
                            documents = []
                            metadata = []
                            for src in _sources:
                                title = src.get("title", "") or src.get("url", "")
                                url = src.get("url", "")
                                documents.append(title)
                                metadata.append({
                                    "source": url,
                                    "name": title,
                                    "url": url
                                })
                            if __event_emitter__:
                                await __event_emitter__({
                                    "type": "source",
                                    "data": {
                                        "document": documents,
                                        "metadata": metadata
                                    }
                                })
                        choices = chunk.get("choices") or []
                        if not choices:
                            continue
                        choice = choices[0]
                        delta = choice.get("delta") or {}
                        if delta.get("tool_calls"):
                            _tool_handoff = True
                        if choice.get("finish_reason") is not None:
                            _aggregate_finish = choice["finish_reason"]
                        _rc = delta.get("reasoning_content") or delta.get("reasoning") or ""
                        if _rc:
                            _draft_open = False
                            if not _think_open:
                                _think_open = True
                                yield "<think>\n"
                            yield _rc
                            reasoning_buffer += _rc
                            any_text = True
                        text_piece = delta.get("content") or ""
                        if not text_piece:
                            continue
                        # This string-only Pipe cannot retract an emitted final
                        # answer. Show genuine provisional tokens as a labeled
                        # draft until the aggregate acknowledges completion.
                        if not _think_open:
                            _think_open = True
                            yield "<think>\n"
                        if not _draft_open:
                            _draft_open = True
                            yield "\n[Unconfirmed final draft] "
                        yield text_piece
                        any_text = True
                        raw_buffer += text_piece

            _close = _think_close()
            if _close:
                yield _close

            # Reasoning/advisory output never becomes a final answer, tool
            # result, polish input or stored follow-up. A visible partial answer
            # remains explicitly unfinished after a producer error or missing ack.
            if _tool_handoff and _aggregate_finish == "tool_calls" and not _stream_error:
                await self._emit(__event_emitter__, "🛠️ Tool handoff acknowledged; frontend tool handling is required", done=True)
                yield "\n\n_🛠️ Tool handoff acknowledged; this Pipe requires frontend tool handling._"
                return
            raw_text = raw_buffer.strip()
            if _stream_error or _aggregate_finish != "stop" or _tool_handoff or not raw_text:
                await self._emit(__event_emitter__, "❌ Inference unfinished", done=True)
                yield "\n\n_⚠️ The inference stream did not complete an acknowledged final answer. Partial output above is unfinished._"
                return

            _answer_started = True
            yield raw_text
            async for _c in self._confirm_and_followup(
                    raw_text, body, url, headers, __event_call__, __event_emitter__):
                yield _c
            await self._emit(__event_emitter__, "✅", done=True)
        except asyncio.TimeoutError:
            _close = _think_close()
            if _close:
                yield _close
            await self._emit(__event_emitter__,
                             f"⏱️ {self.valves.TIMEOUT_S}s",
                             done=True)
            yield f"\n\n_⏱️ {self.valves.TIMEOUT_S}s_"
        except Exception as e:
            _close = _think_close()
            if _close:
                yield _close
            await self._emit(__event_emitter__,
                             f"❌ {type(e).__name__}: {e}",
                             done=True)
            yield f"\n\n_❌ {type(e).__name__}: {e}_"
        finally:
            stop_tail.set()
            try:
                await asyncio.wait_for(tail_task, timeout=1.0)
            except (asyncio.TimeoutError, Exception):
                pass
