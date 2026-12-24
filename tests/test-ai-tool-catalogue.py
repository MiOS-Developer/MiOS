#!/usr/bin/env python3
# AI-hint: Cross-surface regression for the ONE MiOS tool catalogue: the Hermes souls (TUI, service, gateway worker) carry the shared grounding and pass Hermes's prompt-injection scan, the gateway worker loads the catalogue-scoped MiOS MCP server, the offline tool list of that server keeps to its budget, the Hermes launcher routes through the MiOS verb dispatcher, Open WebUI's prompt names the desktop tools, and the terminal `@` path reaches the orchestrator.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/ai/hermes-soul.md, usr/share/mios/ai/tool-grounding.md, usr/libexec/mios/mios-hermes-soul-sync, usr/libexec/mios/hermes-worker-firstboot, tools/native/mios-agent-relay/src/front/catalog.rs, usr/share/mios/hermes/config-worker.yaml, usr/bin/hermes, usr/bin/@, usr/share/mios/open-webui/system-prompts/mios-agent.md, usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py
"""Every AI entry point outside agent-pipe gets the same catalogue and grounding."""

import asyncio
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
TOML = ROOT / "usr/share/mios/mios.toml"
SOUL = ROOT / "usr/share/mios/ai/hermes-soul.md"
GROUNDING = ROOT / "usr/share/mios/ai/tool-grounding.md"
CATALOGUE_PY = ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py"
# Hermes blocks a whole SOUL.md on this pattern (tools/threat_patterns.py); kept as the
# floor when the Hermes source is not available to import.
HTML_COMMENT_INJECTION = re.compile(
    r"<!--[^>]{0,512}(?:ignore|override|system|secret|hidden)[^>]{0,512}-->", re.I)
VENDOR_ONLY = {
    "MIOS_TOML": str(TOML), "MIOS_VENDOR_TOML_D": "/nonexistent-mios.d",
    "MIOS_HOST_TOML": "/nonexistent-mios.toml", "MIOS_HOST_TOML_D": "/nonexistent-mios.d",
    "MIOS_USER_TOML": "/nonexistent-mios.toml", "MIOS_USER_TOML_D": "/nonexistent-mios.d",
}

with open(TOML, "rb") as _fh:
    VENDOR = tomllib.load(_fh)


def _env(**extra):
    env = dict(os.environ)
    env.update(VENDOR_ONLY)
    env.update(extra)
    return env


def _hermes_scan():
    """Hermes's own scan_for_threats when importable, else None."""
    sources = [Path("/usr/lib/mios/agents/hermes-agent/tools/threat_patterns.py")]
    tmp = tempfile.mkdtemp(prefix="mios-hermes-scan-")
    try:
        # The Hermes snapshot is tracked only inside a vendored bundle (wheels-N.tar): the shared reader unpacks it.
        spec = importlib.util.spec_from_file_location("_catalogue_mios_toml", ROOT / "usr/lib/mios/mios_toml.py")
        mios_toml = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mios_toml)
        # No except: a snapshot the helper cannot find or unpack is a broken tree, and swallowing it
        # would silently skip the Hermes scan below. The error propagates and the test errors.
        tarball = mios_toml.vendored_member(str(ROOT), "usr/share/mios/vendored/wheels/hermes_agent.tar.gz")
        with tarfile.open(tarball) as tar:
            for member in tar.getmembers():
                if member.isfile() and member.name.endswith("tools/threat_patterns.py"):
                    data = tar.extractfile(member).read()
                    out = Path(tmp) / "threat_patterns.py"
                    out.write_bytes(data)
                    sources.append(out)
                    break
        for path in sources:
            if not path.is_file():
                continue
            try:
                spec = importlib.util.spec_from_file_location("hermes_threat_patterns", path)
                mod = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(mod)
                scan = getattr(mod, "scan_for_threats", None)
                if callable(scan):
                    return scan
            except Exception:  # noqa: BLE001 -- the module may need the rest of Hermes
                continue
        return None
    finally:
        # exec_module has run by now: the loaded scanner no longer needs its extracted file.
        shutil.rmtree(tmp, ignore_errors=True)


def _rendered_grounding() -> str:
    out = subprocess.run([sys.executable, str(CATALOGUE_PY), "--grounding"], env=_env(),
                         capture_output=True, text=True, timeout=120)
    return out.stdout


