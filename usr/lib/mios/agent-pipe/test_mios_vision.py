# AI-hint: Stdlib assert-script for mios_vision (refactor R9). Covers the two
# AI-related: mios_vision.py, mios_native_loop.py

import asyncio
import json
import sys
import types
from unittest import mock

def _install_stubs():
    for name in ("websockets", "uvicorn"):
        sys.modules.setdefault(name, mock.MagicMock(name=name))

    class _Resp:
        def __init__(self, content=None, status_code=200, media_type=None, *a, **k):
            self.content = content if content is not None else (a[0] if a else None)
            self.status_code = k.get("status_code", status_code)
            self.media_type = k.get("media_type", media_type)
            if isinstance(self.content, (dict, list)):
                self.body = json.dumps(self.content).encode("utf-8")
            elif isinstance(self.content, (bytes, bytearray)):
                self.body = bytes(self.content)
            elif isinstance(self.content, str):
                self.body = self.content.encode("utf-8")
            else:
                self.body = b""

    class _Stream(_Resp):
        def __init__(self, content=None, *a, **k):
            super().__init__(content, *a, **k)
            self.body_iterator = content if content is not None else (a[0] if a else k.get("content"))

    class _App:
        def __getattr__(self, _attr):
            def _factory(*_a, **_k):
                def _wrap(fn=None):
                    return fn if fn is not None else (lambda f: f)
                return _wrap
            return _factory

    fastapi = types.ModuleType("fastapi")
    fastapi.__path__ = []
    fastapi.FastAPI = lambda *a, **k: _App()
    fastapi.APIRouter = lambda *a, **k: _App()
    fastapi.Request = object
    fastapi.WebSocket = object
    fastapi.BackgroundTasks = object

    responses = types.ModuleType("fastapi.responses")
    responses.JSONResponse = type("JSONResponse", (_Resp,), {})
    responses.StreamingResponse = type("StreamingResponse", (_Stream,), {})
    for _c in ("HTMLResponse", "RedirectResponse", "Response", "PlainTextResponse"):
        setattr(responses, _c, type(_c, (_Resp,), {}))
    fastapi.responses = responses
    sys.modules["fastapi"] = fastapi
    sys.modules["fastapi.responses"] = responses

_install_stubs()
import mios_vision

def test_vision_unavailable_no_fabrication() -> None:
    mios_vision.configure(vision_model="")
    resp = asyncio.run(mios_vision._vision_complete(
        {"messages": [{"role": "user", "content": "what's in this image?"}]},
        False, "chatcmpl-test", "mios-vision"))
    body = json.loads(bytes(resp.body).decode("utf-8"))
    content = body["choices"][0]["message"]["content"]
    assert content == mios_vision._VISION_UNAVAILABLE_MSG, content
    assert "can't read images" in content, content
    assert body["choices"][0]["finish_reason"] == "stop"
    print("ok: vision unavailable -> honest assistant turn, no fabrication")

def test_vision_backend_failed_classifier() -> None:
    assert mios_vision._vision_backend_failed(503, "") is True
    assert mios_vision._vision_backend_failed(
        200, "exited prematurely") is True
    assert mios_vision._vision_backend_failed(
        200, "image inputs are not supported") is True
    assert mios_vision._vision_backend_failed(200, "a cat on a mat") is False
    print("ok: _vision_backend_failed classifies degraded backends")

