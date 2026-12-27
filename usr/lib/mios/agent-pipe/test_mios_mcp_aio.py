# AI-hint: Two-sided native AIO MCP tests: real upstream process, private tmux sockets, protocol negotiation, exit receipts and negative controls.
# AI-related: /usr/libexec/mios/mios-mcp-server, /usr/share/mios/mios.toml [mcp.tmux], /usr/share/doc/mios/mcp-tmux.md
# AI-functions: TestMcpAio, load_relay, payload
import asyncio
import errno
import hashlib
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
import socket
import shutil
import secrets
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
SSOT = ROOT / "usr/share/mios/mios.toml"
if getattr(importlib.util.find_spec("mcp"), "origin", None) is None:
    _mcp_py = tomllib.loads(SSOT.read_text(encoding="utf-8"))["mcp"]["python"]
    if _mcp_py == sys.executable or not os.access(_mcp_py, os.X_OK):
        raise SystemExit("the MCP SDK ([mcp].python) is required")
    os.execv(_mcp_py, [_mcp_py, *sys.argv])

RELAY = ROOT / "usr/libexec/mios/mios-mcp-server"
_RELAY_CANDIDATES = [
    ROOT / "tools/native/target/x86_64-unknown-linux-musl/release/mios-agent-relay",
    ROOT / "tools/native/target/release/mios-agent-relay",
    ROOT / "tools/native/target/debug/mios-agent-relay",
]
_REPO_RELAY = next((str(p) for p in _RELAY_CANDIDATES if p.is_file() and os.access(p, os.X_OK)), None)
if _REPO_RELAY and not os.environ.get("MIOS_HOST_TOML"):
    _aio_cfg_dir = tempfile.TemporaryDirectory(prefix="mios-aio-host-")
    _aio_host = Path(_aio_cfg_dir.name) / "host.toml"
    _aio_host.write_text(f'[mcp.agents]\nbinary = {json.dumps(_REPO_RELAY)}\n', encoding="utf-8")
    os.environ["MIOS_HOST_TOML"] = str(_aio_host)
    os.environ["MIOS_HOST_TOML_D"] = f"{_aio_cfg_dir.name}/absent-host.d"
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")
os.environ["MIOS_RESOLVER_NATIVE"] = "0"

def load_relay():
    loader = importlib.machinery.SourceFileLoader("mios_mcp_aio_relay", str(RELAY))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module

relay = load_relay()
CONFIG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["mcp"]["tmux"]

# CI runs against the same verified release asset as the image installer. It
# does not depend on a previously installed binary or an upstream download.
_PAYLOAD = tempfile.TemporaryDirectory(prefix="mios-mcp-test-binary-")
_arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(relay.platform.machine().lower(), relay.platform.machine().lower())
asset = CONFIG["assets"].get(_arch)
if asset:
    archive = ROOT / asset["path"]
    if archive.is_file() and hashlib.sha256(archive.read_bytes()).hexdigest() != asset["sha256"]:
        raise RuntimeError("tmux-mcp test asset checksum mismatch")
    if archive.is_file():
        with tarfile.open(archive) as package:
            binary = Path(_PAYLOAD.name) / "tmux-mcp"
            binary.write_bytes(package.extractfile("tmux-mcp").read())
            binary.chmod(0o755)
        os.environ["MIOS_TMUX_MCP_BINARY"] = str(binary)

def setUpModule():
    if shutil.which("tmux") is None:
        raise unittest.SkipTest("native tmux dependency absent")
    # Network use in this suite is limited to its private loopback HTTP
    # fixtures. Reject an external URL before a connection can be opened.
    original = urllib.request.urlopen
    def fixture_urlopen(url, *args, **kwargs):
        from urllib.parse import urlparse
        address = url.full_url if isinstance(url, urllib.request.Request) else url
        if urlparse(address).hostname != "127.0.0.1":
            raise AssertionError("network outside the loopback fixture")
        return original(url, *args, **kwargs)
    guard = patch.object(urllib.request, "urlopen", fixture_urlopen)
    guard.start()
    unittest.addModuleCleanup(guard.stop)

def payload(result):
    wire = result.model_dump(by_alias=True, exclude_none=True)
    if wire.get("structuredContent"):
        return wire["structuredContent"]
    for block in result.content:
        if block.type == "text":
            try:
                return json.loads(block.text)
            except ValueError:
                continue
    raise AssertionError("missing structured command receipt")