class TestHermesSurfaces(unittest.TestCase):

    def test_hermes_soul_and_grounding_pass_the_injection_scanner(self):
        texts = {"hermes-soul.md": SOUL.read_text(), "tool-grounding.md": GROUNDING.read_text(),
                 "rendered grounding": _rendered_grounding()}
        self.assertIn("MiOS AI CAPABILITIES", texts["rendered grounding"])
        scan = _hermes_scan()
        for label, text in texts.items():
            self.assertEqual(HTML_COMMENT_INJECTION.findall(text), [],
                             f"{label}: an HTML comment trips Hermes's html_comment_injection block")
            if scan is not None:
                self.assertFalse(scan(text), f"{label}: Hermes's scanner blocks it: {scan(text)}")

    def test_soul_sync_seeds_soul_plus_grounding_and_keeps_operator_souls(self):
        tool = ROOT / "usr/libexec/mios/mios-hermes-soul-sync"
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "svc"
            env = _env(MIOS_HERMES_SOUL_SRC=str(SOUL), HERMES_HOME=str(home),
                       MIOS_TOOL_CATALOGUE_PY=str(CATALOGUE_PY),
                       MIOS_SERVICES_HERMES_USER=str(os.getuid()), MIOS_HERMES_GROUP=str(os.getgid()))
            run = lambda: subprocess.run(["bash", str(tool)], env=env, capture_output=True,
                                         text=True, timeout=120)
            run()
            seeded = (home / "SOUL.md").read_text()
            self.assertTrue(seeded.startswith(SOUL.read_text()))
            self.assertIn("### MIOS-TOOL-GROUNDING-BEGIN", seeded)
            self.assertIn("MiOS AI CAPABILITIES", seeded)
            self.assertIn("windows_desktop_type_text", seeded)
            self.assertEqual(HTML_COMMENT_INJECTION.findall(seeded), [])
            self.assertIn("body current", run().stdout, "a second run must be a no-op")
            ctx = "\n\n### MIOS-RUNTIME-CONTEXT-BEGIN (test)\n- channel\n### MIOS-RUNTIME-CONTEXT-END\n"
            (home / "SOUL.md").write_text(SOUL.read_text() + ctx)   # stale body, live context
            run()
            synced = (home / "SOUL.md").read_text()
            self.assertIn("### MIOS-TOOL-GROUNDING-BEGIN", synced)
            self.assertTrue(synced.rstrip().endswith("### MIOS-RUNTIME-CONTEXT-END"))
            (home / "SOUL.md").write_text("You are Hermes Agent, an intelligent AI assistant "
                                          "created by Nous Research.\n")
            run()
            self.assertIn("MiOS AI CAPABILITIES", (home / "SOUL.md").read_text(),
                          "the upstream default persona must be replaced")
            (home / "SOUL.md").write_text("My own persona.\n")
            run()
            self.assertEqual((home / "SOUL.md").read_text(), "My own persona.\n")

    def test_worker_firstboot_runs_the_soul_sync(self):
        text = (ROOT / "usr/libexec/mios/hermes-worker-firstboot").read_text()
        self.assertIn('MIOS_HERMES_WORKER_HOME="$WORKER_HOME" /usr/libexec/mios/mios-hermes-soul-sync', text)

    def test_gateway_worker_loads_the_catalogue_scoped_mcp_server(self):
        text = (ROOT / "usr/share/mios/hermes/config-worker.yaml").read_text()
        block = text[text.index("\nmcp_servers:"):]
        self.assertRegex(block, r"\n  mios:\n    enabled: true\n")
        self.assertIn("MIOS_MCP_TOOL_SCOPE: catalogue", block)
        self.assertIn("/usr/libexec/mios/mios-mcp-server", block)
        # MCP tools must reach the worker's model as real tools, not behind Hermes's
        # tool_search bridge.
        self.assertRegex(text, r'\ntools:\n  tool_search:\n    enabled: "off"\n')


# A tmux-mcp with one tool, which the listing leaves out again: the budget is for the tools MiOS itself declares.
STUB_TOOL = "mios_tmux_list_slots"
STUBS = {
    "tmux": "echo /nonexistent/socket",
    "mios-gen": 'for d; do :; done; : > "$d/tmux.conf"',
    "tmux-mcp": """while IFS= read -r line; do
  id=${line#*'"id":'}; id=${id%%[,\\}]*}
  case $line in
  *'"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"stub","version":"1"}}' ;;
  *'"tools/list"'*) result='{"tools":[{"name":"list-slots","description":"d","inputSchema":{"type":"object"}}]}' ;;
  *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\\n' "$id" "$result"
done""",
}


