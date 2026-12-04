# AI-hint: OpenAI streaming SSE chunk + status-emit primitives extracted from server.py (refactor WS R2 leaf wave).
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import asyncio
import json
import logging
import math
import os
import re
import time
import uuid
import inspect
from typing import Any, Optional


class ChatStreamError(ValueError):
    """Public stream failure code; never carries an upstream body or secret."""


def visible_thinking_payload(payload, *, model_config=None, caller_template=None):
    """Request the maintained template mode only for visible model stages.

    A caller/model's exact boolean opt-out wins. No model-name guessing and no
    invented reasoning: a template may legitimately return content without it.
    Other payload fields, template options and all caller budgets stay intact.
    """
    out = dict(payload)
    template = dict(out.get("chat_template_kwargs") or {})
    model_template = (model_config or {}).get("chat_template_kwargs") or {}
    caller_template = caller_template if isinstance(caller_template, dict) else {}
    modes = [value.get("enable_thinking") for value in (template, model_template, caller_template)
             if isinstance(value, dict) and type(value.get("enable_thinking")) is bool]
    template["enable_thinking"] = not any(value is False for value in modes)
    out["chat_template_kwargs"] = template
    return out


def target_thinking_config(endpoint, model, registry=None, binding=None):
    """Find explicit model template policy by exact resolved endpoint/model."""
    if registry is None:
        from mios_pipe.routing import agentreg
        registry = agentreg._AGENT_REGISTRY
        if binding is None and callable(agentreg._agent_binding):
            binding = lambda cfg: agentreg._agent_binding(cfg, None)
    def key(value):
        return str(value or "").rstrip("/").removesuffix("/chat/completions").removesuffix("/v1").lower()
    modes = []
    for cfg in (registry or {}).values():
        if not isinstance(cfg, dict):
            continue
        ep, name = binding(cfg) if binding else (cfg.get("endpoint"), cfg.get("model"))
        if key(ep) == key(endpoint) and str(name or "") == str(model or ""):
            value = (cfg.get("chat_template_kwargs") or {}).get("enable_thinking")
            if type(value) is bool:
                modes.append(value)
    return {"chat_template_kwargs": {"enable_thinking": not any(v is False for v in modes)}} if modes else {}


class ParticipantStream:
    """Stable identity and monotonic sequence for one real model/stage stream."""
    def __init__(self, turn, key, *, model, lane, stage):
        self.id = "ps_" + uuid.uuid5(uuid.NAMESPACE_URL, f"mios:{turn}:{stage}:{key}").hex
        self.agent, self.model, self.lane, self.stage = str(key), str(model), str(lane), str(stage)
        self.sequence = 0

    def event(self, kind, *, text=None, model=None, finish_reason=None, error=None):
        if model:
            self.model = str(model)
        result = {"id": self.id, "agent": self.agent, "model": str(model or self.model),
                  "lane": self.lane, "stage": self.stage,
                  "sequence": self.sequence, "kind": kind}
        self.sequence += 1
        if text is not None:
            result["text"] = text
        if finish_reason is not None:
            result["finish_reason"] = finish_reason
        if error is not None:
            result["error"] = error
        return result


async def emit_stream_event(callback, value):
    if callback is not None:
        result = callback(value)
        if inspect.isawaitable(result):
            await result


async def drain_stream_task(task, queue, *, keepalive_s=5.0):
    """Drain a bounded producer without a sentinel that could block cleanup."""
    pending = None
    try:
        while True:
            if pending is None:
                pending = asyncio.create_task(queue.get())
            done, _ = await asyncio.wait((pending, task), timeout=keepalive_s,
                                         return_when=asyncio.FIRST_COMPLETED)
            if pending.done():
                item, pending = pending.result(), None
                yield item
            elif task in done:
                if not queue.empty():
                    item, pending = await pending, None
                    yield item
                    continue
                await task
                return
            elif not done:
                yield None
    finally:
        if pending is not None:
            pending.cancel()
            await asyncio.gather(pending, return_exceptions=True)


