# AI-hint: OpenAI /v1/responses API orchestration and heartbeat helpers extracted from chat.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
from __future__ import annotations
from typing import Any
import asyncio
import json
import time
import uuid
from . import chat as _p

def _responses_heartbeat_s() -> float:
    """Upstream silence before a Responses stream re-sends response.in_progress.

    [agent_pipe].stream_keepalive_s; 15 s when unset or invalid."""
    try:
        value = float((_p._toml_section("agent_pipe") or {})["stream_keepalive_s"])
    except (KeyError, TypeError, ValueError):
        return 15.0
    return value if 0 < value < float("inf") else 15.0


async def _with_heartbeats(lines, interval: float):
    """Yield each upstream line, or None after `interval` s with no line.

    SSE comment lines are not events to Responses clients: an SDK parser
    drops them before its idle timer sees them. A slow prompt read (a CPU
    lane takes minutes on a large tool list) must still produce events, or
    the client times out, reconnects and cancels the request it waited on.
    """
    iterator = lines.__aiter__()
    pending = None
    try:
        while True:
            if pending is None:
                pending = asyncio.ensure_future(iterator.__anext__())
            done, _ = await asyncio.wait({pending}, timeout=interval)
            if not done:
                yield None
                continue
            task, pending = pending, None
            try:
                line = task.result()
            except StopAsyncIteration:
                return
            yield line
    finally:
        if pending is not None:
            pending.cancel()
            await asyncio.gather(pending, return_exceptions=True)