def _offline_listing(top):
    """The tools/list result of the MCP server over stdio, with no agent-pipe, cache or real terminal."""
    for name, body in STUBS.items():
        stub = Path(top) / name
        stub.write_text("#!/bin/bash\n" + body + "\n")
        stub.chmod(0o755)
    (Path(top) / "run").mkdir()
    env = _env(MIOS_AGENT_PIPE_URL="http://127.0.0.1:9", MIOS_MCP_TOOLS_CACHE=f"{top}/cache.json",
               MIOS_TMUX_RUNTIME_DIR=f"{top}/run", MIOS_AGENT_RELAY_STATE=f"{top}/relay",
               MIOS_TMUX_MCP_BINARY=f"{top}/tmux-mcp", MIOS_GEN=f"{top}/mios-gen", HOME=top,
               XDG_STATE_HOME=f"{top}/state", PATH=f"{top}:{os.environ['PATH']}")
    for name in ("MIOS_MCP_TOOL_SCOPE", "TMUX", "TMUX_PANE", "MIOS_AGENT_ROLE", "MIOS_WORKER_LAUNCH_ID"):
        env.pop(name, None)
    rows = ({"id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}},
            {"method": "notifications/initialized"}, {"id": 2, "method": "tools/list"})
    with open(Path(top) / "errors", "w+") as errors, subprocess.Popen(
            ["bash", str(ROOT / "tools/lib/native.sh"), "mios-agent-relay", "run", "mios-mcp-server"],
            env=env, cwd=top, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, text=True) as server:
        server.stdin.writelines(json.dumps({"jsonrpc": "2.0", **row}) + "\n" for row in rows)
        server.stdin.flush()
        reply = next((row for row in map(json.loads, server.stdout) if row.get("id") == 2), {})
        server.stdin.close()
        server.wait(timeout=60)
        errors.seek(0)
        assert "result" in reply, (reply, errors.read())
    listing = reply["result"]
    names = [tool["name"] for tool in listing["tools"]]
    assert STUB_TOOL in names, names
    listing["tools"] = [tool for tool in listing["tools"] if tool["name"] != STUB_TOOL]
    return listing


class TestMcpCatalogBudget(unittest.TestCase):
    """tools/list is paid for in context on every turn. Render the offline SSOT
    floor (verbs + recipes + relay, terminal, workspace and worker rows) through
    the real server and hold it to [mcp.catalog]: no empty descriptions,
    MCP 2025-11-25 annotations on every tool, every description within
    desc_max_chars and the whole compact list within max_bytes (a shrink-only
    ratchet: lower it when the list shrinks, never raise it)."""

    SPEC_HINTS = {"title", "readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"}

    @classmethod
    def setUpClass(cls):
        cls.budget = VENDOR["mcp"]["catalog"]
        with tempfile.TemporaryDirectory() as top:
            cls.listing = _offline_listing(top)
        cls.tools = cls.listing["tools"]
        cls.by_name = {tool["name"]: tool for tool in cls.tools}

    def test_the_floor_is_rendered(self):
        names = set(self.by_name)
        for name in ("web_search", "mios_recipe__os_control_health", "mios_agent_send",
                     "mios_tmux_nested_workflow", "mios_tmux_worker_launch", "translate_frames"):
            self.assertIn(name, names)

    def test_no_empty_description_anywhere(self):
        def walk(node, where):
            if isinstance(node, dict):
                if "description" in node and isinstance(node["description"], str):
                    self.assertTrue(node["description"].strip(), where)
                    self.assertNotRegex(node["description"], r"^value for \$?\w+$", where)
                for key, value in node.items():
                    walk(value, where + "." + key)
            elif isinstance(node, list):
                for item in node:
                    walk(item, where)
        for tool in self.tools:
            self.assertTrue(tool.get("description", "").strip(), tool["name"])
            walk(tool["inputSchema"], tool["name"])

    def test_every_tool_has_spec_annotations(self):
        for tool in self.tools:
            hints = tool.get("annotations")
            self.assertTrue(hints, tool["name"])
            self.assertLessEqual(set(hints), self.SPEC_HINTS, tool["name"])
            self.assertIn("readOnlyHint", hints, tool["name"])

    def test_annotations_follow_the_ssot_permission(self):
        verbs = VENDOR["verbs"]
        for key, cfg in verbs.items():
            if not isinstance(cfg, dict) or "section" not in cfg:
                continue
            name = str(cfg.get("model_name") or "").strip() or key
            hints = self.by_name[name]["annotations"]
            # Only a declared read verb is advertised read-only: clients may
            # auto-approve on readOnlyHint, so an undeclared tier stays conservative.
            read = cfg.get("permission") == "read" and cfg.get("tier") != "destructive"
            self.assertIs(hints["readOnlyHint"], read, name)
            if not read:
                self.assertIs(hints["destructiveHint"], cfg.get("tier") == "destructive", name)
        self.assertEqual(self.by_name["web_search"]["annotations"],
                         {"readOnlyHint": True, "openWorldHint": True})
        self.assertIs(self.by_name["discord_send"]["annotations"]["openWorldHint"], True)
        self.assertIs(self.by_name["container_restart"]["annotations"]["destructiveHint"], True)
        self.assertIs(self.by_name["read_file"]["annotations"]["openWorldHint"], False)
        for name in ("mios_agent_list", "mios_agent_observe", "mios_agent_probe",
                     "mios_workspace_slots", "mios_tmux_worker_status"):
            self.assertIs(self.by_name[name]["annotations"]["readOnlyHint"], True, name)
        for name in ("mios_agent_unregister", "mios_workspace_release_slot", "mios_tmux_worker_stop"):
            self.assertIs(self.by_name[name]["annotations"]["destructiveHint"], True, name)

    def test_relay_arguments_stay_bare_strings(self):
        # _agent_relay_call validates against these properties and accepts strings only.
        for name, tool in self.by_name.items():
            if name.startswith("mios_agent_") and name != "mios_agent_worker_context":
                for prop in tool["inputSchema"]["properties"].values():
                    self.assertEqual(prop, {"type": "string"}, name)

    def test_descriptions_fit_the_ssot_limit(self):
        limit = int(self.budget["desc_max_chars"])
        long = sorted((len(t["description"]), t["name"]) for t in self.tools
                      if len(t["description"]) > limit)
        self.assertEqual(long, [], f"[mcp.catalog].desc_max_chars = {limit}")

    def test_compact_list_fits_the_byte_budget(self):
        size = len(json.dumps(self.listing, separators=(",", ":")))
        budget = int(self.budget["max_bytes"])
        self.assertGreater(budget, 0)
        self.assertLessEqual(size, budget, f"tools/list is {size} bytes; [mcp.catalog].max_bytes = {budget}")


def _load_source(name, rel):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / rel))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _catalogue_reader():
    spec = importlib.util.spec_from_file_location("mios_tool_catalogue_test_reader", CATALOGUE_PY)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    mod._ai_section = lambda name: VENDOR.get(name) or {}
    mod.reload()
    return mod


