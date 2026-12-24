#!/usr/bin/env python3
# AI-hint: Executes production HTTP handlers with failing dependencies to verify public redaction and preserved success/error envelopes.
# AI-related: usr/lib/mios/agent-pipe/server.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, usr/lib/mios/gateway-agent/server.py, usr/lib/mios/crawl4ai/mios-crawl4ai-service.py
"""No service startup, browser, model, database server or network is invoked."""
import ast
import asyncio
import base64
from contextlib import AsyncExitStack
import hashlib
import hmac
import json
import os
from pathlib import Path
import sys
import time
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch
import uuid

ROOT = Path(__file__).resolve().parents[1]
MARKER = "internal-private-path-and-credential-marker"
PIPE = "usr/lib/mios/agent-pipe/server.py"
PORTAL = "usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py"
PORTAL_CONFIG = "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_config.py"
GATEWAY = "usr/lib/mios/gateway-agent/server.py"
CRAWL = "usr/lib/mios/crawl4ai/mios-crawl4ai-service.py"
CONFIG = "usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py"
SETTINGS = "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py"
STATUS = "usr/lib/mios/agent-pipe/mios_pipe/portal_status.py"


def response(content=None, status_code=200, **kwargs):
    return SimpleNamespace(content=content, status_code=status_code)


def handlers(path, names, **injected):
    tree = ast.parse((ROOT / path).read_text(encoding="utf-8"))
    definitions = [node for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in names]
    assert len(definitions) == len(names), (path, names)
    for node in definitions:
        node.decorator_list = []
    future = ast.ImportFrom(module="__future__", names=[ast.alias(name="annotations")], level=0)
    scope = dict(JSONResponse=response, Response=response, log=Mock(), os=os, sys=sys, uuid=uuid, json=json, **injected)
    exec(compile(ast.fix_missing_locations(ast.Module(body=[future, *definitions], type_ignores=[])), str(ROOT / path), "exec"), scope)
    return scope


def constant(path, name):
    for node in ast.parse((ROOT / path).read_text(encoding="utf-8")).body:
        if isinstance(node, ast.Assign) and [getattr(t, "id", None) for t in node.targets] == [name]:
            return ast.literal_eval(node.value)
    raise AssertionError((path, name))


