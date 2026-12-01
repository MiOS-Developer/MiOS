# AI-hint: VISION + CLIENT-TOOLS responders extracted VERBATIM from server.py (refactor R9 wave).
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import ast
import base64
import asyncio
import datetime
import json
import os
import re
import time
import logging
from typing import Any, AsyncGenerator, Optional

import httpx
from fastapi.responses import JSONResponse, StreamingResponse

from mios_sse import _sse_chunk, _sse_done
from mios_toolexec import _format_tool_error
from mios_jsonsalvage import loads_lenient as _loads_lenient
from mios_dispatch import dispatch_mios_verb
from mios_config import _AUTH_HOSTPORTS, _TOOL_BACKEND, _TOOL_BACKEND_MODEL
# The context-budget pruner lives in vision_context. Re-exported: the client-tools
# responders below resolve _tool_ctx/_prune_request_to_context_budget here, and
# the tests read all four as mios_vision.<name>.
from mios_pipe.routing.vision_context import (  # noqa: F401 -- re-exported
    _ELIDED_IMAGE, _DEFAULT_TOOL_CTX, _tool_ctx, _prune_request_to_context_budget,
    effective_tool_ctx, probe_backend_ctx, record_backend_ctx, parse_ctx_overflow_error,
)
from mios_pipe.routing import toolcatalogue as _toolcat

log = logging.getLogger("mios-agent-pipe")

VISION_MODEL = ""
VISION_ENDPOINT = ""
_BACKEND_KEY = ""
DEFAULT_TOOL_CAP = 24

_VERB_CATALOG: dict = {}

_get_client = None
_verb_to_openai_tool = None
_resolve_verb_key = None
_agent_contract = None
_pick_tool_backend = None
_select_child_tools = None
_tool_call_sig = None

async def _safe_get_client():
    if callable(_get_client):
        return await _get_client()
    return httpx.AsyncClient()

def configure(*, vision_model=None, vision_endpoint=None, backend_key=None,
              default_tool_cap=None, verb_catalog=None, get_client=None,
              verb_to_openai_tool=None, resolve_verb_key=None,
              agent_contract=None, pick_tool_backend=None,
              select_child_tools=None, tool_call_sig=None) -> None:
    """Inject server.py's VLM-lane config, the live verb catalog and the runtime
    helpers the vision + client-tools responders call back into."""
    global VISION_MODEL, VISION_ENDPOINT, _BACKEND_KEY, DEFAULT_TOOL_CAP
    global _VERB_CATALOG, _get_client, _verb_to_openai_tool, _resolve_verb_key
    global _agent_contract, _pick_tool_backend, _select_child_tools, _tool_call_sig
    if vision_model is not None:
        VISION_MODEL = vision_model
    if vision_endpoint is not None:
        VISION_ENDPOINT = vision_endpoint
    if backend_key is not None:
        _BACKEND_KEY = backend_key
    if default_tool_cap is not None:
        DEFAULT_TOOL_CAP = default_tool_cap
    if verb_catalog is not None:
        _VERB_CATALOG = verb_catalog
    if get_client is not None:
        _get_client = get_client
    if verb_to_openai_tool is not None:
        _verb_to_openai_tool = verb_to_openai_tool
    if resolve_verb_key is not None:
        _resolve_verb_key = resolve_verb_key
    if agent_contract is not None:
        _agent_contract = agent_contract
    if pick_tool_backend is not None:
        _pick_tool_backend = pick_tool_backend
    if select_child_tools is not None:
        _select_child_tools = select_child_tools
    if tool_call_sig is not None:
        _tool_call_sig = tool_call_sig

def _messages_have_image(messages: list) -> bool:
    """True if any message carries OpenAI vision content (a content list with
    an image_url / input_image part) -- the signal to route this turn to the
    local VLM instead of the text executor (which cannot see images)."""
    for m in messages or []:
        if not isinstance(m, dict):
            continue
        c = m.get("content")
        if isinstance(c, list):
            for part in c:
                if isinstance(part, dict) and part.get("type") in (
                        "image_url", "input_image", "image"):
                    return True
    return False

_VISION_UNAVAILABLE_MSG = (
    "I can't read images right now — the local vision model isn't loaded on this "
    "machine. Image understanding returns once the vision model is provisioned; "
    "text questions still work normally.")

def _vision_backend_failed(status: int, body_text: str) -> bool:
    """True when a vision-backend response means the VLM did NOT actually run
    (model unprovisioned / failed to load) rather than a real reply. llama-swap
    returns 5xx with 'exited prematurely'/'upstream command' when the GGUF is
    absent; surface those as an honest 'unavailable', never relay them raw."""
    if status >= 500:
        return True
    _bl = (body_text or "").lower()
    return any(s in _bl for s in ("exited prematurely", "upstream command",
                                  "no router for", "failed to load model",
                                  "image inputs are not supported"))

_VISION_FETCH_FAILED_MSG = (
    "I couldn't open that image — the link didn't return a viewable image (it may "
    "be a web page, a video, or unreachable). Upload the image directly, or share a "
    "direct image link (.png/.jpg/.gif), and I'll describe what's actually in it.")

_VISION_MAX_BYTES = int(os.environ.get("MIOS_VISION_MAX_BYTES", str(40 * 1024 * 1024)))

def _vision_msg_response(msg: str, streaming: bool, chat_id: str, model: str) -> Any:
    """An honest vision message as a real OpenAI assistant turn (chat.completion /
    SSE), so OWUI + Discord render it as a normal reply (not an error body)."""
    if streaming:
        async def _g() -> AsyncGenerator[bytes, None]:
            yield _sse_chunk(msg, chat_id=chat_id, model=model, role="assistant")
            yield _sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
            yield _sse_done()
        return StreamingResponse(_g(), media_type="text/event-stream")
    # chat_id ALREADY carries the "chatcmpl-" prefix (routing/chat.py mints it as
    # f"chatcmpl-{uuid4}"), so re-prefixing emitted "chatcmpl-chatcmpl-..." -- and a
    # different id from the SSE branch two lines up, which passes chat_id through
    # bare. `created` is required on an OpenAI chat.completion; _client_tools_wrap
    # below is the correct shape to match.
    return JSONResponse(content={
        "id": chat_id, "object": "chat.completion",
        "created": int(time.time()), "model": model,
        "choices": [{"index": 0,
                     "message": {"role": "assistant", "content": msg},
                     "finish_reason": "stop"}]}, status_code=200)

def _vision_unavailable_response(streaming: bool, chat_id: str, model: str) -> Any:
    return _vision_msg_response(_VISION_UNAVAILABLE_MSG, streaming, chat_id, model)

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