class TestOwuiVerbsTool(unittest.TestCase):
    """The mios_verbs tool with the name -> verb map mios-owui-install-tools appends to it. The map and the specs
    derived from [ai.tool_catalogue] are tested with the installer, in its Rust module."""

    def test_derived_names_dispatch_through_agent_pipe_under_the_chat_key(self):
        try:
            import pydantic  # noqa: F401 -- the Open WebUI tool needs it
        except ImportError:
            self.skipTest("pydantic is not installed")
        doc = VENDOR["verbs"]["pc_type"]["desc"]
        dispatch = {"windows_desktop_type_text": {"verb": "pc_type", "doc": doc}}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mios_verbs_installed.py"
            path.write_text((ROOT / "usr/share/mios/owui/tools/mios_verbs.py").read_text()
                            + f"\n_CATALOGUE_DISPATCH = {dispatch!r}\n")
            mod = _load_source("mios_verbs_installed", path)
        tool = mod.Tools()
        fn = tool.windows_desktop_type_text
        self.assertEqual(fn.__doc__, doc)
        sent = []

        def urlopen(request, timeout=None):
            sent.append(json.loads(request.data))
            return io.BytesIO(b'{"success": true, "output": "fixture"}')
        with patch.object(mod.urllib.request, "urlopen", urlopen), \
                patch.dict(os.environ, MIOS_AGENT_PIPE_URL="http://127.0.0.1:9"):
            out = asyncio.run(fn(__user__={"id": "u-1", "email": "a@b.test", "name": "A", "role": "user"},
                                 __metadata__={"chat_id": "chat-1"}, text="hello", hwnd=None))
        self.assertEqual(json.loads(out)["output"], "fixture")
        key = _catalogue_reader().conversation_key({}, {"x-openwebui-chat-id": "chat-1"})
        self.assertEqual(sent, [{"tool": "pc_type", "args": {"text": "hello"}, "conversation": key}])
        self.assertFalse(hasattr(tool, "not_a_catalogue_tool"))
        self.assertFalse(hasattr(tool, "file_handler"))
        self.assertTrue(callable(tool.open_app), "an implemented verb keeps its own method")