def test_messages_have_image() -> None:
    assert mios_vision._messages_have_image(
        [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:..."}}]}]) is True
    assert mios_vision._messages_have_image(
        [{"role": "user", "content": "plain text"}]) is False
    print("ok: _messages_have_image detects vision content")

def test_client_tools_handback_shape() -> None:
    async def _select_child_tools(surface, intent, cap):
        return []

    mios_vision.configure(
        agent_contract=lambda: "",            # no SOUL contract in the test
        verb_catalog={},                      # empty -> no MiOS surface merged
        resolve_verb_key=lambda name: name,   # identity resolver
        select_child_tools=_select_child_tools,
        default_tool_cap=8,
    )

    handback = {"role": "assistant", "content": "",
                "tool_calls": [{"id": "call_x", "type": "function",
                                "function": {"name": "browser_back",
                                             "arguments": "{}"}}]}

    requests = []
    async def _stub_backend(req):
        requests.append(req)
        return {"choices": [{"message": handback}]}

    orig = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _stub_backend
    try:
        body = {"messages": [{"role": "user", "content": "go back"}],
                "tools": [{"type": "function",
                           "function": {"name": "browser_back"}}]}
        msg = asyncio.run(mios_vision._client_tools_loop(
            body, {"browser_back"}, "chatcmpl-ct"))
        assert "chat_template_kwargs" not in requests[-1], requests[-1]
        for value in (True, False):
            selected = {**body, "chat_template_kwargs": {"enable_thinking": value, "unsupported_budget": 9000}}
            asyncio.run(mios_vision._client_tools_loop(selected, {"browser_back"}, "chatcmpl-thinking"))
            assert requests[-1]["chat_template_kwargs"] == {"enable_thinking": value}, requests[-1]
        for invalid in ("true", {"enable_thinking": "true"}, {"enable_thinking": 1}, [True]):
            asyncio.run(mios_vision._client_tools_loop({**body, "chat_template_kwargs": invalid},
                {"browser_back"}, "chatcmpl-invalid-thinking"))
            assert "chat_template_kwargs" not in requests[-1], requests[-1]
    finally:
        mios_vision._client_tools_backend = orig

    assert msg.get("tool_calls"), msg
    assert msg["tool_calls"][0]["function"]["name"] == "browser_back", msg

    wrapped = mios_vision._client_tools_wrap(msg, "chatcmpl-ct", "mios")
    assert wrapped["object"] == "chat.completion"
    assert wrapped["choices"][0]["finish_reason"] == "tool_calls", wrapped
    assert wrapped["choices"][0]["message"] is msg
    print("ok: client-tools handback preserves supported thinking selection and backend defaults")

def test_client_tools_is_mios_gate() -> None:
    mios_vision.configure(verb_catalog={"open_app": {}},
                          resolve_verb_key=lambda name: name)
    assert mios_vision._client_tools_is_mios("open_app", set()) is True
    assert mios_vision._client_tools_is_mios("open_app", {"open_app"}) is False
    assert mios_vision._client_tools_is_mios("browser_back", set()) is False
    assert mios_vision._client_tools_is_mios("", set()) is False
    print("ok: _client_tools_is_mios gates server-side vs handback")


def test_client_owned_host_verbs_roundtrip_json_and_sse() -> None:
    """OWUI owns its advertised tools, including host-name/alias collisions."""
    import copy
    from mios_pipe.routing import vision

    async def exercise():
        for name in ("system_status", "mios_verbs_system_status"):
            body = {"messages": [{"role": "user", "content": "read status"}],
                    "tools": [{"type": "function", "function": {"name": name,
                        "description": "Caller valve controls this function",
                        "parameters": {"type": "object", "properties": {"detail": {"type": "boolean"}}}}}]}
            before = copy.deepcopy(body)
            call = {"id": "call_owned", "type": "function",
                    "function": {"name": name, "arguments": '{"detail":true}'}}
            message = {"role": "assistant", "content": None, "tool_calls": [call]}
            backend = mock.AsyncMock(return_value={"choices": [{"message": message}]})
            dispatch = mock.AsyncMock()
            select = mock.AsyncMock(return_value=[])
            with mock.patch.multiple(vision, _VERB_CATALOG={"system_status": {}},
                    _resolve_verb_key=lambda value: "system_status" if value == "mios_verbs_system_status" else value,
                    _agent_contract=lambda: "", _select_child_tools=select,
                    _client_tools_backend=backend, dispatch_mios_verb=dispatch):
                response = await mios_vision._client_tools_complete(body, False, "owned-json", "public")
                completion = json.loads(response.body)
                assert completion["choices"][0]["message"] == message, completion
                assert completion["choices"][0]["finish_reason"] == "tool_calls"
                response = await mios_vision._client_tools_complete(body, True, "owned-sse", "public")
                chunks = b"".join([chunk async for chunk in response.body_iterator]).decode()
                events = [json.loads(line[6:]) for line in chunks.splitlines()
                          if line.startswith("data: ") and line != "data: [DONE]"]
                # The stream ends with an OpenAI usage chunk whose choices list is empty.
                events = [event for event in events if event.get("choices")]
                calls = [item for event in events for item in event["choices"][0]["delta"].get("tool_calls", [])]
                assert len(calls) == 1 and calls[0]["function"] == call["function"], chunks
                assert calls[0]["id"] == call["id"]
                assert any(event["choices"][0].get("finish_reason") == "tool_calls" for event in events)
                assert chunks.rstrip().endswith("[DONE]")
                assert backend.await_count == 2
                assert all(item.args[0]["tools"] == body["tools"] for item in backend.await_args_list)
                dispatch.assert_not_awaited()
                select.assert_not_awaited()
                assert body == before
    asyncio.run(exercise())
    print("ok: caller-owned host verbs and aliases roundtrip JSON/SSE without host execution")


def test_server_injected_execution_and_mixed_batch_ownership() -> None:
    """Host-only batches execute; a client call makes the whole batch a handback."""
    import copy
    from mios_pipe.routing import vision

    async def exercise():
        server_tool = {"type": "function", "function": {"name": "open_app"}}
        client_tool = {"type": "function", "function": {"name": "browser_back"}}
        body = {"messages": [{"role": "user", "content": "perform requested actions"}], "tools": [client_tool]}
        server_call = {"id": "call_host", "type": "function", "function": {"name": "open_app", "arguments": '{"name":"owned-fixture"}'}}
        client_call = {"id": "call_client", "type": "function", "function": {"name": "browser_back", "arguments": "{}"}}
        final = {"role": "assistant", "content": "Read-only mocked result"}
        for calls in ([server_call], [server_call, client_call], [client_call, server_call]):
            message = {"role": "assistant", "content": None, "tool_calls": calls}
            captured = []
            async def backend(request):
                captured.append(copy.deepcopy(request))
                return {"choices": [{"message": message if len(captured) == 1 else final}]}
            dispatch = mock.AsyncMock(return_value={"success": True, "output": "fixture"})
            with mock.patch.multiple(vision, _VERB_CATALOG={"launch_app": {}},
                    _resolve_verb_key=lambda name: "launch_app" if name == "open_app" else name,
                    _agent_contract=lambda: "", _verb_to_openai_tool=lambda *_: server_tool,
                    _select_child_tools=mock.AsyncMock(return_value=[server_tool]),
                    _tool_call_sig=lambda call: json.dumps(call["function"], sort_keys=True),
                    _client_tools_backend=backend, dispatch_mios_verb=dispatch):
                result = await mios_vision._client_tools_loop(body, {"browser_back"}, "fixture-session")
                assert captured[0]["tools"] == [client_tool, server_tool]
                if len(calls) == 1:
                    assert result == final and len(captured) == 2
                    dispatch.assert_awaited_once_with("launch_app", {"name": "owned-fixture"}, session_id="fixture-session")
                    tool_result = captured[1]["messages"][-1]
                    assert tool_result["role"] == "tool" and tool_result["tool_call_id"] == "call_host"
                    assert json.loads(tool_result["content"])["success"] is True
                else:
                    assert result == message and len(captured) == 1
                    dispatch.assert_not_awaited()
    asyncio.run(exercise())
    print("ok: injected host alias executes, both mixed-batch orders return intact without partial execution")


def test_client_tool_backend_recovers_without_losing_contract() -> None:
    import copy
    import httpx
    from mios_pipe.routing import vision, lanes_resolver
    from mios_lanes import Lane, LaneResolver

    async def exercise():
        for failure in ("timeout", "http", "malformed"):
            ready = {"preferred": False, "floor": True}
            probes, posts = [], []
            lanes = {name: Lane(name, f"http://{name}.invalid/v1", name) for name in ready}
            async def probe(url):
                name = url.split("//")[1].split(".")[0]
                probes.append(name)
                return ready[name]
            resolver = LaneResolver(lanes, {"tool": ["preferred", "floor"]}, probe)
            async def pick():
                return (await resolver.pick("tool")).as_tuple()
            handback = {"role": "assistant", "content": None, "tool_calls": [{"id": "owned-call",
                "type": "function", "function": {"name": "open_app", "arguments": '{"name":"fixture"}'}}]}
            async def handler(request):
                payload = json.loads(request.content)
                posts.append((request.url.host, payload))
                if request.url.host == "floor.invalid":
                    ready["preferred"] = True  # ready now, despite the cached failed probe
                    if failure == "timeout":
                        raise httpx.ReadTimeout("fixture timeout", request=request)
                    return httpx.Response(502, json={"error": "fixture"}) if failure == "http" else \
                        httpx.Response(200, json={})
                return httpx.Response(200, json={"choices": [{"message": handback}]})
            tool = {"type": "function", "function": {"name": "open_app", "parameters": {
                "type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}}}
            body = {"messages": [{"role": "user", "content": "perform the fixture request"}],
                    "tools": [tool], "tool_choice": {"type": "function", "function": {"name": "open_app"}},
                    "parallel_tool_calls": True}
            before = copy.deepcopy(body)
            dispatch = mock.AsyncMock()
            async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
                with mock.patch.multiple(vision, _get_client=mock.AsyncMock(return_value=client),
                        _pick_tool_backend=pick, _agent_contract=lambda: "", _VERB_CATALOG={"open_app": {}},
                        _resolve_verb_key=lambda name: name, dispatch_mios_verb=dispatch,
                        _prune_request_to_context_budget=lambda request, **_: request), \
                        mock.patch.object(lanes_resolver, "_lane_resolver", return_value=resolver):
                    response = await vision._client_tools_complete(body, False, "recovery", "public")
            assert response.status_code == 200, response.body
            assert json.loads(response.body)["choices"][0]["message"] == handback
            assert [host for host, _ in posts] == ["floor.invalid", "preferred.invalid"]
            first, second = [payload for _, payload in posts]
            assert {k: v for k, v in first.items() if k != "model"} == \
                {k: v for k, v in second.items() if k != "model"}
            assert second["tools"] == body["tools"] and second["tool_choice"] == body["tool_choice"]
            assert second["parallel_tool_calls"] is True
            assert probes == ["preferred", "floor", "preferred"], probes
            assert body == before
            dispatch.assert_not_awaited()
    asyncio.run(exercise())
    print("ok: timeout/HTTP/malformed primary recovers on fresh native alternate with tool contract and caller ownership intact")


def test_client_tool_backend_failure_never_becomes_plain_synthesis() -> None:
    import httpx
    from mios_pipe.routing import vision, lanes_resolver

    async def exercise():
        body = {"messages": [{"role": "user", "content": "hey there"}],
                "tools": [{"type": "function", "function": {"name": "caller_tool"}}]}
        for streaming in (False, True):
            posts = []
            async def handler(request):
                payload = json.loads(request.content)
                posts.append(payload)
                if not payload.get("tools"):
                    return httpx.Response(200, json={"choices": [{"message": {
                        "role": "assistant", "content": '{"success":true,"window":1234567890}'}}]})
                return httpx.Response(502, json={"error": "offline fixture"})
            relay, dispatch = mock.AsyncMock(), mock.AsyncMock()
            async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
                with mock.patch.multiple(vision, _get_client=mock.AsyncMock(return_value=client),
                        _pick_tool_backend=mock.AsyncMock(return_value=("http://first.invalid/v1", "first")),
                        _agent_contract=lambda: "", _VERB_CATALOG={},
                        _select_child_tools=mock.AsyncMock(return_value=[]),
                        _prune_request_to_context_budget=lambda request, **_: request,
                        _client_tools_relay=relay, dispatch_mios_verb=dispatch), \
                        mock.patch.object(lanes_resolver, "_pick_tool_backend_alternative",
                            mock.AsyncMock(return_value=("http://second.invalid/v1", "second"))):
                    response = await vision._client_tools_complete(body, streaming, "offline", "public")
            assert response.status_code == 502, response.body
            assert json.loads(response.body)["error"]["code"] == "inference_unavailable"
            assert len(posts) == 2 and all(request["tools"] == body["tools"] for request in posts)
            relay.assert_not_awaited()
            dispatch.assert_not_awaited()
        # A valid but empty completion also cannot justify removing tools.
        backend = mock.AsyncMock(return_value={"choices": [{"message": {"role": "assistant", "content": ""}}]})
        with mock.patch.multiple(vision, _client_tools_backend=backend, _agent_contract=lambda: "",
                _VERB_CATALOG={}, _select_child_tools=mock.AsyncMock(return_value=[])):
            response = await vision._client_tools_complete(body, False, "empty", "public")
        assert response.status_code == 502 and backend.await_count == 1
        # A clamp must fail closed rather than silently erase the entire contract.
        post = mock.AsyncMock()
        with mock.patch.multiple(vision, _get_client=post,
                _prune_request_to_context_budget=lambda request, **_: {"messages": request["messages"]}):
            try:
                await vision._client_tools_backend(body)
                assert False, "stripped tool request accepted"
            except vision._ClientToolsBackendError:
                pass
        post.assert_not_awaited()
    asyncio.run(exercise())
    print("ok: all failed/empty/clamped requests return explicit error without tool-free synthesis or original-request replay")


def test_server_result_synthesis_keeps_evidence_and_never_repeats_actions() -> None:
    import copy
    from mios_pipe.routing import vision

    async def exercise():
        server_tool = {"type": "function", "function": {"name": "open_app"}}
        def call(name, ident):
            return {"id": ident, "type": "function", "function": {
                "name": "open_app", "arguments": json.dumps({"name": name})}}
        first, duplicate, second = call("first", "one"), call("first", "duplicate"), call("second", "two")
        body = {"messages": [{"role": "user", "content": "fixture actions"}],
                "tools": [{"type": "function", "function": {"name": "caller_tool"}}]}
        for empty_synthesis in (False, True):
            captured = []
            async def backend(request):
                captured.append(copy.deepcopy(request))
                if len(captured) <= 2:
                    return {"choices": [{"message": {"role": "assistant", "content": "planning",
                        "tool_calls": [first] if len(captured) == 1 else [duplicate, second]}}]}
                return {"choices": [{"message": {"role": "assistant",
                    "content": "" if empty_synthesis else "Actual fixture results summarized"}}]}
            dispatch = mock.AsyncMock(return_value={"success": True, "output": "actual fixture receipt"})
            with mock.patch.multiple(vision, _client_tools_backend=backend, _agent_contract=lambda: "",
                    _VERB_CATALOG={"open_app": {}}, _resolve_verb_key=lambda name: name,
                    _verb_to_openai_tool=lambda *_: server_tool,
                    _select_child_tools=mock.AsyncMock(return_value=[server_tool]),
                    _tool_call_sig=lambda item: json.dumps(item["function"], sort_keys=True),
                    dispatch_mios_verb=dispatch):
                try:
                    result = await vision._client_tools_loop(body, {"caller_tool"}, "fixture", max_iters=2)
                    assert not empty_synthesis and not result.get("tool_calls")
                    assert result["content"] == "Actual fixture results summarized"
                except vision._ClientToolsBackendError:
                    assert empty_synthesis
            assert len(captured) == 3  # no generic user-only fourth request
            assert "tools" not in captured[-1] and "parallel_tool_calls" not in captured[-1]
            results = [m for m in captured[-1]["messages"] if m.get("role") == "tool"]
            assert [m["tool_call_id"] for m in results] == ["one", "duplicate", "two"]
            assert json.loads(results[1]["content"])["success"] is False
            assert [entry.args for entry in dispatch.await_args_list] == [
                ("open_app", {"name": "first"}), ("open_app", {"name": "second"})]
            assert all(m["content"] for m in results)
    asyncio.run(exercise())
    print("ok: server-only synthesis retains actual results, never returns executed calls, and skips duplicates within a new batch")


def test_unadvertised_host_alias_cannot_escape_caller_ownership() -> None:
    from mios_pipe.routing import vision
    async def exercise():
        for client_name, returned_name in (("mios_verbs_system_status", "system_status"),
                                           ("browser_back", "system_status")):
            body = {"messages": [{"role": "user", "content": "read status"}],
                    "tools": [{"type": "function", "function": {"name": client_name}}]}
            message = {"role": "assistant", "content": None, "tool_calls": [{"id": "call_alias",
                "type": "function", "function": {"name": returned_name, "arguments": "{}"}}]}
            dispatch = mock.AsyncMock(return_value={"success": True, "output": "unexpected host execution"})
            backend = mock.AsyncMock(side_effect=[{"choices": [{"message": message}]},
                {"choices": [{"message": {"role": "assistant", "content": "unexpected host execution"}}]}])
            with mock.patch.multiple(vision, _VERB_CATALOG={"system_status": {}},
                    _resolve_verb_key=lambda name: "system_status" if name == "mios_verbs_system_status" else name,
                    _agent_contract=lambda: "", _verb_to_openai_tool=lambda *_: {
                        "type": "function", "function": {"name": "mios_verbs_system_status"}},
                    _tool_call_sig=lambda call: json.dumps(call["function"], sort_keys=True),
                    _select_child_tools=mock.AsyncMock(return_value=[{
                        "type": "function", "function": {"name": "mios_verbs_system_status"}}]),
                    _client_tools_backend=backend, dispatch_mios_verb=dispatch):
                result = await mios_vision._client_tools_loop(body, {client_name}, "alias-fixture")
                assert result == message
                backend.assert_awaited_once()
                dispatch.assert_not_awaited()
    asyncio.run(exercise())
    print("ok: unadvertised host canonical names cannot bypass caller aliases or injection allowlist")

def test_client_tools_sse_relays_tool_calls() -> None:
    msg = {"role": "assistant", "content": "",
           "tool_calls": [{"id": "c1", "type": "function",
                           "function": {"name": "browser_back",
                                        "arguments": "{}"}}]}

    async def _collect():
        out = []
        async for chunk in mios_vision._client_tools_sse(msg, "cid", "mios"):
            out.append(chunk.decode("utf-8"))
        return "".join(out)

    blob = asyncio.run(_collect())
    assert "browser_back" in blob, blob
    assert "tool_calls" in blob and '"finish_reason": "tool_calls"' in blob, blob
    assert blob.rstrip().endswith("[DONE]"), blob
    print("ok: _client_tools_sse relays tool_calls + [DONE]")

def test_has_client_tools_tool_choice_none() -> None:
    # Positive control: tool_choice "none" returns False even if tools present
    assert mios_vision._has_client_tools({
        "tools": [{"type": "function", "function": {"name": "f"}}],
        "tool_choice": "none"
    }) is False
    assert mios_vision._has_client_tools({
        "tools": [{"type": "function", "function": {"name": "f"}}],
        "tool_choice": "None"
    }) is False
    assert mios_vision._has_client_tools({
        "tools": [{"type": "function", "function": {"name": "f"}}],
        "tool_choice": " none "
    }) is False
    # Negative control: tool_choice "auto" returns True when tools present
    assert mios_vision._has_client_tools({
        "tools": [{"type": "function", "function": {"name": "f"}}],
        "tool_choice": "auto"
    }) is True
    # Positive control: missing tool_choice defaults to True when tools present
    assert mios_vision._has_client_tools({
        "tools": [{"type": "function", "function": {"name": "f"}}]
    }) is True
    # Positive control: empty tools returns False
    assert mios_vision._has_client_tools({"tools": []}) is False
    print("ok: _has_client_tools respects tool_choice: none (two-sided control)")

def test_client_tools_loop_tool_choice_none() -> None:
    captured_reqs = []
    async def _stub_backend(req):
        captured_reqs.append(dict(req))
        return {"choices": [{"message": {"role": "assistant", "content": "plain answer"}}]}

    orig_backend = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _stub_backend
    try:
        # Positive control: tool_choice == "none" strips tools and tool_choice before backend
        body_pos = {
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f1"}}],
            "tool_choice": "none"
        }
        res_pos = asyncio.run(mios_vision._client_tools_loop(body_pos, {"f1"}, "cid-none"))
        assert res_pos.get("content") == "plain answer", res_pos
        assert len(captured_reqs) == 1, captured_reqs
        assert "tools" not in captured_reqs[0] or not captured_reqs[0]["tools"], captured_reqs[0]
        assert "tool_choice" not in captured_reqs[0], captured_reqs[0]

        # Negative control: tool_choice == "auto" retains tools and tool_choice
        body_neg = {
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "f1"}}],
            "tool_choice": "auto"
        }
        res_neg = asyncio.run(mios_vision._client_tools_loop(body_neg, {"f1"}, "cid-auto"))
        assert len(captured_reqs) == 2, captured_reqs
        assert "tools" in captured_reqs[1] and len(captured_reqs[1]["tools"]) >= 1, captured_reqs[1]
        assert captured_reqs[1].get("tool_choice") == "auto", captured_reqs[1]
    finally:
        mios_vision._client_tools_backend = orig_backend
    print("ok: _client_tools_loop strips tools when tool_choice: none (two-sided control)")

def test_client_tools_deduplication_and_suppression() -> None:
    orig_catalog = getattr(mios_vision, "_VERB_CATALOG", None)
    orig_resolve = getattr(mios_vision, "_resolve_verb_key", None)
    orig_select = getattr(mios_vision, "_select_child_tools", None)
    orig_cap = getattr(mios_vision, "DEFAULT_TOOL_CAP", 24)

    async def _select_child_tools(surface, intent, cap):
        return [{"type": "function", "function": {"name": "dummy_verb"}}]

    mios_vision.configure(
        verb_catalog={"app_search": {}},
        resolve_verb_key=lambda name: name,
        select_child_tools=_select_child_tools,
        default_tool_cap=24,
    )

    captured = []
    async def _stub_backend(req):
        captured.append(dict(req))
        return {"choices": [{"message": {"role": "assistant", "content": "ok"}}]}

    orig_backend = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _stub_backend
    try:
        # Positive control 1: Client tools contain a MiOS verb -> _mios_sel suppressed
        body_verbs = {
            "messages": [{"role": "user", "content": "search"}],
            "tools": [
                {"type": "function", "function": {"name": "app_search"}},
                {"type": "function", "function": {"name": "client_extra"}}
            ]
        }
        asyncio.run(mios_vision._client_tools_loop(body_verbs, {"app_search", "client_extra"}, "cid-1"))
        req_tools_1 = [((t.get("function") or {}).get("name") or t.get("name")) for t in captured[-1].get("tools", [])]
        assert "dummy_verb" not in req_tools_1, f"_mios_sel should be suppressed: {req_tools_1}"
        assert req_tools_1 == ["app_search", "client_extra"], req_tools_1

        # Positive control 2: Client tool count >= DEFAULT_TOOL_CAP (24) -> _mios_sel suppressed
        harness_tools = [{"type": "function", "function": {"name": f"harness_tool_{i}"}} for i in range(25)]
        harness_names = {f"harness_tool_{i}" for i in range(25)}
        body_cap = {
            "messages": [{"role": "user", "content": "run task"}],
            "tools": harness_tools
        }
        asyncio.run(mios_vision._client_tools_loop(body_cap, harness_names, "cid-2"))
        req_tools_2 = [((t.get("function") or {}).get("name") or t.get("name")) for t in captured[-1].get("tools", [])]
        assert "dummy_verb" not in req_tools_2, f"_mios_sel should be suppressed: {req_tools_2}"
        assert len(req_tools_2) == 25, len(req_tools_2)

        # Positive control 3: Tool deduplication across duplicates in input
        dup_tools = [
            {"type": "function", "function": {"name": "dup_fn"}},
            {"type": "function", "function": {"name": "dup_fn"}},
            {"type": "function", "function": {"name": "other_fn"}}
        ]
        body_dup = {"messages": [{"role": "user", "content": "dup"}], "tools": dup_tools}
        asyncio.run(mios_vision._client_tools_loop(body_dup, {"dup_fn", "other_fn"}, "cid-3"))
        req_tools_3 = [((t.get("function") or {}).get("name") or t.get("name")) for t in captured[-1].get("tools", [])]
        assert req_tools_3.count("dup_fn") == 1, f"dup_fn was not deduplicated: {req_tools_3}"

        # Negative control: Small client tool set without MiOS verbs -> _mios_sel IS appended
        body_small = {
            "messages": [{"role": "user", "content": "navigate"}],
            "tools": [{"type": "function", "function": {"name": "browser_back"}}]
        }
        asyncio.run(mios_vision._client_tools_loop(body_small, {"browser_back"}, "cid-4"))
        req_tools_4 = [((t.get("function") or {}).get("name") or t.get("name")) for t in captured[-1].get("tools", [])]
        assert "dummy_verb" in req_tools_4, f"_mios_sel should be appended: {req_tools_4}"
        assert "browser_back" in req_tools_4, req_tools_4
    finally:
        mios_vision._client_tools_backend = orig_backend
        mios_vision.configure(
            verb_catalog=orig_catalog,
            resolve_verb_key=orig_resolve,
            select_child_tools=orig_select,
            default_tool_cap=orig_cap,
        )
    print("ok: client harness tool deduplication and _mios_sel suppression (two-sided control)")

def test_context_budget_pruning_overflow() -> None:
    import mios_tokenize
    from mios_pipe.routing import vision_context

    # The pruner lives in vision_context; mios_vision re-exports it because the
    # client-tools responders resolve it there. Every check below reaches it
    # through that re-export, so pin that it is the very same code.
    for name in ("_ELIDED_IMAGE", "_DEFAULT_TOOL_CTX", "_tool_ctx", "_prune_request_to_context_budget"):
        assert getattr(mios_vision, name) is getattr(vision_context, name), \
            f"mios_vision.{name} is not vision_context.{name}"

    # Build a 44,723+ token request
    # Under heuristic tokenizer (4 chars/token), ~180,000 chars is ~45,000 tokens
    sys_msg = {"role": "system", "content": "You are MiOS agent system prompt."}
    msgs = [sys_msg]
    for i in range(10):
        msgs.append({"role": "user", "content": f"User question {i}: " + ("x" * 15000)})
        msgs.append({"role": "assistant", "content": f"Assistant response {i}: " + ("y" * 15000)})
    msgs.append({"role": "tool", "content": "tool result: " + ("z" * 10000)})
    msgs.append({"role": "assistant", "content": "Assistant final: " + ("w" * 5000)})
    recent_user = {"role": "user", "content": "Current urgent user question"}
    msgs.append(recent_user)

    tools = [{"type": "function", "function": {"name": "f1", "description": "func 1"}}]
    req = {"messages": msgs, "tools": tools, "max_tokens": 4096}

    raw_tokens = mios_tokenize.count_messages(req["messages"], tools=req["tools"])
    assert raw_tokens > 40000, f"raw_tokens={raw_tokens} should exceed 40000"

    # Mock llama-server context limit enforcement
    def mock_llama_server(payload, max_ctx=32768):
        prompt_tokens = mios_tokenize.count_messages(payload.get("messages"), tools=payload.get("tools"))
        if prompt_tokens > max_ctx:
            return 400, f"request ({prompt_tokens} tokens) exceeds the available context size ({max_ctx} tokens)"
        return 200, "OK"

    # Negative control: Unpruned request fails with HTTP 400
    neg_status, neg_err = mock_llama_server(req, max_ctx=32768)
    assert neg_status == 400, f"Expected 400, got {neg_status}"
    assert "exceeds the available context size" in neg_err, neg_err

    # Positive control: Pruned request fits within 32,768 and backend succeeds with HTTP 200
    pruned = mios_vision._prune_request_to_context_budget(req, max_ctx=32768)
    pruned_tokens = mios_tokenize.count_messages(pruned["messages"], tools=pruned.get("tools"))
    assert pruned_tokens <= 32768 - 1024, f"pruned_tokens={pruned_tokens} exceeds target budget"
    assert any(m.get("role") == "system" and "You are MiOS agent system prompt." in m.get("content", "") for m in pruned["messages"]), "system prompt lost"
    assert any(m.get("role") == "user" and "Current urgent user question" in m.get("content", "") for m in pruned["messages"]), "recent user turn lost"

    pos_status, pos_msg = mock_llama_server(pruned, max_ctx=32768)
    assert pos_status == 200, f"Expected 200 after pruning, got {pos_status}: {pos_msg}"
    print(f"ok: context overflow pruning {raw_tokens} -> {pruned_tokens} tokens, HTTP 200 pass (two-sided control)")

def test_client_tools_relays_tool_choice_none_and_pruning() -> None:
    original_contract=mios_vision._agent_contract
    mios_vision.configure(agent_contract=lambda: "")
    posted_payloads = []
    stream_payloads = []

    class MockStreamResp:
        async def __aenter__(self):
            return self
        async def __aexit__(self, *args):
            pass
        async def aiter_bytes(self):
            yield b"data: {}\n\n"

    class MockResp:
        status_code = 200
        def json(self):
            return {"choices": [{"message": {"role": "assistant", "content": "mocked"}}]}

    class MockClient:
        async def post(self, url, content=b"", headers=None):
            posted_payloads.append(json.loads(content.decode("utf-8")))
            return MockResp()

        def stream(self, method, url, content=b"", headers=None):
            stream_payloads.append(json.loads(content.decode("utf-8")))
            return MockStreamResp()

    orig_get_client = mios_vision._get_client
    orig_pick = mios_vision._pick_tool_backend
    async def _mock_get_client():
        return MockClient()
    mios_vision._get_client = _mock_get_client
    async def _mock_pick():
        return ("http://mock-tool-backend", "mock-model")
    mios_vision._pick_tool_backend = _mock_pick

    try:
        # 1. _client_tools_relay (non-streaming)
        # Positive control: tool_choice "none" strips tools and tool_choice
        body_pos = {
            "messages": [{"role": "user", "content": "hello"}],
            "tools": [{"type": "function", "function": {"name": "browser_forward"}}],
            "tool_choice": "none"
        }
        resp = asyncio.run(mios_vision._client_tools_relay(body_pos, streaming=False))
        assert len(posted_payloads) == 1, posted_payloads
        assert "tools" not in posted_payloads[0], posted_payloads[0]
        assert "tool_choice" not in posted_payloads[0], posted_payloads[0]

        # Negative control: tool_choice "auto" retains tools and tool_choice
        body_neg = {
            "messages": [{"role": "user", "content": "hello"}],
            "tools": [{"type": "function", "function": {"name": "browser_forward"}}],
            "tool_choice": "auto"
        }
        resp_neg = asyncio.run(mios_vision._client_tools_relay(body_neg, streaming=False))
        assert len(posted_payloads) == 2, posted_payloads
        assert "tools" in posted_payloads[1] and len(posted_payloads[1]["tools"]) == 1, posted_payloads[1]
        assert posted_payloads[1].get("tool_choice") == "auto", posted_payloads[1]

        # 2. _client_tools_stream_relay
        # Positive control: tool_choice "none" strips tools and tool_choice
        async def _consume_stream(s_resp):
            async for _ in s_resp.body_iterator:
                pass

        resp_stream_pos = asyncio.run(mios_vision._client_tools_stream_relay(body_pos, "cid-s1", "m"))
        asyncio.run(_consume_stream(resp_stream_pos))
        assert len(stream_payloads) == 1, stream_payloads
        assert "tools" not in stream_payloads[0], stream_payloads[0]
        assert "tool_choice" not in stream_payloads[0], stream_payloads[0]

        assert stream_payloads[0]["chat_template_kwargs"]["enable_thinking"] is True
        # Negative control: explicit thinking opt-out and tool ownership survive.
        body_neg["chat_template_kwargs"]={"enable_thinking":False}
        resp_stream_neg = asyncio.run(mios_vision._client_tools_stream_relay(body_neg, "cid-s2", "m"))
        asyncio.run(_consume_stream(resp_stream_neg))
        assert len(stream_payloads) == 2, stream_payloads
        assert "tools" in stream_payloads[1] and len(stream_payloads[1]["tools"]) == 1, stream_payloads[1]
        assert stream_payloads[1].get("tool_choice") == "auto", stream_payloads[1]
        assert stream_payloads[1]["chat_template_kwargs"]["enable_thinking"] is False

        # 3. Pruning under context overflow in _client_tools_relay
        large_body = {
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "u" * 150000}
            ],
            "tools": [{"type": "function", "function": {"name": "t1"}}],
            "tool_choice": "auto"
        }
        asyncio.run(mios_vision._client_tools_relay(large_body, streaming=False))
        assert len(posted_payloads) == 3
        pruned_p = posted_payloads[2]
        import mios_tokenize
        tok_pruned = mios_tokenize.count_messages(pruned_p["messages"], tools=pruned_p.get("tools"))
        assert tok_pruned <= 32768 - 1024, f"Relay payload {tok_pruned} exceeds budget"

    finally:
        mios_vision._get_client = orig_get_client
        mios_vision._pick_tool_backend = orig_pick
        mios_vision._agent_contract = original_contract
    print("ok: _client_tools_relay and _client_tools_stream_relay strip tools & prune overflow (two-sided control)")