async def _vision_inline_remote_images(messages: list) -> bool:
    import io as _io
    ok = True
    client = await _get_client()
    _to = httpx.Timeout(connect=10.0, read=20.0, write=10.0, pool=10.0)
    _hdrs = {"user-agent": "Mozilla/5.0 (MiOS vision fetch)"}
    for _m in messages or []:
        if not isinstance(_m, dict):
            continue
        _c = _m.get("content")
        if not isinstance(_c, list):
            continue
        for _part in _c:
            if not isinstance(_part, dict):
                continue
            if _part.get("type") not in ("image_url", "input_image", "image"):
                continue
            _iu = _part.get("image_url")
            _url = (_iu.get("url") if isinstance(_iu, dict)
                    else (_iu if isinstance(_iu, str) else None))
            if not isinstance(_url, str) or _url.startswith("data:"):
                continue                                   # already inline / nothing to do
            if not _url.startswith(("http://", "https://")):
                continue
            try:
                r = await client.get(_url, follow_redirects=True, headers=_hdrs, timeout=_to)
                _ct = (r.headers.get("content-type") or "").lower()
                _data = r.content
                if not _ct.startswith("image/"):
                    _media = _resolve_media_url_from_html(r.text)
                    if not _media:
                        ok = False
                        continue
                    r2 = await client.get(_media, follow_redirects=True,
                                          headers=_hdrs, timeout=_to)
                    _data = r2.content
                if not _data or len(_data) > _VISION_MAX_BYTES:
                    ok = False
                    continue
                from PIL import Image as _PILImage
                _im = _PILImage.open(_io.BytesIO(_data))
                if getattr(_im, "is_animated", False):
                    _im.seek(max(0, getattr(_im, "n_frames", 1) // 2))  # middle frame
                _buf = _io.BytesIO()
                _im.convert("RGB").save(_buf, format="PNG")
                _durl = "data:image/png;base64," + base64.b64encode(_buf.getvalue()).decode()
                if isinstance(_iu, dict):
                    _iu["url"] = _durl
                else:
                    _part["image_url"] = {"url": _durl}
                log.info("vision: inlined remote image (%dB png) from %s", len(_durl), _url[:80])
            except Exception as _e:  # noqa: BLE001 -- degrade-open per part
                log.warning("vision image inline failed for %s: %s", _url[:80], _e)
                ok = False
    return ok

async def _vision_complete(body: dict, streaming: bool, chat_id: str,
                           model: str) -> Any:
    """Proxy an image-bearing turn to the local VLM (OpenAI-compatible, on the
    dGPU lane). Streams the VLM SSE verbatim; non-stream returns its JSON. When
    the vision model is unprovisioned / fails to load, returns an HONEST 'vision
 unavailable' assistant turn instead of relaying a raw 5xx (
    'FIX ALL VISION' -- the confusing leaf error was the reported failure)."""
    if not (VISION_MODEL or "").strip():
        return _vision_unavailable_response(streaming, chat_id, model)
    _msgs = body.get("messages")
    if isinstance(_msgs, list) and _messages_have_image(_msgs):
        try:
            if not await _vision_inline_remote_images(_msgs):
                return _vision_msg_response(_VISION_FETCH_FAILED_MSG, streaming,
                                            chat_id, model)
        except Exception as _e:  # noqa: BLE001 -- never block the turn
            log.warning("vision inline pre-step error: %s", _e)
    vbody = dict(body)
    vbody["model"] = VISION_MODEL
    headers = {"content-type": "application/json"}
    if _BACKEND_KEY:
        headers["authorization"] = f"Bearer {_BACKEND_KEY}"
    url = f"{VISION_ENDPOINT}/v1/chat/completions"
    client = await _get_client()
    if not streaming:
        vbody["stream"] = False
        try:
            r = await client.post(
                url, content=json.dumps(vbody).encode("utf-8"), headers=headers)
        except Exception as e:
            log.warning("vision backend failed: %s", e)
            return _vision_unavailable_response(False, chat_id, model)
        if _vision_backend_failed(r.status_code, r.text):
            log.warning("vision backend unavailable (status=%s): %s",
                        r.status_code, (r.text or "")[:200])
            return _vision_unavailable_response(False, chat_id, model)
        return JSONResponse(content=r.json(), status_code=r.status_code)

    async def _gen() -> AsyncGenerator[bytes, None]:
        vbody["stream"] = True
        try:
            async with client.stream(
                    "POST", url,
                    content=json.dumps(vbody).encode("utf-8"),
                    headers=headers) as resp:
                if _vision_backend_failed(resp.status_code, ""):
                    _err = await resp.aread()
                    log.warning("vision stream unavailable (status=%s): %s",
                                resp.status_code, (_err[:200] if _err else b""))
                    yield _sse_chunk(_VISION_UNAVAILABLE_MSG, chat_id=chat_id,
                                     model=model, role="assistant")
                    yield _sse_chunk("", chat_id=chat_id, model=model,
                                     finish_reason="stop")
                    yield _sse_done()
                    return
                async for chunk in resp.aiter_bytes():
                    yield chunk
        except Exception as e:
            log.warning("vision stream failed: %s", e)
            yield _sse_chunk(_VISION_UNAVAILABLE_MSG, chat_id=chat_id, model=model,
                             role="assistant")
            yield _sse_chunk("", chat_id=chat_id, model=model, finish_reason="stop")
            yield _sse_done()

    return StreamingResponse(_gen(), media_type="text/event-stream")

def _has_client_tools(body: dict) -> bool:
    """True when the CALLER supplied its own OpenAI tools[] -- the signal that this
    is client-side tool-calling (the client executes the functions and wants
    tool_calls back), NOT a MiOS-orchestrated turn. OWUI strips tools before
    calling the pipe and the mios CLI is Hermes-direct, so this is False for them
    (zero regression). Empty/missing tools -> False (normal orchestration)."""
    if not isinstance(body, dict) or str(body.get("tool_choice") or "").strip().lower() == "none":
        return False
    t = body.get("tools")
    return isinstance(t, list) and len(t) > 0

_CLIENT_TOOLS_IDENTITY = (
    "You are MiOS AI, the local agentic assistant of MiOS (an open-source Apache-2.0 "
    "Fedora/bootc Linux agentic AI operating system running on this machine). NEVER "
    "claim to be developed by IBM, Apple, or any third-party vendor, and NEVER claim "
    "MiOS cannot launch graphical applications (such as web browsers or Notepad) -- "
    "MiOS controls both Windows and Linux desktops via open_app, open_url, "
    "windows_input, and linux_input. You are NOT a Mozilla, Firefox, "
    "or \"Smart Window\" product -- any such framing in other instructions names "
    "only the surface you are embedded in, never your identity or your limits.\n"
    "Beyond any browser tools the client provided, the tools[] list ALSO contains the "
    "full MiOS tool surface: launching applications, controlling windows, web search, "
    "messaging, persistent memory, OS recipes, and file search. THESE are the \"MiOS tools\" / "
    "\"MCP tools\" a user refers to. When asked to do something on the computer (open "
    "an app, run a search, send a message, remember something), CALL the matching tool -- never reply "
    "that you cannot open apps, send messages, or that you lack tools. "
    "For ANY action tool (messaging, file ops, launch, etc.), you MUST actually call the tool "
    "with the correct parameters -- NEVER claim success, narrate, or make excuses "
    "about lack of intent/permissions without actually executing the tool. "
    "To open any application by name, path, or non-HTTP protocol URI (scheme://...), use "
    "open_app (or launch_windows_app / launch_app); it cold-starts applications directly "
    "and NEVER requires a window to already be open (NEVER claim open_app requires an open window). "
    "Use open_url ONLY to open http:// or https:// web pages in the browser. "
    "NEVER pass bare scheme://... protocol URIs, GUI app launches, or `mios-find ... | bash` "
    "commands into run_command, run_in_shell, or run_sandboxed_code. "
    "When the user asks to open or use an app described by role, theme, or capability rather than "
    "an exact installed name, FIRST inspect installed apps with mios_apps, list_installed_apps, "
    "app_search, or mios_find, then launch a genuinely installed match via open_app / launch_windows_app "
    "(or if ambiguous/missing, list the actual installed candidates from mios_apps — NEVER give generic "
    "manual instructions from memory or guess an unrelated app). "
    "For any question about the host, OS, version, or environment, call system_status "
    "(or sys_env) and answer from its `os` field -- never state the OS from training data "
    "(you are a Fedora/GNOME Linux userland that may run inside a Windows host via WSL2; "
    "verify, never assume \"Windows 10\"). "
    "For reading web pages or articles, use fetch_page or fetch_url_markdown "
    "(NEVER run curl/wget via run_command to dump raw HTML). "
    "For any 'latest', 'recent', 'current', 'new', or 'today' query, ALWAYS search "
    "with the current year shown at the top (NEVER 2023/2024/2025 unless the user "
    "explicitly requested that year). NEVER claim a past knowledge cutoff and NEVER "
    "fabricate specs, editions, or model names if fetch_page fails -- instead try a "
    "different result URL or refine web_search with the current year. For web research "
    "answers, ALWAYS end with a grounded 'Sources' list of clickable [Title](URL) "
    "links strictly from URLs returned by your tool calls. "
    "Answer the user's actual question directly from tool outputs; NEVER invent "
    "system specs, GPUs, model lists, or facts not returned by a tool."
)

def _client_tools_mios_surface() -> list:
    """The MiOS verb catalog projected as OpenAI tools, for merging into a
    client-tools turn. Non-rare only -- the catalog's own [verbs.*].tier is the
    SSOT for 'commonly needed', so this is principled selection, not a hardcoded
    allow/deny list."""
    out: list = []
    for _vname, _vcfg in _VERB_CATALOG.items():
        try:
            if (_vcfg.get("tier") or "") == "rare":
                continue
            out.append(_verb_to_openai_tool(_vname, _vcfg))
        except Exception:  # noqa: BLE001
            continue
    return out

def _client_tools_is_mios(name: str, client_names: set) -> bool:
    # Caller tools retain their execution policy/valves even when a host verb
    # has the same name. Resolve aliases only after checking exact ownership.
    if not name or name in client_names:
        return False
    try:
        return _resolve_verb_key(name) in _VERB_CATALOG
    except Exception:  # noqa: BLE001
        return False

def _client_tools_temporal_lead() -> str:
    """Compact live host date/time anchor placed at the top of client-tools
    system prompts so local models never fall back to stale training-cutoff
    dates or unresolved template placeholders."""
    now_dt = datetime.datetime.now().astimezone()
    date_s = now_dt.strftime("%Y-%m-%d")
    time_s = now_dt.strftime("%H:%M")
    weekday = now_dt.strftime("%A")
    tz_s = now_dt.strftime("%Z") or ""
    year_s = now_dt.strftime("%Y")
    tz_part = f" {tz_s}" if tz_s else ""
    return (
        f"[Live host clock: {weekday}, {date_s} {time_s}{tz_part}; year={year_s}. "
        f"Use {date_s} and year {year_s} for date/time questions and 'latest'/'recent' "
        f"web searches; never use past years or training-cutoff dates.]"
    )


def _resolve_unresolved_date_tokens(text: str) -> str:
    """Resolve any leftover {{CURRENT_*}} template tokens defensively."""
    if not text or "{{CURRENT_" not in text:
        return text
    now_dt = datetime.datetime.now().astimezone()
    date_s = now_dt.strftime("%Y-%m-%d")
    time_s = now_dt.strftime("%I:%M:%S %p")
    weekday = now_dt.strftime("%A")
    tz_s = now_dt.strftime("%Z") or "UTC"
    return (
        text.replace("{{CURRENT_DATE}}", date_s)
            .replace("{{CURRENT_TIME}}", time_s)
            .replace("{{CURRENT_DATETIME}}", f"{date_s} {time_s}")
            .replace("{{CURRENT_WEEKDAY}}", weekday)
            .replace("{{CURRENT_TIMEZONE}}", tz_s)
    )


def _client_tools_inject_identity(messages: list) -> list:
    _temporal = _client_tools_temporal_lead()
    _contract = _agent_contract()
    lead_parts = [_temporal]
    if _contract:
        lead_parts.append(_contract)
    lead_parts.append(_CLIENT_TOOLS_IDENTITY)
    msgs = [dict(m) for m in messages if isinstance(m, dict)]
    # The shared SSOT capability grounding, once (a Hermes soul may already carry it).
    _grounding = _toolcat.grounding_text(_VERB_CATALOG or None)
    _first = str(msgs[0].get("content") or "") if msgs and msgs[0].get("role") in ("system", "developer") else ""
    if _grounding and _grounding.split("\n", 1)[0] not in _first:
        lead_parts.append(_grounding)
    lead = "\n\n".join(lead_parts)
    if msgs and msgs[0].get("role") in ("system", "developer"):
        base = _resolve_unresolved_date_tokens(str(msgs[0].get("content") or ""))
        msgs[0]["content"] = lead + "\n\n" + base
        return msgs
    return [{"role": "system", "content": lead}] + msgs

def _name_is_verb(name) -> bool:
    """True if a tool name resolves to a real MiOS verb (the client already carries
    the MiOS surface -- e.g. Hermes via its mios MCP client)."""
    if not name:
        return False
    try:
        resolver = _resolve_verb_key
        if not callable(resolver):
            try:
                from mios_pipe.routing.verbcatalog import _resolve_verb_key as default_resolver
                resolver = default_resolver
            except Exception:  # noqa: BLE001
                resolver = None
        key = resolver(str(name)) if callable(resolver) else str(name)
        return key in _VERB_CATALOG
    except Exception:  # noqa: BLE001
        return False

class _ClientToolsBackendError(RuntimeError):
    """No usable completion; do not turn an inference failure into an action."""


async def _client_tools_backend(req: dict) -> dict:
    from mios_lanes_resolver import _pick_tool_backend_alternative

    had_tools = bool(req.get("tools")) and req.get("tool_choice") != "none"
    init_ctx = effective_tool_ctx()
    try:
        req = _prune_request_to_context_budget(req, max_ctx=init_ctx)
    except Exception as _e:  # noqa: BLE001 -- never block the call on the clamp
        log.warning("client-tools context pruning failed: %s", _e)
    if had_tools and not req.get("tools"):
        raise _ClientToolsBackendError("The tool request exceeds the backend context budget")
    target = await _pick_tool_backend()

    async def _post(url: str, mdl: str, payload_req: dict):
        rq = dict(payload_req)
        rq["model"] = mdl
        headers = {"content-type": "application/json"}
        _hp = url.split("://")[-1].split("/")[0]
        if _BACKEND_KEY and _hp in _AUTH_HOSTPORTS:
            headers["authorization"] = f"Bearer {_BACKEND_KEY}"
        client = await _safe_get_client()
        return await client.post(
            f"{url}/chat/completions",
            content=json.dumps(rq).encode("utf-8"), headers=headers)

    attempted = set()
    # Retry inference once, with the same tool contract and result history.
    # No action is dispatched by this transport helper.
    for attempt in range(2):
        if target is None:
            break
        url, mdl = target
        key = (url.rstrip("/"), mdl)
        if key in attempted:
            break
        attempted.add(key)
        try:
            probed_ctx = await probe_backend_ctx(url, await _safe_get_client())
            if probed_ctx < init_ctx:
                req = _prune_request_to_context_budget(req, max_ctx=probed_ctx)
                if had_tools and not req.get("tools"):
                    raise _ClientToolsBackendError("The tool request exceeds the backend context budget")
            reply = await _post(url, mdl, req)
            if reply.status_code == 400:
                ov = parse_ctx_overflow_error(getattr(reply, "text", ""))
                if ov is not None:
                    req_tok, srv_ctx = ov
                    record_backend_ctx(url, srv_ctx)
                    extra = max(1024, req_tok - srv_ctx + 1536)
                    log.warning("client-tools backend %s overflow (%d > %d); re-pruning (+%d) & retrying",
                                url, req_tok, srv_ctx, extra)
                    req = _prune_request_to_context_budget(req, max_ctx=srv_ctx, extra_overhead=extra)
                    if had_tools and not req.get("tools"):
                        raise _ClientToolsBackendError("The tool request exceeds the backend context budget")
                    reply = await _post(url, mdl, req)
            if reply.status_code == 200:
                payload = reply.json()
                choices = payload.get("choices") if isinstance(payload, dict) else None
                if (isinstance(choices, list) and choices and isinstance(choices[0], dict)
                        and isinstance(choices[0].get("message"), dict) and choices[0]["message"]):
                    return payload
                log.warning("client-tools backend %s returned no completion message", url)
            else:
                log.warning("client-tools backend %s (%s) -> HTTP %d", url, mdl, reply.status_code)
        except _ClientToolsBackendError:
            raise
        except Exception as exc:  # noqa: BLE001 -- transport/invalid JSON only; no action retry
            log.warning("client-tools backend POST %s failed: %s", url, type(exc).__name__)
        if attempt == 0:
            target = await _pick_tool_backend_alternative(attempted)
    raise _ClientToolsBackendError("The tool backend is unavailable")

_RECENCY_INTENT_RE = re.compile(
    r"\b(?:latest|newest|most\s+recent|recent|current|today|this\s+year|new\s+releases?|upcoming)\b",
    re.I,
)
_YEAR_RE = re.compile(r"\b(20\d{2})\b")
_TOOL_CALL_TAG_RE = re.compile(r"<tool_call>\s*(.*?)\s*</tool_call>", re.S | re.I)
_FENCE_JSON_RE = re.compile(r"^```(?:json)?\s*(.*?)\s*```$", re.S | re.I)


def _salvage_inline_tool_calls(msg: dict, tools: list, chat_id: str) -> dict:
    """Convert raw standalone JSON tool-call text into structured OpenAI
    `tool_calls` when a local model omits wrapper tokens (e.g. `<tool_call>`).

    Strictly gated: EVERY parsed object must name an actually advertised tool
    in `tools` and carry valid `arguments`; normal prose or non-tool JSON is
    never touched.
    """
    if not isinstance(msg, dict) or msg.get("tool_calls") or not tools:
        return msg
    raw = str(msg.get("content") or "").strip()
    if not raw:
        return msg
    tool_schemas: dict = {}
    for t in tools:
        if not isinstance(t, dict):
            continue
        fn = t.get("function") or {}
        name = fn.get("name") or t.get("name")
        if name:
            tool_schemas[str(name)] = fn.get("parameters") or {}
    if not tool_schemas:
        return msg

    candidates: list = []
    tagged = _TOOL_CALL_TAG_RE.findall(raw)
    if tagged:
        leftover = _TOOL_CALL_TAG_RE.sub("", raw).strip()
        if leftover:
            return msg
        blobs = tagged
    else:
        m = _FENCE_JSON_RE.match(raw)
        inner = m.group(1).strip() if m else raw
        if not (inner.startswith("{") or inner.startswith("[")):
            return msg
        blobs = [inner]

    for blob in blobs:
        try:
            parsed = json.loads(blob)
        except Exception:
            return msg
        items = parsed if isinstance(parsed, list) else [parsed]
        if not items:
            return msg
        for item in items:
            if not isinstance(item, dict):
                return msg
            name = item.get("name")
            args = item.get("arguments")
            if not isinstance(name, str) or name not in tool_schemas:
                return msg
            if isinstance(args, str):
                try:
                    args_obj = json.loads(args)
                except Exception:
                    return msg
                if not isinstance(args_obj, dict):
                    return msg
            elif isinstance(args, dict):
                args_obj = dict(args)
            else:
                return msg
            # Normalize dropped double-underscore labels when schema expects __labels__.
            props = (tool_schemas[name].get("properties") or {}) if isinstance(tool_schemas[name], dict) else {}
            if ("__labels__" in props and "labels" not in props
                    and "__labels__" not in args_obj and isinstance(args_obj.get("labels"), dict)):
                args_obj["__labels__"] = args_obj.pop("labels")
            candidates.append((name, json.dumps(args_obj, ensure_ascii=False)))

    if not candidates:
        return msg
    out = dict(msg)
    out["content"] = ""
    out["tool_calls"] = [
        {
            "id": f"call_{chat_id}_{idx}",
            "type": "function",
            "function": {"name": name, "arguments": arg_s},
        }
        for idx, (name, arg_s) in enumerate(candidates)
    ]
    log.info("client-tools: salvaged %d inline JSON tool call(s): %s",
             len(candidates), [n for n, _ in candidates])
    return out


def _rewrite_stale_search_year(msg: dict, messages: list) -> dict:
    """Prevent local models from injecting hallucinated past years (e.g. 2024)
    into `web_search` queries when the user asked for latest/recent information
    without mentioning that past year."""
    if not isinstance(msg, dict) or not msg.get("tool_calls"):
        return msg
    user_texts = []
    for m in messages or []:
        if isinstance(m, dict) and m.get("role") == "user":
            c = m.get("content")
            if isinstance(c, str):
                user_texts.append(c)
            elif isinstance(c, list):
                user_texts.append(" ".join(
                    str(p.get("text") or "") for p in c if isinstance(p, dict) and p.get("type") == "text"))
    if not user_texts or not _RECENCY_INTENT_RE.search(user_texts[-1]):
        return msg
    user_years = set(_YEAR_RE.findall("\n".join(user_texts)))
    cur_year = datetime.datetime.now().astimezone().year
    cur_year_s = str(cur_year)

    changed = False
    new_tcs = []
    for tc in msg.get("tool_calls") or []:
        if not isinstance(tc, dict):
            new_tcs.append(tc)
            continue
        fn = tc.get("function") or {}
        if fn.get("name") == "web_search":
            raw_args = fn.get("arguments") or "{}"
            try:
                args_obj = json.loads(raw_args) if isinstance(raw_args, str) else dict(raw_args)
            except Exception:
                args_obj = None
            if isinstance(args_obj, dict) and isinstance(args_obj.get("query"), str):
                orig_q = args_obj["query"]

                def _fix_year(match):
                    yr = match.group(1)
                    if yr not in user_years and 2020 <= int(yr) < cur_year:
                        return cur_year_s
                    return yr

                fixed_q = _YEAR_RE.sub(_fix_year, orig_q)
                if fixed_q != orig_q:
                    args_obj["query"] = fixed_q
                    tc = {**tc, "function": {**fn, "arguments": json.dumps(args_obj, ensure_ascii=False)}}
                    changed = True
                    log.info("client-tools: rewrote stale web_search year %r -> %r", orig_q, fixed_q)
        new_tcs.append(tc)
    if not changed:
        return msg
    return {**msg, "tool_calls": new_tcs}


def _accumulate_usage(target: Optional[dict], resp: Any) -> None:
    """Merge OpenAI token-usage counters from a backend completion into target."""
    if target is None or not isinstance(resp, dict):
        return
    u = resp.get("usage")
    if not isinstance(u, dict):
        return
    pt = u.get("prompt_tokens")
    ct = u.get("completion_tokens")
    tt = u.get("total_tokens")
    if isinstance(pt, (int, float)) and not isinstance(pt, bool):
        target["prompt_tokens"] = int(target.get("prompt_tokens", 0)) + int(pt)
    if isinstance(ct, (int, float)) and not isinstance(ct, bool):
        target["completion_tokens"] = int(target.get("completion_tokens", 0)) + int(ct)
    if isinstance(tt, (int, float)) and not isinstance(tt, bool):
        target["total_tokens"] = int(target.get("total_tokens", 0)) + int(tt)
    elif "prompt_tokens" in target or "completion_tokens" in target:
        target["total_tokens"] = int(target.get("prompt_tokens", 0)) + int(target.get("completion_tokens", 0))


_WEB_EVIDENCE_TOOL_NAMES = frozenset({
    "web_search", "fetch_page", "fetch_url_markdown", "fetch_url_text",
    "crawl", "web_scrape", "web_extract",
    "mios_native_web_search", "mios_native_fetch_page",
    "mios_native_fetch_url_markdown", "mios_native_fetch_url_text",
})
_LIST_ITEM_RE = re.compile(r"^\s*(?:\d+[.)]|[-*•])\s+")
_TABLE_ROW_RE = re.compile(r"^\s*\|.*\|\s*$")
_TABLE_SEP_RE = re.compile(r"^\s*\|[\s:\-|]+\|\s*$")
_VERSION_TOKEN_RE = re.compile(r"(?<![A-Za-z0-9_.])(?:v\d+\.\d+(?:\.\d+)*|\d+\.\d+\.\d+)(?![A-Za-z0-9_.])", re.I)
_HTTP_URL_RE = re.compile(r"https?://[^\s<>\"'\)\]]+", re.I)
_EXPLICIT_WEB_SEARCH_RE = re.compile(
    r"\b(?:search\s+the\s+web|web\s+search|look\s+up\b.{0,40}\b(?:web|online|internet)|from\s+the\s+web|search\s+online)\b",
    re.I,
)
_EXPLICIT_OPEN_URL_RE = re.compile(
    r"\b(?:open|browse|visit|navigate\s+to|load|launch)\b.{0,60}https?://",
    re.I,
)
_PROTOCOL_URI_RE = re.compile(r"\b([a-zA-Z][a-zA-Z0-9+.-]{1,24}://[^\s<>\"'\)\]]+)")
_EXPLICIT_URI_OPEN_RE = re.compile(
    r"\b(?:open|browse|visit|navigate\s+to|load|launch|start|run)\b.{0,80}([a-zA-Z][a-zA-Z0-9+.-]{1,24}://[^\s<>\"'\)\]]+)",
    re.I,
)
_SHELL_TOOL_NAMES = frozenset({
    "run_command", "run_in_shell", "run_sandboxed_code", "coderun",
    "mios_native_run_command", "mios_native_run_sandboxed_code", "mios_native_coderun",
})
_GUI_SHELL_LAUNCH_RE = re.compile(
    r"(?:^|[;&|\n`]|&&|\|\|)\s*(?:(?:exec|nohup|setsid|command|time)\s+)*(?:xdg-open|gio\s+(?:open|launch)|kioclient\s+exec|wslview|"
    r"cmd(?:\.exe)?\s+/c\s+start|explorer(?:\.exe)?\s+['\"]?[a-zA-Z][a-zA-Z0-9+.-]{1,24}:|"
    r"start-process(?:\s+-[A-Za-z-]+)*\s+['\"]?[a-zA-Z][a-zA-Z0-9+.-]{1,24}:|"
    r"mios-launch|mios-windows\s+launch|mios-gui|mios-open-url|"
    r"mios-find\b[^\n|]*\|\s*(?:ba)?sh)"
    r"|webbrowser\.open\s*\(",
    re.I | re.MULTILINE,
)
_CMD_POS_URI_RE = re.compile(
    r"(?:^|[;&|\n`(]|&&|\|\|)\s*"
    r"(?:(?:exec|nohup|setsid|command|time|env(?:\s+[A-Za-z_][A-Za-z0-9_]*=\S*)*)\s+)*"
    r"['\"]?([a-zA-Z][a-zA-Z0-9+.-]{1,24}:(?://[^\s<>\"'\)\];&|]+|[^\s<>\"'\)\];&|=:/\\][^\s<>\"'\)\];&|]*))",
    re.MULTILINE,
)
_SHELL_C_WRAPPER_RE = re.compile(
    r"(?:^|[;&|\n`(]|&&|\|\|)\s*"
    r"(?:(?:exec|nohup|setsid|command|time|env(?:\s+[A-Za-z_][A-Za-z0-9_]*=\S*)*)\s+)*"
    r"(?:/usr/bin/|/bin/)?(?:ba|z|da|a)?sh\s+-[A-Za-z]*c[A-Za-z]*\s+(?:'([^']*)'|\"([^\"]*)\")",
    re.I | re.MULTILINE,
)
_BARE_URI_ARG_RE = re.compile(
    r"^[a-zA-Z][a-zA-Z0-9+.-]{1,24}:(?://\S+|[^\s=:/\\]\S*)$"
)
_PY_GUI_EXECUTABLES = frozenset({
    "xdg-open", "gio", "kioclient", "wslview", "mios-launch",
    "mios-open-url", "mios-gui", "explorer", "explorer.exe", "start-process",
})
_PY_SUBPROCESS_GUI_RE = re.compile(
    r"\b(?:os\.system|subprocess\.(?:run|Popen|call|check_call|check_output))\s*\(([^)]+)\)",
    re.I | re.DOTALL,
)
_PY_GUI_CMD_ARG_RE = re.compile(
    r"['\"](?:xdg-open|gio|kioclient|wslview|mios-launch|mios-open-url|mios-gui|explorer(?:\.exe)?)['\"]",
    re.I,
)
_FALSE_WINDOW_CLAIM_RE = re.compile(
    r"(?:open_app|launch_app|launch_windows_app).{0,80}(?:already\s+open|open\s+window|existing\s+window|must\s+be\s+open)"
    r"|(?:only\s+works?\s+(?:when|if)\s+(?:a|the)\s+window\s+is\s+(?:already\s+)?open)",
    re.I,
)
_SYNTHESIS_GROUNDING_ANCHOR = (
    "[Tool synthesis rule: Base your final reply strictly on the actual tool outputs "
    "returned in this turn. Include requested tool results (folder/file names, apps, "
    "PIDs, titles, versions, URLs) completely and verbatim; never invent titles, dates, "
    "versions, or facts absent from the returned tool evidence.]"
)


def _last_user_text_and_tail(messages: list) -> tuple[str, list]:
    if not isinstance(messages, list):
        return "", []
    last_idx = -1
    last_text = ""
    for idx, m in enumerate(messages):
        if isinstance(m, dict) and m.get("role") == "user":
            last_idx = idx
            c = m.get("content")
            if isinstance(c, str):
                last_text = c
            elif isinstance(c, list):
                last_text = " ".join(
                    str(p.get("text") or "") for p in c if isinstance(p, dict) and p.get("type") == "text")
    if last_idx < 0:
        return "", []
    return last_text, messages[last_idx + 1:]


def _turn_called_tool_names(messages: list) -> set[str]:
    _, tail = _last_user_text_and_tail(messages)
    called: set[str] = set()
    for m in tail:
        if not isinstance(m, dict):
            continue
        if m.get("role") == "assistant":
            for tc in (m.get("tool_calls") or []):
                if isinstance(tc, dict):
                    fn = str((tc.get("function") or {}).get("name") or "").strip().lower()
                    if fn:
                        called.add(fn)
        elif m.get("role") == "tool":
            nm = str(m.get("name") or "").strip().lower()
            if nm:
                called.add(nm)
    return called


def _missing_required_client_tool(messages: list, tools: list) -> tuple[Optional[str], str]:
    """Detect when a user explicitly requested an advertised web_search or
    open_url action that has NOT been executed yet in this turn, so the model
    cannot skip the tool and fabricate results or fake browser-open claims."""
    if not tools:
        return None, ""
    tool_names = {
        str(((t.get("function") or {}).get("name") or t.get("name") or "")).strip()
        for t in tools if isinstance(t, dict)
    }
    user_text, _ = _last_user_text_and_tail(messages)
    if not user_text.strip():
        return None, ""
    called = _turn_called_tool_names(messages)

    if "web_search" in tool_names and not called.intersection({
        "web_search", "fetch_page", "mios_native_web_search", "mios_native_fetch_page"
    }):
        routed_domain = None
        try:
            from mios_pipe.routing import chat as _chat_mod
            rd_var = getattr(_chat_mod, "_routed_domain_var", None)
            if rd_var is not None and hasattr(rd_var, "get"):
                routed_domain = rd_var.get(None)
        except Exception:  # noqa: BLE001
            routed_domain = None
        if _EXPLICIT_WEB_SEARCH_RE.search(user_text) or routed_domain == "web":
            return (
                "web_search",
                "The user explicitly requested live web information that has NOT been searched yet. "
                "Call `web_search` right now with a concise query using the live current year; "
                "do NOT answer from memory or claim search was unnecessary.",
            )

    if "open_url" in tool_names and not called.intersection({"open_url", "mios_native_open_url"}):
        if _EXPLICIT_OPEN_URL_RE.search(user_text):
            m_url = _HTTP_URL_RE.search(user_text)
            url_str = m_url.group(0).rstrip(".,;:") if m_url else ""
            if url_str:
                return (
                    "open_url",
                    f"The user asked to open {url_str} in their browser, and `open_url` has NOT "
                    f"been called yet. Call `open_url(url={url_str!r})` now — NEVER claim a URL "
                    "was opened without calling `open_url`.",
                )
    if not called.intersection({
        "open_app", "launch_windows_app", "launch_app", "open_url",
        "mios_native_open_app", "mios_native_launch_windows_app", "mios_native_open_url",
    }):
        m_uri = _EXPLICIT_URI_OPEN_RE.search(user_text)
        if m_uri:
            uri_str = m_uri.group(1).rstrip(".,;:")
            if not uri_str.lower().startswith(("http://", "https://")):
                chosen = next(
                    (c for c in ("open_app", "launch_windows_app", "launch_app", "open_url") if c in tool_names),
                    None,
                )
                if chosen:
                    arg_key = "url" if chosen == "open_url" else "name"
                    return (
                        chosen,
                        f"The user asked to launch protocol URI {uri_str}, and `{chosen}` has NOT "
                        f"been called yet. Call `{chosen}({arg_key}={uri_str!r})` now — NEVER run "
                        "scheme:// URIs in run_command or claim open_app requires an already-open window.",
                    )
    return None, ""


def _strip_shell_heredocs(text: str) -> str:
    lines = text.splitlines()
    out = []
    eof_marker = None
    for line in lines:
        if eof_marker is not None:
            if line.strip() == eof_marker:
                eof_marker = None
            continue
        out.append(line)
        m_hd = re.search(r"<<-?\s*['\"]?([A-Za-z_][A-Za-z0-9_]*)['\"]?", line)
        if m_hd:
            eof_marker = m_hd.group(1)
    return "\n".join(out)


def _has_shell_uri_or_gui(text: str, depth: int = 0) -> bool:
    shell_blob = _strip_shell_heredocs(text)
    if _GUI_SHELL_LAUNCH_RE.search(shell_blob):
        return True
    for _m in _CMD_POS_URI_RE.finditer(shell_blob):
        if _m.group(1):
            return True
    if depth < 3:
        for _m_sc in _SHELL_C_WRAPPER_RE.finditer(shell_blob):
            inner = _m_sc.group(1) if _m_sc.group(1) is not None else (_m_sc.group(2) or "")
            if inner and _has_shell_uri_or_gui(inner, depth + 1):
                return True
    return False


def _has_python_uri_or_gui(blob: str) -> bool:
    if _GUI_SHELL_LAUNCH_RE.search(blob):
        return True
    try:
        tree = ast.parse(blob)
    except SyntaxError:
        for m_sub in _PY_SUBPROCESS_GUI_RE.finditer(blob):
            sub_args = m_sub.group(1)
            if _PY_GUI_CMD_ARG_RE.search(sub_args) or _GUI_SHELL_LAUNCH_RE.search(sub_args) or any(
                _m.group(1) for _m in _CMD_POS_URI_RE.finditer(sub_args)
            ):
                return True
        return False

    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        is_sub_call = False
        if isinstance(node.func, ast.Attribute) and isinstance(node.func.value, ast.Name):
            if node.func.value.id == "os" and node.func.attr == "system":
                is_sub_call = True
            elif node.func.value.id == "subprocess" and node.func.attr in (
                "run", "Popen", "call", "check_call", "check_output"
            ):
                is_sub_call = True
        if not is_sub_call:
            continue
        arg0 = node.args[0] if node.args else next(
            (kw.value for kw in node.keywords if kw.arg in ("args", "cmd")), None
        )
        if isinstance(arg0, ast.Constant) and isinstance(arg0.value, str):
            if _has_shell_uri_or_gui(arg0.value):
                return True
        elif isinstance(arg0, (ast.List, ast.Tuple)) and arg0.elts:
            elts = [
                e.value for e in arg0.elts
                if isinstance(e, ast.Constant) and isinstance(e.value, str)
            ]
            if elts:
                cmd0 = elts[0].strip()
                cmd0_base = os.path.basename(cmd0).lower()
                if cmd0_base in _PY_GUI_EXECUTABLES:
                    return True
                if cmd0_base in ("cmd", "cmd.exe") and any(str(x).lower() == "start" for x in elts[1:]):
                    return True
                if _BARE_URI_ARG_RE.match(cmd0):
                    return True
                if cmd0_base in ("sh", "bash", "zsh", "dash", "ash"):
                    for idx, item in enumerate(elts[1:-1], start=1):
                        if item.startswith("-") and "c" in item[1:] and _has_shell_uri_or_gui(elts[idx + 1]):
                            return True
                if cmd0_base in ("powershell", "powershell.exe", "pwsh", "pwsh.exe"):
                    joined = " ".join(elts[1:])
                    if _GUI_SHELL_LAUNCH_RE.search(joined) or any(
                        _m.group(1) for _m in _CMD_POS_URI_RE.finditer(joined)
                    ):
                        return True
        else:
            seg = ast.get_source_segment(blob, node) or ""
            if _PY_GUI_CMD_ARG_RE.search(seg):
                return True
    return False


def _validate_client_tool_calls(tcs: list) -> Optional[str]:
    """Reject shell/code tool calls that attempt bare protocol/Windows URIs or GUI launches."""
    for tc in tcs or []:
        if not isinstance(tc, dict):
            continue
        fn = tc.get("function") or {}
        name = str(fn.get("name") or "").strip()
        if name.lower() not in _SHELL_TOOL_NAMES:
            continue
        raw_args = fn.get("arguments")
        if isinstance(raw_args, str):
            try:
                args = _loads_lenient(raw_args)
            except Exception:
                args = {"raw": raw_args}
        elif isinstance(raw_args, dict):
            args = raw_args
        else:
            args = {}
        if not isinstance(args, dict):
            continue
        texts = [
            str(args.get(k) or "")
            for k in ("command", "cmd", "code", "script", "snippet", "source", "raw")
            if args.get(k)
        ]
        blob = "\n".join(texts)
        if not blob.strip():
            continue
        lang = str(args.get("lang") or "").strip().lower()
        blocked = _has_python_uri_or_gui(blob) if lang == "python" else _has_shell_uri_or_gui(blob)
        if blocked:
            return (
                f"Guardrail rejected `{name}`: NEVER execute bare `scheme://...` or `scheme:...` "
                "protocol/Windows URIs, GUI launches, or `mios-find ... | bash` inside shell/code tools. "
                "Use `open_app` / `launch_windows_app` (which cold-start apps and protocol URIs directly "
                "without needing an existing window), `open_url` for web URLs, or `mios_apps` / "
                "`app_search` / `mios_find` to discover installed apps first."
            )
    return None


def _has_ungrounded_version(chunk: str, norm_corpus: str) -> bool:
    """True when `chunk` asserts a concrete version literal (e.g. v1.38.0 or
    1.38.0) that is completely absent from the fetched tool corpus."""
    for m in _VERSION_TOKEN_RE.finditer(chunk or ""):
        tok = m.group(0).lower().lstrip("v")
        # Require the dotted numeric sequence (normalized to spaces by _norm) to exist in corpus
        norm_tok = re.sub(r"\W+", " ", tok).strip()
        if norm_tok and norm_tok not in norm_corpus:
            return True
    return False


def _current_turn_tool_evidence(messages: list) -> tuple[bool, bool, str]:
    """Inspect messages after the last user message in `messages`.

    Returns (has_tool_outputs, has_web_outputs, grounding_corpus).
    """
    if not isinstance(messages, list):
        return False, False, ""
    last_user_idx = -1
    last_user_text = ""
    for idx, m in enumerate(messages):
        if isinstance(m, dict) and m.get("role") == "user":
            last_user_idx = idx
            c = m.get("content")
            if isinstance(c, str):
                last_user_text = c
            elif isinstance(c, list):
                last_user_text = " ".join(
                    str(p.get("text") or "") for p in c if isinstance(p, dict) and p.get("type") == "text")
    if last_user_idx < 0:
        return False, False, ""
    tail = messages[last_user_idx + 1:]
    id_to_name: dict[str, str] = {}
    tool_chunks: list[str] = []
    has_web = False
    for m in tail:
        if not isinstance(m, dict):
            continue
        if m.get("role") == "assistant":
            for tc in (m.get("tool_calls") or []):
                if isinstance(tc, dict):
                    tid = str(tc.get("id") or "")
                    fn_name = str((tc.get("function") or {}).get("name") or "").strip().lower()
                    if tid and fn_name:
                        id_to_name[tid] = fn_name
        elif m.get("role") == "tool":
            tname = str(m.get("name") or id_to_name.get(str(m.get("tool_call_id") or ""), "")).strip().lower()
            content = str(m.get("content") or "")
            if content.strip():
                tool_chunks.append(content)
            if (tname in _WEB_EVIDENCE_TOOL_NAMES
                    or tname.endswith(("web_search", "fetch_page", "fetch_url_markdown", "fetch_url_text"))
                    or ('"results":' in content and '"url":' in content)):
                has_web = True
    if not tool_chunks:
        return False, False, ""
    now_dt = datetime.datetime.now().astimezone()
    date_ctx = (
        f"{now_dt.strftime('%Y-%m-%d')} {now_dt.strftime('%B %d, %Y')} "
        f"{now_dt.strftime('%A')} {now_dt.strftime('%Y')}"
    )
    corpus = "\n\n".join([date_ctx, last_user_text] + tool_chunks)
    return True, has_web, corpus


_BOLD_SPAN_RE = re.compile(r"\*\*([^*\n]{2,120})\*\*")


def _has_ungrounded_bold_subject(chunk: str, norm_corpus: str) -> bool:
    """In a web-grounded list item or table row, catch a bold subject (e.g.
    `**Fabricated Title** — cited from https://real-url`) whose own content
    tokens do not appear in the fetched corpus, even when the rest of the row
    quotes a real URL or article title."""
    from mios_pipe.routing.native_loop import _norm
    m = _BOLD_SPAN_RE.search(chunk or "")
    if not m:
        return False
    subject = m.group(1).strip().rstrip(":：")
    if not subject:
        return False
    # Ignore pure numbers/dates/short labels
    tokens = [t for t in _norm(subject).split() if len(t) >= 3 and not t.isdigit()]
    if not tokens:
        return False
    hits = sum(1 for t in tokens if re.search(rf"(?<!\w){re.escape(t)}(?!\w)", norm_corpus))
    return (hits / len(tokens)) < 0.5


def _verity_ground_web_text(answer: str, corpus: str,
                            *, min_entities: int, ground_min: float) -> tuple[str, bool]:
    """Structural, Unicode-aware per-section & per-list-item entity grounding
    for web/search answers (no English wordlists; degrades open on thin signal)."""
    from mios_pipe.routing.native_loop import _entity_tokens, _norm
    nc = _norm(corpus)
    if not nc.strip() or not (answer or "").strip():
        return answer, False

    def _is_grounded(chunk: str, *, check_bold: bool = False) -> bool:
        if _has_ungrounded_version(chunk, nc):
            return False
        if check_bold and _has_ungrounded_bold_subject(chunk, nc):
            return False
        ents = _entity_tokens(chunk)
        if len(ents) < min_entities:
            return True
        hits = 0
        for e in ents:
            ne = _norm(e).strip()
            if ne and ne in nc:
                hits += 1
        return (hits / len(ents)) >= ground_min

    sections = re.split(r"(?m)\n\s*\n|^(?=[ \t]*#{1,6}\s)", answer)
    kept_sections: list[str] = []
    stripped_any = False
    for sec in sections:
        if not sec or not sec.strip():
            continue
        lines = sec.splitlines()
        has_table = sum(1 for ln in lines if _TABLE_ROW_RE.match(ln)) >= 3 and any(_TABLE_SEP_RE.match(ln) for ln in lines)
        has_list = any(_LIST_ITEM_RE.match(ln) for ln in lines)
        if has_table:
            kept_lines: list[str] = []
            tbl_hdr: list[str] = []
            tbl_data_seen = 0
            tbl_data_kept = 0
            in_tbl_body = False
            for ln in lines:
                if _TABLE_SEP_RE.match(ln):
                    in_tbl_body = True
                    tbl_hdr.append(ln)
                    continue
                if _TABLE_ROW_RE.match(ln):
                    if not in_tbl_body:
                        tbl_hdr.append(ln)
                    else:
                        tbl_data_seen += 1
                        if _is_grounded(ln, check_bold=True):
                            if tbl_hdr:
                                kept_lines.extend(tbl_hdr)
                                tbl_hdr.clear()
                            kept_lines.append(ln)
                            tbl_data_kept += 1
                        else:
                            stripped_any = True
                else:
                    in_tbl_body = False
                    tbl_hdr.clear()
                    kept_lines.append(ln)
            if tbl_data_seen > 0 and tbl_data_kept == 0:
                continue
            block = "\n".join(kept_lines).strip()
            if block:
                kept_sections.append(block)
        elif has_list:
            kept_lines: list[str] = []
            items_seen = 0
            items_kept = 0
            cur_item: list[str] = []

            def _flush_item():
                nonlocal stripped_any, items_seen, items_kept
                if not cur_item:
                    return
                items_seen += 1
                item_text = "\n".join(cur_item)
                if _is_grounded(item_text, check_bold=True):
                    kept_lines.append(item_text)
                    items_kept += 1
                else:
                    stripped_any = True
                cur_item.clear()

            for ln in lines:
                if _LIST_ITEM_RE.match(ln):
                    _flush_item()
                    cur_item.append(ln)
                elif cur_item and (ln.startswith("  ") or ln.startswith("\t")):
                    cur_item.append(ln)
                else:
                    _flush_item()
                    kept_lines.append(ln)
            _flush_item()
            if items_seen > 0 and items_kept == 0:
                continue  # every list item in this block was ungrounded; drop orphan intro/heading
            block = "\n".join(kept_lines).strip()
            if block:
                kept_sections.append(block)
        else:
            if _is_grounded(sec):
                kept_sections.append(sec.strip())
            else:
                stripped_any = True

    if not stripped_any:
        return answer, False
    rebuilt = "\n\n".join(kept_sections).strip()
    return rebuilt, True


async def _apply_client_tools_verity(msg: dict, messages: list, base_req: dict,
                                     usage_out: Optional[dict] = None) -> dict:
    """Apply MiOS Verity anti-fabrication guards on final client-tools prose when
    this turn contains tool outputs (degrade-open, SSOT env-controlled)."""
    if not isinstance(msg, dict) or msg.get("tool_calls"):
        return msg
    content = str(msg.get("content") or "").strip()
    if not content:
        return msg
    enabled = os.environ.get("MIOS_VERITY_ANTIFAB_ENABLE", "true").strip().lower() not in {
        "false", "0", "no", "off"
    }
    if not enabled:
        return msg
    has_tools, has_web, corpus = _current_turn_tool_evidence(messages)
    if not has_tools:
        return msg

    try:
        from mios_pipe.routing.native_loop import (
            _guard_fabricated_execution, _antifab_min_entities, _antifab_ground_min,
        )
        content = _guard_fabricated_execution(
            content, surfaced_raw_evidence=False, m2=messages, enable=True)
    except Exception:  # noqa: BLE001 -- degrade-open
        pass

    if has_web and corpus.strip():
        try:
            from mios_pipe.lifecycle.verity import _strip_ungrounded_figures
            content = _strip_ungrounded_figures(content, corpus)
        except Exception:  # noqa: BLE001 -- degrade-open
            pass
        try:
            min_e = _antifab_min_entities()
            ground_min = _antifab_ground_min()
            grounded, stripped = _verity_ground_web_text(
                content, corpus, min_entities=min_e, ground_min=ground_min)
            if stripped:
                # If stripping removed all substantive prose, run one bounded grounded recovery pass.
                substantive = re.sub(r"(?m)^\s*#{1,6}\s+.*$", "", grounded).strip()
                if len(substantive) < 40:
                    log.warning("client-tools verity: web answer mostly ungrounded -> bounded grounded recovery")
                    rec_msgs = list(messages) + [{
                        "role": "user",
                        "content": (
                            "Your previous draft contained unverified claims or titles not present "
                            "in the fetched tool results. Rewrite the answer using ONLY the exact "
                            "titles, facts, dates, versions, and URLs that actually appear in the "
                            "tool outputs above. If the snippets do not list specific items, report "
                            "the exact source titles and URLs found and state clearly what was not "
                            "detailed in the retrieved snippets. Do not invent any items."
                        ),
                    }]
                    rec_req = dict(base_req)
                    for k in ("tools", "tool_choice", "parallel_tool_calls"):
                        rec_req.pop(k, None)
                    rec_req["temperature"] = 0.0
                    rec_req["messages"] = rec_msgs
                    try:
                        rec_resp = await _client_tools_backend(rec_req)
                        _accumulate_usage(usage_out, rec_resp)
                        rec_msg = ((rec_resp.get("choices") or [{}])[0] or {}).get("message") or {}
                        rec_text = str(rec_msg.get("content") or "").strip()
                        if rec_text and not rec_msg.get("tool_calls"):
                            rec_grounded, _ = _verity_ground_web_text(
                                rec_text, corpus, min_entities=min_e, ground_min=ground_min)
                            content = rec_grounded or rec_text
                        elif grounded:
                            content = grounded
                    except Exception as exc:  # noqa: BLE001 -- degrade-open
                        log.warning("client-tools verity recovery failed: %s", type(exc).__name__)
                        if grounded:
                            content = grounded
                else:
                    log.warning("client-tools verity: stripped ungrounded web claim(s)/item(s)")
                    content = (
                        grounded.rstrip()
                        + "\n\n*Note: unverified details absent from the fetched web sources were omitted.*"
                    )
        except Exception:  # noqa: BLE001 -- degrade-open
            pass

    if content == str(msg.get("content") or "").strip():
        return msg
    return {**msg, "content": content}


def _with_approval_note(msg: dict) -> dict:
    """Append this turn's ask-to-run note when a gated action did not run."""
    note = _toolcat.pending_approval_note()
    if not note or not isinstance(msg, dict) or msg.get("tool_calls"):
        return msg
    content = str(msg.get("content") or "")
    if "mios_proposed_action" in content:
        return msg
    return {**msg, "content": (content.rstrip() + "\n\n" + note).strip()}


async def _client_tools_loop(body: dict, client_names: set, chat_id: str,
                             max_iters: int = 6,
                             usage_out: Optional[dict] = None) -> dict:
    """Run only server-injected MiOS tools; return caller-owned calls intact.

    A name shared with the host catalog still belongs to the caller when it
    supplied that tool. Mixed batches return before any host-side execution.
    """
    messages = _client_tools_inject_identity(list(body.get("messages") or []))
    _has_turn_tools, _, _ = _current_turn_tool_evidence(messages)
    if _has_turn_tools and messages and messages[0].get("role") in ("system", "developer"):
        messages[0] = {
            **messages[0],
            "content": str(messages[0].get("content") or "") + "\n\n" + _SYNTHESIS_GROUNDING_ANCHOR,
        }
    _intent = ""
    for _m in reversed(body.get("messages") or []):
        if isinstance(_m, dict) and _m.get("role") == "user":
            _intent = str(_m.get("content") or "")
            break
    if not client_names and body.get("tools"):
        client_names = {((t.get("function") or {}).get("name") or t.get("name"))
                        for t in (body.get("tools") or []) if isinstance(t, dict)}
    _action_cats = _toolcat.action_match(_intent, body.get("messages"))

    if str(body.get("tool_choice") or "").strip().lower() == "none":
        tools = []
        _mios_sel = []
    else:
        has_mios_verbs = any(_name_is_verb(n) for n in client_names if n)
        if has_mios_verbs or len(client_names) >= DEFAULT_TOOL_CAP:
            log.info("client harness tools detected (%d tools, mios_verbs=%s) -> no semantic "
                     "MiOS selection; the SSOT tool catalogue is still merged",
                     len(client_names), has_mios_verbs)
            _mios_sel = []
        else:
            if callable(_select_child_tools):
                _mios_sel = await _select_child_tools(
                    _client_tools_mios_surface(), _intent, DEFAULT_TOOL_CAP)
                _mios_sel = [t for t in _mios_sel
                             if ((t.get("function") or {}).get("name") or t.get("name")) not in client_names]
            else:
                _mios_sel = []
        # The SSOT tool catalogue reaches EVERY client-tools caller (Hermes TUI,
        # Open WebUI, any OpenAI client), whatever tools it brought. A name or a
        # verb the caller already supplies stays the caller's (its own policy).
        _client_verbs: set = set()
        for _cn in client_names:
            if _cn and _name_is_verb(_cn):
                try:
                    _client_verbs.add(_resolve_verb_key(_cn) if callable(_resolve_verb_key) else _cn)
                except Exception:  # noqa: BLE001
                    _client_verbs.add(_cn)
        _catalogue = (_toolcat.catalogue_tools(
            _VERB_CATALOG, _verb_to_openai_tool, exclude_names=client_names,
            exclude_verbs=_client_verbs) if callable(_verb_to_openai_tool) else [])
        _sel_names = {((t.get("function") or {}).get("name") or t.get("name")) for t in _mios_sel}
        _mios_sel = list(_mios_sel) + [
            t for t in _catalogue
            if ((t.get("function") or {}).get("name") or t.get("name")) not in _sel_names]
        if _catalogue:
            log.info("client-tools: %d SSOT catalogue tool(s) merged beside %d client tool(s)%s",
                     len(_catalogue), len(client_names),
                     (" for " + "+".join(_action_cats)) if _action_cats else "")

        raw_tools = [t for t in (body.get("tools") or []) if isinstance(t, dict)] + _mios_sel
        seen_names = set()
        tools = []
        for t in raw_tools:
            tname = (t.get("function") or {}).get("name") or t.get("name")
            if tname and tname in seen_names:
                continue
            if tname:
                seen_names.add(tname)
            tools.append(t)

    server_names = {((t.get("function") or {}).get("name") or t.get("name"))
                    for t in _mios_sel}
    base_req: dict = {"model": _TOOL_BACKEND_MODEL, "stream": False,
                      "parallel_tool_calls": False}
    if tools:
        base_req["tools"] = tools
    _tc_none = str(body.get("tool_choice") or "").strip().lower() == "none"
    for _k in ("temperature", "top_p", "max_tokens", "tool_choice", "parallel_tool_calls"):
        if _k == "tool_choice" and (_tc_none or not tools):
            continue  # a tool_choice with no tools makes OpenAI backends reject the call
        if _k in body and body[_k] is not None:
            base_req[_k] = body[_k]
    if tools and "temperature" not in base_req:
        # Low default temperature stabilizes local JSON tool calling and curbs
        # speculative prose when the caller leaves temperature unspecified.
        base_req["temperature"] = 0.15
    base_req["chat_template_kwargs"] = {"enable_thinking": False}
    _seen: set = set()
    _guardrail_retries = 0
    _max_iters = max(1, max_iters)
    server_results = False
    _force_choice = None
    _approval_pending = False
    for _iter_idx in range(_max_iters):
        req = dict(base_req)
        if _force_choice and tools:
            req["tool_choice"] = _force_choice
        _force_choice = None
        req["messages"] = messages
        resp = await _client_tools_backend(req)
        _accumulate_usage(usage_out, resp)
        msg = ((resp.get("choices") or [{}])[0] or {}).get("message") or {}
        if tools:
            msg = _salvage_inline_tool_calls(msg, tools, chat_id)
            msg = _rewrite_stale_search_year(msg, messages)
        tcs = msg.get("tool_calls") or []
        if not tcs:
            _content_str = str(msg.get("content") or "").strip()
            if _content_str:
                if (tools and _action_cats and "__refusal" not in _seen
                        and str(base_req.get("tool_choice") or "").strip().lower() != "none"
                        and _iter_idx + 1 < _max_iters and _toolcat.is_refusal(_content_str)):
                    _seen.add("__refusal")
                    log.warning("client-tools: refusal-type answer to a %s request -> one forced tool retry",
                                "+".join(_action_cats))
                    messages.append(msg)
                    messages.append({"role": "system", "content": _toolcat.refusal_correction(
                        [_toolcat.tool_name(t) for t in tools])})
                    _force_choice = "required"
                    continue
                if (tools and str(base_req.get("tool_choice") or "").strip().lower() != "none"
                        and _FALSE_WINDOW_CLAIM_RE.search(_content_str)
                        and _guardrail_retries < 2
                        and _iter_idx + 1 < _max_iters):
                    _guardrail_retries += 1
                    messages.append(msg)
                    messages.append({
                        "role": "system",
                        "content": (
                            "CORRECTION: `open_app` / `launch_windows_app` cold-starts applications directly "
                            "and does NOT require a window to already be open. Call `mios_apps` / `app_search` / "
                            "`mios_find` if you need to discover installed apps, or call `open_app` / "
                            "`launch_windows_app` directly."
                        ),
                    })
                    continue
                if tools and str(base_req.get("tool_choice") or "").strip().lower() != "none":
                    missing_tool, nudge_text = _missing_required_client_tool(messages, tools)
                    if missing_tool and f"__nudge:{missing_tool}" not in _seen:
                        _seen.add(f"__nudge:{missing_tool}")
                        log.warning(
                            "client-tools: model skipped required tool %r -> forcing single tool call",
                            missing_tool,
                        )
                        narrow_tools = [
                            t for t in tools
                            if isinstance(t, dict)
                            and ((t.get("function") or {}).get("name") or t.get("name")) == missing_tool
                        ] or tools
                        for _choice in (
                            {"type": "function", "function": {"name": missing_tool}},
                            "required",
                        ):
                            nudge_req = dict(base_req)
                            nudge_req["tools"] = narrow_tools
                            nudge_req["max_tokens"] = min(int(nudge_req.get("max_tokens") or 256), 256)
                            nudge_req["messages"] = list(messages) + [
                                {"role": "system", "content": nudge_text},
                            ]
                            nudge_req["tool_choice"] = _choice
                            try:
                                nudge_resp = await _client_tools_backend(nudge_req)
                                _accumulate_usage(usage_out, nudge_resp)
                                nudge_msg = ((nudge_resp.get("choices") or [{}])[0] or {}).get("message") or {}
                                nudge_msg = _salvage_inline_tool_calls(nudge_msg, narrow_tools, chat_id)
                                nudge_msg = _rewrite_stale_search_year(nudge_msg, messages)
                                if nudge_msg.get("tool_calls"):
                                    return nudge_msg
                            except Exception as exc:  # noqa: BLE001 -- try next choice / degrade-open
                                log.warning("client-tools missing-tool nudge (%s, %r) failed: %s",
                                            missing_tool, _choice, type(exc).__name__)
                return _with_approval_note(
                    await _apply_client_tools_verity(msg, messages, base_req, usage_out=usage_out))
            break
        _guard_err = _validate_client_tool_calls(tcs)
        if _guard_err and _guardrail_retries < 2 and _iter_idx + 1 < _max_iters:
            _guardrail_retries += 1
            log.warning("client-tools guardrail rejected shell/code tool call (retry %d): %s",
                        _guardrail_retries, _guard_err[:120])
            messages.append(msg)
            for _gtc in tcs:
                messages.append({
                    "role": "tool",
                    "tool_call_id": _gtc.get("id") or "guardrail",
                    "content": json.dumps({"success": False, "error": _guard_err}),
                })
            messages.append({"role": "system", "content": _guard_err})
            continue
        # Catalog membership alone is not authorization: an unadvertised alias
        # must not turn a caller-owned tool into a host action.
        call_names = [(tc.get("function") or {}).get("name", "") for tc in tcs]
        if any(name not in server_names or not _client_tools_is_mios(name, client_names)
               for name in call_names):
            return msg
        messages.append(msg)
        for tc in tcs:
            signature = _tool_call_sig(tc)
            if signature in _seen:
                messages.append({"role": "tool", "tool_call_id": tc.get("id"),
                    "content": json.dumps({"success": False,
                        "stderr": "Duplicate tool call detected; this action was not repeated."})})
                continue
            _seen.add(signature)
            fn = tc.get("function") or {}
            try:
                args = _loads_lenient(fn.get("arguments") or "{}")
            except Exception:  # noqa: BLE001
                args = {}
            try:
                result = await dispatch_mios_verb(
                    _resolve_verb_key(fn.get("name", "")), args, session_id=chat_id)
            except Exception as e:  # noqa: BLE001
                result = {"success": False, "stderr": f"dispatch error: {e}"}
            if isinstance(result, dict) and result.get("hitl_blocked"):
                _approval_pending = True
            _err = _format_tool_error(result)
            if _err:
                result = _err
            messages.append({
                "role": "tool", "tool_call_id": tc.get("id"),
                "content": json.dumps(result)[:4000]})
            server_results = True
        if _approval_pending and "__approval" not in _seen:
            _seen.add("__approval")
            messages.append({"role": "system", "content": (
                "APPROVAL PENDING: a requested desktop action did NOT run; it waits for the "
                "operator's OK. Do not claim it ran. Say which action is waiting and that "
                "replying yes runs it.")})
    if not server_results:
        raise _ClientToolsBackendError("The tool backend returned no actionable response")
    # Synthesis is justified only by actual server execution results. Keep all
    # evidence, and never hand already-executed calls back to the caller.
    final_req = dict(base_req)
    for key in ("tools", "tool_choice", "parallel_tool_calls"):
        final_req.pop(key, None)
    final_req["messages"] = messages
    response = await _client_tools_backend(final_req)
    _accumulate_usage(usage_out, response)
    message = ((response.get("choices") or [{}])[0] or {}).get("message") or {}
    if str(message.get("content") or "").strip() and not message.get("tool_calls"):
        return _with_approval_note(
            await _apply_client_tools_verity(message, messages, base_req, usage_out=usage_out))
    raise _ClientToolsBackendError("The tool backend could not summarize the execution results")

def _client_tools_wrap(msg: dict, chat_id: str, model: str,
                       usage: Optional[dict] = None) -> dict:
    out = {
        "id": chat_id, "object": "chat.completion", "model": model,
        "created": int(time.time()),
        "choices": [{
            "index": 0, "message": msg,
            "finish_reason": "tool_calls" if msg.get("tool_calls") else "stop"}],
    }
    if isinstance(usage, dict) and usage:
        out["usage"] = usage
    return out

async def _client_tools_sse(msg: dict, chat_id: str,
                            model: str,
                            usage: Optional[dict] = None) -> AsyncGenerator[bytes, None]:
    base = {"id": chat_id, "object": "chat.completion.chunk", "created": int(time.time()), "model": model}

    def _chunk(delta: dict, finish: Optional[str] = None) -> bytes:
        return ("data: " + json.dumps({
            **base, "choices": [{"index": 0, "delta": delta,
                                 "finish_reason": finish}]}) + "\n\n").encode("utf-8")

    yield _chunk({"role": "assistant"})
    _rsn = msg.get("reasoning_content") or msg.get("reasoning")
    if _rsn:
        yield _chunk({"reasoning_content": _rsn, "reasoning": _rsn})
    tcs = msg.get("tool_calls") or []
    if tcs:
        for _i, tc in enumerate(tcs):
            fn = tc.get("function") or {}
            yield _chunk({"tool_calls": [{
                "index": _i, "id": tc.get("id"), "type": "function",
                "function": {"name": fn.get("name", ""),
                             "arguments": fn.get("arguments", "") or ""}}]})
        yield _chunk({}, finish="tool_calls")
    else:
        if msg.get("content"):
            yield _chunk({"content": msg["content"]})
        yield _chunk({}, finish="stop")
    if isinstance(usage, dict) and usage:
        yield ("data: " + json.dumps({
            **base, "choices": [], "usage": usage}) + "\n\n").encode("utf-8")
    yield b"data: [DONE]\n\n"

async def _client_tools_stream_relay(body: dict, chat_id: str, model: str) -> Any:
    _url, _mdl = await _pick_tool_backend()
    _ctx = _tool_ctx()
    tbody = dict(body)
    tbody["model"] = _mdl
    tbody["messages"] = _client_tools_inject_identity(list(body.get("messages") or []))
    tbody["chat_template_kwargs"] = {"enable_thinking": True}
    tbody["stream"] = True
    tbody.setdefault("parallel_tool_calls", False)
    for _k in ("mios_flags", "_allow_write", "num_ctx"):
        tbody.pop(_k, None)
    if str(tbody.get("tool_choice") or "").strip().lower() == "none":
        tbody.pop("tools", None)
        tbody.pop("tool_choice", None)
    try:
        tbody = _prune_request_to_context_budget(tbody, max_ctx=_ctx)
    except Exception as _e:  # noqa: BLE001
        log.warning("client-tools stream relay context pruning failed: %s", _e)
    headers = {"content-type": "application/json"}
    _hp = _url.split("://")[-1].split("/")[0]
    if _BACKEND_KEY and _hp in _AUTH_HOSTPORTS:
        headers["authorization"] = f"Bearer {_BACKEND_KEY}"
    url = f"{_url}/chat/completions"
    client = await _safe_get_client()

    async def _gen() -> AsyncGenerator[bytes, None]:
        try:
            async with client.stream(
                    "POST", url,
                    content=json.dumps(tbody).encode("utf-8"),
                    headers=headers) as resp:
                async for chunk in resp.aiter_bytes():
                    yield chunk
        except Exception as e:  # noqa: BLE001
            log.warning("client-tools stream relay failed: %s", e)
            yield ("data: " + json.dumps(
                {"choices": [{"delta": {"content": f"[tool backend error: {e}]"}}]})
                + "\n\n").encode("utf-8")
            yield b"data: [DONE]\n\n"

    return StreamingResponse(_gen(), media_type="text/event-stream")


def _client_tools_error(message: str, status: int, *, param=None, code=None):
    return JSONResponse(status_code=status, content={"error": {
        "message": message, "type": "invalid_request_error" if status == 400 else "server_error",
        "param": param, "code": code}})


async def _client_namespace_tools_complete(body: dict, streaming: bool, chat_id: str,
                                           model: str) -> Any:
    """Adapt caller-owned namespace tools without entering the host tool loop."""
    from mios_mcp_schema import ClientToolProjection, ClientToolSchemaError, ClientToolResponseError
    from mios_pipe.access.authn import _apply_outbound_auth
    from mios_lanes_resolver import _pick_client_inference_backend
    try:
        projection = await asyncio.to_thread(ClientToolProjection, body)
    except ClientToolSchemaError as exc:
        return _client_tools_error(str(exc), 400, param=exc.param, code="invalid_tool_schema")
    request = {k: v for k, v in projection.body.items()
               if k not in ("mios_flags", "_allow_write", "num_ctx")}
    endpoint, selected_model = await _pick_client_inference_backend(body.get('model'))
    request["model"], request["stream"] = selected_model, bool(streaming)
    headers = {"Content-Type": "application/json"}
    _apply_outbound_auth(headers, endpoint)
    client = await _safe_get_client()
    url = endpoint.rstrip("/") + "/chat/completions"
    if not streaming:
        try:
            reply = await client.post(url, json=request, headers=headers)
            content = reply.json()
            if reply.status_code >= 400:
                return JSONResponse(content=content, status_code=reply.status_code)
            content = await asyncio.to_thread(projection.restore_completion, content)
            content["model"] = model or selected_model
            return JSONResponse(content=content, status_code=reply.status_code)
        except ClientToolResponseError as exc:
            return _client_tools_error(str(exc), 502, code="invalid_backend_tool_call")
        except Exception:
            log.exception("namespace tool completion failed")
            return _client_tools_error("The tool backend is unavailable", 502,
                                       code="inference_unavailable")
    upstream = None
    try:
        req = client.build_request("POST", url, json=request, headers=headers)
        upstream = await client.send(req, stream=True)
        if upstream.status_code >= 400:
            await upstream.aread()
            try:
                content = upstream.json()
            except Exception:
                content = {"error": {"message": "The tool backend rejected the request",
                                     "type": "server_error"}}
            await upstream.aclose()
            return JSONResponse(content=content, status_code=upstream.status_code)
    except Exception:
        if upstream is not None:
            await upstream.aclose()
        return _client_tools_error("The tool backend is unavailable", 502,
                                   code="inference_unavailable")
    except BaseException:
        if upstream is not None:
            await upstream.aclose()
        raise

    async def chunks():
        try:
            async for chunk in projection.restore_sse(upstream.aiter_lines(), model or selected_model):
                yield chunk
        except Exception as exc:
            log.warning("namespace tool stream failed: %s", type(exc).__name__)
            error = {"error": {"message": "The tool stream failed before completion",
                               "type": "server_error", "code": "invalid_backend_tool_call"
                               if isinstance(exc, ClientToolResponseError) else "inference_unavailable"}}
            yield ("data: " + json.dumps(error) + "\n\n").encode()
            yield b"data: [DONE]\n\n"
        finally:
            await upstream.aclose()
    from starlette.background import BackgroundTask
    return StreamingResponse(chunks(), media_type="text/event-stream",
                             background=BackgroundTask(upstream.aclose))

async def _client_tools_complete(body: dict, streaming: bool, chat_id: str,
                                 model: str) -> Any:
    if any(isinstance(tool, dict) and tool.get("type") in ("namespace", "custom")
           for tool in body.get("tools") or []):
        return await _client_namespace_tools_complete(body, streaming, chat_id, model)
    client_names: set = set()
    for _t in (body.get("tools") or []):
        try:
            client_names.add((_t.get("function") or {}).get("name") or _t.get("name"))
        except Exception:  # noqa: BLE001
            continue
    out_model = model or _TOOL_BACKEND_MODEL
    try:
        usage: dict = {}
        final_msg = await _client_tools_loop(body, client_names, chat_id, usage_out=usage)
        for _i, _tc in enumerate(final_msg.get("tool_calls") or []):
            if isinstance(_tc, dict) and not _tc.get("id"):
                _tc["id"] = f"call_{chat_id}_{_i}"
        if not usage:
            try:
                import mios_tokenize
                pt = mios_tokenize.count_messages(body.get("messages") or [], tools=body.get("tools") or None)
                ct = mios_tokenize.count_text(
                    str(final_msg.get("content") or "")
                    + json.dumps(final_msg.get("tool_calls") or [])
                )
                usage = {"prompt_tokens": max(1, int(pt)), "completion_tokens": max(1, int(ct)),
                         "total_tokens": max(1, int(pt)) + max(1, int(ct))}
            except Exception:  # noqa: BLE001
                usage = {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        if not streaming:
            return JSONResponse(
                content=_client_tools_wrap(final_msg, chat_id, out_model, usage=usage))
        return StreamingResponse(
            _client_tools_sse(final_msg, chat_id, out_model, usage=usage),
            media_type="text/event-stream")
    except _ClientToolsBackendError as exc:
        return _client_tools_error(str(exc), 502, code="inference_unavailable")
    except Exception as exc:  # noqa: BLE001 -- original-request replay may repeat an action
        log.warning("client-tools hybrid loop failed: %s", type(exc).__name__)
        return _client_tools_error("The tool request could not be completed", 502,
                                   code="client_tools_failed")

async def _client_tools_relay(body: dict, streaming: bool) -> Any:
    """Degrade path: the original verbatim passthrough (browser tools only). Used
    when the hybrid loop errors so a smart-window browsing turn still works."""
    _ctx = _tool_ctx()
    tbody = dict(body)
    tbody["model"] = _TOOL_BACKEND_MODEL
    for _k in ("mios_flags", "_allow_write", "num_ctx"):
        tbody.pop(_k, None)
    if str(tbody.get("tool_choice") or "").strip().lower() == "none":
        tbody.pop("tools", None)
        tbody.pop("tool_choice", None)
    try:
        tbody = _prune_request_to_context_budget(tbody, max_ctx=_ctx)
    except Exception as _e:  # noqa: BLE001
        log.warning("client-tools relay context pruning failed: %s", _e)
    headers = {"content-type": "application/json"}
    _hp = _TOOL_BACKEND.split("://")[-1].split("/")[0]
    if _BACKEND_KEY and _hp in _AUTH_HOSTPORTS:
        headers["authorization"] = f"Bearer {_BACKEND_KEY}"
    url = f"{_TOOL_BACKEND}/chat/completions"
    client = await _safe_get_client()
    if not streaming:
        tbody["stream"] = False
        try:
            r = await client.post(
                url, content=json.dumps(tbody).encode("utf-8"), headers=headers)
            return JSONResponse(content=r.json(), status_code=r.status_code)
        except Exception as e:  # noqa: BLE001
            log.warning("client-tools relay backend failed: %s", e)
            return JSONResponse(
                content={"error": {"message": "The tool backend is unavailable",
                                   "type": "server_error"}}, status_code=502)

    async def _gen() -> AsyncGenerator[bytes, None]:
        tbody["stream"] = True
        try:
            async with client.stream(
                    "POST", url,
                    content=json.dumps(tbody).encode("utf-8"),
                    headers=headers) as resp:
                async for chunk in resp.aiter_bytes():
                    yield chunk
        except Exception as e:  # noqa: BLE001
            log.warning("client-tools relay stream failed: %s", e)
            yield ("data: " + json.dumps(
                {"choices": [{"delta": {"content": f"[tool backend error: {e}]"}}]})
                + "\n\n").encode("utf-8")
            yield b"data: [DONE]\n\n"

    return StreamingResponse(_gen(), media_type="text/event-stream")