async def bounded_response_bytes(response, limit=8 * 1024 * 1024):
    """Read identity-encoded raw bytes before decoding or line buffering."""
    encodings = [value for key, value in (getattr(response, "headers", {}) or {}).items()
                 if str(key).lower() == "content-encoding"]
    if any(str(value).strip().lower() not in {"", "identity"} for value in encodings):
        raise ChatStreamError("unsupported_content_encoding")
    consumed = 0
    # A compatible in-process transport may supply an already-read identity
    # response. Native streamed responses always take the raw iterator below.
    if getattr(response, "is_stream_consumed", False):
        block = response.content
        if len(block) > limit:
            raise ChatStreamError("stream_size_limit")
        yield block
        return
    async for block in response.aiter_raw():
        consumed += len(block)
        if consumed > limit:
            raise ChatStreamError("stream_size_limit")
        yield block


async def bounded_response_body(response):
    return b"".join([block async for block in bounded_response_bytes(response)])


async def bounded_response_lines(response):
    pending = bytearray()
    skip_lf = False
    async for block in bounded_response_bytes(response):
        if not block:
            continue
        pending.extend(block)
        if skip_lf:
            if pending[0] == 10:
                del pending[0]
            skip_lf = False
        while True:
            cr, lf = pending.find(b"\r"), pending.find(b"\n")
            ends = [value for value in (cr, lf) if value >= 0]
            if not ends:
                break
            end = min(ends)
            is_cr = pending[end] == 13
            raw = bytes(pending[:end]);del pending[:end + 1]
            if is_cr:
                if pending:
                    if pending[0] == 10:
                        del pending[0]
                else:
                    skip_lf = True
            # UTF-8 code points may span transport chunks, never a CR/LF byte.
            # Decode only complete physical lines (or the final EOF remainder).
            yield raw.decode("utf-8")
    if pending:
        yield bytes(pending).decode("utf-8")


