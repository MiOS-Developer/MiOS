#!/usr/bin/env python3
# AI-hint: Cross-surface regression for the ONE MiOS tool catalogue: the Hermes souls (TUI, service, gateway worker) carry the shared grounding and pass Hermes's prompt-injection scan, the gateway worker loads the catalogue-scoped MiOS MCP server, the MCP scope admits exactly the catalogue, the Hermes launcher routes through the MiOS verb dispatcher, Open WebUI's prompt names the desktop tools, and the terminal `@` path reaches the orchestrator.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/ai/hermes-soul.md, usr/share/mios/ai/tool-grounding.md, usr/libexec/mios/mios-hermes-soul-sync, usr/libexec/mios/hermes-worker-firstboot, usr/libexec/mios/mios-mcp-server, usr/share/mios/hermes/config-worker.yaml, usr/bin/hermes, usr/bin/@, usr/share/mios/open-webui/system-prompts/mios-agent.md, usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py
"""Every AI entry point outside agent-pipe gets the same catalogue and grounding."""

import asyncio
import contextlib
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


def _load_mcp(name, scope):
    os.environ.update(VENDOR_ONLY)
    if scope is None:
        os.environ.pop("MIOS_MCP_TOOL_SCOPE", None)
    else:
        os.environ["MIOS_MCP_TOOL_SCOPE"] = scope
    loader = importlib.machinery.SourceFileLoader(
        name, str(ROOT / "usr/libexec/mios/mios-mcp-server"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class TestMcpScope(unittest.TestCase):

    def tearDown(self):
        os.environ.pop("MIOS_MCP_TOOL_SCOPE", None)

    def test_native_worker_tools_follow_workspace_role_and_transport(self):
        mod = _load_mcp("mios_mcp_server_workspace", "workspace_head")
        tools = {row["name"] for row in mod.mios_worker_launch.tool_rows()}
        head = {"mios_tmux_fleet_start", "mios_tmux_fleet_stop", "mios_tmux_worker_context", "mios_tmux_worker_launch", "mios_tmux_worker_status"}
        for scope, expected in (("workspace_head", head), ("workspace_worker", {"mios_agent_worker_context"}),
                                ("workspace_operator", set()), ("workspace_head,workspace_worker", set()),
                                ("workspace_head,unknown", set())):
            with self.subTest(scope=scope):
                os.environ["MIOS_MCP_TOOL_SCOPE"] = scope
                self.assertEqual({name for name in tools if mod._scope_allows(name)}, expected)
                if expected:
                    self.assertTrue(mod._local_worker_tools(True, False, None))
                    self.assertFalse(mod._local_worker_tools(True, True, None))
                    self.assertFalse(mod._local_worker_tools(False, False, object()))
        os.environ["MIOS_MCP_TOOL_SCOPE"] = ""
        self.assertFalse(mod._local_worker_tools(True, False, None))

    def test_verified_stdio_task_tools_and_identity_boundaries(self):
        from unittest.mock import patch
        for role in ("workspace_head", "workspace_worker"):
            mod = _load_mcp("mios_mcp_server_" + role, role)
            with patch.object(mod, "_workspace_witness", return_value=role):
                mod._bind_workspace_stdio(True)
                self.assertFalse(mod._scope_allows("file_edit"))
                mod._bind_workspace_stdio(False)
                for name in ("file_edit", "run_in_shell", "web_search", "skill_lookup"):
                    self.assertTrue(mod._scope_allows(name), (role, name))
                for name in ("mios_tmux_fleet_start", "mios_tmux_fleet_stop", "mios_tmux_worker_launch",
                             "mios_workspace_release_slot"):
                    self.assertEqual(mod._scope_allows(name), role == "workspace_head")
                self.assertFalse(mod._scope_allows("mios_tmux_send_keys"))
                os.environ["MIOS_MCP_TOOL_SCOPE"] = role + ",unknown"
                self.assertFalse(mod._scope_allows("file_edit"))

    def test_catalogue_scope_admits_exactly_the_catalogue_and_terminal(self):
        mod = _load_mcp("mios_mcp_server_scoped", "catalogue")
        for name in ("launch_windows_app", "windows_desktop_type_text", "windows_desktop_press_key",
                     "windows_desktop_screenshot", "create_file", "file_edit", "web_search",
                     "fetch_page", "run_in_shell", "mios_tmux_execute_command"):
            self.assertTrue(mod._scope_allows(name), name)
        for name in ("agent_route", "delegate_subtask_to_peer_agent", "mios_agent_send",
                     "transfer_session_to_agent", "service_restart", "mios_recipe__reboot",
                     "mios_tmux_nested_workflow"):
            self.assertFalse(mod._scope_allows(name), name)
        unscoped = _load_mcp("mios_mcp_server_unscoped", None)
        self.assertTrue(unscoped._scope_allows("agent_route"))


class TestMcpCatalogBudget(unittest.TestCase):
    """tools/list is paid for in context on every turn. Render the offline SSOT
    floor (verbs + recipes + relay, terminal, workspace and worker rows) through
    the real SDK handler and hold it to [mcp.catalog]: no empty descriptions,
    MCP 2025-11-25 annotations on every tool, every description within
    desc_max_chars and the whole compact list within max_bytes (a shrink-only
    ratchet: lower it when the list shrinks, never raise it)."""

    SPEC_HINTS = {"title", "readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"}

    @classmethod
    def setUpClass(cls):
        from unittest.mock import patch
        import types as pytypes
        os.environ["MIOS_AGENT_PIPE_URL"] = "http://127.0.0.1:9"
        mod = _load_mcp("mios_mcp_server_budget", None)
        cls.budget = VENDOR["mcp"]["catalog"]

        class _NoTerminal:
            tools = []

            async def start(self):
                return None

        bridge = pytypes.SimpleNamespace(default=_NoTerminal(), config={"enabled": True}, federation=None)
        ctx = pytypes.SimpleNamespace(lifespan_context=bridge, request=None)

        def _down(*_a, **_k):
            raise OSError("agent-pipe is down in this test")

        with patch.object(mod, "_fetch_live_tools", _down), \
                patch.object(mod, "_tools_cache_load", lambda: None), \
                patch.object(mod, "_local_worker_tools", lambda *_a: True), \
                patch.object(mod.mios_worker_launch, "project_relay_rows", lambda _api, rows: rows):
            handler = mod._sdk_server()._request_handlers["tools/list"].handler
            result = asyncio.run(handler(ctx, None))
        cls.listing = result.model_dump(mode="json", exclude_none=True, by_alias=True)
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

    def test_live_agent_pipe_rows_are_leaned_and_annotated(self):
        # The live /v1/tools path: an older agent-pipe still sends empty and
        # "value for <arg>" property descriptions; both are dropped on the wire.
        mod = _load_mcp("mios_mcp_server_live_rows", None)
        rows = mod._build_mcp_tools({"tools": [
            {"type": "function", "x-mios-verb": "crawl", "x-mios-permission": "read", "x-mios-read-only": True,
             "x-mios-section": "Discovery / resolution",
             "function": {"name": "fetch_url_markdown", "description": "d", "parameters": {
                 "type": "object", "properties": {"url": {"type": "string", "description": ""},
                                                  "os": {"type": "string", "description": "value for os"},
                                                  "keep": {"type": "string", "description": "value for other"}}}}},
            {"type": "function", "x-mios-permission": "write", "x-mios-destructive": True,
             "function": {"name": "wipe", "description": "", "parameters": {"type": "object", "properties": {}}}},
            {"type": "function", "x-mios-skill": "s",
             "function": {"name": "mios_skill__s", "description": "s", "parameters": None}}]})
        fetch, wipe, skill = rows
        self.assertEqual(fetch["inputSchema"]["properties"]["url"], {"type": "string"})
        self.assertEqual(fetch["inputSchema"]["properties"]["os"], {"type": "string"})
        self.assertEqual(fetch["inputSchema"]["properties"]["keep"]["description"], "value for other")
        self.assertEqual(fetch["annotations"], {"readOnlyHint": True, "openWorldHint": True})
        self.assertNotIn("description", wipe)
        self.assertEqual(wipe["annotations"],
                         {"readOnlyHint": False, "destructiveHint": True, "openWorldHint": False})
        self.assertEqual(skill["annotations"], {"readOnlyHint": False})
        # Negative control: a row whose tier defaults to read for RBAC but was
        # never declared read (e.g. handoff) must not be advertised read-only.
        undeclared, = mod._build_mcp_tools({"tools": [
            {"type": "function", "x-mios-verb": "handoff", "x-mios-permission": "read",
             "function": {"name": "transfer_session_to_agent", "description": "d",
                          "parameters": {"type": "object", "properties": {}}}}]})
        self.assertIs(undeclared["annotations"]["readOnlyHint"], False)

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
    """The Open WebUI mios_verbs spec list is derived from [ai.tool_catalogue]; these
    fail the moment the installed list and the catalogue drift apart."""

    @classmethod
    def setUpClass(cls):
        os.environ.update(VENDOR_ONLY)
        cls.installer = _load_source("mios_owui_install_tools_drift", "usr/libexec/mios/mios-owui-install-tools")
        cls.source = (ROOT / "usr/share/mios/owui/tools/mios_verbs.py").read_text()
        cls.specs, cls.dispatch = cls.installer.derive_specs(config=VENDOR, source=cls.source)
        cls.methods = cls.installer.method_args(cls.source)

    def test_every_catalogue_and_extra_verb_is_offered_once(self):
        names = [s["name"] for s in self.specs]
        self.assertEqual(len(names), len(set(names)), "a spec name must appear once")
        owui = VENDOR["owui"]["verbs_tool"]
        owned = set(owui["owned_elsewhere"])
        catalogue = _catalogue_reader()
        for key in catalogue.catalogue_verbs(verb_catalog=VENDOR["verbs"]) + owui["extra_verbs"]:
            cfg = VENDOR["verbs"][key]
            facing = str(cfg.get("model_name") or "").strip() or key
            if key in owned or facing in owned:
                self.assertNotIn(facing, names, f"{key} is served by another Open WebUI tool")
                continue
            self.assertTrue(key in names or facing in names, f"{key} ({facing}) missing from mios_verbs")
        for need in ("windows_desktop_type_text", "windows_desktop_press_key", "windows_desktop_click",
                     "windows_desktop_screenshot", "open_app", "list_windows", "create_file",
                     "file_edit", "web_search", "open_url", "run_in_shell"):
            self.assertIn(need, names)

    def test_every_spec_runs_a_method_or_the_agent_pipe_dispatcher(self):
        for spec in self.specs:
            name = spec["name"]
            props = set(spec["parameters"]["properties"])
            self.assertTrue(set(spec["parameters"]["required"]) <= props, name)
            if name in self.methods:
                self.assertNotIn(name, self.dispatch)
                self.assertTrue(props <= set(self.methods[name][0]),
                                f"{name}: spec parameters the method does not take: {props - set(self.methods[name][0])}")
            else:
                self.assertIn(name, self.dispatch, f"{name} has neither a method nor a dispatch verb")
                self.assertIn(self.dispatch[name]["verb"], VENDOR["verbs"])
                self.assertTrue(self.dispatch[name]["doc"], f"{name}: Open WebUI replaces an empty doc with the name")

    def test_installer_writes_exactly_the_derived_list_and_map(self):
        import sqlite3
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "webui.db"
            con = sqlite3.connect(db)
            con.executescript(
                "CREATE TABLE tool (id TEXT PRIMARY KEY, user_id TEXT, name TEXT, content TEXT, specs TEXT,"
                " meta TEXT, created_at INTEGER, updated_at INTEGER);"
                "CREATE TABLE model (id TEXT PRIMARY KEY, meta TEXT, updated_at INTEGER);"
                "CREATE TABLE user (id TEXT, role TEXT, created_at INTEGER);"
                "INSERT INTO user VALUES ('admin-fixture', 'admin', 1);"
                "INSERT INTO model VALUES ('mios-ai', '{}', 1);")
            con.commit()
            con.close()
            inst = self.installer
            saved = (inst.DB_PATH, inst.SRC_PATH, inst.model_targets, inst.derive_specs)
            inst.DB_PATH, inst.model_targets = db, (lambda: ["mios-ai"])
            inst.SRC_PATH = ROOT / "usr/share/mios/owui/tools/mios_verbs.py"
            inst.derive_specs = lambda source=None: saved[3](config=VENDOR, source=source)
            try:
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    self.assertEqual(inst.install_local_tools(), 0)
            finally:
                inst.DB_PATH, inst.SRC_PATH, inst.model_targets, inst.derive_specs = saved
            con = sqlite3.connect(db)
            content, specs = con.execute("SELECT content, specs FROM tool WHERE id='mios_verbs'").fetchone()
            con.close()
        self.assertEqual(json.loads(specs), self.specs, "installed specs drifted from [ai.tool_catalogue]")
        self.assertIn("_CATALOGUE_DISPATCH = " + repr(self.dispatch), content)
        self.assertTrue(content.startswith(self.source.rstrip("\n")))

    def test_derived_names_dispatch_through_agent_pipe_under_the_chat_key(self):
        try:
            import pydantic  # noqa: F401 -- the Open WebUI tool needs it
        except ImportError:
            self.skipTest("pydantic is not installed")
        content = self.installer.with_dispatch_map(self.source, self.dispatch)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mios_verbs_installed.py"
            path.write_text(content)
            loader = importlib.machinery.SourceFileLoader("mios_verbs_installed", str(path))
            spec = importlib.util.spec_from_loader(loader.name, loader)
            mod = importlib.util.module_from_spec(spec)
            loader.exec_module(mod)
        seen = []
        mod._dispatch_verb = lambda verb, args, conversation, timeout: seen.append(
            (verb, args, conversation)) or {"success": True, "output": "fixture"}
        tool = mod.Tools()
        fn = tool.windows_desktop_type_text
        self.assertEqual(fn.__doc__, VENDOR["verbs"]["pc_type"]["desc"])
        out = asyncio.run(fn(__metadata__={"chat_id": "chat-1"}, text="hello", hwnd=None))
        self.assertEqual(json.loads(out)["output"], "fixture")
        key = _catalogue_reader().conversation_key({}, {"x-openwebui-chat-id": "chat-1"})
        self.assertEqual(seen, [("pc_type", {"text": "hello"}, key)])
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

    def test_mios_hermes_verb_sets_ssot_defaults_and_preserves_overrides(self):
        cli = _load_source("mios_cli_hermes_dispatch", "usr/bin/mios")
        with patch.dict(os.environ, VENDOR_ONLY, clear=False):
            cli._AI_CONFIG = None
            self.assertEqual(cli._hermes_web_defaults(), {
                "SEARXNG_URL": f"http://localhost:{VENDOR['ports']['searxng']}",
                "FIRECRAWL_API_URL": f"http://127.0.0.1:{VENDOR['ports']['firecrawl']}",
                "MIOS_CRAWL_SERVICE_URL": f"http://127.0.0.1:{VENDOR['ports']['crawl4ai']}",
            })
        exports = {
            "MIOS_URLS_SEARXNG": "http://127.0.0.1:8811",
            "MIOS_NETWORK_LOOPBACK": "127.0.0.1",
            "MIOS_PORTS_FIRECRAWL": 3002,
            "MIOS_PORTS_CRAWL4AI": 3003,
        }
        with patch.object(cli, "_ai_configuration", return_value=(None, {}, exports)):
            with patch.dict(os.environ, {"SEARXNG_URL": "", "FIRECRAWL_API_URL": "http://custom:1",
                                         "MIOS_CRAWL_SERVICE_URL": ""}, clear=False):
                cli._configure_hermes_environment()
                self.assertEqual(os.environ["SEARXNG_URL"], exports["MIOS_URLS_SEARXNG"])
                self.assertEqual(os.environ["FIRECRAWL_API_URL"], "http://custom:1")
                self.assertEqual(os.environ["MIOS_CRAWL_SERVICE_URL"], "http://127.0.0.1:3003")

    def test_mios_hermes_dispatch_execs_payload_and_refuses_missing_payload(self):
        cli = _load_source("mios_cli_hermes_verb", "usr/bin/mios")
        self.assertEqual(cli.KNOWN_VERBS["hermes"],
                         ["/usr/lib/mios/agents/.venv/bin/hermes"])

        class ExecReached(Exception):
            pass

        with tempfile.TemporaryDirectory() as tmp:
            payload = Path(tmp) / "hermes-payload"
            payload.write_text("#!/bin/sh\nexit 0\n")
            payload.chmod(0o755)
            catalog = dict(cli.KNOWN_VERBS, hermes=[str(payload)])
            with patch.object(cli, "KNOWN_VERBS", catalog), \
                    patch.object(cli, "_hermes_web_defaults", return_value={"SEARXNG_URL": "http://search:1"}), \
                    patch.object(cli.os, "execvp", side_effect=ExecReached) as execvp, \
                    patch.dict(os.environ, {"SEARXNG_URL": ""}, clear=False):
                with self.assertRaises(ExecReached):
                    cli.main(["mios", "hermes", "chat", "-q", "hello"])
                execvp.assert_called_once_with(str(payload),
                                               [str(payload), "chat", "-q", "hello"])
                self.assertEqual(os.environ["SEARXNG_URL"], "http://search:1")

            missing = Path(tmp) / "missing-hermes"
            with patch.object(cli, "KNOWN_VERBS", dict(cli.KNOWN_VERBS, hermes=[str(missing)])), \
                    contextlib.redirect_stderr(io.StringIO()) as stderr:
                result = cli.main(["mios", "hermes", "status"])
            self.assertEqual(result, 127)
            self.assertIn("direct install not found", stderr.getvalue())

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
        cli = (ROOT / "usr/bin/mios").read_text()
        self.assertIn("is_orchestrator", cli, "the CLI leaves the grounding to agent-pipe")


if __name__ == "__main__":
    unittest.main()