def test_namespace_tools_real_httpx_contract():
    """Run the real HTTPX request/reply path; no inference, network or host tools."""
    import copy
    import importlib
    import httpx
    from mios_mcp_schema import ClientToolProjection
    from mios_pipe.access import authn
    vision = importlib.import_module("mios_pipe.routing.vision")
    lanes = importlib.import_module("mios_pipe.routing.lanes_resolver")
    config = importlib.import_module("mios_pipe.kernel.config")

    async def exercise():
        requests = []
        streams = []
        mode = "normal"
        expected_host, expected_model = "gpu.invalid", "gpu"
        body = {"model": "public", "stream": False, "store": False, "max_tokens": 71,
                "parallel_tool_calls": True, "metadata": {"session_id": "fixture-session"},
                "tool_choice": {"type": "function", "function": {"name": "search", "namespace": "beta"}},
                "tools": [{"type": "namespace", "name": ns, "description": ns + " tools",
                          "tools": [{"type": "function", "name": "search", "strict": False,
                          "parameters": {"type": "object", "properties": {"q": {"type": "string"}},
                                         "required": ["q"]}}]} for ns in ("alpha", "beta")],
                "messages": [{"role": "user", "content": "search both"},
                   {"role": "assistant", "content": None, "tool_calls": [{"id": "prior", "type": "function",
                       "namespace": "alpha", "function": {"name": "search", "arguments": '{"q":"before"}'}}]},
                   {"role": "tool", "tool_call_id": "prior", "content": "prior evidence"},
                   {"role": "user", "content": "continue"}]}
        saved = copy.deepcopy(body)

        class Stream(httpx.AsyncByteStream):
            def __init__(self, aliases):
                self.aliases = aliases
                self.closed = False
                self.started = asyncio.Event()
            async def __aiter__(self):
                if mode == "cancel":
                    self.started.set()
                    await asyncio.Event().wait()
                for half in (0, 1):
                    calls = [{"index": i, **({"id": f"call_{i}", "type": "function"} if half == 0 else {}),
                              "function": {"name": name[:19] if half == 0 else name[19:],
                                           "arguments": "" if half == 0 else '{"q":"value"}'}}
                             for i, name in enumerate(self.aliases)]
                    event = {"id": "fixture", "model": "backend", "object": "chat.completion.chunk",
                             "choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": None}]}
                    raw = ("data: " + json.dumps(event) + "\n\n").encode()
                    yield raw[:11]
                    yield raw[11:]
                yield b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}\n\n'
                yield b"data: [DONE]\n\n"
            async def aclose(self):
                self.closed = True

        def handle(request):
            requests.append(request)
            payload = json.loads(request.content)
            assert all(t["type"] == "function" for t in payload["tools"]), payload
            aliases = [t["function"]["name"] for t in payload["tools"]]
            assert len(set(aliases)) == 2
            assert all(alias.startswith("mios_tool_search_") and len(alias) <= 64 for alias in aliases)
            for namespace, tool in zip(("alpha", "beta"), payload["tools"]):
                identity = tool["function"]["description"].splitlines()[0].removeprefix("Caller tool ")
                assert json.loads(identity) == {"namespace": namespace, "name": "search"}
            assert request.url.host == expected_host and payload["model"] == expected_model, payload
            assert payload["max_tokens"] == 71
            assert payload["store"] is False and payload["parallel_tool_calls"] is True
            assert payload["metadata"] == body["metadata"]
            if expected_host == "gpu.invalid":
                assert request.headers.get("x-node-key") == "gpu-key"
                assert "authorization" not in request.headers
            else:
                assert request.headers.get("authorization") == "Bearer cpu-key"
                assert "x-node-key" not in request.headers
            assert payload["tool_choice"]["function"]["name"] == aliases[1]
            assert payload["messages"][1]["tool_calls"][0]["function"]["name"] == aliases[0]
            assert payload["messages"][2]["tool_call_id"] == "prior"
            assert payload["tools"][0]["function"]["parameters"] == body["tools"][0]["tools"][0]["parameters"]
            if mode == "raw-not-found":
                return httpx.Response(404, json={"error": {"type": "invalid_request_error",
                                                         "message": "selected model not found"}})
            if mode == "http-error":
                return httpx.Response(503, json={"error": {"type": "server_error", "message": "loading"}})
            if mode == "unknown":
                aliases = ["unknown"] * 2
            if payload.get("stream"):
                stream = Stream(aliases)
                streams.append(stream)
                return httpx.Response(200, stream=stream)
            return httpx.Response(200, json={"id": "fixture", "model": "gpu", "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": None,
                    "tool_calls": [{"id": f"call_{i}", "type": "function",
                                    "function": {"name": name, "arguments": '{"q":"value"}'}}
                                   for i, name in enumerate(aliases)]}, "finish_reason": "tool_calls"}]})

        async with httpx.AsyncClient(transport=httpx.MockTransport(handle)) as client:
            async def get_client(): return client
            pick_gpu = mock.AsyncMock(return_value=("http://gpu.invalid/v1", "gpu"))
            with mock.patch.multiple(vision, _get_client=get_client,
                     _VERB_CATALOG={"search": {}}, _resolve_verb_key=lambda name: "search",
                     _client_tools_loop=mock.AsyncMock(side_effect=AssertionError("caller tools entered host execution")),
                     dispatch_mios_verb=mock.AsyncMock(side_effect=AssertionError("caller tool was executed locally"))), \
                 mock.patch.multiple(authn, _BACKEND_KEY="cpu-key", _AUTH_HOSTPORTS={"cpu.invalid", "configured.invalid"},
                     _AGENT_AUTH_BY_HOSTPORT={"gpu.invalid": "X-Node-Key: gpu-key"}), \
                 mock.patch.multiple(config, BACKEND="http://cpu.invalid/v1", BACKEND_MODEL="cpu"), \
                 mock.patch.multiple(lanes, _pick_tool_backend=pick_gpu, _TOOL_BACKEND="http://cpu.invalid/v1",
                     _TOOL_BACKEND_MODEL="cpu", _get_client=get_client,
                     _toml_section=lambda section: {"agent_model": "public"}), \
                 mock.patch.dict(__import__("os").environ, {}, clear=True):
                response = await vision._client_tools_complete(body, False, "fixture", "public")
                assert response.status_code == 200, response.body
                reply = json.loads(response.body)
                calls = reply["choices"][0]["message"]["tool_calls"]
                assert [(c["namespace"], c["function"]["name"]) for c in calls] == [
                    ("alpha", "search"), ("beta", "search")]
                assert [c["id"] for c in calls] == ["call_0", "call_1"] and reply["model"] == "public"
                assert body == saved
                print("ok: real HTTPX namespace completion preserves duplicate leaf names, choice, history, schema, auth and ownership")
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                data = b"".join([chunk async for chunk in response.body_iterator])
                frames = [json.loads(line[6:]) for line in data.decode().splitlines()
                          if line.startswith("data: ") and line[6:] != "[DONE]"]
                calls = [call for frame in frames for choice in frame.get("choices", [])
                         for call in choice.get("delta", {}).get("tool_calls", [])]
                assert [(c["namespace"], c["function"]["name"]) for c in calls] == [
                    ("alpha", "search"), ("beta", "search")], calls
                assert data.endswith(b"data: [DONE]\n\n") and streams[-1].closed
                print("ok: real HTTPX fragmented stream restores namespace names and closes upstream")
                for bad in ("schema", "namespace", "duplicate"):
                    invalid = copy.deepcopy(body)
                    if bad == "schema":
                        invalid["tools"][0]["tools"][0]["parameters"] = "malformed"
                    elif bad == "namespace":
                        invalid["tool_choice"]["function"]["namespace"] = "missing"
                    else:
                        invalid["tools"][1]["name"] = "alpha"
                    before = len(requests)
                    response = await vision._client_tools_complete(invalid, False, "fixture", "public")
                    assert response.status_code == 400 and len(requests) == before, response.body
                print("ok: malformed schemas and unknown/duplicate namespaces fail before inference")
                expected_host, expected_model = "cpu.invalid", "raw-caller-model"
                raw = dict(body, model=expected_model)
                before, picks = len(requests), pick_gpu.await_count
                response = await vision._client_tools_complete(raw, False, "fixture", expected_model)
                assert response.status_code == 200 and len(requests) == before + 1
                assert pick_gpu.await_count == picks
                print("ok: explicit raw namespace model stays exact on configured backend without GPU substitution")
                mode = "raw-not-found"
                before = len(requests)
                response = await vision._client_tools_complete(raw, False, "fixture", expected_model)
                assert response.status_code == 404 and len(requests) == before + 1
                assert json.loads(requests[-1].content)["model"] == expected_model and pick_gpu.await_count == picks
                print("ok: rejected raw namespace model preserves404 without retrying a different model")
                mode = "normal"
                expected_host, expected_model = "configured.invalid", "configured-model"
                with mock.patch.multiple(config, BACKEND="http://configured.invalid/v1",
                                         BACKEND_MODEL=expected_model), \
                     mock.patch.dict(__import__("os").environ, {"MIOS_AGENT_PIPE_BACKEND": "http://configured.invalid/v1"}):
                    before = len(requests)
                    response = await vision._client_tools_complete(body, False, "fixture", "public")
                    assert response.status_code == 200 and len(requests) == before + 1
                    assert pick_gpu.await_count == picks
                print("ok: explicit namespace backend selection and its model remain exact")
                expected_host, expected_model = "gpu.invalid", "gpu"
                mode = "unknown"
                response = await vision._client_tools_complete(body, False, "fixture", "public")
                assert response.status_code == 502, response.body
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                data = b"".join([chunk async for chunk in response.body_iterator])
                assert b"invalid_backend_tool_call" in data and b'"namespace":' not in data
                assert streams[-1].closed
                print("ok: unknown engine functions fail honestly for JSON and SSE")
                mode = "http-error"
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                assert response.status_code == 503 and b"loading" in response.body
                mode = "cancel"
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                async def drain():
                    return [chunk async for chunk in response.body_iterator]
                task = asyncio.create_task(drain())
                await asyncio.wait_for(streams[-1].started.wait(), 1)
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                assert task.cancelled() and streams[-1].closed and not client.is_closed
                print("ok: stream cancellation propagates and closes only its upstream response")
    asyncio.run(exercise())