async def collect_chat_stream(client, url, payload, *, headers, timeout, on_delta, on_http_error=None):
    """Read genuine OpenAI deltas with backpressure and a bounded accumulator.

    Tool fragments are assembled for the existing executor; no tool runs here.
    A partial/malformed/unacknowledged stream never becomes a successful result.
    """
    body = {**payload, "stream": True}
    content, reasoning, calls = [], [], {}
    finish, served, usage = None, str(body.get("model") or ""), None
    consumed = 0
    buffered = False

    async def consume(raw):
        nonlocal finish, served, usage
        if not isinstance(raw, dict) or raw.get("error"):
            raise ChatStreamError("upstream_error")
        if isinstance(raw.get("model"), str):
            served = raw["model"]
        if raw.get("usage") is not None:
            usage = raw["usage"]
        for choice in raw.get("choices") or []:
            if not isinstance(choice, dict) or choice.get("index", 0) != 0:
                raise ChatStreamError("invalid_choice")
            delta = choice.get("delta") or {}
            if not isinstance(delta, dict):
                raise ChatStreamError("invalid_delta")
            if finish is not None and (delta or choice.get("finish_reason") is not None):
                raise ChatStreamError("delta_after_finish")
            for channel, text in (("reasoning", delta.get("reasoning_content") or delta.get("reasoning")),
                                  ("content", delta.get("content"))):
                if text is not None and not isinstance(text, str):
                    raise ChatStreamError("invalid_delta")
                if text:
                    (content if channel == "content" else reasoning).append(text)
                    await emit_stream_event(on_delta, {"kind": channel, "text": text, "model": served,
                        **({"buffered": True} if buffered else {})})
            for call in delta.get("tool_calls") or []:
                index = call.get("index", 0)
                if type(index) is not int or not 0 <= index < 128:
                    raise ChatStreamError("invalid_tool_index")
                row = calls.setdefault(index, {"id": "", "type": "function", "function": {"name": "", "arguments": ""}})
                if call.get("id"):
                    if row["id"] and row["id"] != call["id"]:
                        raise ChatStreamError("conflicting_tool_id")
                    row["id"] = str(call["id"])
                for key in ("name", "arguments"):
                    part = (call.get("function") or {}).get(key)
                    if part is not None:
                        if not isinstance(part, str):
                            raise ChatStreamError("invalid_tool_delta")
                        row["function"][key] += part
            if choice.get("finish_reason") is not None:
                finish = choice["finish_reason"]

    stream_headers = {key: value for key, value in (headers or {}).items()
                      if str(key).lower() != "accept-encoding"}
    stream_headers["Accept-Encoding"] = "identity"
    async with client.stream("POST", url, content=json.dumps(body).encode(),
                             headers=stream_headers, timeout=timeout) as response:
        encodings = [value for key, value in (getattr(response, "headers", {}) or {}).items()
                     if str(key).lower() == "content-encoding"]
        if any(str(value).strip().lower() not in {"", "identity"} for value in encodings):
            raise ChatStreamError("unsupported_content_encoding")
        if response.status_code != 200:
            if on_http_error is not None:
                await emit_stream_event(on_http_error, response)
            raise ChatStreamError("upstream_http_error")
        pending, plain = [], []
        saw_sse = False
        async for line in bounded_response_lines(response):
            if line.startswith("data:"):
                saw_sse = True
                pending.append(line[5:].lstrip())
            elif line and not line.startswith((":", "event:", "id:", "retry:")):
                if saw_sse:
                    raise ChatStreamError("invalid_sse")
                plain.append(line)
                continue
            # Some compatible engines omit blank separators. A complete single
            # JSON data line is already one event; multiline data remains joined.
            data = "\n".join(pending)
            if not data:
                continue
            if data == "[DONE]":
                pending.clear()
                break
            try:
                raw = json.loads(data)
            except ValueError:
                if not line:
                    raise ChatStreamError("invalid_sse_json")
                continue
            pending.clear()
            await consume(raw)
        if pending:
            raise ChatStreamError("truncated_sse")
        if plain:
            # A compatible endpoint may ignore stream=True. Preserve its actual
            # completion, explicitly marked buffered rather than faking tokens.
            buffered = True
            try:
                raw = json.loads("\n".join(plain))
                choices = []
                for choice in raw.get("choices") or []:
                    message = dict(choice["message"])
                    if message.get("tool_calls"):
                        message["tool_calls"] = [{**call, "index": i} for i, call in enumerate(message["tool_calls"])]
                    choices.append({**choice, "delta": message})
                await consume({**raw, "choices": choices})
            except (ValueError, KeyError, TypeError):
                raise ChatStreamError("invalid_completion_fallback") from None
    if finish not in ("stop", "tool_calls"):
        raise ChatStreamError("incomplete_stream")
    message = {"role": "assistant", "content": "".join(content)}
    if reasoning:
        message["reasoning_content"] = "".join(reasoning)
    if calls:
        message["tool_calls"] = [calls[i] for i in sorted(calls)]
    if finish == "tool_calls" and not calls:
        raise ChatStreamError("missing_tool_calls")
    if calls and finish != "tool_calls":
        raise ChatStreamError("invalid_tool_acknowledgement")
    return {"model": served, "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": usage, "buffered": buffered}


async def read_chat_request(request, *, loads, ingress_key, client_tools_passthrough,
                            has_client_tools):
    """Validate the body and route-local credentials before streaming headers."""
    from starlette.responses import JSONResponse

    try:
        body_bytes = await request.body()
        body = loads(body_bytes.decode("utf-8", errors="replace")) if body_bytes else {}
    except json.JSONDecodeError:
        return None, JSONResponse(
            content={"error": {"message": "invalid JSON body",
                               "type": "invalid_request_error"}},
            status_code=400,
        )

    if not isinstance(body, dict):
        return None, JSONResponse(status_code=400, content={"error": {
            "message": "body must be a JSON object", "type": "invalid_request_error"}})
    messages = body.get("messages")
    if not messages or not isinstance(messages, list):
        return None, JSONResponse(
            content={"error": {"message": "you must provide a 'messages' array",
                               "type": "invalid_request_error",
                               "param": "messages", "code": None}},
            status_code=400)
    if body.get("stream_options") is not None and not isinstance(body["stream_options"], dict):
        return None, JSONResponse(status_code=400, content={"error": {
            "message": "stream_options must be a JSON object", "type": "invalid_request_error",
            "param": "stream_options", "code": None}})

    plain = str(body.get("tool_choice") or "").strip().lower() == "none"
    if ingress_key and (plain or (client_tools_passthrough and has_client_tools(body))):
        credential = (request.headers.get("authorization") or "").removeprefix("Bearer ").strip()
        allowed = credential == ingress_key
        if plain and not allowed:
            from mios_pipe.access.authn import _check_inbound_principal
            allowed = bool(_check_inbound_principal(credential))
        if not allowed:
            return None, JSONResponse(status_code=401, content={"error": {
                "message": "unauthorized", "type": "invalid_request_error"}})
    return body, None