class TestMcpAio(unittest.IsolatedAsyncioTestCase):
    async def test_network_guard_rejects_external_destination(self):
        with self.assertRaisesRegex(AssertionError, "outside the loopback"):
            urllib.request.urlopen("https://example.invalid/DEVLOOP-PLANTED-NETWORK")

    async def asyncSetUp(self):
        self.bridge = relay._TmuxBridge(CONFIG)
        await self.bridge.start()

    async def asyncTearDown(self):
        await self.bridge.close()

    async def execute(self, command, **args):
        return await self.bridge.call("mios_tmux_execute_command", {"command": command, **args})

    async def warm_slot(self):
        """Start the slot's helper shell under the default budget.

        A fresh slot's shell can take several seconds to accept input (about 7 s on
        MiOS-DEV, main and branch alike), which a tight timeoutSeconds would count.
        Warming it first leaves the short budget measuring only the command under
        test: a swallowed exit receipt still never completes and still times out.
        """
        ready = await self.execute("true")
        self.assertFalse(ready.is_error, ready)
        self.assertEqual(payload(ready)["exitCode"], 0)

    def mock_agent_commands(self, directory, codex_script=None):
        """Require the native dispatch contract without contacting a provider."""
        dispatcher = Path(directory) / "mios"
        dispatcher.write_text('#!/bin/sh\n[ "$1" = agent ] || exit 24\n'
                              'agent="$2"; shift 2\nexport MIOS_MOCK_DISPATCHED=1\n'
                              'exec "$(dirname "$0")/$agent" "$@"\n')
        dispatcher.chmod(0o755)
        for agent in ("codex", "agy"):
            shim = Path(directory) / agent
            script = codex_script if agent == "codex" and codex_script else f"echo '{agent} 1.0.0 (mock)'\n"
            shim.write_text('#!/bin/sh\n[ "$MIOS_MOCK_DISPATCHED" = 1 ] || exit 25\n' + script)
            shim.chmod(0o755)
        return dict(os.environ, PATH=f"{directory}:{os.environ.get('PATH', '')}",
                    MIOS_AGENT_PIPE_URL="http://127.0.0.1:1", MIOS_MCP_LIST_TIMEOUT="1",
                    MIOS_MCP_TOOLS_CACHE=os.devnull)

    async def test_positive_and_planted_nonzero_receipt(self):
        good = await self.execute("printf 'POSITIVE-CONTROL\\n'")
        self.assertFalse(good.model_dump(by_alias=True).get("isError"), good)
        self.assertEqual(payload(good)["exitCode"], 0)
        self.assertIn("POSITIVE-CONTROL", payload(good)["output"])
        bad = await self.execute("printf 'DEVLOOP-PLANTED-EXIT\\n'; (exit 23)")
        self.assertTrue(bad.model_dump(by_alias=True).get("isError"), bad)
        self.assertEqual(payload(bad)["exitCode"], 23)
        self.assertIn("DEVLOOP-PLANTED-EXIT", payload(bad)["output"])

    async def test_heredoc_receipt_with_and_without_final_newline(self):
        await self.warm_slot()
        for ending in ("", "\n"):
            with self.subTest(final_newline=bool(ending)):
                command = ("printf 'BEFORE-HEREDOC\\n'\ncat <<'MIOS_TEST_EOF'\n"
                           "HEREDOC-COMPLETE\nMIOS_TEST_EOF" + ending)
                result = await self.execute(command, timeoutSeconds=2)
                self.assertFalse(result.is_error, result)
                self.assertFalse(payload(result)["timedOut"])
                self.assertEqual(payload(result)["exitCode"], 0)
                self.assertEqual(payload(result)["output"], "BEFORE-HEREDOC\nHEREDOC-COMPLETE")

    async def test_heredoc_preserves_nonzero_exit_receipt(self):
        await self.warm_slot()
        result = await self.execute("sh <<'MIOS_TEST_EOF'\n"
                                    "printf 'HEREDOC-FAILED\\n'\nexit 7\nMIOS_TEST_EOF",
                                    timeoutSeconds=2)
        self.assertTrue(result.is_error, result)
        self.assertFalse(payload(result)["timedOut"])
        self.assertEqual(payload(result)["exitCode"], 7)
        self.assertEqual(payload(result)["output"], "HEREDOC-FAILED")
        state = await self.bridge.call("mios_tmux_pane_state", {})
        self.assertFalse(state.is_error, state)
        self.assertTrue(payload(state)["isAlive"])

    async def test_trailing_comment_does_not_swallow_exit_receipt(self):
        await self.warm_slot()
        result = await self.execute("printf COMMENT-COMPLETE # final comment", timeoutSeconds=2)
        self.assertFalse(result.is_error, result)
        self.assertFalse(payload(result)["timedOut"])
        self.assertEqual(payload(result)["exitCode"], 0)
        self.assertEqual(payload(result)["output"], "COMMENT-COMPLETE")

    async def test_private_client_socket_and_teardown(self):
        other = relay._TmuxBridge(CONFIG)
        try:
            await other.start()
            self.assertNotEqual(self.bridge.directory.name, other.directory.name)
            self.assertEqual(os.stat(self.bridge.directory.name).st_mode & 0o777, 0o700)
            first = await self.execute('printf FIRST > "$HOME/client-marker"; printf "%s" "$HOME"')
            self.assertEqual(payload(first)["exitCode"], 0, first)
            self.assertEqual(payload(first)["output"], self.bridge.directory.name)
            again = await self.execute('cat "$HOME/client-marker"')
            self.assertEqual(payload(again)["output"], "FIRST")
            result = await other.call("mios_tmux_execute_command", {
                "command": 'test ! -e "$HOME/client-marker" && printf second:unset'})
            self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
            self.assertIn("second:unset", payload(result)["output"])
            directory = self.bridge.directory.name
            await self.bridge.close()
            self.assertFalse(os.path.exists(directory))
            survivor = await other.call("mios_tmux_execute_command", {"command": "printf SURVIVOR"})
            self.assertFalse(survivor.model_dump(by_alias=True).get("isError"), survivor)
            self.assertIn("SURVIVOR", payload(survivor)["output"])
        finally:
            await other.close()

    async def test_timeout_kills_busy_slot_and_is_error(self):
        result = await self.execute("printf DEVLOOP-PLANTED-TIMEOUT; sleep 30", timeoutSeconds=1)
        self.assertTrue(result.model_dump(by_alias=True).get("isError"), result)
        self.assertTrue(payload(result)["timedOut"])
        slots = await self.bridge.call("mios_tmux_list_slots", {})
        self.assertEqual(payload(slots), [])
        recovered = await self.execute("printf RECOVERED")
        self.assertFalse(recovered.model_dump(by_alias=True).get("isError"), recovered)
        self.assertIn("RECOVERED", payload(recovered)["output"])

    async def test_negative_policy_no_visible_pane_or_unbounded_slot(self):
        for args, needle in (({"slot": 0}, "slot"), ({"slot": CONFIG["max_slots"]+1}, "slot"),
                             ({"slot": True}, "slot"), ({"isolated": False}, "isolated"),
                             ({"paneId": "%0"}, "paneId"), ({"timeoutSeconds": 0}, "timeoutSeconds")):
            result = await self.execute("printf SHOULD-NOT-RUN", **args)
            self.assertTrue(result.model_dump(by_alias=True).get("isError"), result)
            self.assertIn(needle, result.content[0].text)
        disallowed = await self.bridge.call("mios_tmux_disallowed_tool", {"message": "SHOULD-NOT-RUN"})
        self.assertTrue(disallowed.model_dump(by_alias=True).get("isError"))

    async def test_ambient_secrets_and_shell_hooks_are_absent(self):
        other = relay._TmuxBridge(CONFIG)
        with patch.dict(os.environ, {"MIOS_TEST_SECRET": "DEVLOOP-PLANTED-SECRET", "BASH_ENV": "/invalid"}):
            try:
                await other.start()
                result = await other.call("mios_tmux_execute_command", {
                    "command": "printf '%s:%s' \"${MIOS_TEST_SECRET-unset}\" \"${BASH_ENV-unset}\""})
                self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
                self.assertIn("unset:unset", payload(result)["output"])
            finally:
                await other.close()

    async def test_coerced_utf8_locale_reaches_the_upstream_slot_registry(self):
        # tmux picks a UTF-8 client from LC_ALL, LC_CTYPE or LANG. Python's
        # C-locale coercion exports only LC_CTYPE; without it upstream's tab-
        # separated registry scan reads "_" and every isolated slot vanishes.
        with patch.dict(os.environ, {"LC_CTYPE": "C.UTF-8"}):
            for key in ("LANG", "LC_ALL"):
                os.environ.pop(key, None)
            other = relay._TmuxBridge(CONFIG)
            try:
                await other.start()
                opened = await other.call("mios_tmux_write_to_display", {"text": "LOCALE-REGISTRY", "slot": 5})
                self.assertFalse(opened.is_error, opened)
                self.assertIn(5, [row["slot"] for row in payload(await other.call("mios_tmux_list_slots", {}))])
                captured = await other.call("mios_tmux_capture_pane", {"slot": 5})
                self.assertFalse(captured.is_error, captured)
                self.assertIn("LOCALE-REGISTRY", captured.content[0].text)
            finally:
                await other.close()

    async def test_parallel_slots_are_independent(self):
        results = await asyncio.gather(self.execute("sleep 1; printf SLOT1", slot=1),
                                       self.execute("printf SLOT2", slot=2))
        for slot, result in enumerate(results, 1):
            self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
            self.assertIn(f"SLOT{slot}", payload(result)["output"])

    async def test_caller_theme_survives_private_worker_home(self):
        with tempfile.TemporaryDirectory() as directory:
            override = Path(directory) / "theme.toml"
            override.write_text('[colors]\nbg = "#123456"\n')
            with patch.dict(os.environ, {"MIOS_USER_TOML": str(override)}):
                other = relay._TmuxBridge(CONFIG)
                try:
                    await other.start()
                    before = (Path(other.directory.name) / "tmux.conf").read_bytes()
                    self.assertIn(b"#123456", before)
                    result = await other.call("mios_tmux_execute_command", {"command": "printf CALLER-THEME"})
                    self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
                    self.assertEqual((Path(other.directory.name) / "tmux.conf").read_bytes(), before)
                    self.assertEqual(other.env["MIOS_THEME_PROJECTED"], "1")
                finally:
                    await other.close()

    async def test_one_stdio_endpoint_lists_system_and_tmux_tools(self):
        from mcp import Client, StdioServerParameters
        env = dict(os.environ, MIOS_AGENT_PIPE_URL="http://127.0.0.1:1",
                   MIOS_MCP_LIST_TIMEOUT="1", MIOS_MCP_TOOLS_CACHE=os.devnull)
        async with Client(StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)) as client:
            names = {t.name for t in (await client.list_tools()).tools}
            self.assertIn("mios_tmux_execute_command", names)
            self.assertTrue(any(not n.startswith("mios_tmux_") for n in names), names)
            result = await client.call_tool("mios_tmux_execute_command", {"command": "printf AIO-ENDPOINT"})
            self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
            self.assertIn("AIO-ENDPOINT", payload(result)["output"])

    async def test_packaging_positive_and_corruption_negative(self):
        for asset in CONFIG["assets"].values():
            content = (ROOT / asset["path"]).read_bytes()
            self.assertEqual(hashlib.sha256(content).hexdigest(), asset["sha256"])
            self.assertNotEqual(hashlib.sha256(content + b"DEVLOOP-PLANTED-CORRUPTION").hexdigest(), asset["sha256"])
        with patch.dict(os.environ, {"MIOS_TMUX_MCP_BINARY": "/nonexistent/DEVLOOP-PLANTED-BINARY"}):
            broken = relay._TmuxBridge(CONFIG)
            try:
                with self.assertRaisesRegex(RuntimeError, "DEVLOOP-PLANTED-BINARY"):
                    await broken.start()
            finally:
                await broken.close()

    async def test_cross_process_agent_messages_require_recipient_receipts(self):
        from mcp import Client, StdioServerParameters
        with tempfile.TemporaryDirectory(prefix="mios-agent-relay-proof-") as state:
            env = dict(os.environ, MIOS_AGENT_RELAY_STATE=state,
                       MIOS_AGENT_PIPE_URL="http://127.0.0.1:1",
                       MIOS_MCP_LIST_TIMEOUT="1", MIOS_MCP_TOOLS_CACHE=os.devnull)
            params = StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)
            async with Client(params) as head, Client(params) as worker:
                registered = payload(await head.call_tool("mios_agent_register", {
                    "agent_id": "proof-head", "kind": "codex"}))
                recipient = payload(await worker.call_tool("mios_agent_register", {
                    "agent_id": "proof-worker", "kind": "agy"}))
                identity = {"agent_id": "proof-head", "token": registered["token"]}
                worker_identity = {"agent_id": "proof-worker", "token": recipient["token"]}
                # Expire presence while retaining the worker's authenticated mailbox.
                registry = Path(state) / "state.json"
                dormant = json.loads(registry.read_text())
                dormant["agents"]["proof-worker"]["expires"] = 1
                registry.write_text(json.dumps(dormant))
                message = {**identity, "to": "proof-worker", "message_id": "proof-1",
                           "message": "Bounded transport test; no provider invocation."}
                queued = payload(await head.call_tool("mios_agent_send", message))
                self.assertEqual(queued["status"], "queued")
                self.assertFalse(queued["recipient_online"])
                await head.call_tool("mios_agent_register", {"agent_id": "proof-third", "kind": "codex"})
                imposter = await worker.call_tool("mios_agent_register", {
                    "agent_id": "proof-worker", "kind": "agy", "token": "DEVLOOP-PLANTED-IMPERSONATION-00000"})
                self.assertTrue(imposter.model_dump(by_alias=True).get("isError"))
                self.assertIn("another lease", imposter.content[0].text)
                before = (Path(state) / "state.json").read_bytes()
                observed = payload(await head.call_tool("mios_agent_observe", {}))
                self.assertEqual((Path(state) / "state.json").read_bytes(), before)
                self.assertEqual(next(row for row in observed["messages"] if row["message_id"] == "proof-1")["status"], "queued")
                for private in (registered["token"], recipient["token"], message["message"]):
                    self.assertNotIn(private, json.dumps(observed))
                names = {row.name for row in (await worker.list_tools()).tools}
                self.assertTrue({"mios_agent_receive", "mios_tmux_execute_command", "system_status"} <= names)
                inbox = payload(await worker.call_tool("mios_agent_receive", worker_identity))
                self.assertEqual([row["message"] for row in inbox["messages"]], [message["message"]])
                misrouted = await head.call_tool("mios_agent_ack", {**identity, "message_id": "proof-1"})
                self.assertTrue(misrouted.model_dump(by_alias=True).get("isError"))
                self.assertIn("does not belong", misrouted.content[0].text)
                stolen = await worker.call_tool("mios_agent_receive", {
                    **worker_identity, "token": "DEVLOOP-PLANTED-INVALID-LEASE-TOKEN"})
                self.assertTrue(stolen.model_dump(by_alias=True).get("isError"))
                self.assertIn("invalid lease", stolen.content[0].text)
                acknowledged = payload(await worker.call_tool("mios_agent_ack", {
                    **worker_identity, "message_id": "proof-1"}))
                self.assertEqual(acknowledged["status"], "received")
                observed = payload(await worker.call_tool("mios_agent_observe", {}))
                self.assertEqual(next(row for row in observed["messages"] if row["message_id"] == "proof-1")["status"], "received")
                retry = payload(await head.call_tool("mios_agent_send", message))
                self.assertEqual(retry["status"], "received")
                self.assertTrue(retry["duplicate"])
                self.assertEqual(payload(await worker.call_tool("mios_agent_receive", worker_identity))["messages"], [])
                offline = await head.call_tool("mios_agent_send", {
                    **message, "to": "DEVLOOP-PLANTED-ABSENT", "message_id": "missing-1"})
                self.assertTrue(offline.model_dump(by_alias=True).get("isError"))
                self.assertIn("offline", offline.content[0].text)
                public = payload(await worker.call_tool("mios_agent_list", {}))
                self.assertNotIn(registered["token"], json.dumps(public))
                await worker.call_tool("mios_agent_unregister", worker_identity)
                await head.call_tool("mios_agent_unregister", identity)

    async def test_cancelled_command_retires_occupied_slot(self):
        running = asyncio.create_task(self.execute("sleep 30", slot=3))
        await asyncio.sleep(0.3)
        running.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await running
        recovered = await self.execute("printf CANCEL-RECOVERED", slot=3)
        self.assertFalse(recovered.model_dump(by_alias=True).get("isError"), recovered)
        self.assertIn("CANCEL-RECOVERED", payload(recovered)["output"])

    async def test_existing_tools_dispatch_and_resources_over_stdio(self):
        from mcp import Client, StdioServerParameters
        catalog = relay._build_catalog_from_ssot()
        catalog += [{"name": name, "description": "MiOS API preservation probe",
                     "inputSchema": {"type": "object", "properties": {}}}
                    for name in ("mios_test_verb", "mios_skill__test", "mios_recipe__test")]
        resource = {"uri": "mios://recipe/test", "name": "test", "mimeType": "text/plain"}

        class Backend(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def reply(self, body):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            def do_GET(self):
                if self.path == "/v1/tools":
                    self.reply({"tools": catalog})
                elif self.path == "/v1/resources":
                    self.reply({"resources": [resource]})
                elif "DEVLOOP-PLANTED-MISSING" in self.path:
                    self.reply({"error": "DEVLOOP-PLANTED-MISSING"})
                else:
                    self.reply({"contents": [{"uri": resource["uri"], "mimeType": "text/plain", "text": "RESOURCE-PRESERVED"}]})

            def do_POST(self):
                args = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                self.reply({"success": not args.get("args", {}).get("fail"), "path": self.path, "body": args})

        backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
        thread = threading.Thread(target=backend.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as cache:
                # Native catalog only: an empty caller tier federates no caller-owned [mcp.servers].
                env = dict(os.environ, MIOS_AGENT_PIPE_URL=f"http://127.0.0.1:{backend.server_port}",
                           MIOS_MCP_TOOLS_CACHE=str(Path(cache) / "tools.json"),
                           MIOS_USER_TOML=str(Path(cache) / "user.toml"),
                           MIOS_USER_TOML_D=str(Path(cache) / "user.d"))
                async with Client(StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)) as client:
                    names = {t.name for t in (await client.list_tools()).tools}
                    self.assertEqual({n for n in names if not n.startswith(("mios_tmux_", "mios_agent_", "mios_workspace_")) and n != "translate_frames"}, {t["name"] for t in catalog})
                    for name, path, body in (
                        ("mios_test_verb", "/v1/dispatch", {"tool": "mios_test_verb", "args": {"x": 1}}),
                        ("mios_skill__test", "/skills/run", {"name": "test", "params": {"x": 1}}),
                        ("mios_recipe__test", "/v1/dispatch", {"tool": "os_recipe", "args": {"name": "test", "params": {"x": 1}}}),
                    ):
                        result = await client.call_tool(name, {"x": 1})
                        self.assertFalse(result.model_dump(by_alias=True).get("isError"), result)
                        self.assertEqual(payload(result)["path"], path)
                        self.assertEqual(payload(result)["body"], body)
                    targeted = await client.call_tool("mios_recipe__test", {"x": 1, "os": "windows"})
                    self.assertEqual(payload(targeted)["body"], {
                        "tool": "os_recipe", "args": {"name": "test", "params": {"x": 1}, "os": "windows"}})
                    bad = await client.call_tool("mios_test_verb", {"fail": True})
                    self.assertTrue(bad.model_dump(by_alias=True).get("isError"), bad)
                    resources = (await client.list_resources()).resources
                    self.assertEqual([str(r.uri) for r in resources], [resource["uri"]])
                    read = await client.read_resource(resource["uri"])
                    self.assertEqual(read.contents[0].text, "RESOURCE-PRESERVED")
                    with self.assertRaisesRegex(Exception, "DEVLOOP-PLANTED-MISSING"):
                        await client.read_resource("mios://recipe/DEVLOOP-PLANTED-MISSING")
        finally:
            await asyncio.to_thread(backend.shutdown)
            backend.server_close()

    async def test_http_sessions_and_legacy_protocol_are_isolated(self):
        from mcp import Client
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        with tempfile.TemporaryDirectory(prefix="mios-http-test-") as directory, tempfile.TemporaryFile() as log:
            env = dict(os.environ, MIOS_PORTS_MCP=str(port), RUNTIME_DIRECTORY=directory)
            process = subprocess.Popen([sys.executable, str(RELAY), "--http", "--tmux-only"],
                                       env=env, stdout=log, stderr=log)
            try:
                url = f"http://127.0.0.1:{port}"
                for _attempt in range(100):
                    try:
                        with urllib.request.urlopen(url + "/health", timeout=0.2) as response:
                            self.assertEqual(json.load(response)["status"], "ok")
                        break
                    except OSError:
                        if process.poll() is not None:
                            log.seek(0)
                            self.fail(log.read().decode())
                        await asyncio.sleep(0.05)
                else:
                    self.fail("HTTP server did not become healthy")
                async with Client(url + "/mcp") as other:
                    async with Client(url + "/mcp") as first:
                        tools = (await first.list_tools()).tools
                        self.assertIn("mios_tmux_execute_command", {t.name for t in tools})
                        denied = await first.call_tool("mios_tmux_execute_command", {"command": "printf DEVLOOP-PLANTED-SHARED"})
                        self.assertTrue(denied.model_dump(by_alias=True).get("isError"), denied)
                        a = payload(await first.call_tool("mios_tmux_session_open", {}))["session"]
                        b = payload(await other.call_tool("mios_tmux_session_open", {}))["session"]
                        self.assertNotEqual(a, b)
                        result = await first.call_tool("mios_tmux_execute_command", {"session": a, "command": 'printf FIRST > "$HOME/client-marker"'})
                        self.assertEqual(payload(result)["exitCode"], 0, result)
                        result = await first.call_tool("mios_tmux_execute_command", {"session": a, "command": 'cat "$HOME/client-marker"'})
                        self.assertEqual(payload(result)["output"], "FIRST")
                        result = await other.call_tool("mios_tmux_execute_command", {"session": b, "command": 'test ! -e "$HOME/client-marker" && printf PRIVATE'})
                        self.assertEqual(payload(result)["output"], "PRIVATE")
                        await first.call_tool("mios_tmux_session_close", {"session": a})
                        denied = await first.call_tool("mios_tmux_execute_command", {"session": a, "command": "printf DEVLOOP-PLANTED-REUSE"})
                        self.assertTrue(denied.model_dump(by_alias=True).get("isError"), denied)
                    result = await other.call_tool("mios_tmux_execute_command", {"session": b, "command": "printf HTTP-SURVIVOR"})
                    self.assertIn("HTTP-SURVIVOR", payload(result)["output"])
                    await other.call_tool("mios_tmux_session_close", {"session": b})
                async with Client(url + "/mcp", mode="legacy") as legacy:
                    token = payload(await legacy.call_tool("mios_tmux_session_open", {}))["session"]
                    result = await legacy.call_tool("mios_tmux_execute_command", {"session": token, "command": "printf LEGACY-PRESERVED"})
                    self.assertEqual(payload(result)["output"], "LEGACY-PRESERVED")
            finally:
                process.terminate()
                await asyncio.to_thread(process.wait, 10)
            self.assertEqual(list(Path(directory).iterdir()), [], "HTTP shutdown leaked tmux sessions")

    async def test_installer_refuses_corrupt_archive_before_replacement(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "source"
            target = Path(directory) / "target"
            config_path = source / "usr/share/mios/mios.toml"
            config_path.parent.mkdir(parents=True)
            config_path.write_bytes((ROOT / "usr/share/mios/mios.toml").read_bytes())
            broken = source / asset["path"]
            broken.parent.mkdir(parents=True)
            broken.write_bytes(b"DEVLOOP-PLANTED-CORRUPTION")
            existing = target / CONFIG["binary"].lstrip("/")
            existing.parent.mkdir(parents=True)
            existing.write_bytes(b"PREVIOUS-BINARY")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                relay._install_native(source, target)
            self.assertEqual(existing.read_bytes(), b"PREVIOUS-BINARY")

    async def test_offline_installer_ships_the_unified_monitor_dependency_closure(self):
        # Use the real release/font archives and actual payload copies. Only
        # external provisioning (font-cache/venv/pip) is suppressed in this root.
        with tempfile.TemporaryDirectory() as directory, patch.object(relay.subprocess, "run"), patch.object(relay.shutil, "which", return_value=sys.executable):
            target = Path(directory)
            relay._install_native(ROOT, target)
            for relative in ("usr/libexec/mios/mios-mon.py", "usr/lib/mios/mios_agent_tui.py", "usr/lib/mios/mios_toml.py"):
                self.assertEqual((target / relative).read_bytes(), (ROOT / relative).read_bytes())
            module = target / "usr/lib/mios/mios_agent_tui.py"
            compile(module.read_text(), str(module), "exec")
            self.assertTrue(os.access(target / "usr/libexec/mios/mios-mon.py", os.X_OK))

    async def test_translate_frames_tool_positive_and_negative_controls(self):
        from mcp import Client, StdioServerParameters
        import mios_translate
        env = dict(os.environ, MIOS_AGENT_PIPE_URL="http://127.0.0.1:1",
                   MIOS_MCP_LIST_TIMEOUT="1", MIOS_MCP_TOOLS_CACHE=os.devnull)
        async with Client(StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)) as client:
            names = {t.name for t in (await client.list_tools()).tools}
            self.assertIn("translate_frames", names)
            self.assertIn("mios_tmux_nested_workflow", names)

            # Positive control: auto-detect AGY frames
            res = await client.call_tool("translate_frames", {
                "source": "auto",
                "frames": [
                    {"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": "POSITIVE-TRANSLATION"}},
                    {"event": "result", "result": {"status": "SUCCESS", "response": "COMPLETE"}}
                ],
                "evidence": {
                    "diff_bytes": 100, "positive": True, "negative": True, "tree_restored": True, "exit_code": 0
                }
            })
            self.assertFalse(res.model_dump(by_alias=True).get("isError"), res)
            data = payload(res)
            self.assertEqual(data["schema"], "loop.v1")
            self.assertEqual(data["events"][0]["text"], "POSITIVE-TRANSLATION")
            self.assertEqual(data["events"][1]["status"], "delivered")
            self.assertEqual(data["responses_items"][0]["type"], "message")

            # Positive control: Chat Completions streaming accumulation
            res = await client.call_tool("translate_frames", {
                "source": "chat_completions",
                "frames": [
                    {"object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "test_fn", "arguments": "{\"x\":"}}]}}]},
                    {"object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "42}"}}]}}]},
                    {"object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}
                ]
            })
            self.assertFalse(res.model_dump(by_alias=True).get("isError"), res)
            data = payload(res)
            self.assertEqual(data["events"][0]["arguments"], {"x": 42})
            self.assertEqual(data["events"][1]["status"], "unverified")

            # Negative control: credential field refusal
            bad_cred = await client.call_tool("translate_frames", {
                "source": "openai_chat",
                "frames": [{"object": "chat.completion", "choices": [{"message": {"role": "assistant", "api_key": "DEVLOOP-PLANTED-SECRET"}}]}]
            })
            self.assertTrue(bad_cred.model_dump(by_alias=True).get("isError"), bad_cred)
            self.assertIn("CREDENTIAL FIELD REFUSED: api_key", bad_cred.content[0].text)

            # Negative control: unknown source
            bad_source = await client.call_tool("translate_frames", {
                "source": "DEVLOOP-PLANTED-UNKNOWN-SOURCE",
                "frames": [{}]
            })
            self.assertTrue(bad_source.model_dump(by_alias=True).get("isError"), bad_source)
            self.assertIn("UNKNOWN SOURCE", bad_source.content[0].text)

            # Negative control: vacuous demotion
            vacuous = await client.call_tool("translate_frames", {
                "source": "openai_chat",
                "frames": [{"object": "chat.completion", "choices": [{"message": {"role": "assistant", "content": "done"}, "finish_reason": "stop"}]}],
                "evidence": {
                    "diff_bytes": 0, "positive": True, "negative": True, "tree_restored": True, "exit_code": 0
                }
            })
            self.assertFalse(vacuous.model_dump(by_alias=True).get("isError"), vacuous)
            self.assertEqual(payload(vacuous)["events"][1]["status"], "vacuous")

    async def test_nested_workflow_and_parallel_slots_isolation(self):
        from mcp import Client, StdioServerParameters
        with tempfile.TemporaryDirectory(prefix="mios-mock-agent-bin-") as mock_bin:
            env = self.mock_agent_commands(mock_bin)
            async with Client(StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)) as client:
                # Positive control: execute nested workflow in slot 1 and slot 2 in parallel
                results = await asyncio.gather(
                    client.call_tool("mios_tmux_nested_workflow", {"agent": "codex", "task": "--version", "slot": 1}),
                    client.call_tool("mios_tmux_nested_workflow", {"agent": "agy", "task": "--version", "slot": 2}),
                )
                for res in results:
                    self.assertFalse(res.model_dump(by_alias=True).get("isError"), res)
                    p = payload(res)
                    self.assertEqual(p["status"], "completed")
                    self.assertEqual(p["exitCode"], 0)
                    self.assertTrue(len(p["output"]) > 0)
                    self.assertTrue(p["receiptVerified"])
                    self.assertEqual(p["communication"]["status"], "not_requested")
                    self.assertFalse(p["communication"]["acknowledged"])
                    self.assertFalse(p["communication"]["replyReceived"])
                self.assertEqual(payload(results[0])["agent"], "codex")
                self.assertEqual(payload(results[0])["slot"], 1)
                self.assertEqual(payload(results[1])["agent"], "agy")
                self.assertEqual(payload(results[1])["slot"], 2)

                # Negative control: unknown agent rejected
                unknown = await client.call_tool("mios_tmux_nested_workflow", {"agent": "DEVLOOP-PLANTED-AGENT", "task": "--version"})
                self.assertTrue(unknown.model_dump(by_alias=True).get("isError"), unknown)
                self.assertIn("not in the SSOT CLI catalog", unknown.content[0].text)

                # Negative control: invalid slot number rejected
                bad_slot = await client.call_tool("mios_tmux_nested_workflow", {"agent": "codex", "task": "--version", "slot": 9999})
                self.assertTrue(bad_slot.model_dump(by_alias=True).get("isError"), bad_slot)
                self.assertIn("tmux slot must be an integer", bad_slot.content[0].text)

    async def test_nested_receipts_failures_and_fabricated_delivery(self):
        from mcp import Client, StdioServerParameters
        script = ("case \"$*\" in\n"
                  "  *PLANTED-EXIT*) printf 'DEVLOOP-PLANTED-EXIT'; exit 23;;\n"
                  "  *PLANTED-TIMEOUT*) printf 'DEVLOOP-PLANTED-TIMEOUT'; sleep 30;;\n"
                  "  *) printf '%s\\n' '{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"DEVLOOP-PLANTED-DELIVERED\"}}';;\n"
                  "esac\n")
        with tempfile.TemporaryDirectory(prefix="mios-nested-failure-bin-") as directory:
            env = self.mock_agent_commands(directory, script)
            async with Client(StdioServerParameters(command=sys.executable, args=[str(RELAY)], env=env)) as client:
                failed = await client.call_tool("mios_tmux_nested_workflow", {
                    "agent": "codex", "task": "DEVLOOP-PLANTED-EXIT", "slot": 6})
                self.assertTrue(failed.model_dump(by_alias=True).get("isError"))
                self.assertEqual(payload(failed)["exitCode"], 23)
                self.assertEqual(payload(failed)["status"], "failed")
                self.assertIn("DEVLOOP-PLANTED-EXIT", payload(failed)["output"])
                timed = await client.call_tool("mios_tmux_nested_workflow", {
                    "agent": "codex", "task": "DEVLOOP-PLANTED-TIMEOUT", "slot": 7, "timeoutSeconds": 1})
                self.assertTrue(timed.model_dump(by_alias=True).get("isError"))
                self.assertTrue(payload(timed)["timedOut"])
                self.assertEqual(payload(timed)["status"], "failed")
                slots = payload(await client.call_tool("mios_tmux_list_slots", {}))
                self.assertNotIn(7, [row["slot"] for row in slots])
                fabricated = await client.call_tool("mios_tmux_nested_workflow", {
                    "agent": "codex", "task": "bounded transport test", "slot": 8})
                self.assertFalse(fabricated.model_dump(by_alias=True).get("isError"))
                data = payload(fabricated)
                self.assertEqual(data["status"], "completed")
                self.assertEqual(data["communication"]["status"], "not_requested")
                self.assertFalse(data["communication"]["acknowledged"])
                statuses = [event.get("status") for event in data["translation"]["events"]]
                self.assertNotIn("delivered", statuses)
                self.assertIn("unverified", statuses)

    async def test_nested_busy_pane_is_refused_and_auto_reservation_is_distinct(self):
        with tempfile.TemporaryDirectory(prefix="mios-nested-busy-bin-") as directory:
            env = self.mock_agent_commands(directory)
            with patch.dict(os.environ, env):
                other = relay._TmuxBridge(CONFIG)
                try:
                    await other.start()
                    # The pattern matches printed output only, never the echoed command line.
                    busy = await other.call("mios_tmux_start_and_watch", {
                        "slot": 1, "command": "printf 'DEVLOOP-PLANTED-%s\\n' BUSY; sleep 30",
                        "pattern": "DEVLOOP-PLANTED-BUSY", "timeout": 5})
                    self.assertFalse(busy.model_dump(by_alias=True).get("isError"), busy)
                    with self.assertRaisesRegex(ValueError, "busy"):
                        await other.nested_workflow({"agent": "codex", "task": "--version", "slot": 1})
                    results = await asyncio.gather(
                        other.nested_workflow({"agent": "codex", "task": "--version"}),
                        other.nested_workflow({"agent": "agy", "task": "--version"}))
                    self.assertNotEqual(results[0]["slot"], results[1]["slot"])
                    self.assertNotIn(1, [row["slot"] for row in results])
                    self.assertTrue(all(row["status"] == "completed" for row in results))
                    state = payload(await other.call("mios_tmux_pane_state", {"slot": 1}))
                    self.assertNotEqual(state["foregroundCmd"], "bash")
                finally:
                    await other.close()

    async def test_nested_endpoint_is_resolved_without_ambient_endpoint(self):
        with patch.dict(os.environ, {}, clear=False):
            os.environ.pop("MIOS_AI_ENDPOINT", None)
            other = relay._TmuxBridge(CONFIG)
            try:
                await other.start()
                self.assertEqual(other.env["MIOS_AI_ENDPOINT"], relay.mios_toml.emit_exports()["MIOS_AI_ENDPOINT"])
                self.assertNotIn("${", other.env["MIOS_AI_ENDPOINT"])
                self.assertNotIn("MIOS_AI_KEY", other.env)
            finally:
                await other.close()

    async def test_nested_missing_or_fabricated_exit_receipt_is_failed(self):
        from mcp import types
        async def fake_receipt(*_args):
            data = {"status": "delivered", "exitCode": "0", "output": "DEVLOOP-PLANTED-FAKE-RECEIPT"}
            return types.CallToolResult(content=[types.TextContent(type="text", text=json.dumps(data))], structuredContent=data)
        with patch.object(self.bridge, "_call_locked", fake_receipt):
            data = await self.bridge.nested_workflow({"agent": "codex", "task": "--version", "slot": 9})
        self.assertEqual(data["status"], "failed")
        self.assertIsNone(data["exitCode"])
        self.assertFalse(data["receiptVerified"])
        self.assertFalse(data["communication"]["acknowledged"])
        self.assertIn("no verified process exit receipt", data["error"])

    def test_terminal_ansi_cleaning_and_receipt_extraction(self):
        import mios_translate
        raw_terminal = "\x1b[32m[PASS]\x1b[0m \x1b[1mCommand completed\x1b[0m\r\n{\"exitCode\": 0, \"output\": \"OK\"}\n"
        clean = mios_translate.strip_ansi(raw_terminal)
        self.assertNotIn("\x1b", clean)
        self.assertIn("[PASS] Command completed", clean)
        receipt = mios_translate.extract_embedded_receipt(raw_terminal)
        self.assertIsNotNone(receipt)
        self.assertEqual(receipt["exitCode"], 0)
        self.assertEqual(receipt["output"], "OK")

    async def test_upstream_v2_tools_and_direct_structured_content(self):
        result = await self.execute("printf 'DIRECT-STRUCTURED'")
        wire = result.model_dump(by_alias=True, exclude_none=True)
        self.assertIn("structuredContent", wire)
        self.assertEqual(wire["structuredContent"]["exitCode"], 0)
        self.assertIn("DIRECT-STRUCTURED", wire["structuredContent"]["output"])
        self.assertIn("duration_s", wire["structuredContent"])
        self.assertIsInstance(wire["structuredContent"]["duration_s"], (int, float))

        notif = await self.bridge.call("mios_tmux_notify", {"message": "TEST-NOTIFICATION"})
        self.assertFalse(notif.model_dump(by_alias=True).get("isError"))

        wtd = await self.bridge.call("mios_tmux_write_to_display", {"text": "HELLO-DISPLAY", "slot": 4})
        self.assertFalse(wtd.model_dump(by_alias=True).get("isError"))
        p_wtd = payload(wtd)
        self.assertEqual(p_wtd.get("slot"), 4)

        ss = await self.bridge.call("mios_tmux_screenshot_pane", {"slot": 4})
        self.assertFalse(ss.model_dump(by_alias=True).get("isError"))
        wire_ss = ss.model_dump(by_alias=True, exclude_none=True)
        self.assertIn("structuredContent", wire_ss)
        self.assertEqual(wire_ss["structuredContent"].get("slot"), 4)

        await self.bridge.call("mios_tmux_close_pane", {"slot": 4})