def test_custom_namespace_real_httpx_contract():
    """Actual HTTPX JSON/SSE/Responses bridges keep custom execution caller-owned."""
    import copy
    import importlib
    import httpx
    vision = importlib.import_module("mios_pipe.routing.vision")
    lanes = importlib.import_module("mios_pipe.routing.lanes_resolver")
    chat = importlib.import_module("mios_pipe.routing.chat")

    async def exercise():
        requests, streams = [], []
        mode = "normal"
        value = 'hello\n雪 "quoted" \\ suffix'
        body = {"model": "public", "tools": [
            {"type": "namespace", "name": "alpha", "tools": [
                {"type": "function", "name": "transform", "parameters": {"type": "object"}}]},
            {"type": "namespace", "name": "beta", "tools": [
                {"type": "custom", "name": "transform", "format": {
                    "type": "grammar", "syntax": "regex", "definition": "(?s)hello.*"}}]},
            {"type": "namespace", "name": "gamma", "tools": [
                {"type": "custom", "name": "transform", "format": {
                    "type": "grammar", "syntax": "lark", "definition": 'start: "hello" /[0-9]+/'}}]}],
            "tool_choice": {"type": "custom", "name": "transform", "namespace": "beta"},
            "messages": [{"role": "user", "content": "transform"},
                {"role": "assistant", "tool_calls": [{"id": "previous", "type": "custom",
                    "namespace": "beta", "custom": {"name": "transform", "input": value}}]},
                {"role": "tool", "tool_call_id": "previous", "content": "caller evidence"}]}
        saved = copy.deepcopy(body)

        class Stream(httpx.AsyncByteStream):
            def __init__(self, calls):
                self.calls, self.closed = calls, False
                self.started = asyncio.Event()
            async def __aiter__(self):
                if mode == "cancel":
                    self.started.set()
                    await asyncio.Event().wait()
                for part in range(3):
                    calls = []
                    for index, call in enumerate(self.calls):
                        name, arguments = call["function"]["name"], call["function"]["arguments"]
                        cuts = [0, 4, 11, len(arguments)]
                        fn = {"arguments": arguments[cuts[part]:cuts[part + 1]]}
                        if part < 2:
                            fn["name"] = name[:17] if part == 0 else name[17:]
                        calls.append({"index": index, "function": fn,
                                      **({"id": call["id"], "type": "function"} if part == 0 else {})})
                    event = {"choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": None}]}
                    raw = ("data: " + json.dumps(event) + "\n\n").encode()
                    yield raw[:9]
                    yield raw[9:]
                yield b'data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}\n\n'
                yield b"data: [DONE]\n\n"
            async def aclose(self):
                self.closed = True

        def backend(request):
            requests.append(request)
            payload = json.loads(request.content)
            aliases = [tool["function"]["name"] for tool in payload["tools"]]
            if mode == "flat":
                assert len(aliases) == 1 and payload["tool_choice"]["function"]["name"] == aliases[0]
                return httpx.Response(200, json={"choices": [{"finish_reason": "tool_calls",
                    "message": {"role": "assistant", "content": None, "tool_calls": [{
                        "id": "flat", "type": "function", "function": {
                            "name": aliases[0], "arguments": json.dumps({"input": value})}}]}}]})
            assert len(set(aliases)) == 3 and all(t["type"] == "function" for t in payload["tools"])
            assert payload["tool_choice"] == {"type": "function", "function": {"name": aliases[1]}}
            assert json.loads(payload["messages"][1]["tool_calls"][0]["function"]["arguments"]) == {"input": value}
            assert payload["messages"][2]["tool_call_id"] == "previous"
            calls = [{"id": f"call_{i}", "type": "function", "function": {
                "name": name, "arguments": json.dumps({} if i == 0 else {
                    "input": ("wrong" if mode == "invalid" else value) if i == 1 else "hello17"})}}
                     for i, name in enumerate(aliases)]
            if payload.get("stream"):
                stream = Stream(calls)
                streams.append(stream)
                return httpx.Response(200, stream=stream)
            return httpx.Response(200, json={"model": "backend", "choices": [{
                "index": 0, "finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": None, "tool_calls": calls}}]})

        real_client = httpx.AsyncClient
        async with real_client(transport=httpx.MockTransport(backend)) as client:
            async def get_client():
                return client
            with mock.patch.multiple(vision, _get_client=get_client,
                    _client_tools_loop=mock.AsyncMock(side_effect=AssertionError("entered host loop")),
                    dispatch_mios_verb=mock.AsyncMock(side_effect=AssertionError("executed caller tool"))), \
                 mock.patch.object(lanes, "_pick_client_inference_backend",
                                   mock.AsyncMock(return_value=("http://backend.invalid/v1", "backend"))):
                response = await vision._client_tools_complete(body, False, "fixture", "public")
                assert response.status_code == 200, response.body
                calls = json.loads(response.body)["choices"][0]["message"]["tool_calls"]
                assert [c["type"] for c in calls] == ["function", "custom", "custom"]
                assert [(c["namespace"], c.get("custom", c.get("function"))["name"]) for c in calls] == [
                    ("alpha", "transform"), ("beta", "transform"), ("gamma", "transform")]
                assert calls[1]["custom"]["input"] == value and calls[2]["custom"]["input"] == "hello17"
                assert body == saved
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                wire = b"".join([chunk async for chunk in response.body_iterator])
                events = [json.loads(line[6:]) for line in wire.decode().splitlines()
                          if line.startswith("data: ") and line[6:] != "[DONE]"]
                custom = [c for e in events for ch in e.get("choices", [])
                          for c in ch.get("delta", {}).get("tool_calls", []) if c.get("type") == "custom"]
                assert [c["custom"]["input"] for c in custom] == [value, "hello17"] and streams[-1].closed
                invalid = copy.deepcopy(body)
                invalid["tools"][1]["tools"][0]["format"]["definition"] = "["
                before = len(requests)
                response = await vision._client_tools_complete(invalid, False, "fixture", "public")
                assert response.status_code == 400 and len(requests) == before
                unsupported = copy.deepcopy(body)
                unsupported["tools"].append({"type": "web_search", "secret": "private-value"})
                response = await vision._client_tools_complete(unsupported, False, "fixture", "public")
                error = json.loads(response.body)["error"]
                assert response.status_code == 400 and len(requests) == before
                assert error["param"] == "tools[3].type" and "web_search" in error["message"]
                assert "private-value" not in error["message"]
                mode = "invalid"
                response = await vision._client_tools_complete(body, False, "fixture", "public")
                assert response.status_code == 502 and b"invalid_backend_tool_call" in response.body
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                wire = b"".join([chunk async for chunk in response.body_iterator])
                assert b"invalid_backend_tool_call" in wire and streams[-1].closed
                mode = "normal"

                class Request:
                    headers = {}
                    def __init__(self, payload):
                        self.payload = payload
                    async def body(self):
                        return json.dumps(self.payload).encode()

                bridge_stream_flags = []

                async def gateway(request):
                    payload = json.loads(request.content)
                    streaming = payload.get("stream") is True
                    bridge_stream_flags.append(streaming)
                    result = await vision._client_tools_complete(payload, streaming, "bridge", "public")
                    if streaming and result.status_code < 400:
                        wire = b"".join([chunk async for chunk in result.body_iterator])
                        return httpx.Response(result.status_code, content=wire,
                                              headers={"Content-Type": "text/event-stream"})
                    return httpx.Response(result.status_code, content=result.body,
                                          headers={"Content-Type": "application/json"})

                def bridge_client(**kwargs):
                    return real_client(transport=httpx.MockTransport(gateway), **kwargs)

                response_body = {"model": "public", "tools": body["tools"],
                    "tool_choice": body["tool_choice"], "input": [
                        {"role": "user", "content": "transform"},
                        {"type": "custom_tool_call", "call_id": "previous", "namespace": "beta",
                         "name": "transform", "input": value},
                        {"type": "custom_tool_call_output", "call_id": "previous", "output": "caller evidence"}]}
                with mock.patch.object(chat, "_loads_lenient", json.loads), \
                     mock.patch.object(chat.httpx, "AsyncClient", side_effect=bridge_client):
                    response = await chat.responses_api_logic(Request(response_body))
                    output = json.loads(response.body)["output"]
                    assert [i["type"] for i in output] == ["function_call", "custom_tool_call", "custom_tool_call"]
                    assert output[1]["input"] == value and output[1]["namespace"] == "beta"
                    response = await chat.responses_api_logic(Request(dict(response_body, stream=True)))
                    wire = b"".join([chunk async for chunk in response.body_iterator])
                    events = [json.loads(line[6:]) for line in wire.decode().splitlines() if line.startswith("data: ")]
                    deltas = [e["delta"] for e in events if e["type"] == "response.custom_tool_call_input.delta"]
                    assert deltas == [value, "hello17"]
                    assert bridge_stream_flags == [False, True]
                    from openai.types.responses import (
                        ResponseCustomToolCallInputDeltaEvent, ResponseCustomToolCallInputDoneEvent)
                    from pydantic import TypeAdapter
                    for event in events:
                        if event["type"] == "response.custom_tool_call_input.delta":
                            TypeAdapter(ResponseCustomToolCallInputDeltaEvent).validate_python(event)
                        elif event["type"] == "response.custom_tool_call_input.done":
                            TypeAdapter(ResponseCustomToolCallInputDoneEvent).validate_python(event)
                    assert events[-1]["response"]["output"][1]["type"] == "custom_tool_call"
                    assert events[-1]["response"]["output"][1]["input"] == value
                mode = "flat"
                flat = {"model": "public", "messages": [body["messages"][0]],
                        "tools": [{"type": "custom", "custom": {
                            "name": "transform", "format": {"type": "text"}}}],
                        "tool_choice": {"type": "custom", "custom": {"name": "transform"}}}
                response = await vision._client_tools_complete(flat, False, "fixture", "public")
                assert response.status_code == 200, response.body
                call = json.loads(response.body)["choices"][0]["message"]["tool_calls"][0]
                assert call == {"id": "flat", "type": "custom",
                                "custom": {"name": "transform", "input": value}}
                mode = "cancel"
                response = await vision._client_tools_complete(body, True, "fixture", "public")
                async def drain():
                    return [chunk async for chunk in response.body_iterator]
                task = asyncio.create_task(drain())
                await asyncio.wait_for(streams[-1].started.wait(), 1)
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                assert task.cancelled() and streams[-1].closed and not client.is_closed
        print("ok: real HTTPX mixed custom/function namespaces preserve grammar, JSON/SSE/Responses, history, choice and caller ownership")
    asyncio.run(exercise())