def _completion_events(response, *, model: str, include_usage: bool):
    """Preserve a plain completion's choices when a routed reply is not SSE."""
    if isinstance(response, dict):
        payload = response
    else:
        payload = json.loads(response.body)
    if not isinstance(payload, dict):
        raise ValueError("invalid completion object")
    if "error" in payload or getattr(response, "status_code", 200) >= 400:
        error = payload.get("error") or {
            "message": "The chat backend rejected the request",
            "type": "server_error", "code": getattr(response, "status_code", None),
        }
        yield ("data: " + json.dumps({"error": error}) + "\n\n").encode("utf-8")
        yield _sse_done()
        return
    choices = payload.get("choices")
    if not isinstance(choices, list) or not choices:
        raise ValueError("completion has no choices")
    base = {
        "id": payload.get("id") or f"chatcmpl-{uuid.uuid4().hex[:24]}",
        "object": "chat.completion.chunk",
        "created": payload.get("created", int(time.time())),
        "model": payload.get("model") or model,
    }
    for key in ("system_fingerprint", "service_tier"):
        if key in payload:
            base[key] = payload[key]
    for position, choice in enumerate(choices):
        message = choice.get("message")
        if not isinstance(message, dict):
            raise ValueError("completion has no message")
        delta = dict(message)
        if isinstance(delta.get("tool_calls"), list):
            delta["tool_calls"] = [
                {**call, "index": index} for index, call in enumerate(delta["tool_calls"])
            ]
        index = choice.get("index", position)
        chunk = {**base, "choices": [{"index": index, "delta": delta,
                                      "finish_reason": None}]}
        if "logprobs" in choice:
            chunk["choices"][0]["logprobs"] = choice["logprobs"]
        yield ("data: " + json.dumps(chunk) + "\n\n").encode("utf-8")
        chunk["choices"] = [{"index": index, "delta": {},
                              "finish_reason": choice.get("finish_reason", "stop")}]
        yield ("data: " + json.dumps(chunk) + "\n\n").encode("utf-8")
    if include_usage and payload.get("usage") is not None:
        yield ("data: " + json.dumps({**base, "choices": [], "usage": payload["usage"]})
               + "\n\n").encode("utf-8")
    yield _sse_done()


