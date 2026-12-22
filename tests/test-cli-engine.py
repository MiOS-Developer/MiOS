#!/usr/bin/env python3
# AI-hint: Drives the mios command as a program: version, health and status reports, layered AI settings, streamed answers, tool calls and the request policy, against an offline gateway.
# AI-doc: usr/share/doc/mios/manual/mios.md
# AI-related: tools/native/mios-agent-relay/src/front/verbs.rs, tools/native/mios-agent-relay/src/front/chat.rs, usr/lib/mios/mios_toml.py
from __future__ import annotations

import http.server
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import threading
import time
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_MIOS_BIN = os.path.join(_ROOT, "usr", "bin", "mios")
_CLI_LIB = os.path.join(_ROOT, "usr", "lib", "mios")

if _CLI_LIB not in sys.path:
    sys.path.insert(0, _CLI_LIB)

MIOS = [os.path.join(_ROOT, "tools", "lib", "native.sh"), "mios-agent-relay", "run", "mios"]


def _program():
    """The built program's path, as tools/lib/native.sh finds it."""
    script = 'exec() { echo "$1"; exit; }; set -- mios-agent-relay; . "$0"'
    return subprocess.run(["bash", "-c", script, MIOS[0]], capture_output=True, text=True,
                          check=True).stdout.strip()