async def responses_api_logic(request: _p.Request) -> Any:
    try:
        body_bytes = await request.body()
        if not body_bytes:
            body = {}
        else:
            raw_text = body_bytes.decode("utf-8", errors="replace")
            body = _p._loads_lenient(raw_text)
            if body is None or not isinstance(body, dict):
                raise ValueError("invalid JSON body")
    except Exception:
        return _p.JSONResponse(content={"error": {"message": "invalid JSON body",
                            "type": "invalid_request_error"}}, status_code=400)

    model = body.get("model") or _p.BACKEND_MODEL
    inp = body.get("input")
    msgs: list = []
    if body.get("instructions"):
        msgs.append({"role": "system", "content": str(body["instructions"])})

    def invalid_input(message):
        return _p.JSONResponse(status_code=400, content={"error": {
            "message": message, "type": "invalid_request_error", "param": "input"}})

    def message_content(content, *, tool_output=False):
        if isinstance(content, str):
            return content
        if not isinstance(content, list):
            raise ValueError("message content must be a string or a list")
        parts = []
        for part in content:
            if not isinstance(part, dict):
                raise ValueError("message content parts must be objects")
            kind = part.get("type")
            if kind in ("input_text", "output_text", "text"):
                if not isinstance(part.get("text"), str):
                    raise ValueError("text content must be a string")
                parts.append({"type": "text", "text": part["text"]})
            elif kind == "input_image" or (tool_output and kind == "image_url"):
                image = part.get("image_url")
                # Open WebUI retains Chat-format content in function outputs.
                url = image.get("url") if isinstance(image, dict) and tool_output else image
                detail = (image.get("detail", "auto") if isinstance(image, dict) and tool_output
                          else part.get("detail", "auto"))
                if (not isinstance(url, str) or not url.strip() or part.get("file_id")
                        or detail not in ("auto", "low", "high")):
                    raise ValueError("input_image requires an image_url and a valid detail")
                parts.append({"type": "image_url", "image_url": {"url": url, "detail": detail}})
            else:
                # File/audio and future standard input kinds require an
                # explicit adapter; never silently discard them.
                raise ValueError("unsupported message content type")
        return (parts if any(part["type"] == "image_url" for part in parts)
                else "".join(part["text"] for part in parts))

    def append_call(call):
        # Responses puts parallel calls in adjacent input items. Chat expects
        # their outputs after ONE assistant turn containing all those calls.
        if (msgs and msgs[-1].get("role") == "assistant"
                and msgs[-1].get("tool_calls") and msgs[-1].get("content") is None):
            msgs[-1]["tool_calls"].append(call)
        else:
            msgs.append({"role": "assistant", "content": None, "tool_calls": [call]})

    if isinstance(inp, str):
        if inp.strip():
            msgs.append({"role": "user", "content": inp})
    elif isinstance(inp, list):
        for it in inp:
            if not isinstance(it, dict):
                return invalid_input("input items must be objects")
            itype = it.get("type")
            if itype in ("function_call", "custom_tool_call"):
                cid = it.get("call_id") or it.get("id") or f"call_{uuid.uuid4().hex[:12]}"
                if itype == "custom_tool_call":
                    value = it.get("input")
                    if not isinstance(value, str):
                        return _p.JSONResponse(status_code=400, content={"error": {
                            "message": "custom tool history input must be a string",
                            "type": "invalid_request_error", "param": "input"}})
                    call = {"id": cid, "type": "custom", "custom": {
                        "name": it.get("name") or "", "input": value}}
                else:
                    raw_args = it.get("arguments")
                    fn_args = raw_args if isinstance(raw_args, str) else json.dumps(raw_args or {})
                    call = {"id": cid, "type": "function", "function": {
                        "name": it.get("name") or "", "arguments": fn_args}}
                if "namespace" in it:
                    call["namespace"] = it["namespace"]
                append_call(call)
            elif itype in ("function_call_output", "custom_tool_call_output"):
                cid = it.get("call_id") or it.get("id") or ""
                out = it.get("output", "")
                if isinstance(out, list):
                    try:
                        out = message_content(out, tool_output=True)
                    except ValueError as error:
                        return invalid_input(str(error))
                elif not isinstance(out, str):
                    out = json.dumps(out)
                msgs.append({"role": "tool", "tool_call_id": cid, "content": out})
            elif itype == "reasoning":
                # Responses clients replay output items as input. A reasoning
                # item has no speaker role; it must never become a new user
                # instruction when adapting that history to Chat Completions.
                continue
            else:
                if itype not in (None, "message"):
                    return _p.JSONResponse(status_code=400, content={"error": {
                        "message": "unsupported input item type",
                        "type": "invalid_request_error", "param": "input"}})
                role = it.get("role") or "user"
                if role not in ("user", "assistant", "system", "developer"):
                    return invalid_input("unsupported message role")
                c = it.get("content")
                if isinstance(c, list):
                    try:
                        c = message_content(c)
                    except ValueError as error:
                        return invalid_input(str(error))
                elif not isinstance(c, str):
                    return invalid_input("message content must be a string or a list")
                msgs.append({"role": role, "content": c})
    elif inp is not None:
        return invalid_input("input must be a string or a list")

    if not msgs:
        return _p.JSONResponse(content={"error": {"message": "you must provide 'input'",
            "type": "invalid_request_error", "param": "input", "code": None}},
            status_code=400)

    translated_tools = []
    for t in (body.get("tools") or []):
        if not isinstance(t, dict):
            continue
        if t.get("type") == "function":
            if "function" in t and isinstance(t["function"], dict):
                translated_tools.append(t)
            else:
                translated_tools.append({
                    "type": "function",
                    "function": {
                        "name": t.get("name") or "",
                        "description": t.get("description") or "",
                        "parameters": t.get("parameters") or {},
                        **({"strict": t["strict"]} if "strict" in t else {}),
                    }
                })
        else:
            translated_tools.append(t)

    cc_payload: dict = {"model": model, "messages": msgs, "stream": False}
    if translated_tools:
        cc_payload["tools"] = translated_tools
    if body.get("tool_choice"):
        choice = body["tool_choice"]
        if isinstance(choice, dict) and choice.get("type") == "function":
            choice = {"type": "function", "function": {
                "name": choice.get("name") or (choice.get("function") or {}).get("name") or "",
                **({"namespace": choice["namespace"]} if "namespace" in choice else {}),
                **({"namespace": choice["function"]["namespace"]}
                   if isinstance(choice.get("function"), dict) and "namespace" in choice["function"] else {})}}
        cc_payload["tool_choice"] = choice

    if "store" in body:
        cc_payload["store"] = body["store"]
    if body.get("max_output_tokens") is not None:
        cc_payload["max_tokens"] = body["max_output_tokens"]
    for key in ("temperature", "top_p", "parallel_tool_calls", "stop", "chat_template_kwargs"):
        if key in body:
            cc_payload[key] = body[key]

    streaming = bool(body.get("stream", False))
    _port = str(_p.agent_pipe_port())
    from mios_callers import passed_on
    headers = {"Content-Type": "application/json", **passed_on()}
    authorization = request.headers.get("authorization")
    if authorization:
        headers["Authorization"] = authorization

    def response_usage(usage):
        normalized = _p._normalize_usage(usage or {})
        return {
            "input_tokens": normalized.get("input_tokens", normalized.get("prompt_tokens", 0)),
            "output_tokens": normalized.get("output_tokens", normalized.get("completion_tokens", 0)),
            "total_tokens": normalized.get("total_tokens", 0),
            "input_tokens_details": {
                "cached_tokens": (usage.get("prompt_tokens_details") or {}).get("cached_tokens", 0),
                "cache_write_tokens": (usage.get("prompt_tokens_details") or {}).get("cache_write_tokens", 0),
            },
            "output_tokens_details": {"reasoning_tokens": (usage.get("completion_tokens_details") or {}).get("reasoning_tokens", 0)},
        }

    def valid_usage(value):
        if not isinstance(value, dict):
            return False
        for key in ("prompt_tokens", "completion_tokens", "total_tokens"):
            if value.get(key) is not None and (type(value[key]) is not int or value[key] < 0):
                return False
        for key, field in (("prompt_tokens_details", "cached_tokens"),
                           ("completion_tokens_details", "reasoning_tokens")):
            detail = value.get(key)
            if detail is not None and (not isinstance(detail, dict)
                    or (field in detail and (type(detail[field]) is not int or detail[field] < 0))):
                return False
        return True

    async def complete():
        try:
            async with _p.httpx.AsyncClient(timeout=300.0) as client:
                reply = await client.post(f"http://127.0.0.1:{_port}/v1/chat/completions",
                                          json=cc_payload, headers=headers)
            if getattr(reply, "status_code", 200) >= 400:
                try:
                    error = reply.json().get("error")
                    if not isinstance(error, dict):
                        raise ValueError("invalid error envelope")
                except Exception:
                    error = {"message": "The response backend rejected the request", "type": "api_error"}
                return reply.status_code, error, None
            completion = reply.json()
            choices = completion.get("choices") or []
            message = choices[0].get("message") if choices else None
            incomplete = choices and choices[0].get("finish_reason") in {"length", "content_filter"}
            if not isinstance(message, dict) or not (
                (isinstance(message.get("content"), str) and message["content"].strip())
                or message.get("tool_calls") or incomplete
            ):
                return 503, {"message": "The configured inference backend returned no output",
                             "type": "server_error", "code": "inference_unavailable"}, None
            if message.get("content") is not None and not isinstance(message["content"], str):
                return 502, {"message": "The inference backend returned malformed text content",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            usage = completion.get("usage")
            if usage is not None and not valid_usage(usage):
                return 502, {"message": "The inference backend returned malformed token usage",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            calls = message.get("tool_calls") or []
            if not isinstance(calls, list) or any(
                not isinstance(call, dict)
                or (call.get("id") is not None and not isinstance(call["id"], str))
                or call.get("type", "function") not in ("function", "custom")
                or not isinstance(call.get(call.get("type", "function")), dict)
                or not isinstance(call[call.get("type", "function")].get("name"), str)
                or not call[call.get("type", "function")]["name"].strip()
                or (call.get("type") == "custom" and not isinstance(call["custom"].get("input"), str))
                for call in calls
            ):
                return 502, {"message": "The inference backend returned malformed tool calls",
                             "type": "server_error", "code": "invalid_backend_response"}, None
            return 200, None, completion
        except Exception:
            _p.log.exception("responses relay backend failed")
            return 502, {"message": "The response backend is unavailable",
                         "type": "server_error", "code": "inference_unavailable"}, None

    def completion_status(completion):
        reason = completion["choices"][0].get("finish_reason")
        if reason == "length":
            return "incomplete", "max_output_tokens"
        if reason == "content_filter":
            return "incomplete", "content_filter"
        return "completed", None

    def output_items(completion):
        message = completion["choices"][0]["message"]
        answer = message.get("content") or ""
        items = []
        status, _ = completion_status(completion)
        reasoning = message.get("reasoning_content") or message.get("reasoning")
        if isinstance(reasoning, str) and reasoning:
            items.append({"type": "reasoning", "id": "rs_" + uuid.uuid4().hex[:24],
                          "status": status,
                          "summary": [{"type": "summary_text", "text": reasoning}]})
        if answer:
            items.append({
                "type": "message", "id": "msg_" + uuid.uuid4().hex[:24],
                "status": status, "role": "assistant",
                "content": [{"type": "output_text", "text": answer, "annotations": []}],
            })
        for call in message.get("tool_calls") or []:
            custom = call.get("type") == "custom"
            payload = call["custom"] if custom else call["function"]
            value = payload["input"] if custom else payload.get("arguments") or "{}"
            if not isinstance(value, str):
                value = json.dumps(value)
            items.append({
                "type": "custom_tool_call" if custom else "function_call",
                "id": ("ctc_" if custom else "fc_") + uuid.uuid4().hex[:24],
                "status": status, "call_id": call.get("id") or "call_" + uuid.uuid4().hex[:12],
                "name": payload["name"], "input" if custom else "arguments": value,
                **({"namespace": call["namespace"]} if "namespace" in call else {}),
            })
        return answer, items

    resp_id = "resp_" + uuid.uuid4().hex[:24]
    created_at = int(time.time())

    response_tools = []
    for tool in body.get("tools") or []:
        if not isinstance(tool, dict):
            continue
        if tool.get("type") == "function":
            tool = {"type": "function", **(tool.get("function") or tool)}
            tool.setdefault("strict", False)
        response_tools.append(tool)

    response_choice = body.get("tool_choice") or "auto"
    if (isinstance(response_choice, dict) and response_choice.get("type") == "function"
            and isinstance(response_choice.get("function"), dict)):
        response_choice = {"type": "function", "name": response_choice["function"].get("name") or "",
                           **({"namespace": response_choice["function"]["namespace"]}
                              if "namespace" in response_choice["function"] else {})}

    def envelope(status, output=None, usage=None, error=None, incomplete_reason=None):
        # ResponseError has its own wire schema, distinct from an HTTP error.
        failure = {"code": "server_error", "message": error["message"]} if error else None
        return {"id": resp_id, "object": "response", "created_at": created_at,
                "model": model, "status": status, "output": output or [],
                "usage": usage, "error": failure,
                "incomplete_details": {"reason": incomplete_reason} if incomplete_reason else None,
                "parallel_tool_calls": body.get("parallel_tool_calls", True),
                "tool_choice": response_choice, "tools": response_tools}

    if not streaming:
        status, error, completion = await complete()
        if error:
            return _p.JSONResponse(status_code=status, content={"error": error})
        answer, items = output_items(completion)
        status, reason = completion_status(completion)
        response = envelope(status, items, response_usage(completion.get("usage") or {}),
                            incomplete_reason=reason)
        response["output_text"] = answer
        return _p.JSONResponse(content=response)

    async def stream_events() -> _p.AsyncGenerator[bytes, None]:
        sequence = 0

        def event(kind, **payload):
            nonlocal sequence
            data = {"type": kind, "sequence_number": sequence, **payload}
            sequence += 1
            return f"event: {kind}\ndata: {json.dumps(data)}\n\n".encode("utf-8")

        yield event("response.created", response=envelope("in_progress"))
        yield event("response.in_progress", response=envelope("in_progress"))
        # Consume upstream SSE directly. Awaiting a non-streaming completion
        # here hid every council token and serialized the entire response.
        # Iteration provides backpressure; closing this generator also closes
        # the HTTP stream, including while upstream is waiting for inference.
        rows = []
        reasoning_rows = {}
        participant_closed = set()
        participant_sequences = {}
        tool_rows = {}
        text_row = None
        finish_reason = None
        usage = {}
        error = None

        def add_item(item):
            row = {"item": item, "index": len(rows), "closed": False}
            rows.append(row)
            return row

        def location(row):
            return {"item_id": row["item"]["id"], "output_index": row["index"]}

        def close_row(row, status="completed"):
            if row["closed"]:
                return
            row["closed"] = True
            item = row["item"]
            item["status"] = status
            loc = location(row)
            if item["type"] == "reasoning":
                part = item["summary"][0]
                yield event("response.reasoning_summary_text.done", **loc,
                            summary_index=0, text=part["text"])
                yield event("response.reasoning_summary_part.done", **loc,
                            summary_index=0, part=part)
            elif item["type"] == "message":
                part = item["content"][0]
                yield event("response.output_text.done", **loc,
                            content_index=0, text=part["text"], logprobs=[])
                yield event("response.content_part.done", **loc, content_index=0, part=part)
            elif item["type"] == "custom_tool_call":
                yield event("response.custom_tool_call_input.done", **loc, input=item["input"])
            else:
                yield event("response.function_call_arguments.done", **loc,
                            arguments=item["arguments"], name=item["name"])
            yield event("response.output_item.done", output_index=row["index"], item=item)

        def close_reasoning():
            for row in reasoning_rows.values():
                yield from close_row(row)
            reasoning_rows.clear()

        def open_reasoning(identity, participant=None):
            row = reasoning_rows.get(identity)
            if row is None:
                item = {"type": "reasoning", "id": "rs_" + uuid.uuid4().hex[:24],
                        "status": "in_progress", "summary": []}
                if participant is not None:
                    item["mios_participant"] = dict(participant)
                row = reasoning_rows[identity] = add_item(item)
                yield event("response.output_item.added", output_index=row["index"], item=dict(item))
                item["summary"] = [{"type": "summary_text", "text": ""}]
                yield event("response.reasoning_summary_part.added", **location(row),
                            summary_index=0, part={"type": "summary_text", "text": ""})
            return row

        def open_tool(state, final=False):
            if state.get("row") is None:
                if not state["name"] or (not state["call_id"] and not final):
                    return
                state["call_id"] = state["call_id"] or "call_" + uuid.uuid4().hex[:12]
                custom = state["kind"] == "custom"
                item = {"type": "custom_tool_call" if custom else "function_call",
                        "id": ("ctc_" if custom else "fc_") + uuid.uuid4().hex[:24],
                        "call_id": state["call_id"], "name": state["name"],
                        "status": "in_progress", "input" if custom else "arguments": ""}
                if state.get("namespace") is not None:
                    item["namespace"] = state["namespace"]
                state["row"] = add_item(item)
                yield event("response.output_item.added", output_index=state["row"]["index"],
                            item=dict(item))
            row = state["row"]
            item = row["item"]
            item["name"] = state["name"]
            value_key = "input" if state["kind"] == "custom" else "arguments"
            fragment = state["value"][len(item[value_key]):]
            if fragment:
                item[value_key] += fragment
                kind = "response.custom_tool_call_input.delta" if state["kind"] == "custom" else "response.function_call_arguments.delta"
                yield event(kind, **location(row), delta=fragment)

        def consume(chunk):
            nonlocal text_row, finish_reason, usage, error
            if not isinstance(chunk, dict):
                raise ValueError("invalid chunk")
            if chunk.get("error"):
                value = chunk["error"]
                error = value if isinstance(value, dict) and isinstance(value.get("message"), str) else {"message": "The inference stream failed"}
                return
            if chunk.get("usage") is not None:
                value = chunk["usage"]
                if not valid_usage(value):
                    raise ValueError("invalid usage")
                usage = value
            participant = chunk.get("mios_participant")
            if participant is not None:
                if (not isinstance(participant, dict) or not isinstance(participant.get("id"), str)
                        or type(participant.get("sequence")) is not int):
                    raise ValueError("invalid participant identity")
                identity = participant["id"]
                if identity in participant_closed:
                    raise ValueError("participant emitted after completion")
                if participant["sequence"] <= participant_sequences.get(identity, -1):
                    raise ValueError("participant sequence did not advance")
                participant_sequences[identity] = participant["sequence"]
                # Final answer content stays a standard message item. Advisory
                # participant streams use independent standard reasoning items.
                if participant.get("stage") != "final":
                    row = yield from open_reasoning(identity, participant)
                    row["item"]["mios_participant"] = dict(participant)
                    if participant.get("kind") in {"done", "error"}:
                        yield from close_row(row, "incomplete" if participant["kind"] == "error" else "completed")
                        reasoning_rows.pop(identity, None)
                        participant_closed.add(identity)
                elif participant.get("kind") in {"done", "error"}:
                    participant_closed.add(identity)
                    if participant["kind"] == "error" and participant.get("retryable") is not True:
                        error = {"message": "The combined inference stream failed", "code": "inference_unavailable"}
                        return
            choices = chunk.get("choices") or []
            if not isinstance(choices, list):
                raise ValueError("invalid choices")
            for choice in choices:
                if not isinstance(choice, dict) or choice.get("index", 0) != 0:
                    raise ValueError("invalid choice")
                delta = choice.get("delta") or {}
                if not isinstance(delta, dict):
                    raise ValueError("invalid delta")
                reasoning = delta.get("reasoning_content") or delta.get("reasoning")
                if reasoning is not None and not isinstance(reasoning, str):
                    raise ValueError("invalid reasoning")
                if reasoning:
                    identity = participant["id"] if participant else chunk.get("model") or model
                    if not isinstance(identity, str):
                        raise ValueError("invalid reasoning identity")
                    row = yield from open_reasoning(identity, participant)
                    row["item"]["summary"][0]["text"] += reasoning
                    yield event("response.reasoning_summary_text.delta", **location(row),
                                summary_index=0, delta=reasoning)
                text = delta.get("content")
                if text is not None and not isinstance(text, str):
                    raise ValueError("invalid text")
                if text:
                    yield from close_reasoning()
                    if text_row is None:
                        item = {"type": "message", "id": "msg_" + uuid.uuid4().hex[:24],
                                "status": "in_progress", "role": "assistant", "content": []}
                        if participant:
                            item["mios_participant"] = dict(participant)
                        text_row = add_item(item)
                        yield event("response.output_item.added", output_index=text_row["index"], item=dict(item))
                        item["content"] = [{"type": "output_text", "text": "", "annotations": []}]
                        yield event("response.content_part.added", **location(text_row), content_index=0,
                                    part={"type": "output_text", "text": "", "annotations": []})
                    text_row["item"]["content"][0]["text"] += text
                    yield event("response.output_text.delta", **location(text_row), content_index=0,
                                delta=text, logprobs=[])
                calls = delta.get("tool_calls") or []
                if not isinstance(calls, list):
                    raise ValueError("invalid calls")
                if calls:
                    yield from close_reasoning()
                for call in calls:
                    if not isinstance(call, dict) or (call.get("id") is not None and not isinstance(call["id"], str)):
                        raise ValueError("invalid call identity")
                    index = call.get("index", 0)
                    if not isinstance(index, int) or index < 0:
                        raise ValueError("invalid call index")
                    prior = tool_rows.get(index)
                    kind = call.get("type") or (prior["kind"] if prior else "function")
                    if kind not in ("function", "custom"):
                        raise ValueError("invalid call kind")
                    state = tool_rows.setdefault(index, {"kind": kind, "call_id": "", "name": "", "value": ""})
                    if state["kind"] != kind:
                        raise ValueError("changed call kind")
                    if call.get("id"):
                        if state["call_id"] and state["call_id"] != call["id"]:
                            raise ValueError("changed call identity")
                        state["call_id"] = call["id"]
                    if "namespace" in call:
                        if call["namespace"] is not None and not isinstance(call["namespace"], str):
                            raise ValueError("invalid call namespace")
                        state["namespace"] = call["namespace"]
                    payload = call.get(kind) or {}
                    if not isinstance(payload, dict):
                        raise ValueError("invalid call payload")
                    for key in ("name", "input" if kind == "custom" else "arguments"):
                        if key in payload and not isinstance(payload[key], str):
                            raise ValueError("invalid call fragment")
                    state["name"] += payload.get("name", "")
                    state["value"] += payload.get("input" if kind == "custom" else "arguments", "")
                    yield from open_tool(state)
                if choice.get("finish_reason") is not None:
                    if not isinstance(choice["finish_reason"], str):
                        raise ValueError("invalid finish reason")
                    finish_reason = choice["finish_reason"]

        request_body = {**cc_payload, "stream": True, "stream_options": {"include_usage": True}}
        heartbeat_s = _p._responses_heartbeat_s()
        try:
            timeout = _p.httpx.Timeout(None, connect=15.0)
            async with _p.httpx.AsyncClient(timeout=timeout) as client:
                async with client.stream("POST", f"http://127.0.0.1:{_port}/v1/chat/completions",
                                         json=request_body, headers=headers) as reply:
                    if reply.status_code >= 400:
                        await reply.aread()
                        try:
                            error = reply.json()["error"]
                            if not isinstance(error, dict) or not isinstance(error.get("message"), str):
                                raise ValueError("invalid error")
                        except Exception:
                            error = {"message": "The response backend rejected the request"}
                    else:
                        data_lines = []
                        async for line in _p._with_heartbeats(reply.aiter_lines(), heartbeat_s):
                            if line is None:
                                yield event("response.in_progress", response=envelope("in_progress"))
                                continue
                            if line.startswith(":"):
                                yield b": keepalive\n\n"
                            if line.startswith("data:"):
                                data_lines.append(line[5:].lstrip())
                            if line or not data_lines:
                                continue
                            data = "\n".join(data_lines)
                            data_lines.clear()
                            if data.strip() == "[DONE]":
                                break
                            for emitted in consume(json.loads(data)):
                                yield emitted
                            if error:
                                break
                        if data_lines and not error:
                            data = "\n".join(data_lines)
                            if data.strip() != "[DONE]":
                                for emitted in consume(json.loads(data)):
                                    yield emitted
            if not error:
                for state in tool_rows.values():
                    if not state["name"]:
                        raise ValueError("missing call name")
                    for emitted in open_tool(state, final=True):
                        yield emitted
                if finish_reason is None:
                    error = {"message": "The inference stream ended without a completion",
                             "code": "inference_unavailable"}
                elif text_row is None and not tool_rows and finish_reason not in {"length", "content_filter"}:
                    error = {"message": "The configured inference backend returned no output",
                             "code": "inference_unavailable"}
        except asyncio.CancelledError:
            raise
        except Exception:
            error = {"message": "The inference stream returned invalid or unavailable output",
                     "code": "invalid_backend_response"}

        status = "failed" if error else "incomplete" if finish_reason in {"length", "content_filter"} else "completed"
        item_status = "incomplete" if status != "completed" else "completed"
        for row in rows:
            for emitted in close_row(row, item_status):
                yield emitted
        reason = {"length": "max_output_tokens", "content_filter": "content_filter"}.get(finish_reason)
        response = envelope(status, [row["item"] for row in rows], response_usage(usage),
                            error=error, incomplete_reason=reason if not error else None)
        response["output_text"] = text_row["item"]["content"][0]["text"] if text_row else ""
        yield event(f"response.{status}", response=response)

    return _p.StreamingResponse(stream_events(), media_type="text/event-stream")