def deferred_chat_response(response_factory, *, keepalive_s: float,
                           model: str, include_usage: bool = False):
    """Start SSE before routing, retaining one context through planning and output.

    The bounded queue provides backpressure. Only the consumer times out while
    waiting: a heartbeat never cancels model work. Disconnects cancel the owner
    task, which closes the returned stream and its background resources.
    """
    from starlette.responses import StreamingResponse

    if not math.isfinite(keepalive_s) or keepalive_s <= 0:
        raise ValueError("stream keepalive interval must be finite and positive")

    async def events():
        queue = asyncio.Queue(maxsize=1)

        async def produce():
            response = None
            try:
                response = await response_factory()
                if isinstance(response, StreamingResponse):
                    async for chunk in response.body_iterator:
                        await queue.put(chunk)
                else:
                    for chunk in _completion_events(response, model=model,
                                                    include_usage=include_usage):
                        await queue.put(chunk)
            finally:
                close = getattr(getattr(response, "body_iterator", None), "aclose", None)
                for cleanup in (close, getattr(response, "background", None)):
                    if cleanup is not None:
                        try:
                            await cleanup()
                        except Exception as exc:
                            # Cleanup cannot retroactively turn a completed stream
                            # into another completion/error or expose private data.
                            logging.getLogger(__name__).warning(
                                "stream cleanup failed (%s)", type(exc).__name__)

        producer = asyncio.create_task(produce())
        pending = None
        try:
            yield b": keepalive\n\n"
            while True:
                if pending is None:
                    pending = asyncio.create_task(queue.get())
                done, _ = await asyncio.wait(
                    (pending, producer), timeout=keepalive_s,
                    return_when=asyncio.FIRST_COMPLETED)
                if pending.done():
                    chunk, pending = pending.result(), None
                    yield chunk
                elif producer in done:
                    # Drain any final queued chunk before observing completion.
                    if not queue.empty():
                        chunk, pending = await pending, None
                        yield chunk
                        continue
                    await producer
                    return
                elif not done:
                    yield b": keepalive\n\n"
        except Exception:
            # Headers have already been sent; failures stay on the SSE wire.
            # Exception strings may contain upstream credentials or private data.
            yield b'data: {"error":{"message":"The chat pipeline failed","type":"server_error","code":"pipeline_error"}}\n\n'
            yield _sse_done()
        finally:
            tasks = [producer] + ([pending] if pending is not None else [])
            for task in tasks:
                if not task.done():
                    task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    return disconnect_aware_response(StreamingResponse(
        events(), media_type="text/event-stream",
        headers={"Cache-Control": "no-cache", "X-Accel-Buffering": "no"}))


def disconnect_aware_response(response):
    """Watch ASGI disconnects even while upstream awaits produce no body events."""
    from starlette.responses import StreamingResponse
    from starlette.requests import ClientDisconnect

    if not isinstance(response, StreamingResponse):
        return response

    class DisconnectAwareStreamingResponse(StreamingResponse):
        async def __call__(self, scope, receive, send):
            stream = asyncio.create_task(self.stream_response(send))
            disconnected = asyncio.create_task(self.listen_for_disconnect(receive))
            try:
                done, _ = await asyncio.wait(
                    (stream, disconnected), return_when=asyncio.FIRST_COMPLETED)
                if stream in done:
                    try:
                        await stream
                    except OSError as exc:
                        raise ClientDisconnect() from exc
                else:
                    await disconnected
            finally:
                for task in (stream, disconnected):
                    if not task.done():
                        task.cancel()
                await asyncio.gather(stream, disconnected, return_exceptions=True)
                close = getattr(self.body_iterator, "aclose", None)
                if close is not None:
                    await close()
            if self.background is not None:
                await self.background()

    async def display_events():
        # Format after aggregate queue ordering, never in concurrent producers.
        # One previous heading bounds state independently of participant count.
        display = _ParticipantDisplay()
        try:
            async for chunk in response.body_iterator:
                yield display.render(chunk)
        finally:
            close = getattr(response.body_iterator, "aclose", None)
            if close is not None:
                await close()

    wrapped = DisconnectAwareStreamingResponse(
        display_events(), status_code=response.status_code,
        media_type=response.media_type, background=response.background)
    wrapped.raw_headers = response.raw_headers
    return wrapped


STATUS_AS_REASONING = os.environ.get(
    "MIOS_STATUS_AS_REASONING", "true").lower() not in {"false", "0", "no"}

_DEBUG_ENABLE = False
_SURFACE_DEFAULT = "clean"

def _sse_chunk(content: Optional[str], *, chat_id: str, model: str,
               role: Optional[str] = None,
               finish_reason: Optional[str] = None,
               mios_status: Optional[dict] = None,
               reasoning: Optional[str] = None,
               participant: Optional[dict] = None) -> bytes:
    delta: dict[str, Any] = {}
    if role:
        delta["role"] = role
    if reasoning is not None:
        delta["reasoning_content"] = reasoning
        delta["reasoning"] = reasoning
    if content is not None:
        delta["content"] = content
    chunk = {
        "id": chat_id,
        "object": "chat.completion.chunk",
        "created": int(time.time()),
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason,
        }],
    }
    if mios_status:
        chunk["mios_status"] = mios_status
    if participant is not None:
        chunk["mios_participant"] = {key: value for key, value in participant.items() if key != "text"}
    return ("data: " + json.dumps(chunk) + "\n\n").encode("utf-8")