class TestCliEngine(unittest.TestCase):
    """Validates unified CLI engine, POSIX exit codes, and adaptive formatting."""

    def setUp(self):
        self.env = os.environ.copy()
        self.env["MIOS_ROOT"] = _ROOT

    def test_cli_binary_exists(self):
        # The command is a link to the compiled program, which answers by the name it is started as.
        self.assertTrue(os.path.islink(_MIOS_BIN), f"Missing {_MIOS_BIN}")
        self.assertEqual(os.path.basename(os.readlink(_MIOS_BIN)), "mios-agent-relay")
        named = subprocess.run(["bash", "-c", 'exec -a mios "$0" version --json', _program()],
                               env=self.env, capture_output=True, text=True)
        self.assertEqual(named.returncode, 0, f"Error: {named.stderr}")
        self.assertEqual(json.loads(named.stdout).get("version"), "0.3.0")

    def test_version_json_output(self):
        res = subprocess.run([*MIOS, "version", "--json"], env=self.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        data = json.loads(res.stdout)
        self.assertEqual(data.get("version"), "0.3.0")
        self.assertEqual(data.get("law_conformance"), 16)

    def test_version_yaml_output(self):
        res = subprocess.run([*MIOS, "version", "--yaml"], env=self.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        self.assertIn("version: 0.3.0", res.stdout)
        self.assertIn("law_conformance: 16", res.stdout)

    def test_health_json_output(self):
        res = subprocess.run([*MIOS, "health", "--json"], env=self.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        data = json.loads(res.stdout)
        self.assertEqual(data.get("status"), "healthy")
        self.assertTrue(data.get("immutable_root"))

    def test_status_json_output(self):
        # The live probe is a program of its own; the command shows the object it prints.
        live = {"os": {"name": "fixture"}, "cpu": {"cores": 4}, "memory": {"total_mib": 1}, "services": {"failed": []}}
        with tempfile.TemporaryDirectory(prefix="mios-status-") as root:
            probe = pathlib.Path(root, "usr/libexec/mios/mios-system-status")
            probe.parent.mkdir(parents=True)
            probe.write_text(f"#!/bin/sh\necho '{json.dumps(live)}'\n")
            probe.chmod(0o755)
            res = subprocess.run([*MIOS, "status", "--json"], env={**self.env, "MIOS_ROOT": root},
                                 capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        self.assertEqual(json.loads(res.stdout), live)

    def test_formatter_module_direct(self):
        from cli.formatter import OutputFormatter
        formatter = OutputFormatter(force_format="json")
        sample = {"test": 123, "active": True}
        out = formatter.format(sample)
        parsed = json.loads(out)
        self.assertEqual(parsed["test"], 123)



class Gateway(http.server.ThreadingHTTPServer):
    """Stands in for every gateway: the command reaches it as its HTTP proxy, whatever the endpoint."""

    daemon_threads = True

    def __init__(self, handler):
        self.handler, self.requests, self.tunnels = handler, [], []
        self.idle = threading.Event()
        super().__init__(("127.0.0.1", 0), Exchange)
        threading.Thread(target=self.serve_forever, args=(0.05,), daemon=True).start()

    def close(self):
        self.idle.set()
        self.shutdown()
        self.server_close()


class Exchange(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        request = {"url": self.path, "key": self.headers["authorization"], "body": body}
        self.server.requests.append(request)
        self.server.handler(self, len(self.server.requests))

    def do_CONNECT(self):
        self.server.tunnels.append(self.path)
        self.send_error(502)

    def reply(self, status, content_type, body, *, length=None):
        body = body.encode()
        self.send_response(status)
        self.send_header("content-type", content_type)
        self.send_header("content-length", str(len(body) if length is None else length))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def wire(*parts):
    chunks = []
    for delta, reason in parts:
        chunks.append("data: " + json.dumps({"id": "fixture", "object": "chat.completion.chunk",
            "created": 1, "model": "fixture", "choices": [{"index": 0,
            "delta": delta, "finish_reason": reason}]}) + "\n\n")
    return "".join(chunks) + "data: [DONE]\n\n"


def stream(*wires):
    """Answer each request with the next of WIRES."""
    return lambda exchange, attempt: exchange.reply(200, "text/event-stream", wires[attempt - 1])


def unavailable(exchange, attempt):
    exchange.reply(503, "application/json", json.dumps(
        {"error": {"message": "fixture unavailable", "type": "server_error"}}))


success = stream(*[wire(({"role": "assistant", "content": "A completed answer."}, None), ({}, "stop"))] * 2)


class ChatCase(unittest.TestCase):
    """One `mios` run at a time, with its own layers, home and session directory."""

    def setUp(self):
        held = tempfile.TemporaryDirectory(prefix="mios-cli-")
        self.addCleanup(held.cleanup)
        self.root = pathlib.Path(held.name)
        self.host = self.root / "host" / "mios.toml"
        self.user = self.root / "user" / "mios.toml"
        for path in (self.host, self.user):
            path.parent.mkdir()
            path.write_text("")
        share = self.root / "share" / "ai"
        share.mkdir(parents=True)
        (share / "system.md").write_text("LOCAL_PROMPT\n")
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("MIOS_", "OPENAI_", "PYTHON")) and not key.lower().endswith("_proxy")}
        if "MIOS_NATIVE_BIN_DIR" in os.environ:
            self.env["MIOS_NATIVE_BIN_DIR"] = os.environ["MIOS_NATIVE_BIN_DIR"]
        self.env.update(HOME=str(self.root / "home"), XDG_STATE_HOME=str(self.root / "state"),
            MIOS_CLI_SESSION_ID="fixture", MIOS_SHARE_DIR=str(share.parent),
            MIOS_VENDOR_TOML=os.path.join(_ROOT, "usr/share/mios/mios.toml"),
            MIOS_VENDOR_TOML_D=os.path.join(_ROOT, "usr/lib/mios/mios.d"),
            MIOS_HOST_TOML=str(self.host), MIOS_HOST_TOML_D=str(self.host.parent / "mios.d"),
            MIOS_USER_TOML=str(self.user), MIOS_USER_TOML_D=str(self.user.parent / "mios.d"),
            MIOS_DB_AUTHORITATIVE="0")

    def mios(self, handler, *argv, env=None):
        gateway = Gateway(handler)
        try:
            result = subprocess.run([*MIOS, *(argv or ("An opaque request.",))],
                env={**self.env, "http_proxy": f"http://127.0.0.1:{gateway.server_port}",
                     "https_proxy": f"http://127.0.0.1:{gateway.server_port}", **(env or {})},
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        finally:
            gateway.close()
        self.requests, self.tunnels = gateway.requests, gateway.tunnels
        self.output, self.errors = result.stdout, result.stderr
        return result.returncode

    def saved(self):
        """The history each saved session holds."""
        return [json.loads(path.read_text())["history"]
                for path in (self.root / "state").glob("mios/cli-sessions/*.json")]


class OfflineCase(ChatCase):
    def setUp(self):
        super().setUp()
        self.env.update(MIOS_AI_KEY="offline-fixture", MIOS_AI_ENDPOINT="http://offline.invalid/v1",
                        MIOS_AI_GATEWAY_MODEL="fixture")


class TestCliChatCompletion(OfflineCase):
    """Streamed answers, in the wire form the gateway sends."""

    def test_final_answer_after_progress(self):
        self.assertEqual(self.mios(stream(wire(({"role": "assistant", "content": "Tool evidence. "}, None),
            ({"content": "Here is the final answer."}, None), ({}, "stop")))), 0, self.errors)
        self.assertIn("Here is the final answer.", self.output)
        self.assertIn("Here is the final answer.", self.saved()[0][-1]["content"])
        self.assertEqual(len(self.requests), 1)

    def test_thinking_of_many_models_prints_in_whole_blocks(self):
        # Live Dec 19: two machines thinking at once came out mixed word by word under one heading.
        def piece(pid, kind, text=None):
            delta = {"reasoning_content": text} if text else {}
            return ("data: " + json.dumps({"id": "f", "object": "chat.completion.chunk", "created": 1,
                "model": "f", "choices": [{"index": 0, "delta": delta, "finish_reason": None}],
                "mios_participant": {"id": pid, "kind": kind, "processor": "CPU", "machine": pid,
                                     "agent": "node:" + pid + "-cpu"}}) + "\n\n")
        # agent-pipe's short heading ("[CPU]") does not name the machine; the view does.
        text = "".join([piece("a", "reasoning", "\n[CPU] A1 "), piece("b", "reasoning", "\n[CPU] B1 "),
            piece("a", "reasoning", "A2 "), piece("b", "reasoning", "B2 "), piece("a", "done"),
            piece("b", "done")]) + wire(({"role": "assistant", "content": "Done."}, None), ({}, "stop"))
        self.assertEqual(self.mios(stream(text)), 0, self.errors)
        self.assertIn("[CPU · a · a-cpu] A1 A2 ", self.errors)
        self.assertIn("[CPU · b · b-cpu] B1 B2 ", self.errors)
        self.assertEqual(1, self.errors.count("[CPU · a · a-cpu]"))

    def test_truncated_and_empty_streams_fail(self):
        for reason, content in ((None, "partial"), ("length", "partial"),
                ("content_filter", "partial"), ("stop", "")):
            with self.subTest(reason=reason, content=content):
                self.assertEqual(self.mios(stream(
                    wire(({"role": "assistant", "content": content}, reason)))), 1)
                self.assertEqual(self.saved(), [])

    def test_tool_call_requires_completed_final_answer(self):
        call = {"index": 0, "id": "offline-call", "type": "function",
            "function": {"name": "inspect_fixture", "arguments": "{}"}}
        started = "[tool] inspect_fixture({})"
        tool_wire = wire(({"role": "assistant", "tool_calls": [call]}, None), ({}, "tool_calls"))
        for final_ok in (True, False):
            final = wire(({"role": "assistant", "content": "A completed answer." if final_ok else ""}, None),
                ({}, "stop" if final_ok else None))
            self.assertEqual(self.mios(stream(tool_wire, final)), 0 if final_ok else 1, self.errors)
            if final_ok:
                self.assertIn("A completed answer.", self.output)
            self.assertEqual(len(self.requests), 2)
            self.assertEqual(self.output.count(started), 1)
        self.assertEqual(self.mios(stream(
            wire(({"role": "assistant", "tool_calls": [call]}, None)))), 1)
        self.assertNotIn(started, self.output)


class TestCliRequestPolicy(OfflineCase):
    """Bound interactive request attempts at the wire."""

    def test_default_gateway_failure_is_not_replayed(self):
        self.assertEqual(self.mios(unavailable), 1)
        self.assertEqual(len(self.requests), 1)
        self.assertIn("fixture unavailable", self.errors)
        self.assertEqual(self.saved(), [])

    def test_explicit_sdk_retry_is_opt_in(self):
        def handler(exchange, attempt):
            unavailable(exchange, attempt) if attempt == 1 else success(exchange, attempt)
        result = self.mios(handler, env={"MIOS_AI_CLI_MAX_RETRIES": "1"})
        self.assertEqual(result, 0, self.errors)
        self.assertEqual(len(self.requests), 2)
        self.assertIn("A completed answer.", self.output)

    def test_layered_timeouts_reach_the_actual_http_request(self):
        # The transport's own arguments show the connection limit; a silent gateway shows the other.
        real, seen = self.root / "bin" / "curl", self.root / "curl-args"
        real.parent.mkdir()
        real.write_text(f'#!/bin/sh\necho "$@" > {seen}\nPATH=${{PATH#*:}} exec curl "$@"\n')
        real.chmod(0o755)
        self.env["PATH"] = f"{real.parent}:{self.env['PATH']}"
        def silent(exchange, attempt):
            exchange.server.idle.wait(30)
        host = "[ai.cli]\nmax_retries=0\ntimeout_s=%s\nconnect_timeout_s=%s\n"
        for layer, env, connect, whole in (
                (host % (1.5, 2.0), {}, 2.0, 3.5),
                (host % (12.5, 2.0), {"MIOS_AI_CLI_TIMEOUT_S": "0.5",
                                      "MIOS_AI_CLI_CONNECT_TIMEOUT_S": "0.25"}, 0.25, 0.75)):
            with self.subTest(env=env):
                self.host.write_text(layer)
                self.assertEqual(self.mios(success, env=env), 0, self.errors)
                limit = re.search(r"--connect-timeout (\S+)", seen.read_text())
                self.assertEqual(float(limit[1]), connect)
                begun = time.monotonic()
                self.assertEqual(self.mios(silent, env=env), 1)
                spent = time.monotonic() - begun
                self.assertGreaterEqual(spent, whole)
                self.assertLess(spent, whole + 8)

    def test_sdk_read_timeout_is_not_retried_by_default(self):
        def silent(exchange, attempt):
            exchange.server.idle.wait(30)
        self.assertEqual(self.mios(silent, env={"MIOS_AI_CLI_TIMEOUT_S": "0.5",
                                                "MIOS_AI_CLI_CONNECT_TIMEOUT_S": "0.5"}), 1)
        self.assertEqual(len(self.requests), 1)
        self.assertIn("APITimeoutError", self.errors)
        self.assertEqual(self.saved(), [])

    def test_invalid_limits_fail_before_sdk_or_transport(self):
        invalid = (("MAX_RETRIES", "-1"), ("MAX_RETRIES", "0.5"),
                   ("TIMEOUT_S", "0"), ("TIMEOUT_S", "nan"), ("TIMEOUT_S", "inf"),
                   ("CONNECT_TIMEOUT_S", "-1"), ("CONNECT_TIMEOUT_S", "not-seconds"))
        for key, value in invalid:
            with self.subTest(key=key, value=value):
                self.assertEqual(self.mios(success, env={"MIOS_AI_CLI_" + key: value}), 2)
                self.assertEqual(self.requests, [])
                self.assertIn("invalid AI configuration", self.errors)

    def test_interrupted_stream_never_replays_partial_output(self):
        prefix = wire(({"role": "assistant", "content": "Partial answer."}, None)).split("data: [DONE]", 1)[0]
        def handler(exchange, attempt):
            exchange.reply(200, "text/event-stream", prefix, length=9999)
        self.assertEqual(self.mios(handler, env={"MIOS_AI_CLI_MAX_RETRIES": "2"}), 1)
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(self.output.count("Partial answer."), 1)
        self.assertEqual(self.saved(), [])

    def test_tool_action_is_not_replayed_when_final_request_fails(self):
        call = {"index": 0, "id": "fixture-action", "type": "function",
            "function": {"name": "fixture_action", "arguments": "{}"}}
        first = stream(wire(({"role": "assistant", "tool_calls": [call]}, None), ({}, "tool_calls")))
        def handler(exchange, attempt):
            first(exchange, attempt) if attempt == 1 else unavailable(exchange, attempt)
        self.assertEqual(self.mios(handler), 1)
        self.assertEqual(len(self.requests), 2)
        self.assertEqual(self.output.count("[tool] fixture_action({})"), 1)
        results = [row for row in self.requests[1]["body"]["messages"] if row["role"] == "tool"]
        self.assertEqual([row["tool_call_id"] for row in results], ["fixture-action"])
        self.assertEqual(self.saved(), [])

    def test_local_help_ignores_invalid_request_policy(self):
        self.assertEqual(self.mios(unavailable, "--help", env={"MIOS_AI_CLI_MAX_RETRIES": "-1"}), 0)
        self.assertEqual(self.requests, [])

    def roles(self):
        return [m.get("role") for m in self.requests[0]["body"]["messages"]]

    def test_orchestrator_port_from_ssot_and_user_location_forwarding(self):
        # Resolve SSOT [ports].agent_pipe dynamically instead of hardcoding port literal
        import mios_toml
        ap_port = mios_toml.load_merged()["ports"]["agent_pipe"]
        ep = f"http://localhost:{ap_port}/v1"
        res = self.mios(success, "what is the weather",
                        env={"MIOS_AI_ENDPOINT": ep, "MIOS_USER_LOCATION": "Toronto, ON"})
        self.assertEqual(res, 0, self.errors)
        self.assertNotIn("system", self.roles(), "orchestrator endpoint must not prepend duplicate local system prompt")
        vars_out = self.requests[0]["body"]["metadata"]["variables"]
        self.assertEqual(vars_out.get("USER_LOCATION"), "Toronto, ON")

    def test_default_endpoint_targets_ssot_agent_pipe_not_hermes(self):
        import mios_toml
        mios_toml.clear_cache()
        ports = mios_toml.load_merged()["ports"]
        del self.env["MIOS_AI_ENDPOINT"], self.env["MIOS_AI_GATEWAY_MODEL"]
        self.assertEqual(self.mios(success), 0, self.errors)
        url = self.requests[0]["url"]
        self.assertEqual(url, f"http://localhost:{ports['agent_pipe']}/v1/chat/completions")
        self.assertNotEqual(url, f"http://localhost:{ports['hermes']}/v1/chat/completions")

    def test_orchestrator_port_exact_match_and_non_orchestrator_hermes(self):
        import mios_toml
        mios_toml.clear_cache()
        ports = mios_toml.load_merged()["ports"]
        ap_port = str(ports["agent_pipe"])
        hermes_port = str(ports["hermes"])
        for env in (
            # Port prefix collision negative control: "870" must NOT match ":8700"
            {"MIOS_AI_ENDPOINT": f"http://localhost:{ap_port}/v1", "MIOS_PORTS_AGENT_PIPE": ap_port[:-1]},
            # Explicit Hermes endpoint is NOT orchestrator -> local system prompt preserved
            {"MIOS_AI_ENDPOINT": f"http://localhost:{hermes_port}/v1"},
        ):
            with self.subTest(env=env):
                self.assertEqual(self.mios(success, "hello there", env=env), 0, self.errors)
                self.assertIn("system", self.roles())
                self.assertIn("LOCAL_PROMPT", self.requests[0]["body"]["messages"][0]["content"])


class TestMiosChatConfig(ChatCase):
    """The layered connection settings, as the request that leaves shows them."""

    def setUp(self):
        super().setUp()
        self.vendor = self.root / "usr/share/mios/mios.toml"
        self.vendor.parent.mkdir(parents=True)
        self.vendor.write_text('''[ports]\nstack_id=0\n[ports.categories.agent]\nbase=17000\nstride=2\nmembers=["gateway", "agent_pipe"]\n[ai]\nendpoint="http://127.0.0.1:${MIOS_PORTS_AGENT_PIPE}/v1"\nagent_model="Fixture Public"\nmodel="fixture-base"\napi_key="fixture-config-key"\n[ai.cli]\nmax_retries=0\ntimeout_s=90.0\nconnect_timeout_s=5.0\n''')
        self.env.update(MIOS_TOML_ROOT=str(self.root), MIOS_VENDOR_TOML=str(self.vendor),
                        MIOS_VENDOR_TOML_D=str(self.vendor.parent / "mios.d"))

    def connection(self, env=None):
        """The endpoint, model and key of the one request a prompt makes."""
        self.assertEqual(self.mios(success, env=env), 0, self.errors)
        self.assertEqual(len(self.requests), 1)
        request = self.requests[0]
        self.assertTrue(request["url"].endswith("/chat/completions"))
        return {"endpoint": request["url"].removesuffix("/chat/completions"),
                "model": request["body"]["model"], "key": request["key"].removeprefix("Bearer ")}

    def test_no_login_environment_expands_category_derived_port(self):
        self.assertEqual(self.connection(), {"endpoint": "http://127.0.0.1:17002/v1",
            "model": "Fixture Public", "key": "fixture-config-key"})
        values = self.connection({"MIOS_AI_KEY": "fixture-explicit-key"})
        self.assertEqual(values["endpoint"], "http://127.0.0.1:17002/v1")
        self.assertEqual(values["key"], "fixture-explicit-key")

    def test_layer_fragments_user_precedence_and_empty_values(self):
        self.host.write_text('[ports.categories.agent]\nbase=18000\n[ai]\nagent_model="Host Public"\n')
        user_d = self.user.parent / "mios.d"
        user_d.mkdir()
        (user_d / "80-connection.toml").write_text('[ports.categories.agent]\nbase=19000\n[ai]\nagent_model="User Public"\n')
        (user_d / "90-empty.toml").write_text('[ai]\nendpoint=""\nagent_model=""\n')
        values = self.connection()
        self.assertEqual(values["endpoint"], "http://127.0.0.1:19002/v1")
        self.assertEqual(values["model"], "User Public")

    def test_explicit_endpoint_model_key_and_gateway_compatibility(self):
        explicit = {"MIOS_AI_MODEL": "Explicit Model", "MIOS_AI_KEY": "fixture-explicit-key"}
        values = self.connection({"MIOS_AI_ENDPOINT": "http://localhost:8642/v1", **explicit})
        self.assertEqual(values, {"endpoint": "http://localhost:8642/v1", "model": "Explicit Model",
                                  "key": "fixture-explicit-key"})
        self.assertNotIn("fixture-explicit-key", self.output + self.errors)
        # Nothing past the tunnel's name is visible over TLS, so the failure names the rest.
        secure = "https://fixture.invalid:9443/openai/v1"
        self.assertEqual(self.mios(success, env={"MIOS_AI_ENDPOINT": secure, **explicit}), 1)
        self.assertEqual(self.tunnels, ["fixture.invalid:9443"])
        self.assertIn(f"endpoint: {secure}\n", self.errors)
        self.assertIn("model: Explicit Model\n", self.errors)
        self.assertNotIn("fixture-explicit-key", self.output + self.errors)
        values = self.connection({"MIOS_AI_MODEL": "base-override", "MIOS_AI_GATEWAY_MODEL": "Gateway Override"})
        self.assertEqual(values["model"], "Gateway Override")
        values = self.connection({"MIOS_PORTS_AGENT_PIPE": "20001"})
        self.assertEqual(values["endpoint"], "http://127.0.0.1:20001/v1")
        values = self.connection({"MIOS_AI_ENDPOINT": "http://fixture.invalid:${MIOS_PORTS_AGENT_PIPE}/v1"})
        self.assertEqual(values["endpoint"], "http://fixture.invalid:17002/v1")

    def test_shared_resolver_matches_python_expansion(self):
        script = ("import json, mios_toml\n"
                  "print(json.dumps({key: mios_toml.resolved_export(name) for key, name in (('endpoint', "
                  "'MIOS_AI_ENDPOINT'), ('model', 'MIOS_AI_AGENT_MODEL'), ('key', 'MIOS_AI_API_KEY'))}))")
        python = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True,
            env={**self.env, "PYTHONPATH": _CLI_LIB, "PYTHONDONTWRITEBYTECODE": "1",
                 "MIOS_RESOLVER_NATIVE": "0"})
        self.assertEqual(python.returncode, 0, python.stderr)
        self.assertEqual(self.connection(), json.loads(python.stdout))

    def test_mios_toml_selector_uses_shared_override_contract(self):
        self.env.pop("MIOS_VENDOR_TOML")
        custom = self.root / "selected.toml"
        custom.write_text(self.vendor.read_text().replace("17000", "21000"))
        values = self.connection({"MIOS_TOML": str(custom)})
        self.assertEqual(values["endpoint"], "http://127.0.0.1:21002/v1")

    def test_bad_connection_values_fail_before_sdk_without_secret_output(self):
        cases = (
            {"MIOS_AI_ENDPOINT": "http://localhost:${MIOS_MISSING_PRIVATE}/v1"},
            {"MIOS_AI_ENDPOINT": "http://localhost:not-a-port/v1"},
            {"MIOS_AI_ENDPOINT": "http://localhost:99999/v1"},
            {"MIOS_AI_ENDPOINT": "https://private-marker@fixture.invalid/v1"},
            {"MIOS_AI_ENDPOINT": "https://fixture.invalid/v1?key=private-marker"},
            {"MIOS_AI_MODEL": "${MIOS_MISSING_PRIVATE}"},
            {"MIOS_AI_KEY": "${MIOS_MISSING_PRIVATE}"},
            {"MIOS_AI_KEY": "private-marker\nheader"},
        )
        for env in cases:
            with self.subTest(fields=list(env)):
                self.assertEqual(self.mios(success, env=env), 2)
                self.assertEqual(self.requests + self.tunnels, [])
                self.assertIn("invalid AI configuration", self.errors)
                self.assertNotIn("panicked", self.errors)
                self.assertNotIn("private-marker", self.output + self.errors)
                self.assertNotIn("MIOS_MISSING_PRIVATE", self.output + self.errors)

    def test_malformed_toml_scalar_is_not_silently_stringified(self):
        original = self.vendor.read_text()
        for field in ("endpoint", "agent_model", "api_key"):
            with self.subTest(field=field):
                self.vendor.write_text(re.sub(r"^" + field + r"=.*$", field + "=23", original, flags=re.M))
                self.assertEqual(self.mios(success), 2)
                self.assertEqual(self.requests, [])
                self.assertIn("must be a string", self.errors)

    def test_local_help_does_not_require_ai_configuration(self):
        self.assertEqual(self.mios(success, "--help", env={"MIOS_AI_ENDPOINT": "${MIOS_MISSING_PRIVATE}"}), 0)
        self.assertEqual(self.requests, [])


if __name__ == "__main__":
    unittest.main()