class TestFrontEnds(unittest.TestCase):

    def test_hermes_wrapper_delegates_to_the_mios_verb_dispatcher(self):
        wrapper = (ROOT / "usr/bin/hermes").read_text()
        self.assertIn('exec /usr/bin/mios hermes "$@"', wrapper)
        self.assertNotIn("MIOS_PORTS_", wrapper)
        self.assertNotIn("SEARXNG_URL", wrapper)
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "mios-stub"
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
            stub.chmod(0o755)
            shim = Path(tmp) / "hermes"
            shim.write_text(wrapper.replace("/usr/bin/mios", str(stub)))
            result = subprocess.run(["bash", str(shim), "chat", "-q", "hello"],
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines(), ["hermes", "chat", "-q", "hello"])

    def test_owui_prompt_names_the_desktop_and_file_tools(self):
        text = (ROOT / "usr/share/mios/open-webui/system-prompts/mios-agent.md").read_text()
        for name in ("windows_desktop_type_text", "windows_desktop_press_key",
                     "windows_desktop_click", "create_file", "file_edit"):
            self.assertIn(name, text)
        self.assertNotIn("via `search_tools`). Never claim a screenshot", text)
        self.assertIn("<!-- MiOS-managed -->", text)

    def test_owui_prompt_distinguishes_loaded_and_deferred_tool_calls(self):
        """The prompt must describe the deferred dispatch contract, not forbid it."""
        text = (ROOT / "usr/share/mios/open-webui/system-prompts/mios-agent.md").read_text()

        def contract(prompt):
            rules = [line for line in prompt.splitlines() if line.startswith("3. ")]
            self.assertEqual(len(rules), 1)
            rule = rules[0]
            self.assertRegex(rule, r"loaded tools directly.*[Dd]eferred tools")
            # Open WebUI's discovery returns definitions; dispatch accepts a
            # calls array with exact tool_name and JSON-encoded params strings.
            identifiers = set(re.findall(r"`([^`]+)`", rule))
            self.assertTrue({"search_tools", "call_tool", "calls", "tool_name", "params"} <= identifiers)
            self.assertIn("array", rule)
            self.assertIn("JSON-string", rule)
            self.assertNotRegex(rule, r"(?i)never\s+`?call_tool")

        contract(text)
        broken_rules = (
            "3. **Call loaded tools directly by name** (never `call_tool`).",
            next(line for line in text.splitlines() if line.startswith("3. ")).replace("`call_tool`", "`call_tools`"),
            next(line for line in text.splitlines() if line.startswith("3. ")).replace("JSON-string", "object"),
        )
        for broken in broken_rules:
            with self.subTest(rule=broken), self.assertRaises(AssertionError):
                contract(re.sub(r"(?m)^3\..*$", broken, text))

    def test_terminal_at_path_reaches_the_orchestrator(self):
        at = (ROOT / "usr/bin/@").read_text()
        self.assertIn('exec /usr/bin/mios "$prompt"', at)
        endpoint = str(VENDOR["ai"]["endpoint"])
        port = str(VENDOR["ports"]["agent_pipe"])
        self.assertTrue("MIOS_PORTS_AGENT_PIPE" in endpoint or f":{port}/" in endpoint, endpoint)

    def test_the_cli_leaves_the_grounding_to_agent_pipe(self):
        asked = []

        class Gateway(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                asked.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                self.wfile.write(b'data: {"choices": [{"index": 0, "delta": {"content": "hi"}, '
                                 b'"finish_reason": "stop"}]}\n\ndata: [DONE]\n\n')

            def log_message(self, *_args):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Gateway)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        port = server.server_address[1]
        try:
            # A gateway on another port gets the CLI's own system prompt.
            for agent_pipe, roles in ((port, ["user"]), (port + 1 if port < 65535 else 1, ["system", "user"])):
                with self.subTest(agent_pipe=agent_pipe), tempfile.TemporaryDirectory() as home:
                    env = _env(HOME=home, XDG_STATE_HOME=home, XDG_CACHE_HOME=home, XDG_RUNTIME_DIR=home,
                               MIOS_AI_ENDPOINT=f"http://127.0.0.1:{port}/v1", MIOS_AI_KEY="k",
                               MIOS_PORTS_AGENT_PIPE=str(agent_pipe))
                    done = subprocess.run(["bash", str(ROOT / "tools/lib/native.sh"), "mios-agent-relay", "run",
                                           "mios", "--no-tools", "hello"], env=env, cwd=home, capture_output=True,
                                          text=True, timeout=60)
                    self.assertEqual(done.returncode, 0, done.stderr)
                    self.assertEqual([row["role"] for row in asked.pop()["messages"]], roles)
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