class _ParticipantDisplay:
    """Request-local fallback headings in actual aggregate emission order."""

    __slots__ = ("previous",)

    def __init__(self):
        self.previous = None

    def render(self, chunk):
        # Managed chunks are complete single SSE frames. Leave arbitrary
        # upstream fragments, Responses events and heartbeat bytes untouched.
        raw = chunk.encode("utf-8") if isinstance(chunk, str) else chunk
        if (not isinstance(raw, bytes) or len(raw) > 8 * 1024 * 1024
                or not raw.startswith(b"data: ") or not raw.endswith(b"\n\n")):
            if raw and not (isinstance(raw, bytes) and raw.startswith(b":")):
                self.previous = None
            return chunk
        try:
            payload = json.loads(raw[6:])
        except (ValueError, UnicodeDecodeError):
            # A fragmented/multi-frame upstream chunk may contain visible text.
            # Pass it through exactly and conservatively end the prior heading.
            self.previous = None
            return chunk
        if not isinstance(payload, dict):
            self.previous = None
            return chunk
        choices = payload.get("choices") or []
        if not isinstance(choices, list) or len(choices) != 1 or not isinstance(choices[0], dict):
            if choices:
                self.previous = None
            return chunk
        delta = choices[0].get("delta") or {}
        if not isinstance(delta, dict):
            self.previous = None
            return chunk
        text = delta.get("reasoning_content") or delta.get("reasoning")
        participant = payload.get("mios_participant")
        if (payload.get("object") == "chat.completion.chunk" and isinstance(participant, dict)
                and isinstance(participant.get("id"), str) and type(participant.get("sequence")) is int
                and participant.get("kind") in {"content", "reasoning"}
                and isinstance(text, str) and text):
            def label(value):
                return str(value or "unknown").replace("\n", " ").replace("\r", " ")[:120]
            labels = tuple(label(participant.get(key)) for key in ("model", "agent", "lane", "stage", "kind"))
            key = tuple(participant.get(field) for field in ("id", "model", "agent", "lane", "stage", "kind"))
            if key != self.previous:
                self.previous = key
                text = f"\n[{' · '.join(labels)}] {text}"
                for field in ("reasoning_content", "reasoning"):
                    if field in delta:
                        delta[field] = text
                return ("data: " + json.dumps(payload) + "\n\n").encode("utf-8")
        elif delta.get("content") or text:
            # Returning from aggregate output or unlabelled reasoning must name
            # the participant again, even when its identity has not changed.
            self.previous = None
        return chunk


def _sse_participant(event, *, chat_id, model):
    """Advisory output stays out of the aggregate answer, including inline UI.

    The actual upstream channel is retained in metadata. OWUI's compatible
    reasoning field displays the real advisory text; it is not invented thought.
    Lane completion/error never finishes the aggregate choice or emits DONE.
    """
    metadata = {key: value for key, value in event.items() if key != "text"}
    text = event.get("text") if event.get("kind") in {"content", "reasoning"} else None
    # The aggregate response adds truthful fallback headings at emission time.
    # Text used by producers and clean model merge inputs remains untouched.
    status = None
    if event.get("kind") in {"start", "done", "error"}:
        status = {"label": f"{event['stage']} · {event['model']}",
                  "done": event["kind"] != "start", "participant": event["id"],
                  "state": event["kind"]}
    return _sse_chunk(None, chat_id=chat_id, model=model, reasoning=text,
                      participant=metadata, mios_status=status)

def _sse_reasoning(text: str, *, chat_id: str, model: str,
                   reasoning_ok: Optional[bool] = None) -> bytes:
    if reasoning_ok is True:
        return _sse_chunk(None, chat_id=chat_id, model=model, reasoning=text)
    if reasoning_ok is False:
        return _sse_chunk(text, chat_id=chat_id, model=model)
    if _SURFACE_DEFAULT == "inline":
        return _sse_chunk(text, chat_id=chat_id, model=model)
    return _sse_chunk(None, chat_id=chat_id, model=model, reasoning=text)