class TestPrivateDirectoryRemoval(unittest.IsolatedAsyncioTestCase):
    """The bridge's teardown waits out a pane shell that still writes into its HOME."""

    async def test_late_write_during_teardown_is_waited_out(self):
        base = tempfile.TemporaryDirectory()
        self.addCleanup(base.cleanup)
        home = tempfile.TemporaryDirectory(prefix="mios-tmux-", dir=base.name)
        real_cleanup, calls = home.cleanup, []
        def racing_cleanup():
            calls.append(1)
            if len(calls) < 3:
                Path(home.name, f"late-{len(calls)}").write_text("history")
                raise OSError(errno.ENOTEMPTY, "Directory not empty", home.name)
            real_cleanup()
        home.cleanup = racing_cleanup
        await relay._remove_private_directory(home)
        self.assertEqual(len(calls), 3)
        self.assertFalse(os.path.exists(home.name))

    async def test_other_errors_and_an_exhausted_budget_are_raised(self):
        class Refusing:
            def __init__(self, code):
                self.code, self.calls = code, 0
            def cleanup(self):
                self.calls += 1
                raise OSError(self.code, os.strerror(self.code))
        denied = Refusing(errno.EACCES)
        with self.assertRaises(PermissionError):
            await relay._remove_private_directory(denied)
        self.assertEqual(denied.calls, 1)
        refilling = Refusing(errno.ENOTEMPTY)
        with self.assertRaises(OSError) as raised:
            await relay._remove_private_directory(refilling, budget_seconds=0.2)
        self.assertEqual(raised.exception.errno, errno.ENOTEMPTY)
        self.assertGreater(refilling.calls, 1)