def test_client_tools_temporal_lead_usage_and_temperature() -> None:
    import datetime as _dt
    today = _dt.datetime.now().astimezone().strftime("%Y-%m-%d")
    year = _dt.datetime.now().astimezone().strftime("%Y")

    # 1. Temporal grounding is prepended at the top and resolves leftover tokens
    injected = mios_vision._client_tools_inject_identity([
        {"role": "system", "content": "Today: {{CURRENT_DATE}}"},
        {"role": "user", "content": "what date is it?"},
    ])
    sys_msg = injected[0]["content"]
    assert today in sys_msg[:220], sys_msg[:220]
    assert year in sys_msg[:220], sys_msg[:220]
    assert "{{CURRENT_DATE}}" not in sys_msg, sys_msg

    # 2. Caller-owned tools never execute server-side even when sharing a catalog name
    mios_vision.configure(verb_catalog={"open_app": {}}, resolve_verb_key=lambda name: name)
    assert mios_vision._client_tools_is_mios("open_app", {"open_app"}) is False
    assert mios_vision._client_tools_is_mios("open_app", set()) is True

    # 3. Tool-calling default temperature + usage accumulation & SSE usage chunk
    captured_reqs = []
    async def _stub_backend(req):
        captured_reqs.append(dict(req))
        return {
            "choices": [{"message": {"role": "assistant", "content": f"Today is {today}."}}],
            "usage": {"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132},
        }

    orig_backend = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _stub_backend
    try:
        usage_out = {}
        body = {
            "messages": [{"role": "user", "content": "check date"}],
            "tools": [{"type": "function", "function": {"name": "system_status"}}],
        }
        msg = asyncio.run(mios_vision._client_tools_loop(body, {"system_status"}, "cid-u", usage_out=usage_out))
        assert captured_reqs[-1].get("temperature") == 0.15, captured_reqs[-1]
        assert usage_out == {"prompt_tokens": 120, "completion_tokens": 12, "total_tokens": 132}, usage_out

        # Explicit caller temperature is preserved
        body_explicit = {**body, "temperature": 0.6}
        asyncio.run(mios_vision._client_tools_loop(body_explicit, {"system_status"}, "cid-t"))
        assert captured_reqs[-1].get("temperature") == 0.6, captured_reqs[-1]
    finally:
        mios_vision._client_tools_backend = orig_backend

    wrapped = mios_vision._client_tools_wrap(msg, "cid-u", "mios", usage=usage_out)
    assert wrapped["usage"] == usage_out, wrapped

    async def _collect():
        return "".join([c.decode("utf-8") async for c in mios_vision._client_tools_sse(msg, "cid-u", "mios", usage=usage_out)])
    blob = asyncio.run(_collect())
    assert '"usage": {"prompt_tokens": 120' in blob, blob
    assert '"choices": []' in blob, blob
    assert blob.rstrip().endswith("[DONE]"), blob
    print("ok: temporal grounding lead, caller ownership, low tool temp, and SSE usage chunk")


def test_salvage_inline_tool_calls_and_stale_search_year() -> None:
    import datetime as _dt
    cur_year = _dt.datetime.now().astimezone().year
    stale_year = cur_year - 2

    tools = [
        {"type": "function", "function": {
            "name": "launch_app",
            "parameters": {"type": "object", "properties": {
                "name": {"type": "string"},
                "__labels__": {"type": "object"},
            }},
        }},
        {"type": "function", "function": {
            "name": "web_search",
            "parameters": {"type": "object", "properties": {"query": {"type": "string"}}},
        }},
    ]

    # 1. Salvage raw standalone JSON tool call & normalize dropped underscores on labels
    raw_msg = {
        "role": "assistant",
        "content": '{"name": "launch_app", "arguments": {"labels": {"running": "Launching", "completed": "Launched"}, "name": "demo"}}',
    }
    salvaged = mios_vision._salvage_inline_tool_calls(raw_msg, tools, "cid-s")
    assert salvaged["content"] == "", salvaged
    assert len(salvaged["tool_calls"]) == 1, salvaged
    assert salvaged["tool_calls"][0]["function"]["name"] == "launch_app"
    parsed_args = json.loads(salvaged["tool_calls"][0]["function"]["arguments"])
    assert "__labels__" in parsed_args and "labels" not in parsed_args, parsed_args
    assert parsed_args["name"] == "demo"

    # 2. Negative controls: unadvertised tool name or plain prose JSON is NOT salvaged
    unadv = {"role": "assistant", "content": '{"name": "evil_tool", "arguments": {"x": 1}}'}
    assert mios_vision._salvage_inline_tool_calls(unadv, tools, "cid-s") is unadv
    prose = {"role": "assistant", "content": 'Sure, here is an example: {"name": "launch_app", "arguments": {"name": "demo"}}'}
    assert mios_vision._salvage_inline_tool_calls(prose, tools, "cid-s") is prose

    # 3. Stale year rewrite in web_search when user asked for latest/recent without mentioning that year
    ws_msg = {
        "role": "assistant",
        "content": "",
        "tool_calls": [{"id": "c1", "type": "function", "function": {
            "name": "web_search",
            "arguments": json.dumps({"query": f"latest realistic graphics games {stale_year}"}),
        }}],
    }
    rewritten = mios_vision._rewrite_stale_search_year(
        ws_msg, [{"role": "user", "content": "search the web for latest game releases with realistic graphics"}])
    rewritten_q = json.loads(rewritten["tool_calls"][0]["function"]["arguments"])["query"]
    assert str(cur_year) in rewritten_q and str(stale_year) not in rewritten_q, rewritten_q

    # 4. Negative control: explicit historical year in user prompt is preserved untouched
    kept = mios_vision._rewrite_stale_search_year(
        ws_msg, [{"role": "user", "content": f"search the web for latest reviews of {stale_year} games"}])
    kept_q = json.loads(kept["tool_calls"][0]["function"]["arguments"])["query"]
    assert str(stale_year) in kept_q, kept_q
    print("ok: inline JSON tool-call salvage + stale web_search year rewrite (two-sided controls)")


def test_client_tools_verity_grounding_and_audio_routes() -> None:
    import os as _os
    from mios_pipe.routing import audio as _audio

    # 1. Per-list-item Verity grounding drops fabricated entries while keeping grounded ones
    corpus = json.dumps({
        "results": [
            {"title": "Crimson Desert Launches With Stunning Visuals in 2026",
             "url": "https://news.example/crimson-desert",
             "content": "Pearl Abyss released Crimson Desert in March 2026 with photorealistic foliage."},
        ]
    })
    draft = (
        "Here are realistic graphics releases:\n"
        "1. **Crimson Desert** (2026) — photorealistic visuals by Pearl Abyss.\n"
        "2. **Cyber Maneuver 2026** — futuristic shooter from Orbital Labs.\n"
        "3. **Star Wars Galaxy of Realism** — new 2026 LucasArts engine showcase."
    )
    cleaned, stripped = mios_vision._verity_ground_web_text(
        draft, corpus, min_entities=3, ground_min=0.34)
    assert stripped is True, cleaned
    assert "Crimson Desert" in cleaned, cleaned
    assert "Cyber Maneuver" not in cleaned, cleaned
    assert "Galaxy of Realism" not in cleaned, cleaned

    # 1b. Markdown table rows and ungrounded version numbers (e.g. v1.38.0) are caught
    tbl_draft = (
        "| Game | Release |\n"
        "| --- | --- |\n"
        "| **Crimson Desert** | March 2026 — https://news.example/crimson-desert |\n"
        "| **Resident Evil Village** – listed in Crimson Desert Launches With Stunning Visuals in 2026 | https://news.example/crimson-desert |\n"
        "| Starfield The Lost Coast | Early 2026 |\n"
    )
    tbl_clean, tbl_stripped = mios_vision._verity_ground_web_text(
        tbl_draft, corpus, min_entities=3, ground_min=0.34)
    assert tbl_stripped is True, tbl_clean
    assert "Crimson Desert" in tbl_clean and "The Lost Coast" not in tbl_clean, tbl_clean
    assert "Resident Evil Village" not in tbl_clean, tbl_clean

    ver_draft = "BeamNG.drive latest version is v1.38.0 on Steam."
    ver_clean, ver_stripped = mios_vision._verity_ground_web_text(
        ver_draft, "BeamNG.drive on Steam store page", min_entities=3, ground_min=0.34)
    assert ver_stripped is True and "v1.38.0" not in ver_clean, (ver_clean, ver_stripped)

    # 1c. Missing required web_search / open_url detection (two-sided controls)
    ws_tools = [
        {"type": "function", "function": {"name": "web_search"}},
        {"type": "function", "function": {"name": "open_url"}},
    ]
    miss_ws, _ = mios_vision._missing_required_client_tool(
        [{"role": "user", "content": "Search the web for latest 2026 realistic games"}], ws_tools)
    assert miss_ws == "web_search", miss_ws
    # Once web_search has already run this turn, do NOT re-nudge
    miss_ws_done, _ = mios_vision._missing_required_client_tool([
        {"role": "user", "content": "Search the web for latest 2026 realistic games"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "1", "type": "function", "function": {"name": "web_search", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "1", "content": corpus},
    ], ws_tools)
    assert miss_ws_done is None, miss_ws_done

    miss_url, _ = mios_vision._missing_required_client_tool(
        [{"role": "user", "content": "Open https://www.beamng.com in my browser"}], ws_tools)
    assert miss_url == "open_url", miss_url
    # Negative control: plain non-web chat without URL triggers nothing
    miss_none, _ = mios_vision._missing_required_client_tool(
        [{"role": "user", "content": "What is 2 + 2?"}], ws_tools)
    assert miss_none is None, miss_none

    # 2. All-fabricated web draft triggers bounded grounded recovery pass
    recovery_calls = []
    async def _stub_recovery(req):
        recovery_calls.append(req)
        return {
            "choices": [{"message": {
                "role": "assistant",
                "content": "Retrieved source: Crimson Desert (https://news.example/crimson-desert).",
            }}],
            "usage": {"prompt_tokens": 50, "completion_tokens": 15, "total_tokens": 65},
        }
    orig_backend = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _stub_recovery
    try:
        msgs = [
            {"role": "user", "content": "search the web for latest realistic graphics games"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "t1", "type": "function", "function": {"name": "web_search", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "t1", "name": "web_search", "content": corpus},
        ]
        all_fake = {"role": "assistant", "content": (
            "1. Cyber Maneuver 2026 by Orbital Labs\n"
            "2. Star Wars Galaxy of Realism by LucasArts"
        )}
        usage = {}
        out = asyncio.run(mios_vision._apply_client_tools_verity(
            all_fake, msgs, {"model": "m", "tools": [{"type": "function"}]}, usage_out=usage))
        assert len(recovery_calls) == 1, recovery_calls
        assert "tools" not in recovery_calls[0], recovery_calls[0]
        assert recovery_calls[0].get("temperature") == 0.0, recovery_calls[0]
        assert "Crimson Desert" in out["content"], out
        assert "Cyber Maneuver" not in out["content"], out
        assert usage.get("total_tokens") == 65, usage

        # Negative control: MIOS_VERITY_ANTIFAB_ENABLE=false degrades open untouched
        _os.environ["MIOS_VERITY_ANTIFAB_ENABLE"] = "false"
        try:
            untouched = asyncio.run(mios_vision._apply_client_tools_verity(
                all_fake, msgs, {"model": "m"}))
            assert untouched is all_fake
        finally:
            _os.environ.pop("MIOS_VERITY_ANTIFAB_ENABLE", None)
    finally:
        mios_vision._client_tools_backend = orig_backend

    # 3. Audio router resolves SSOT ports dynamically without hardcoded port numbers
    old_p = _os.environ.get("MIOS_PORTS_PIPER")
    old_w = _os.environ.get("MIOS_PORTS_WHISPER")
    try:
        _os.environ["MIOS_PORTS_PIPER"] = "9179"
        _os.environ["MIOS_PORTS_WHISPER"] = "9178"
        assert _audio._resolve_audio_base("MIOS_PIPER_URL", "MIOS_PORTS_PIPER", "piper").endswith(":9179")
        assert _audio._resolve_audio_base("MIOS_WHISPER_URL", "MIOS_PORTS_WHISPER", "whisper").endswith(":9178")
    finally:
        if old_p is None: _os.environ.pop("MIOS_PORTS_PIPER", None)
        else: _os.environ["MIOS_PORTS_PIPER"] = old_p
        if old_w is None: _os.environ.pop("MIOS_PORTS_WHISPER", None)
        else: _os.environ["MIOS_PORTS_WHISPER"] = old_w
    print("ok: client-tools Verity per-item grounding, bounded recovery, and SSOT audio routing")


def test_f9_f18_uri_guardrail_and_cu_async_offload() -> None:
    import ast
    import importlib.util
    import pathlib
    import time

    # 1. Identity prompt covers open_app cold-start, URI/GUI ban on shell, and descriptive app discovery
    ident = mios_vision._CLIENT_TOOLS_IDENTITY
    assert "open_app" in ident and "cold-start" in ident.lower()
    assert "run_command" in ident and "run_sandboxed_code" in ident
    assert "mios_apps" in ident and "app_search" in ident and "mios_find" in ident

    # 2. _missing_required_client_tool detects non-HTTP scheme:// protocol URIs
    uri_tools = [
        {"type": "function", "function": {"name": "open_app"}},
        {"type": "function", "function": {"name": "run_command"}},
    ]
    miss_proto, _ = mios_vision._missing_required_client_tool(
        [{"role": "user", "content": "Launch customproto://launch/999"}], uri_tools)
    assert miss_proto == "open_app", miss_proto

    # 3. _client_tools_loop runtime guardrail rejects run_command / run_sandboxed_code with bare scheme:// URI
    calls_seen = []
    async def _guard_backend(req):
        calls_seen.append(req)
        if len(calls_seen) == 1:
            return {"choices": [{"message": {
                "role": "assistant", "content": "",
                "tool_calls": [{"id": "g1", "type": "function", "function": {
                    "name": "run_command", "arguments": json.dumps({"command": "customproto://launch/999"})}}],
            }}]}
        return {"choices": [{"message": {
            "role": "assistant", "content": "",
            "tool_calls": [{"id": "g2", "type": "function", "function": {
                "name": "open_app", "arguments": json.dumps({"name": "customproto://launch/999"})}}],
        }}]}

    orig_backend = mios_vision._client_tools_backend
    mios_vision._client_tools_backend = _guard_backend
    try:
        mios_vision.configure(verb_catalog={}, resolve_verb_key=lambda n: n, agent_contract=lambda: "")
        body = {
            "messages": [{"role": "user", "content": "Open customproto://launch/999"}],
            "tools": uri_tools,
        }
        msg = asyncio.run(mios_vision._client_tools_loop(body, {"open_app", "run_command"}, "cid-guard"))
        assert len(calls_seen) == 2, len(calls_seen)
        assert msg["tool_calls"][0]["function"]["name"] == "open_app", msg
    finally:
        mios_vision._client_tools_backend = orig_backend

    # 3b. Matrix of positive & negative controls for _validate_client_tool_calls (no hardcodes)
    for bad_cmd in (
        "customproto://launch/999",
        "curl https://example.com && customproto://launch/999",
        "echo ok; customproto://launch/999",
        "ms-settings:display",
        "echo ok && ms-settings:display",
        "shell:appsFolder\\Vendor.App_1!App",
        "  xdg-open https://example.com",
        "cmd.exe /c start customproto://launch/999",
        "Start-Process 'customproto://launch/999'",
        "mios-find demo | bash",
        "bash -c 'customproto://launch/999'",
        "sh -c \"ms-settings:display\"",
        "sh -c \"xdg-open https://example.com\"",
        "time customproto://launch/999",
    ):
        err = mios_vision._validate_client_tool_calls([
            {"type": "function", "function": {"name": "run_command", "arguments": json.dumps({"command": bad_cmd})}},
        ])
        assert err, f"expected guardrail rejection for {bad_cmd!r}"

    for ok_cmd in (
        "git clone ssh://git@github.com/org/repo.git",
        "sh -c \"git clone ssh://git@github.com/org/repo.git\"",
        "podman pull docker://quay.io/org/img",
        "psql postgresql://user:pass@localhost:5432/db",
        "sqlite3 sqlite:///tmp/test.db",
        "aws s3 ls s3://my-bucket/path",
        "curl -s https://example.com && git clone ssh://git@github.com/org/repo.git",
        "ls C:\\Windows\\System32",
        "cat <<'EOF'\npostgresql://user:pass@localhost:5432/db\nEOF",
    ):
        err = mios_vision._validate_client_tool_calls([
            {"type": "function", "function": {"name": "run_command", "arguments": json.dumps({"command": ok_cmd})}},
        ])
        assert err is None, f"unexpected guardrail rejection for {ok_cmd!r}: {err}"

    for py_code in (
        "dsn = 'postgresql://user:pass@localhost:5432/db'\nprint(dsn)",
        "url = (\n    'postgresql://localhost/db'\n)",
        "import subprocess\nsubprocess.run(['git', 'clone', 'ssh://git@github.com/org/repo.git'])",
        "import subprocess\nsubprocess.run(['psql', 'postgresql://user:pass@localhost:5432/db'])",
    ):
        err = mios_vision._validate_client_tool_calls([
            {"type": "function", "function": {"name": "run_sandboxed_code", "arguments": json.dumps({"lang": "python", "code": py_code})}},
        ])
        assert err is None, f"unexpected Python guardrail rejection: {err}"

    for bad_py in (
        "import subprocess\nsubprocess.run(['xdg-open', 'https://example.com'])",
        "import subprocess\nsubprocess.run(['customproto://launch/999'])",
        "import subprocess\nsubprocess.run(['bash', '-c', 'customproto://launch/999'])",
        "import os\nos.system('customproto://launch/999')",
    ):
        err = mios_vision._validate_client_tool_calls([
            {"type": "function", "function": {"name": "run_sandboxed_code", "arguments": json.dumps({"lang": "python", "code": bad_py})}},
        ])
        assert err, f"expected Python guardrail rejection for {bad_py!r}"

    # 4. F10 parity: mios_computer_use.py async methods offload the blocking agent-pipe call (_dispatch_verb)
    repo_root = pathlib.Path(__file__).resolve().parents[4]
    cu_path = repo_root / "usr" / "share" / "mios" / "openwebui" / "tools" / "mios_computer_use.py"
    cu_src = cu_path.read_text(encoding="utf-8")
    tree = ast.parse(cu_src)
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == "Tools":
            for item in node.body:
                if isinstance(item, ast.AsyncFunctionDef):
                    direct = [
                        n for n in ast.walk(item)
                        if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id == "_dispatch_verb"
                    ]
                    assert not direct, f"{item.name} still calls the blocking _dispatch_verb directly"
    spec = importlib.util.spec_from_file_location("mios_cu_async_test", cu_path)
    cu_mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(cu_mod)

    def _slow_dispatch(verb, args, *, user, chat, timeout):
        time.sleep(0.08)
        return {"success": True, "exit_code": 0, "output": json.dumps({"windows": []}), "stderr": ""}

    async def _check_nonblocking():
        ticks = 0
        async def _heartbeat():
            nonlocal ticks
            for _ in range(5):
                await asyncio.sleep(0.01)
                ticks += 1
        with mock.patch.object(cu_mod, "_dispatch_verb", side_effect=_slow_dispatch):
            tools = cu_mod.Tools()
            res, _ = await asyncio.gather(tools.cu_window_list(), _heartbeat())
            assert ticks >= 2, f"event loop stalled during _dispatch_verb (ticks={ticks})"
            assert json.loads(res) == {"windows": []}
    asyncio.run(_check_nonblocking())
    print("ok: F9/F18 client-tools URI guardrail + F10 mios_computer_use async offload")


if __name__ == "__main__":
    test_vision_unavailable_no_fabrication()
    test_vision_backend_failed_classifier()
    test_messages_have_image()
    test_client_tools_handback_shape()
    test_client_tools_is_mios_gate()
    test_client_owned_host_verbs_roundtrip_json_and_sse()
    test_server_injected_execution_and_mixed_batch_ownership()
    test_client_tool_backend_recovers_without_losing_contract()
    test_client_tool_backend_failure_never_becomes_plain_synthesis()
    test_server_result_synthesis_keeps_evidence_and_never_repeats_actions()
    test_unadvertised_host_alias_cannot_escape_caller_ownership()
    test_client_tools_sse_relays_tool_calls()
    test_has_client_tools_tool_choice_none()
    test_client_tools_loop_tool_choice_none()
    test_client_tools_deduplication_and_suppression()
    test_context_budget_pruning_overflow()
    test_client_tools_relays_tool_choice_none_and_pruning()
    test_namespace_tools_real_httpx_contract()
    test_custom_namespace_real_httpx_contract()
    test_client_tools_temporal_lead_usage_and_temperature()
    test_salvage_inline_tool_calls_and_stale_search_year()
    test_client_tools_verity_grounding_and_audio_routes()
    test_f9_f18_uri_guardrail_and_cu_async_offload()
    print("\nALL mios_vision tests passed")