def _load_status_labels() -> dict:
    return {
        "prompt":         ("👂", ""),
        "refine":         ("✨", ""),
        "route":          ("🧭", ""),
        "plan":           ("🗺️", ""),
        "agent_target":   ("🤖", ""),
        "tool":           ("🛠️", ""),
        "tool_done":      ("✅", ""),
        "tool_done_warn": ("😅", ""),
        "chat":           ("💬", ""),
        "chat_done":      ("✅", ""),
        "dag_done":       ("✅", ""),
        "dag_done_warn":  ("😅", ""),
        "reflect":        ("🤔", ""),
        "subagent_done":  ("✅", ""),
    }

_HUMAN_LABELS = _load_status_labels()

def _sse_status_phase(*, chat_id: str, model: str, phase: str,
                      done: bool = False,
                      detail: Optional[str] = None) -> bytes:
    emoji, label = _HUMAN_LABELS.get(phase, ("·", phase))
    return _sse_status(chat_id=chat_id, model=model, emoji=emoji,
                       label=label, done=done, detail=detail)

def _sse_status(*, chat_id: str, model: str, emoji: str, label: str,
                done: bool = False, detail: Optional[str] = None) -> bytes:
    payload = {"emoji": emoji, "label": label, "done": done}
    _desc = f"{emoji} {label}".strip()
    if detail:
        d = str(detail).strip()
        if d:
            payload["detail"] = d[:80]
            payload["label"] = f"{label} · {d[:80]}" if label else d[:80]
            _desc = f"{_desc} · {d[:80]}".strip(" ·")
    _has_content = bool((label and str(label).strip())
                        or (detail and str(detail).strip()))
    _content = None
    _reason = None
    if STATUS_AS_REASONING and _has_content and not done:
        if _DEBUG_ENABLE and _SURFACE_DEFAULT == "inline":
            _content = (_desc + "\n")
        else:
            _reason = (_desc + "\n")
    return _sse_chunk(
        _content, chat_id=chat_id, model=model,
        mios_status=payload, reasoning=_reason,
    )

def _enrich_step_emits(refined: Optional[dict], *, chat_id: str, model: str):
    if not isinstance(refined, dict):
        return
    steps = ((refined.get("_web_steps") or [])
             + (refined.get("_readtool_steps") or [])
             + (refined.get("_verity_steps") or []))
    for s in steps:
        if not isinstance(s, dict):
            continue
        yield _sse_status(
            chat_id=chat_id, model=model,
            emoji=str(s.get("emoji", "·")), label=str(s.get("label", "")),
            detail=(str(s.get("detail", "")) or None))

def _node_context(node: dict) -> str:
    if not isinstance(node, dict):
        return ""
    if node.get("agent"):
        return str(node.get("title") or node.get("prompt")
                   or node.get("task") or "").strip()[:64]
    args = node.get("args") or {}
    if isinstance(args, dict):
        for _k in ("query", "id", "name", "path", "url", "title", "unit",
                   "text", "content", "script"):
            _v = args.get(_k)
            if _v:
                return f"{_k}={str(_v)[:48]}"
        for _v in args.values():
            if _v:
                return str(_v)[:48]
    return ""

def _node_status(*, chat_id: str, model: str, name: str, cfg: dict,
                 state: str, context: str = "") -> bytes:
    emoji = {"engage": "🤖", "ok": "✅", "down": "💤"}.get(state, "🤖")
    _ctx = str(context or "").strip()
    _role = str((cfg or {}).get("role") or "").strip()
    _label = _ctx or _role or "working"
    _detail = "" if _label == _ctx else _ctx
    return _sse_status(chat_id=chat_id, model=model, emoji=emoji,
                       label=_label[:80], detail=_detail[:80])