class HttpErrorSafety(unittest.IsolatedAsyncioTestCase):
    def assert_redacted(self, result, status):
        self.assertEqual(result.status_code, status)
        self.assertNotIn(MARKER, json.dumps(result.content))

    async def test_cephfs_health(self):
        import subprocess
        scope = handlers(PIPE, ["cephfs_health"])
        with patch.dict(os.environ, {"MIOS_STORAGE_CEPHFS_ENABLE": "true"}), patch.object(subprocess, "run", side_effect=RuntimeError(MARKER)):
            result = await scope["cephfs_health"]()
        self.assertEqual(result["health"]["status"], "UNAVAILABLE")
        self.assertNotIn(MARKER, json.dumps(result))
        scope["log"].warning.assert_called_once()
        with patch.dict(os.environ, {"MIOS_STORAGE_CEPHFS_ENABLE": "true"}), patch.object(subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout='{"status":"OK"}')):
            self.assertEqual((await scope["cephfs_health"]())["health"]["status"], "OK")

    async def test_lora_failure_and_success(self):
        client = SimpleNamespace(post=AsyncMock(side_effect=RuntimeError(MARKER)))
        vllm_lane = lambda section: {"heavy_engine": "vllm"} if section == "ai" else {}
        scope = handlers(PIPE, ["lora_load"], _TOOL_BACKEND_HEAVY="unused", _toml_section=vllm_lane,
                         _get_client=AsyncMock(return_value=client))
        request = SimpleNamespace(json=AsyncMock(return_value={"lora_name": "adapter", "lora_path": "/adapter"}))
        with patch.dict(os.environ, {"MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE": "single"}):
            self.assert_redacted(await scope["lora_load"](request), 500)
            client.post = AsyncMock(return_value=SimpleNamespace(content=b"ok", status_code=201, headers={}))
            result = await scope["lora_load"](request)
            self.assertEqual((result.status_code, result.content), (201, b"ok"))
        client.post.reset_mock()
        with patch.dict(os.environ, {"MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE": "dual"}):
            self.assert_redacted(await scope["lora_load"](request), 400)
        client.post.assert_not_awaited()

    async def test_ast_diff_and_review(self):
        engine = SimpleNamespace(compute_ast_diff=Mock(side_effect=RuntimeError(MARKER)))
        gate = SimpleNamespace(**{name: Mock(side_effect=RuntimeError(MARKER)) for name in ("create_review", "submit_vote", "get_review")})
        module = SimpleNamespace(AstDiffEngine=lambda: engine, global_gate=gate)
        scope = handlers(PIPE, ["ast_diff_endpoint", "ast_review_endpoint"])
        request = SimpleNamespace(json=AsyncMock(return_value={}))
        with patch.dict(sys.modules, {"mios_ast_diff": module}):
            self.assert_redacted(await scope["ast_diff_endpoint"](request), 400)
            engine.compute_ast_diff = Mock(return_value={"has_semantic_diff": False})
            self.assertEqual((await scope["ast_diff_endpoint"](request)).content, {"has_semantic_diff": False})
            for action, operation in (("create", "create_review"), ("vote", "submit_vote"), ("status", "get_review")):
                request.json.return_value = {"action": action}
                self.assert_redacted(await scope["ast_review_endpoint"](request), 400)
                getattr(gate, operation).side_effect = None
                getattr(gate, operation).return_value = {"review_id": "existing"}
                self.assertEqual((await scope["ast_review_endpoint"](request)).content["review_id"], "existing")

    async def test_portal_configuration_failures_and_success(self):
        config = SimpleNamespace(to_toml=Mock(side_effect=RuntimeError(MARKER)), write_user_config=Mock(), validate_config=Mock(return_value=(True, [])), config_field_errors=Mock(return_value=[]),
                                 TiersUnresolved=type("TiersUnresolved", (RuntimeError,), {}),
                                 AmbiguousRedactedArray=type("AmbiguousRedactedArray", (ValueError,), {}),
                                 REDACTED_ARRAY_REFUSAL=constant(CONFIG, "REDACTED_ARRAY_REFUSAL"),
                                 redact_secrets=Mock(side_effect=lambda merged: {"redacted": merged}),
                                 overlay_operator_toggles=Mock(side_effect=lambda merged: merged),
                                 UNRESOLVED_REFUSAL=constant(CONFIG, "UNRESOLVED_REFUSAL"),
                                 portal_post_toml=handlers(CONFIG, ["portal_post_toml"])["portal_post_toml"])
        toml = SimpleNamespace(load_merged=Mock(return_value={}))
        read = handlers(SETTINGS, ["in_use"], config=config, hashlib=hashlib, fresh=lambda: None)["in_use"]
        settings = SimpleNamespace(in_use=read, CHANGED_MEANWHILE=constant(SETTINGS, "CHANGED_MEANWHILE"))
        portal = SimpleNamespace(_portal_authed=lambda request: True, PORTAL_REQUIRE_LOGIN=True, PORTAL_PASSWORD="fixture-portal-login")  # portal_config reads these from portal.py
        scope = handlers(PORTAL_CONFIG, ["get_portal_config", "post_portal_config"], asyncio=asyncio, _p=lambda: portal, run_db_reseed_bg=lambda: None)
        request = SimpleNamespace(body=AsyncMock(return_value=b"[identity]\nusername='mios'\n"), headers={})
        background = SimpleNamespace(add_task=Mock())
        with patch.dict(sys.modules, {"mios_toml": toml, "mios_pipe.kernel.config": config, "mios_pipe.routing": SimpleNamespace(portal_settings=settings)}):
            self.assert_redacted(await scope["get_portal_config"](request), 500)
            config.to_toml.side_effect = None
            config.to_toml.return_value = "resolved TOML"
            self.assertEqual((await scope["get_portal_config"](request)).content, "resolved TOML")
            config.to_toml.assert_called_with({"redacted": {}})  # serialized only after redaction
            request.body.return_value = ("invalid = " + MARKER).encode()
            self.assert_redacted(await scope["post_portal_config"](request, background), 400)
            request.headers = {"content-type": "application/json"}
            request.body.return_value = ("{" + MARKER).encode()
            self.assert_redacted(await scope["post_portal_config"](request, background), 400)
            request.headers = {}
            config.write_user_config.assert_not_called()
            request.body.return_value = b"[identity]\nusername='mios'\n"
            config.write_user_config.side_effect = RuntimeError(MARKER)
            self.assert_redacted(await scope["post_portal_config"](request, background), 500)
            config.write_user_config.side_effect = config.TiersUnresolved(MARKER)
            refused = await scope["post_portal_config"](request, background)
            self.assert_redacted(refused, 500)
            self.assertIn("nothing was written", refused.content["error"])
            background.add_task.assert_not_called()
            config.write_user_config.side_effect = config.AmbiguousRedactedArray(MARKER)
            refused = await scope["post_portal_config"](request, background)
            self.assert_redacted(refused, 409)
            self.assertIn("nothing was written", refused.content["error"])
            background.add_task.assert_not_called()
            self.assertNotIn(MARKER, str(scope["log"].mock_calls))
            config.write_user_config.side_effect = None
            self.assertEqual((await scope["post_portal_config"](request, background)).content, {"status": "ok"})
            background.add_task.assert_called_once()
            # The save proves the Portal's login to the root helper (an operator-tier key is
            # queued only with it); a Portal without a login hands over no proof at all.
            self.assertEqual(config.write_user_config.call_args.kwargs["proof"], "fixture-portal-login")
            portal.PORTAL_REQUIRE_LOGIN = False
            self.assertEqual((await scope["post_portal_config"](request, background)).content, {"status": "ok"})
            self.assertFalse(config.write_user_config.call_args.kwargs["proof"])

    async def test_validator_errors_are_safe(self):
        scope = handlers(CONFIG, ["validate_config"], _validate_max_bytes=Mock(side_effect=RuntimeError(MARKER)), _VALIDATE_CRITICAL_SECTIONS=("identity", "ports"))
        for payload in ("x = 1", "invalid = " + MARKER):
            ok, errors = scope["validate_config"](payload)
            self.assertFalse(ok)
            self.assertNotIn(MARKER, json.dumps(errors))
            scope["_validate_max_bytes"].side_effect = None
            scope["_validate_max_bytes"].return_value = 10000
        self.assertEqual(scope["validate_config"]("[ports]\ntest = 8700\n"), (True, []))

    async def test_crawl_failure_fallback_and_success(self):
        good = dict(success=True, engine="camoufox", markdown="page", url="https://example.invalid", title="Title", links=3)
        scope = handlers(CRAWL, ["crawl"], _crawl_cdp=AsyncMock(side_effect=RuntimeError(MARKER)), _crawl_camoufox=AsyncMock(side_effect=RuntimeError(MARKER)), _md_ok=lambda value: True, CAMOUFOX_ON=True)
        request = SimpleNamespace(url="https://example.invalid", force_camoufox=False)
        result = await scope["crawl"](request)
        self.assertFalse(result["success"])
        self.assertNotIn(MARKER, json.dumps(result))
        scope["_crawl_camoufox"].side_effect = None
        scope["_crawl_camoufox"].return_value = good
        result = await scope["crawl"](request)
        self.assertTrue(result["success"])
        self.assertEqual((result["engine"], result["links"]), ("camoufox", 3))
        self.assertNotIn(MARKER, json.dumps(result))
        scope["_crawl_cdp"].side_effect = None
        scope["_crawl_cdp"].return_value = dict(good, engine="chrome-cdp")
        self.assertEqual((await scope["crawl"](request))["engine"], "chrome-cdp")

    async def camoufox_crawl(self, machine, launch_error=None, page_error=None, installed=True):
        """The production crawl endpoint and Firefox path on stubbed browsers: (result, browsers opened, open at exit)."""
        opened, live = [], []

        class Browser:
            def __init__(self, name):
                self.name = name
                opened.append(name)
                live.append(name)

            async def new_page(self):
                return SimpleNamespace(goto=AsyncMock(side_effect=page_error), content=AsyncMock(return_value="<p>page</p>"), title=AsyncMock(return_value="Title"))

            async def close(self):
                live.remove(self.name)

        def camoufox_path(download_if_missing=True):
            self.assertFalse(download_if_missing, "a crawl must not ask the network for a build")
            if not installed:
                raise FileNotFoundError(MARKER)

        class Stealth:
            def __init__(self, **options): self.options = options

            async def __aenter__(self):
                if launch_error:
                    raise launch_error
                self.browser = Browser("camoufox")
                return self.browser

            async def __aexit__(self, *args):
                await self.browser.close()
                return False

        class Driver:
            async def __aenter__(self):
                live.append("driver")

                async def launch(headless): return Browser("playwright-firefox")
                return SimpleNamespace(firefox=SimpleNamespace(launch=launch))

            async def __aexit__(self, *args):
                live.remove("driver")
                return False

        generator = lambda: SimpleNamespace(generate_markdown=lambda input_html, base_url: SimpleNamespace(raw_markdown=input_html))
        scope = handlers(CRAWL, ["crawl", "_crawl_camoufox", "_open_firefox", "_page_result"], AsyncExitStack=AsyncExitStack, platform=SimpleNamespace(machine=lambda: machine),
                         DefaultMarkdownGenerator=generator, _crawl_cdp=AsyncMock(side_effect=RuntimeError(MARKER)), _md_ok=bool, CAMOUFOX_ON=True)
        modules = {"camoufox": SimpleNamespace(), "camoufox.async_api": SimpleNamespace(AsyncCamoufox=Stealth),
                   "camoufox.pkgman": SimpleNamespace(camoufox_path=camoufox_path),
                   "playwright": SimpleNamespace(), "playwright.async_api": SimpleNamespace(async_playwright=Driver)}
        with patch.dict(sys.modules, modules):
            result = await scope["crawl"](SimpleNamespace(url="https://example.invalid", force_camoufox=True))
        self.assertNotIn(MARKER, json.dumps(result))
        return result, opened, live

    async def test_plain_firefox_replaces_only_a_missing_aarch64_stealth_browser(self):
        for machine in ("x86_64", "aarch64"):
            result, opened, live = await self.camoufox_crawl(machine)
            self.assertEqual((result["engine"], result["markdown"], opened, live), ("camoufox", "<p>page</p>", ["camoufox"], []))
        missing = FileNotFoundError(MARKER)
        for machine in ("aarch64", "arm64"):
            result, opened, live = await self.camoufox_crawl(machine, launch_error=missing, installed=False)
            self.assertTrue(result["success"])
            self.assertEqual((result["engine"], opened, live), ("playwright-firefox", ["playwright-firefox"], []))
        # Negative controls: an installed stealth browser that fails to start is a failure, x86_64 never
        # falls back, and a page failure is a failure on both.
        for error in (ConnectionError(MARKER), TimeoutError(MARKER), missing):
            result, opened, live = await self.camoufox_crawl("aarch64", launch_error=error)
            self.assertEqual((result["success"], result["engine"], opened, live), (False, "none", [], []))
        for machine in ("x86_64", "AMD64", "riscv64"):
            result, opened, live = await self.camoufox_crawl(machine, launch_error=missing, installed=False)
            self.assertEqual((result["success"], result["engine"], opened, live), (False, "none", [], []))
        for machine in ("x86_64", "aarch64"):
            result, opened, live = await self.camoufox_crawl(machine, page_error=RuntimeError(MARKER))
            self.assertEqual((result["success"], opened, live), (False, ["camoufox"], []))
        result, opened, live = await self.camoufox_crawl("aarch64", installed=False, page_error=RuntimeError(MARKER))
        self.assertEqual((result["success"], opened, live), (False, ["playwright-firefox"], []))

    async def test_gateway_openai_errors_and_native_success(self):
        smol = SimpleNamespace(OpenAIServerModel=Mock(side_effect=RuntimeError(MARKER)), ToolCallingAgent=Mock(side_effect=RuntimeError(MARKER)))
        session = SimpleNamespace(get_session=AsyncMock(return_value=[]), save_session=AsyncMock())
        settings = {}
        scope = handlers(GATEWAY, ["chat_completions", "openai_error"], session_db=session, _toml_section=lambda section: settings, tool_registry=None, skill_catalog_loader=None)
        request = SimpleNamespace(messages=[{"role": "user", "content": "task"}], metadata={}, model="test", stream=False, model_dump=lambda **kw: {})
        with patch.dict(sys.modules, {"smolagents": smol}):
            for code in ("model_init_failed", "agent_init_failed"):
                result = await scope["chat_completions"](request)
                self.assert_redacted(result, 500)
                self.assertEqual(result.content["error"]["code"], code)
                smol.OpenAIServerModel.side_effect = None
            settings["tool_loop_engine"] = "native"
            client = SimpleNamespace(post=AsyncMock(side_effect=RuntimeError(MARKER)))
            class Context:
                async def __aenter__(self): return client
                async def __aexit__(self, *args): return False
            with patch.dict(sys.modules, {"httpx": SimpleNamespace(AsyncClient=lambda: Context())}):
                result = await scope["chat_completions"](request)
                self.assert_redacted(result, 502)
                self.assertEqual(result.content["error"]["code"], "upstream_unavailable")
                client.post.side_effect = None
                client.post.return_value = SimpleNamespace(status_code=200, json=lambda: {"choices": [{"message": {"content": "answer"}}]})
                self.assertEqual((await scope["chat_completions"](request)).content["choices"][0]["message"]["content"], "answer")

    async def test_gateway_agent_execution_and_stream_contracts(self):
        class ActionStep(SimpleNamespace):
            pass

        class FinalAnswerStep(SimpleNamespace):
            pass

        max_steps_error = type("AgentMaxStepsError", (Exception,), {})
        for stream in (False, True):
            for outcome in ("error", "max_steps", "success"):
                with self.subTest(stream=stream, outcome=outcome):
                    failure = max_steps_error(MARKER) if outcome == "max_steps" else RuntimeError(MARKER)
                    agent = SimpleNamespace(run=Mock(side_effect=None if outcome == "success" else failure))
                    agent.run.return_value = [FinalAnswerStep(output="answer")] if stream else "answer"
                    smol = SimpleNamespace(OpenAIServerModel=Mock(), ToolCallingAgent=Mock(return_value=agent))
                    session = SimpleNamespace(get_session=AsyncMock(return_value=[]), save_session=AsyncMock())
                    scope = handlers(GATEWAY, ["chat_completions", "openai_error"],
                                     session_db=session, _toml_section=lambda section: {},
                                     tool_registry=None, skill_catalog_loader=None,
                                     asyncio=asyncio, time=time, StreamingResponse=response)
                    request = SimpleNamespace(messages=[{"role": "user", "content": "task"}],
                                              metadata={}, model="test", stream=stream)
                    modules = {"smolagents": smol, "smolagents.memory": SimpleNamespace(ActionStep=ActionStep),
                               "smolagents.agents": SimpleNamespace(FinalAnswerStep=FinalAnswerStep)}
                    with patch.dict(sys.modules, modules):
                        result = await scope["chat_completions"](request)
                        if stream:
                            chunks = [chunk async for chunk in result.content]
                            self.assertNotIn(MARKER, "".join(chunks))
                            self.assertEqual(chunks[-1], "data: [DONE]\n\n")
                            payloads = [json.loads(chunk.removeprefix("data: ")) for chunk in chunks[:-1]]
                            self.assertEqual(payloads[-1]["choices"][0]["finish_reason"],
                                             "length" if outcome == "max_steps" else "stop")
                            if outcome == "success":
                                self.assertIn("answer", "".join(chunks))
                        elif outcome == "error":
                            self.assert_redacted(result, 500)
                            self.assertEqual(result.content["error"]["code"], "agent_loop_failed")
                        else:
                            self.assertEqual(result["choices"][0]["finish_reason"],
                                             "length" if outcome == "max_steps" else "stop")
                            self.assertEqual(result["choices"][0]["message"]["content"],
                                             "[Agent Max Steps Reached]" if outcome == "max_steps" else "answer")
                        if outcome == "error":
                            self.assertIs(scope["log"].error.call_args.args[1], failure)


    async def test_portal_status_collectors_fail_closed(self):
        """GET /portal/status never 500s and never echoes a collector's exception text."""
        import threading
        names = ["_build", "_payload", "_degraded", "_poll_s", "_empty_agents", "_empty_tasks", "_cached_status",
                 "status_logic"]
        consts = {name: constant(STATUS, name) for name in ("SOURCES", "_STATUS_KEYS", "D_CONFIG", "D_FAILED")}
        cfg = {"refresh_s": 15, "cache_s": 0, "stale_after_s": 120}

        def boom(*_a, **_k):
            raise RuntimeError(MARKER)

        def scope_for(**overrides):
            injected = dict(consts, _CACHE={}, _CACHE_LOCK=threading.Lock(), threading=threading, time=time,
                            asyncio=asyncio, logger=Mock(), _authed=lambda request: True,
                            _node_name=lambda: "node-a", _ssot=lambda: {}, _cfg=lambda doc: cfg,
                            **{name: boom for name in ("_agents", "_spec_snapshot", "_goal", "_goals",
                                                       "_tasks", "_services", "_nodes")})
            injected.update(overrides)
            return handlers(STATUS, names, **injected)
        cases = {"every collector raises": ({}, consts["D_FAILED"], 15, None),
                 "the SSOT load raises": ({"_ssot": boom}, consts["D_CONFIG"], 0, None),
                 "the aggregate itself raises": ({"_cfg": lambda doc: {"cache_s": 0}}, consts["D_FAILED"], 0, None),
                 "the aggregate raises under a valid configuration": ({}, consts["D_FAILED"], 15, boom)}
        for label, (overrides, detail, refresh, aggregate) in cases.items():
            with self.subTest(label):
                scope = scope_for(**overrides)
                if aggregate:
                    scope["_cached_status"] = aggregate  # the client keeps polling and recovers
                result = await scope["status_logic"](SimpleNamespace())
                self.assertEqual(result.status_code, 200)
                self.assertNotIn(MARKER, json.dumps(result.content))
                self.assertEqual([s["name"] for s in result.content["sources"]], list(consts["SOURCES"]))
                self.assertEqual({(s["state"], s["detail"]) for s in result.content["sources"]},
                                 {("unavailable", detail)})
                self.assertEqual(result.content["refresh_s"], refresh)
        scope = scope_for(_authed=lambda request: False)
        denied = await scope["status_logic"](SimpleNamespace())
        self.assertEqual((denied.status_code, denied.content), (401, {"error": "auth required"}))