class TestAgentProjection(unittest.TestCase):
    def test_opencode_v2_banners_select_native_mcp_dialect(self):
        for version in ("opencode v2.5.1\n", "2.0.0", "opencode v2.6.0-beta.1"):
            self.assertTrue(relay._is_opencode_v2_banner(version), version)
        for version in ("1.19.6", "opencode v1.19.6", "error: expected v2.5.1", ""):
            self.assertFalse(relay._is_opencode_v2_banner(version), version)

    def test_client_projection_migrates_invalid_entries_and_preserves_user_config(self):
        with tempfile.TemporaryDirectory(prefix="mios-clients-proof-") as temporary:
            home = Path(temporary)
            endpoint = "http://127.0.0.1:1/v1"
            opencode = home / ".config/opencode/opencode.json"
            opencode.parent.mkdir(parents=True)
            opencode.write_text(json.dumps({"providers": {"local": {"name": "Local MiOS"}},
                "mcp": {"user-server": {"type": "local", "command": ["user-command"]}},
                "provider": {"user-provider": {"name": "Preserve user choice"}}}))
            codex = home / ".codex/config.toml"
            codex.parent.mkdir()
            codex.write_text('model_provider = "openai"\nbase_url = ' + json.dumps(endpoint)
                             + '\n\n[mcp_servers.user-server]\ncommand = "user-command"\n')
            # Clients reach the agent-pipe front door, which advertises the
            # gateway model (MIOS_AI_GATEWAY_MODEL, default ai.agent_model);
            # the inference backend's MIOS_AI_MODEL must never be projected.
            models = {"MIOS_AI_ENDPOINT": endpoint, "MIOS_AI_GATEWAY_MODEL": "projection-model",
                      "MIOS_AI_MODEL": "DEVLOOP-PLANTED-BACKEND-MODEL"}
            with patch.dict(os.environ, models):
                relay._project_agent_clients(home)
                first = {path: path.read_bytes() for path in home.rglob("*") if path.is_file()}
                relay._project_agent_clients(home)
            self.assertEqual(first, {path: path.read_bytes() for path in first})
            for content in first.values():
                self.assertNotIn(b"DEVLOOP-PLANTED-BACKEND-MODEL", content)
            oc = json.loads(opencode.read_text())
            self.assertNotIn("providers", oc)
            self.assertEqual(oc["provider"]["local"]["options"]["baseURL"], endpoint)
            self.assertEqual(oc["model"], "local/projection-model")
            self.assertIn("user-provider", oc["provider"])
            self.assertIn("user-server", oc["mcp"])
            cc = tomllib.loads(codex.read_text())
            self.assertNotIn("model_provider", cc)
            self.assertNotIn("model", cc)
            self.assertEqual(cc["model_providers"]["mios"]["base_url"], endpoint)
            self.assertEqual(cc["model_providers"]["mios"]["wire_api"], "responses")
            self.assertIn("user-server", cc["mcp_servers"])
            codex.write_text('model_provider = "user-provider"\nmodel = "user-model"\n')
            opencode.write_text(json.dumps({"model": "user-provider/user-model"}))
            with patch.dict(os.environ, models):
                relay._project_agent_clients(home)
            self.assertEqual(tomllib.loads(codex.read_text())["model_provider"], "user-provider")
            self.assertEqual(json.loads(opencode.read_text())["model"], "user-provider/user-model")

    def test_agent_cli_env_is_validated(self):
        """[agent_cli].tools env: UPPER_CASE names to strings, nothing else."""
        def cfg(env):
            row = {"name": "tool", "kind": "npm", "launch_template": "tool {task}"}
            if env is not None:
                row["env"] = env
            return {"agent_cli": {"enabled": True, "tools": [row]}}
        for good in (None, {}, {"DISABLE_AUTOUPDATER": "1"}):
            with patch.object(relay.mios_toml, "load_merged", return_value=cfg(good)):
                relay._agent_cli_config()
        for bad in ({"lower": "1"}, {"OK": 1}, ["DISABLE_AUTOUPDATER"], {"BAD-NAME": "1"}):
            with patch.object(relay.mios_toml, "load_merged", return_value=cfg(bad)):
                with self.assertRaises(ValueError):
                    relay._agent_cli_config()

    def test_vendor_ssot_disables_self_update_for_read_only_payload(self):
        vendor = tomllib.loads((Path(__file__).resolve().parents[3] / "share/mios/mios.toml").read_text())
        rows = {row["name"]: row for row in vendor["agent_cli"]["tools"]}
        for name in ("claude", "claude-cloud"):
            self.assertEqual(rows[name]["env"]["DISABLE_AUTOUPDATER"], "1")

    def test_head_orchestrator_brief_seeds_every_catalogued_head(self):
        """[mcp.tmux.workspace.head]: any CLI can be head; prompt_args seed the brief."""
        vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        head = vendor["mcp"]["tmux"]["workspace"]["head"]
        catalog = {row["name"] for row in vendor["agent_cli"]["tools"]}
        self.assertEqual(head["role"], "orchestrator")
        self.assertLessEqual(set(head["prompt_args"]), catalog)
        brief_path = ROOT / head["prompt_file"].lstrip("/")
        brief = brief_path.read_text(encoding="utf-8").strip()
        local = dict(head, prompt_file=str(brief_path))
        for name in sorted(catalog):
            args, env = relay._head_brief_args(name, local, [])
            self.assertEqual(env["MIOS_AGENT_ROLE"], "head")
            self.assertTrue(env["MIOS_HEAD_RELAY_ID"].startswith(head["relay_id_prefix"]))
            self.assertEqual(env["MIOS_HEAD_BRIEF_FILE"], str(brief_path))
            if name in head["prompt_args"]:
                self.assertIn(brief, args)
            else:
                self.assertEqual(args, [])
        # An explicit `mios agent NAME ARGS` is never rewritten.
        self.assertEqual(relay._head_brief_args("codex", local, ["--help"])[0], [])

    def test_claude_head_gets_brief_as_system_prompt_workers_do_not(self):
        """The Claude head's brief is a system prompt plus a kickoff turn; workers keep the plain task."""
        vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        workspace = vendor["mcp"]["tmux"]["workspace"]
        brief_path = ROOT / workspace["head"]["prompt_file"].lstrip("/")
        brief = brief_path.read_text(encoding="utf-8").strip()
        args, _ = relay._head_brief_args("claude", dict(workspace["head"], prompt_file=str(brief_path)), [])
        launch = workspace["head"]["launch_args"]["claude"]
        self.assertEqual(launch[:2], ["--model", "fable"])
        self.assertEqual(args[:len(launch)], launch)
        rest = args[len(launch):]
        self.assertEqual(rest[:2], ["--append-system-prompt", brief])
        self.assertEqual(len(rest), 3)
        self.assertNotIn("{prompt}", rest[2])
        # Launch args never leak into an explicit `mios agent claude ARGS` launch.
        self.assertEqual(relay._head_brief_args("claude", dict(workspace["head"], prompt_file=str(brief_path)), ["--help"])[0], [])
        with self.assertRaises(ValueError):
            relay._head_brief_args("claude", {"prompt_file": str(brief_path), "prompt_args": {"claude": ["{prompt}"]},
                                              "launch_args": {"claude": "--model x"}}, [])
        self.assertEqual(workspace["worker_prompt_args"]["claude"], ["{prompt}"])
        # Negative: without the worker override, a Claude worker would inherit the head flag.
        self.assertNotEqual(workspace["head"]["prompt_args"]["claude"], ["{prompt}"])

    def test_head_brief_missing_is_reported(self):
        import io, contextlib
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            args, env = relay._head_brief_args("claude", {"prompt_file": "/nonexistent/brief.md",
                                                          "prompt_args": {"claude": ["{prompt}"]}}, [])
        self.assertEqual(args, [])
        self.assertIn("head brief /nonexistent/brief.md unreadable", err.getvalue())

    def test_head_orchestrator_brief_rejects_bad_config(self):
        for bad in ({"prompt_file": "relative.md"},
                    {"prompt_file": "/x.md", "relay_id_prefix": "Bad Prefix"}):
            with self.assertRaises(ValueError):
                relay._head_brief_args("codex", bad, [])
        with self.assertRaises(ValueError):
            relay._head_brief_args("codex", {"prompt_file": __file__, "prompt_args": {"codex": "{prompt}"}}, [])
        # A missing brief file degrades to env only, never a crash.
        args, env = relay._head_brief_args("codex", {"prompt_file": "/nonexistent/brief.md",
                                                     "prompt_args": {"codex": ["{prompt}"]}}, [])
        self.assertEqual(args, [])
        self.assertEqual(env["MIOS_AGENT_ROLE"], "head")

    def test_head_orchestrator_brief_is_vendor_neutral(self):
        """Law 5: the shipped brief names no vendor agent products."""
        text = (ROOT / "usr/share/mios/ai/head-orchestrator.md").read_text(encoding="utf-8").lower()
        for vendor_name in ("claude", "codex", "gemini", "openai", "anthropic", "copilot", "antigravity"):
            self.assertNotIn(vendor_name, text)

    def test_head_brief_args_compatible_with_prepare_agent_launch_argv(self):
        """_head_brief_args stays intact while _prepare_agent_launch_argv extends head/slash launch."""
        vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        head = vendor["mcp"]["tmux"]["workspace"]["head"]
        brief_path = ROOT / head["prompt_file"].lstrip("/")
        brief = brief_path.read_text(encoding="utf-8").strip()
        local = dict(head, prompt_file=str(brief_path))
        tools = {row["name"]: row for row in vendor["agent_cli"]["tools"]}
        for name in ("agy", "claude", "codex", "gemini", "opencode", "copilot"):
            legacy_args, legacy_env = relay._head_brief_args(name, local, [])
            prep_args, prep_env = relay._prepare_agent_launch_argv(name, tools[name], [], local, is_head=True)
            self.assertEqual(prep_args, legacy_args)
            self.assertEqual(prep_env, legacy_env)
            self.assertEqual(relay._head_brief_args(name, local, ["--help"])[0], [])
            self.assertEqual(relay._prepare_agent_launch_argv(name, tools[name], ["--help"], local, is_head=True)[0], ["--help"])
        agy_rc, agy_env = relay._prepare_agent_launch_argv("agy", tools["agy"], ["--remote-control"], local, is_head=True)
        self.assertEqual(agy_env["MIOS_AGENT_ROLE"], "head")
        self.assertEqual(agy_rc, ["--remote-control", "-i", brief])
        agy_tw, _ = relay._prepare_agent_launch_argv("agy", tools["agy"], ["/teamwork Fix it"], local, is_head=True)
        self.assertEqual(agy_tw[0], "-i")
        self.assertTrue(agy_tw[1].startswith(f"/teamwork Fix it\n\n{brief}"))