async def _stream_answer(text: str, *, chat_id: str, model: str):
    """Yield the final answer in small character-exact chunks so OWUI renders
    it progressively (live 'typing') instead of one end-of-turn burst -- the
    "thinking prints then switches to the refined copy" jolt (operator
). Pacing is bounded so long answers stream in ~1.2s, not slower.
    Char-slicing preserves the text byte-for-byte (markdown/code intact)."""
    if not text:
        return
    size = int(os.environ.get("MIOS_ANSWER_CHUNK_CHARS", "48"))
    chunks = [text[i:i + size] for i in range(0, len(text), max(1, size))]
    delay = min(0.03, 1.2 / max(1, len(chunks)))
    for ch in chunks:
        yield _sse_chunk(ch, chat_id=chat_id, model=model)
        if delay:
            await asyncio.sleep(delay)

def _sse_done() -> bytes:
    return b"data: [DONE]\n\n"

_TAIL_KIND_EMOJI = {
    "max_retries":    "❌",
    "invalid_tool":   "⚠️",
    "retry":          "↻",
    "delegate_spawn": "🚀",
    "synthesis":      "🔀",
    "subagent_done":  "✅",
    "tool_call":      "🛠️",
    "frontier":       "🛰️",
}
_HERMES_TAIL_PATH = os.environ.get(
    "MIOS_HERMES_TAIL_PATH", "/var/lib/mios/hermes-tail/latest.json")

def _frontier_stream_events(seen_ts: float) -> list:
    path = os.environ.get("MIOS_FRONTIER_STREAM_PATH") or os.path.join(
        os.path.dirname(_HERMES_TAIL_PATH), "frontier.jsonl")
    out: list = []
    try:
        with open(path) as f:
            lines = f.readlines()[-50:]   # only the tail matters (newest wins)
    except (OSError, ValueError):
        return out
    for ln in lines:
        ln = ln.strip()
        if not ln:
            continue
        try:
            ev = json.loads(ln)
        except (json.JSONDecodeError, ValueError):
            continue
        if isinstance(ev, dict) and ev.get("ts", 0) > seen_ts:
            out.append(ev)
    return out

def _tail_latest_status(seen_ts: float, *, chat_id: str,
                        model: str) -> tuple[Optional[bytes], float]:
    """If the hermes-tail holds an event newer than seen_ts, return its
    mios_status SSE chunk (emoji + generative detail) and the advanced
    ts; otherwise (None, seen_ts). Best-effort -- any read/parse error
    just yields no chunk."""
    try:
        with open(_HERMES_TAIL_PATH) as f:
            data = json.load(f)
    except (OSError, json.JSONDecodeError, ValueError):
        data = {}
    newest = None
    new_ts = seen_ts
    for ev in data.get("events", []):
        ts = ev.get("ts", 0)
        if ts > new_ts:
            new_ts = ts
            newest = ev
    for ev in _frontier_stream_events(seen_ts):
        ts = ev.get("ts", 0)
        if ts > new_ts:
            new_ts = ts
            newest = ev
    if newest is None:
        return None, seen_ts
    emoji = _TAIL_KIND_EMOJI.get(str(newest.get("kind", "")), "·")
    detail = str(newest.get("detail", "")).strip()
    return (_sse_status(chat_id=chat_id, model=model, emoji=emoji,
                        label="", done=False, detail=detail), new_ts)

def _iter_answer_chunks(text: str, size: int):
    """Split `text` into ~size-char pieces at WORD boundaries so the final answer
 TYPES OUT smoothly in the front-ends (token-by-token).
    Whitespace is preserved (split keeps the separators). size<=0 -> one chunk."""
    if size <= 0 or len(text) <= size:
        yield text
        return
    buf = ""
    for tok in re.split(r"(\s+)", text):   # words + their trailing whitespace
        if buf and len(buf) + len(tok) > size:
            yield buf
            buf = ""
        buf += tok
    if buf:
        yield buf

def configure(*, debug_enable: bool = True, surface_default: str = "clean", **kwargs) -> None:
    global _DEBUG_ENABLE, _SURFACE_DEFAULT
    _DEBUG_ENABLE = bool(debug_enable)
    _SURFACE_DEFAULT = str(surface_default).strip().lower()
