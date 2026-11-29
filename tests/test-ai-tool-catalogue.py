#!/usr/bin/env python3
# AI-hint: Cross-surface regression for the ONE MiOS tool catalogue: the Hermes souls (TUI, service, gateway worker) carry the shared grounding and pass Hermes's prompt-injection scan, the gateway worker loads the catalogue-scoped MiOS MCP server, the MCP scope admits exactly the catalogue, the hermes wrapper wires Hermes's web tools, Open WebUI's prompt names the desktop tools, and the terminal `@` path reaches the orchestrator.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/ai/hermes-soul.md, usr/share/mios/ai/tool-grounding.md, usr/libexec/mios/mios-hermes-soul-sync, usr/libexec/mios/hermes-worker-firstboot, usr/libexec/mios/mios-mcp-server, usr/share/mios/hermes/config-worker.yaml, usr/bin/hermes, usr/bin/@, usr/share/mios/open-webui/system-prompts/mios-agent.md, usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py
"""Every AI entry point outside agent-pipe gets the same catalogue and grounding."""

import importlib.machinery
import importlib.util
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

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
    tarball = ROOT / "usr/share/mios/vendored/wheels/hermes_agent.tar.gz"
    if tarball.is_file():
        try:
            with tarfile.open(tarball) as tar:
                for member in tar.getmembers():
                    if member.isfile() and member.name.endswith("tools/threat_patterns.py"):
                        data = tar.extractfile(member).read()
                        out = Path(tmp) / "threat_patterns.py"
                        out.write_bytes(data)
                        sources.append(out)
                        break
        except (tarfile.TarError, OSError, EOFError):   # a truncated / pointer tarball
            pass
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


class TestFrontEnds(unittest.TestCase):

    def test_hermes_wrapper_wires_the_local_web_tools(self):
        wrapper = (ROOT / "usr/bin/hermes").read_text()
        ports = VENDOR["ports"]
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "hermes-stub"
            stub.write_text("#!/usr/bin/env bash\n"
                            "printf '%s\\n' \"SEARXNG_URL=${SEARXNG_URL:-}\" "
                            "\"FIRECRAWL_API_URL=${FIRECRAWL_API_URL:-}\" "
                            "\"MIOS_CRAWL_SERVICE_URL=${MIOS_CRAWL_SERVICE_URL:-}\"\n")
            stub.chmod(0o755)
            (Path(tmp) / "usr/bin").mkdir(parents=True)
            (Path(tmp) / "usr/lib").mkdir(parents=True)
            (Path(tmp) / "usr/lib/mios").symlink_to(ROOT / "usr/lib/mios")
            script = Path(tmp) / "usr/bin/hermes"
            script.write_text(wrapper.replace("HERMES_BIN=/usr/lib/mios/agents/.venv/bin/hermes",
                                              f"HERMES_BIN={stub}"))
            env = {k: v for k, v in _env().items()
                   if k not in ("SEARXNG_URL", "FIRECRAWL_API_URL", "MIOS_CRAWL_SERVICE_URL")}
            out = subprocess.run(["bash", str(script)], env=env, capture_output=True, text=True,
                                 timeout=120).stdout
            self.assertRegex(out, r"SEARXNG_URL=http://[^\s]+:%s" % ports["searxng"])
            self.assertRegex(out, r"FIRECRAWL_API_URL=http://[^\s]+:%s" % ports["firecrawl"])
            self.assertRegex(out, r"MIOS_CRAWL_SERVICE_URL=http://[^\s]+:%s" % ports["crawl4ai"])
            env["SEARXNG_URL"] = "http://search.example:1"
            out = subprocess.run(["bash", str(script)], env=env, capture_output=True, text=True,
                                 timeout=120).stdout
            self.assertIn("SEARXNG_URL=http://search.example:1", out, "an operator value wins")

    def test_owui_prompt_names_the_desktop_and_file_tools(self):
        text = (ROOT / "usr/share/mios/open-webui/system-prompts/mios-agent.md").read_text()
        for name in ("windows_desktop_type_text", "windows_desktop_press_key",
                     "windows_desktop_click", "create_file", "file_edit"):
            self.assertIn(name, text)
        self.assertNotIn("via `search_tools`). Never claim a screenshot", text)
        self.assertIn("<!-- MiOS-managed -->", text)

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