class TestDesktopMcp(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="mios-desktop-proof-")
        self.socket = Path(self.directory.name) / relay.mios_toml.load_merged()["terminal"]["desktop"]["namespace"]
        self.session = relay.mios_toml.load_merged()["terminal"]["desktop"]["session"]
        self.head = self.tmux("new-session", "-d", "-s", self.session, "-x", "180", "-y", "48", "-P", "-F", "#{pane_id}", "/bin/bash --noprofile --norc")
        self.bridges = []

    def tmux(self, *args):
        return subprocess.check_output(["tmux", "-S", str(self.socket), "-f", os.devnull, *args], text=True, timeout=5).rstrip("\n")

    async def bridge(self, pane=None):
        bridge = relay._TmuxBridge(CONFIG)
        self.bridges.append(bridge)
        with patch.dict(os.environ, MIOS_TMUX_UI_SOCKET=str(self.socket), MIOS_TMUX_UI_PANE=pane or self.head):
            await bridge.start()
        return bridge

    async def admit(self, head, count=None):
        bridge = await self.bridge(head)
        self.assertEqual(bridge.visible_slots, {}, "opening a connection must not spawn idle workers")
        count = CONFIG["workspace"]["worker_panes"] if count is None else count
        self.assertLessEqual(count, CONFIG["max_slots"])
        for slot in range(1, count + 1):
            marker = f"ADMITTED-WORKSPACE-SLOT-{slot}"
            result = await bridge.call("mios_tmux_execute_command", {"slot": slot, "command": f"printf {marker}"})
            self.assertFalse(result.is_error, result)
            self.assertEqual(payload(result)["exitCode"], 0)
            self.assertIn(marker, payload(result)["output"])
        self.assertEqual(len(bridge.visible_slots), count)
        self.assertEqual(len({record["pane"] for record in bridge.visible_slots.values()}), count)
        return bridge

    async def asyncTearDown(self):
        for bridge in reversed(self.bridges):
            await bridge.close()
        self.tmux("kill-server")
        self.directory.cleanup()

    def test_workspace_slot_ordinals_do_not_follow_transport_ids(self):
        pick = relay._next_workspace_slot
        self.assertEqual(pick("", "%1", True), 2)
        self.assertEqual(pick("%9|%1|1\n%10|%2|2", "%1", True), 2)
        self.assertEqual(pick("", "%1", False), 1)
        occupied = "\n".join(f"%{n+200}|%1|{n}" for n in range(1, 151))
        self.assertEqual(pick(occupied, "%1", True), 151)

    async def test_live_desktop_twelve_workers_share_no_slot(self):
        """Real MCP transport, foreground worker shells, no provider or external network."""
        bridge = await self.bridge()
        count = 12
        self.assertGreaterEqual(CONFIG["max_slots"], count)
        ready = Path(self.directory.name) / "ready"
        ready.mkdir()
        # Separate concurrent command handling from startup of shell profiles.
        # All allocations still go through the real adapter and its ownership checks.
        for slot in range(1, count + 1):
            admitted = await bridge.call("mios_tmux_execute_command",
                                         {"slot": slot, "command": "printf ADMITTED"})
            self.assertFalse(admitted.is_error, (slot, admitted))
            self.assertIn("ADMITTED", payload(admitted)["output"])
        async def run(slot):
            marker = f"TWELVE-WORKER-{slot}"
            command = (f"touch {ready}/slot-{slot}; "
                       f"for i in $(seq 1 120); do "
                       f"test $(ls -1 {ready} | wc -l) -lt {count} || break; sleep .1; done; "
                       f"test $(ls -1 {ready} | wc -l) -eq {count} && printf %s {marker}")
            reply = await bridge.call("mios_tmux_execute_command",
                                      {"slot": slot, "command": command})
            self.assertFalse(reply.is_error, reply)
            result = payload(reply)
            self.assertEqual(result["exitCode"], 0, result)
            self.assertIn(marker, result["output"])
        results = await asyncio.wait_for(asyncio.gather(
            *(run(n) for n in range(1, count + 1)), return_exceptions=True), 75)
        failures = [(n, str(value)) for n, value in enumerate(results, 1) if isinstance(value, BaseException)]
        self.assertEqual(failures, [], (sorted(path.name for path in ready.iterdir()), failures))
        self.assertEqual(len(bridge.visible_slots), count)
        self.assertEqual(len({r["pane"] for r in bridge.visible_slots.values()}), count)

    async def test_live_desktop_nested_heads_have_separate_visible_slots(self):
        parent = await self.bridge()
        result = await parent.call("mios_tmux_execute_command", {"command": "printf DESKTOP-PARENT"})
        self.assertFalse(result.is_error, result)
        self.assertIn("DESKTOP-PARENT", payload(result)["output"])
        child_head = parent.visible_slots[1]["pane"]
        child = await self.bridge(child_head)
        nested = await child.call("mios_tmux_execute_command", {"command": "printf DESKTOP-NESTED"})
        self.assertFalse(nested.is_error, nested)
        self.assertIn("DESKTOP-NESTED", payload(nested)["output"])
        self.assertNotEqual(child.visible_slots[1]["pane"], child_head)
        self.assertEqual(len(self.tmux("list-panes", "-F", "#{pane_id}").splitlines()), 3)
        for owner in (parent, child):
            slots = payload(await owner.call("mios_tmux_list_slots", {}))
            self.assertEqual([row["slot"] for row in slots], [1])
            self.assertIs(slots[0]["isolated"], False)
        await child.close()
        self.assertEqual(len(self.tmux("list-panes", "-F", "#{pane_id}").splitlines()), 2)
        again = await parent.call("mios_tmux_execute_command", {"command": "printf PARENT-SURVIVED"})
        self.assertFalse(again.is_error, again)
        self.assertIn("PARENT-SURVIVED", payload(again)["output"])
        await parent.close()
        self.assertEqual(self.tmux("list-panes", "-F", "#{pane_id}"), self.head)

    async def test_desktop_timeout_and_close_never_reclaim_human_panes(self):
        user = self.tmux("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", self.head, "/bin/bash --noprofile --norc")
        bridge = await self.bridge()
        bad = await bridge.call("mios_tmux_execute_command", {"command": "printf DEVLOOP-PLANTED-DESKTOP-TIMEOUT; sleep 30", "timeoutSeconds": 1})
        self.assertTrue(bad.is_error, bad)
        self.assertTrue(payload(bad)["timedOut"])
        self.assertEqual(set(self.tmux("list-panes", "-F", "#{pane_id}").splitlines()), {self.head, user})
        await bridge.call("mios_tmux_close_pane", {"slot": "all"})
        self.assertEqual(set(self.tmux("list-panes", "-F", "#{pane_id}").splitlines()), {self.head, user})

    async def test_forged_desktop_binding_fails_closed(self):
        with self.assertRaisesRegex(ValueError, "binding"):
            relay._human_tmux_context(str(self.socket), "DEVLOOP-PLANTED-PANE")
        with self.assertRaises((subprocess.CalledProcessError, ValueError)):
            relay._human_tmux_context(str(self.socket), "%99999")
        alias = Path(self.directory.name) / "alias"
        alias.symlink_to(self.socket.parent, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "binding"):
            relay._human_tmux_context(str(alias / self.socket.name), self.head)
        self.assertEqual(self.tmux("list-panes", "-F", "#{pane_id}"), self.head)

    async def test_default_socket_uses_caller_pane_and_rejects_forged_witness(self):
        self.tmux("kill-server")
        self.socket = Path(self.directory.name) / 'default'
        self.session = 'operator-chosen-session'
        self.head = self.tmux("new-session", "-d", "-s", self.session, "-x", "180", "-y", "48", "-P", "-F", "#{pane_id}", "/bin/bash --noprofile --norc")
        daemon = self.tmux("display-message", "-p", "-t", self.head, "#{pid}")
        ambient = {"TMUX": f"{self.socket},{daemon},0", "TMUX_PANE": self.head}
        with patch.dict(os.environ, ambient):
            ui = relay._human_tmux_context(str(self.socket), self.head)
            self.assertEqual(ui['session'], self.session)
            # A different selected session cannot redirect the caller's workspace.
            self.tmux("new-session", "-d", "-s", "unrelated", "/bin/bash --noprofile --norc")
            bridge = await self.bridge()
            result = await bridge.call("mios_tmux_execute_command", {"command": "printf WITNESSED-DEFAULT-SLOT"})
            self.assertFalse(result.is_error, result)
            self.assertIn("WITNESSED-DEFAULT-SLOT", payload(result)["output"])
            self.assertEqual(bridge.visible['session'], self.session)
            self.assertEqual(len(self.tmux("list-panes", "-t", self.head, "-F", "#{pane_id}").splitlines()), 2)
            await bridge.close()
            workspace_head = self.workspace()
            with patch.dict(os.environ, {"TMUX_PANE": workspace_head}):
                workspace_bridge = await self.admit(workspace_head)
                self.assertEqual(len(workspace_bridge.visible_slots), 4)
                self.assertEqual(self.tmux("display-message", "-p", "-t", workspace_head, "#{session_name}"), self.session)
                result = await workspace_bridge.call("mios_tmux_execute_command", {"slot": 2, "command": "printf DEFAULT-WORKSPACE-RECEIPT"})
                self.assertEqual(payload(result)['exitCode'], 0)
                self.assertIn('DEFAULT-WORKSPACE-RECEIPT', payload(result)['output'])
        with patch.dict(os.environ, {**ambient, "TMUX": f"{self.socket},999999,0"}):
            with self.assertRaisesRegex(ValueError, 'native MiOS session'):
                relay._human_tmux_context(str(self.socket), self.head)
        with patch.dict(os.environ, {**ambient, "TMUX_PANE": "%99999"}):
            with self.assertRaisesRegex(ValueError, 'binding'):
                relay._human_tmux_context(str(self.socket), self.head)
        with patch.dict(os.environ, {"TMUX": "", "TMUX_PANE": ""}):
            with self.assertRaisesRegex(ValueError, 'binding'):
                relay._human_tmux_context(str(self.socket), self.head)

    def workspace(self):
        return relay._workspace_call("open", socket=str(self.socket),
            latch="mios-workspace-test-" + secrets.token_hex(8),
            command="/bin/bash --noprofile --norc",
            observer_command="exec /usr/bin/sleep infinity",
            adapter=f"{sys.executable} {RELAY}")["head"]

    async def test_workspace_keeps_the_explicit_directory_for_head_workers_and_observer(self):
        project = Path(self.directory.name) / 'project with spaces #{session_name}'
        project.mkdir()
        head = relay._workspace_call("open", socket=str(self.socket), directory=str(project),
            latch="mios-workspace-test-" + secrets.token_hex(8),
            command="/bin/bash --noprofile --norc", observer_command="exec /usr/bin/sleep infinity",
            adapter=f"{sys.executable} {RELAY}")["head"]
        bridge = await self.admit(head)
        window = self.tmux('display-message', '-p', '-t', head, '#{@mios-workspace-window}')
        roles = [self.tmux('display-message', '-p', '-t', window, '#{' + option + '}')
                 for option in ('@mios-workspace-observer', '@mios-workspace-resource', '@mios-workspace-anchor')]
        owned = {head, *roles, *(record["pane"] for record in bridge.visible_slots.values())}
        self.assertEqual(len(owned), 4 + CONFIG["workspace"]["worker_panes"])
        self.assertNotIn(self.head, owned)
        for pane in owned:
            self.assertRegex(pane, r'^%\d+$')
            self.assertEqual(self.tmux('display-message', '-p', '-t', pane, '#{pane_current_path}'), str(project))
        before = self.tmux('list-panes', '-a', '-F', '#{pane_id}')
        with self.assertRaisesRegex(RuntimeError, 'existing absolute path'):
            relay._workspace_call("open", socket=str(self.socket), directory=str(project / 'missing'),
                session='invalid-directory', latch='mios-workspace-invalid',
                command='sleep infinity', observer_command='sleep infinity', adapter='false')
        self.assertEqual(self.tmux('list-panes', '-a', '-F', '#{pane_id}'), before)

    async def test_workspace_opens_at_native_size_without_losing_head(self):
        self.tmux('kill-server')
        compact = Path(self.directory.name) / 'compact'
        compact.mkdir(mode=0o700)
        self.socket = compact / self.socket.name
        self.head = self.tmux('new-session', '-d', '-s', self.session, '-x', '80', '-y', '20',
                             '-P', '-F', '#{pane_id}', '/bin/bash --noprofile --norc')
        head = self.workspace()
        window = self.tmux('display-message', '-p', '-t', head, '#{window_id}')
        self.assertEqual(len(self.tmux('list-panes', '-t', window, '-F', '#{pane_id}').splitlines()), 2)
        self.assertEqual(self.tmux('display-message', '-p', '-t', head, '#{pane_current_command}'), 'bash')
        before = self.tmux('list-panes', '-a', '-F', '#{pane_id}\t#{pane_pid}')
        visible_windows = self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}').splitlines()
        self.assertEqual(len(visible_windows), 2, 'managed storage leaked into the human tab list')
        again = self.workspace()
        self.assertEqual(again, head)
        self.assertEqual(self.tmux('list-panes', '-a', '-F', '#{pane_id}\t#{pane_pid}'), before)
        bridge = await self.admit(head, count=1)
        focused = relay._workspace_call('focus', {'socket':str(self.socket), 'pane':head}, target='next')
        self.assertEqual(focused['active'], bridge.visible_slots[1]["pane"])
        self.assertNotEqual(focused['active'], head)
        self.assertNotEqual(self.tmux('display-message', '-p', '-t', head, '#{session_name}'), self.session)
        self.assertEqual(self.workspace(), head, 'a parked head must still be reused')
        self.assertEqual(self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}').splitlines(), visible_windows)

    async def test_workspace_resize_hook_uses_its_head_in_caller_socket(self):
        self.tmux('kill-server')
        self.socket = self.socket.with_name('default')
        self.head = self.tmux('new-session', '-d', '-s', self.session, '-x', '180', '-y', '48',
                             '-P', '-F', '#{pane_id}', '/bin/bash --noprofile --norc')
        witness = f"{self.socket},{self.tmux('display-message', '-p', '-t', self.head, '#{pid}')},0"
        with patch.dict(os.environ, TMUX=witness, TMUX_PANE=self.head):
            head = self.workspace()
        window = self.tmux('display-message', '-p', '-t', head, '#{window_id}')
        self.tmux('resize-window', '-t', window, '-x', '61', '-y', '70')
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            layout = self.tmux('display-message', '-p', '-t', window, '#{@mios-workspace-layout}')
            if layout == 'portrait':
                break
            await asyncio.sleep(0.05)
        self.assertEqual(layout, 'portrait', 'the actual resize hook failed to bind to its own head')
        self.assertEqual(len(self.tmux('list-panes', '-t', window, '-F', '#{pane_id}').splitlines()), 2)

    async def test_terminal_agents_action_reuses_embedded_monitor_from_parked_head(self):
        head = self.workspace()
        window = self.tmux('display-message', '-p', '-t', head, '#{@mios-workspace-window}')
        self.tmux('resize-window', '-t', window, '-x', '80', '-y', '19')
        relay._workspace_call('resize', {'socket':str(self.socket), 'pane':head})
        relay._workspace_call('focus', {'socket':str(self.socket), 'pane':head}, target='next')
        before = self.tmux('list-panes', '-a', '-F', '#{pane_id}:#{pane_pid}')
        windows = self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}')
        env = {**os.environ, 'TMUX':self.tmux('display-message', '-p', '-t', head, '#{socket_path},#{pid},#{session_id}'), 'TMUX_PANE':head}
        for action in ['agents', 'agents', 'ai']:
            subprocess.run(['bash', str(ROOT / 'usr/libexec/mios/mios-terminal'), '--action', action], env=env, check=True, timeout=15, capture_output=True, text=True)
            self.assertEqual(self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}'), windows)
            self.assertEqual(self.tmux('list-panes', '-a', '-F', '#{pane_id}:#{pane_pid}'), before)
        observer = self.tmux('display-message', '-p', '-t', window, '#{@mios-workspace-observer}')
        self.assertEqual(self.tmux('display-message', '-p', '-t', observer, '#{window_id}'), window)

    async def test_workspace_desktop_portrait_rotation_preserves_worker_processes(self):
        head = self.workspace()
        self.assertEqual(len(self.tmux("list-panes", "-t", head, "-F", "#{pane_id}").splitlines()), 4 if CONFIG["workspace"].get("empty_spawn_cell") else 3)
        bridge = await self.admit(head)
        before = self.tmux("list-panes", "-t", head, "-F", "#{pane_id}").splitlines()
        self.assertEqual(len(before), 3 + CONFIG["workspace"]["worker_panes"])
        self.assertNotIn(self.head, before, "the operator's original pane was adopted")
        self.assertEqual(len(bridge.visible_slots), 4)
        self.assertEqual(set(self.tmux("list-panes", "-t", head, "-F", "#{pane_id}").splitlines()), set(before))
        result = await bridge.call("mios_tmux_execute_command", {"slot": 2, "command": "printf WORKSPACE-REAL-SLOT"})
        self.assertEqual(payload(result)["exitCode"], 0, result)
        self.assertIn("WORKSPACE-REAL-SLOT", payload(result)["output"])
        pids = {r["pane"]: self.tmux("display-message", "-p", "-t", r["pane"], "#{pane_pid}") for r in bridge.visible_slots.values()}
        window = self.tmux("display-message", "-p", "-t", head, "#{window_id}")
        for width, height, expected in [(61, 70, "portrait"), (160, 48, "desktop"), (80, 19, "compact"), (46, 18, "compact"), (213, 55, "desktop")]:
            self.tmux("resize-window", "-t", window, "-x", str(width), "-y", str(height))
            receipt = relay._workspace_call("resize", {"socket":str(self.socket), "pane":head})
            self.assertEqual(receipt["layout"], expected)
            rows = [r.split("\t") for r in self.tmux("list-panes", "-t", window, "-F", "#{pane_id}\t#{pane_left}\t#{pane_top}\t#{pane_width}\t#{pane_height}").splitlines()]
            cells = {r[0]: list(map(int, r[1:])) for r in rows}
            self.assertEqual(len(rows), 2 if expected != "desktop" else 3 + CONFIG["workspace"]["worker_panes"])
            for left, top, columns, lines in cells.values():
                self.assertGreater(columns, 0)
                self.assertGreater(lines, 0)
                self.assertGreaterEqual(left, 0)
                self.assertGreaterEqual(top, 0)
                self.assertLessEqual(left + columns, width)
                self.assertLessEqual(top + lines, height)
            rectangles = list(cells.values())
            for i, (left, top, columns, lines) in enumerate(rectangles):
                for other_left, other_top, other_columns, other_lines in rectangles[i + 1:]:
                    self.assertTrue(left + columns <= other_left or other_left + other_columns <= left
                                    or top + lines <= other_top or other_top + other_lines <= top)
            if expected != "desktop":
                active, observer = receipt['active'], receipt["observer"]
                # The current SSOT slim monitor stacks above the active agent in
                # both compact and portrait views; hidden workers keep their PIDs.
                self.assertEqual(cells[observer][0:2], [0, 0])
                self.assertEqual(cells[active][0], 0)
                self.assertGreater(cells[active][1], cells[observer][3])
                self.assertEqual(cells[active][2], width)
                self.assertEqual(cells[observer][2], width)
                self.assertEqual(cells[active][3] + cells[observer][3] + 1, height)
                self.assertLess(cells[observer][3], cells[active][3])
                self.assertGreaterEqual(cells[active][3], min(CONFIG["workspace"]["minimum_head_rows"], height - 4))
                hidden = await bridge.call('mios_tmux_execute_command', {'slot': 2, 'command': 'printf COMPACT-SLOT-RECEIPT'})
                self.assertFalse(hidden.is_error, hidden)
                self.assertEqual(payload(hidden)['exitCode'], 0)
                self.assertIn('COMPACT-SLOT-RECEIPT', payload(hidden)['output'])
                self.assertEqual(len(self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}').splitlines()), 2)
                self.assertEqual(len(payload(await bridge.call('mios_tmux_list_slots', {}))), 4)
                focused = relay._workspace_call('focus', {'socket':str(self.socket), 'pane':head}, target='next')
                self.assertNotEqual(focused['active'], receipt['active'])
                self.assertEqual(self.tmux('display-message', '-p', '-t', focused['active'], '#{window_id}'), window)
                self.assertEqual(len(self.tmux('list-panes', '-t', window, '-F', '#{pane_id}').splitlines()), 2)
                visible = await bridge.call('mios_tmux_execute_command', {'slot': 1, 'command': 'printf VISIBLE-COMPACT-RECEIPT'})
                self.assertFalse(visible.is_error, visible)
                with self.assertRaisesRegex(RuntimeError, 'not a member'):
                    relay._workspace_call('focus', {'socket':str(self.socket), 'pane':head}, target=self.head)
            else:
                top = int(CONFIG["workspace"]["desktop_border_status"] == "top")
                self.assertEqual(cells[head][0:2], [0, top])
                self.assertEqual(cells[receipt["resource"]][0], cells[head][0])
                left_roles = CONFIG["workspace"]["layout"]["left_roles"]
                above, below = (head, receipt["resource"]) if left_roles[0] == "chat" else (receipt["resource"], head)
                self.assertGreater(cells[below][1], cells[above][1] + cells[above][3])
                self.assertGreater(cells[receipt["observer"]][0], cells[head][0] + cells[head][2])
                for worker in pids:
                    self.assertGreater(cells[worker][0], cells[head][0] + cells[head][2])
                    self.assertGreater(cells[worker][1], cells[receipt["observer"]][1] + cells[receipt["observer"]][3])
                self.assertEqual(len(self.tmux('list-windows', '-t', self.session, '-F', '#{window_id}').splitlines()), 2)
            for pane, pid in pids.items():
                self.assertEqual(self.tmux("display-message", "-p", "-t", pane, "#{pane_pid}"), pid)
        dynamic_panes = {r["pane"] for r in bridge.visible_slots.values() if r.get("dynamic")}
        await bridge.close()
        remaining = self.tmux("list-panes", "-a", "-F", "#{pane_id}").splitlines()
        self.assertTrue(dynamic_panes.isdisjoint(remaining), "closed dynamic workers must not become idle reservations")
        self.assertEqual(len(self.tmux("list-panes", "-t", head, "-F", "#{pane_id}").splitlines()),
                         4 if CONFIG["workspace"].get("empty_spawn_cell") else 3)
        self.assertEqual(self.tmux("display-message", "-p", "-t", self.head, "#{pane_id}"), self.head)

    async def legacy_reservation(self, head):
        bridge = await self.admit(head, count=1)
        pane = bridge.visible_slots[1]["pane"]
        released = relay._workspace_call("release", bridge.visible, slot=1, owner=bridge.owner_id, pane=pane)
        self.assertTrue(released["managed"])
        self.assertEqual(released["pane"], pane)
        for _ in range(60):
            if self.tmux("display-message", "-p", "-t", pane, "#{pane_current_command}") == "sleep":
                return pane
            await asyncio.sleep(.05)
        self.fail("native release did not establish a sleeping reservation")

    async def test_workspace_claims_a_valid_legacy_reservation(self):
        head = self.workspace()
        blank = await self.legacy_reservation(head)
        bridge = await self.bridge(head)
        result = await bridge.call("mios_tmux_execute_command", {"slot": 1, "command": "printf VALID-RESERVATION-RECEIPT"})
        self.assertFalse(result.is_error, result)
        self.assertEqual(payload(result)["exitCode"], 0)
        self.assertIn("VALID-RESERVATION-RECEIPT", payload(result)["output"])
        self.assertEqual(bridge.visible_slots[1]["pane"], blank)

    async def test_workspace_refuses_changed_blank_reservation(self):
        head = self.workspace()
        blank = await self.legacy_reservation(head)
        self.tmux("respawn-pane", "-k", "-t", blank, "/bin/bash --noprofile --norc")
        pid = self.tmux("display-message", "-p", "-t", blank, "#{pane_pid}")
        bridge = await self.bridge(head)
        result = await bridge.call("mios_tmux_execute_command", {"slot": 1, "command": "printf FORGED-RESERVATION-COMMAND"})
        self.assertTrue(result.is_error, result)
        self.assertIn("reservation witness changed", "\n".join(block.text for block in result.content if block.type == "text"))
        self.assertEqual(self.tmux("display-message", "-p", "-t", blank, "#{pane_pid}"), pid)
        self.assertEqual(self.tmux("display-message", "-p", "-t", blank, "#{pane_current_command}"), "bash")
        self.assertNotIn("FORGED-RESERVATION-COMMAND", self.tmux("capture-pane", "-p", "-t", blank))
        await bridge.close()
        self.assertEqual(self.tmux("display-message", "-p", "-t", blank, "#{pane_pid}"), pid)

    async def test_workspace_rejects_a_replaced_helper_process_without_reclaiming_it(self):
        head = self.workspace()
        bridge = await self.admit(head, count=1)
        pane = bridge.visible_slots[1]["pane"]
        original = self.tmux("display-message", "-p", "-t", pane, "#{pane_pid}")
        self.tmux("respawn-pane", "-k", "-t", pane, "/bin/bash --noprofile --norc")
        replacement = self.tmux("display-message", "-p", "-t", pane, "#{pane_pid}")
        self.assertNotEqual(original, replacement)
        result = await bridge.call("mios_tmux_execute_command", {"slot": 1, "command": "printf REPLACED-PROCESS-COMMAND"})
        self.assertTrue(result.is_error, result)
        self.assertIn("process witness changed", "\n".join(block.text for block in result.content if block.type == "text"))
        self.assertEqual(payload(await bridge.call("mios_tmux_list_slots", {})), [])
        self.assertNotIn("REPLACED-PROCESS-COMMAND", self.tmux("capture-pane", "-p", "-t", pane))
        await bridge.close()
        self.assertEqual(self.tmux("display-message", "-p", "-t", pane, "#{pane_pid}"), replacement)
        self.assertEqual(self.tmux("display-message", "-p", "-t", pane, "#{pane_current_command}"), "bash")

    async def test_chooser_reads_terminal_input_and_redraws_without_launching_unavailable_client(self):
        data = relay.mios_toml.load_merged()
        menu = {"workspace":data["mcp"]["tmux"]["workspace"], "colors":relay.mios_toml.colors(data),
                "agents":[{"name":f"client{i}","installed":False,"mcp":True} for i in range(1,8)]}
        config = Path(self.directory.name) / "menu.json"
        config.write_text(json.dumps(menu))
        self.tmux("set-option", "-w", "-t", self.head, "remain-on-exit", "on")
        self.tmux("respawn-pane", "-k", "-t", self.head,
                  f"{relay.shlex.quote(data['mcp']['agents']['binary'])} --workspace-menu < {relay.shlex.quote(str(config))}")
        async def screen_with(needle):
            for _ in range(80):
                screen = self.tmux("capture-pane", "-p", "-t", self.head)
                if needle in screen:
                    return screen
                await asyncio.sleep(.05)
            self.fail(f"chooser did not render {needle!r}: {screen}")
        self.assertIn("Choose a head CLI", await screen_with("Client>"))
        pid = self.tmux("display-message", "-p", "-t", self.head, "#{pane_pid}")
        self.tmux("send-keys", "-t", self.head, "client1", "Enter")
        await screen_with("Choose an installed client")
        self.assertEqual(self.tmux("display-message", "-p", "-t", self.head, "#{pane_pid}"), pid)
        self.tmux("resize-window", "-t", self.head, "-x", "80", "-y", "8")
        screen = await screen_with("f: compact/auto")
        self.assertIn("Choose a head CLI", screen)
        self.assertIn("client1", screen)
        self.tmux("send-keys", "-t", self.head, "n", "Enter")
        await screen_with("client4")
        self.tmux("send-keys", "-t", self.head, "n", "Enter")
        await screen_with("client7")
        self.tmux("send-keys", "-t", self.head, "q", "Enter")
        for _ in range(80):
            if self.tmux("display-message", "-p", "-t", self.head, "#{pane_dead}") == "1":
                break
            await asyncio.sleep(.05)
        self.assertEqual(self.tmux("display-message", "-p", "-t", self.head, "#{pane_dead_status}"), "0")


if __name__ == "__main__":
    if "--negative-keybindings" in sys.argv:
        data = relay.mios_toml.load_merged()["keybindings"]
        data["actions"][1]["key"] = data["actions"][0]["key"]
        with tempfile.NamedTemporaryFile(mode="w") as source:
            json.dump({"keybindings":data},source)
            source.flush()
            result = subprocess.run(["/usr/libexec/mios/mios-unit-gen","keybindings","--from-json",source.name,"--emit-json"],capture_output=True,text=True)
        print("DEVLOOP-PLANTED-KEYBIND", result.stderr)
        sys.exit(result.returncode)
    if "--negative-receipt" in sys.argv:
        async def negative():
            bridge = relay._TmuxBridge(CONFIG)
            try:
                result = await bridge.call("mios_tmux_execute_command", {
                    "command": "printf DEVLOOP-PLANTED-EXIT; (exit 23)"})
                print(payload(result)["output"])
                return payload(result)["exitCode"] if result.model_dump(by_alias=True).get("isError") else 0
            finally:
                await bridge.close()
        sys.exit(asyncio.run(negative()))
    unittest.main(verbosity=2)