class PortalSessionTests(unittest.TestCase):
    """Execute actual session settings/functions without importing service dependencies."""

    def sessions(self, config=None, environment=None, login=None):
        """The Portal's session code over a login: `login` is what the applied credstore
        holds (mios_credentials.portal_login), else the config's password stands in for it."""
        tree = ast.parse((ROOT / PORTAL).read_text(encoding="utf-8"))
        assignments = {"PORTAL_PASSWORD", "PORTAL_USER", "PORTAL_SESSION_TTL",
                       "_portal_secret_cfg", "_PORTAL_SECRET"}
        functions = {"_pcfg", "_portal_session_key", "_portal_make_token", "_portal_token_ok"}

        def names(target):
            return [e.id for e in target.elts] if isinstance(target, ast.Tuple) else [getattr(target, "id", None)]
        nodes = [node for node in tree.body if
                 (isinstance(node, ast.FunctionDef) and node.name in functions) or
                 (isinstance(node, ast.Assign) and any(
                     name in assignments for target in node.targets for name in names(target)))]
        applied = login if login is not None else ((config or {}).get("password") or "test-password", "mios")
        scope = {"os": os, "hashlib": hashlib, "hmac": hmac, "base64": base64,
                 "time": time, "Optional": __import__("typing").Optional,
                 "_portal_login": lambda: applied,
                 "mios_credentials": SimpleNamespace(session_key=lambda _password: None),     # test_mios_devices.py
                 "_PORTAL_TOML": {"portal": config or {}, "identity": {"default_password": "test-password"}}}
        with patch.dict(os.environ, environment or {}, clear=True):
            exec(compile(ast.Module(nodes, type_ignores=[]), PORTAL, "exec"), scope)
        return scope

    def test_password_key_uses_stretched_derivation(self):
        expected = hashlib.pbkdf2_hmac("sha256", b"test-password", b"mios-portal-session|v2", 600000)
        with patch.object(hashlib, "pbkdf2_hmac", wraps=hashlib.pbkdf2_hmac) as derive:
            scope = self.sessions()
        self.assertEqual(scope["_PORTAL_SECRET"], expected)
        derive.assert_called_once_with("sha256", b"test-password", b"mios-portal-session|v2", 600000)

    def test_worker_restart_rotation_and_legacy_rejection(self):
        first, second = self.sessions(), self.sessions()
        token = first["_portal_make_token"]("mios")
        self.assertTrue(second["_portal_token_ok"](token))
        changed = self.sessions({"password": "rotated-password"})
        self.assertFalse(changed["_portal_token_ok"](token))
        body = token.partition(".")[0]
        legacy_key = hashlib.sha256(b"mios-portal-session|test-password").digest()
        legacy = body + "." + hmac.new(legacy_key, body.encode("ascii"), hashlib.sha256).hexdigest()[:32]
        self.assertFalse(second["_portal_token_ok"](legacy))
        self.assertFalse(second["_portal_token_ok"](token[:-1] + ("0" if token[-1] != "0" else "1")))
        with patch.object(time, "time", return_value=time.time() + 604801):
            self.assertFalse(second["_portal_token_ok"](token))

    def test_no_applied_login_never_keys_sessions_with_an_empty_password(self):
        # Nothing applied (no credstore): every login is refused, and the session key is a
        # per-process random one -- never a derivation of "" that anyone could recompute.
        with patch.object(hashlib, "pbkdf2_hmac", side_effect=AssertionError("derived a key from no password")):
            first = self.sessions(login=("", ""))
            second = self.sessions(login=("", ""))
        self.assertEqual(first["PORTAL_PASSWORD"], "")
        self.assertEqual(len(first["_PORTAL_SECRET"]), 32)
        self.assertNotEqual(first["_PORTAL_SECRET"], second["_PORTAL_SECRET"])
        self.assertFalse(second["_portal_token_ok"](first["_portal_make_token"]("mios")))

    def test_explicit_secret_keeps_sessions_across_password_changes(self):
        with patch.object(hashlib, "pbkdf2_hmac", side_effect=AssertionError("explicit secret must bypass derivation")):
            first = self.sessions({"secret": "stable-test-key"})
            second = self.sessions({"secret": "stable-test-key", "password": "rotated-password"})
            environment = self.sessions({"secret": "ignored"}, {"MIOS_PORTAL_SECRET": "stable-test-key"})
        token = first["_portal_make_token"]("mios")
        self.assertTrue(second["_portal_token_ok"](token))
        self.assertTrue(environment["_portal_token_ok"](token))

    def test_ssot_and_environment_work_factor(self):
        for config, environment, expected in (
            ({"session_kdf_iterations": 610000}, {}, 610000),
            ({"session_kdf_iterations": 610000}, {"MIOS_PORTAL_SESSION_KDF_ITERATIONS": "620000"}, 620000),
            ({"session_kdf_iterations": 610000}, {"MIOS_PORTAL_SESSION_KDF_ITERATIONS": ""}, 610000),
        ):
            with self.subTest(config=config, environment=environment):
                with patch.object(hashlib, "pbkdf2_hmac", return_value=b"derived-test-key") as derive:
                    scope = self.sessions(config, environment)
                self.assertEqual(scope["_PORTAL_SECRET"], b"derived-test-key")
                self.assertEqual(derive.call_args.args[-1], expected)
        for value in (0, -1, 599999, "invalid", True, 600000.5):
            with self.subTest(invalid=value), self.assertRaises(ValueError):
                self.sessions({"session_kdf_iterations": value})


if __name__ == "__main__":
    unittest.main(verbosity=2)
