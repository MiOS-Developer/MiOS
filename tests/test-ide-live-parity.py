#!/usr/bin/env python3
# AI-hint: Integrated IDE live-parity checks for the candidate tree: SSOT four-repo workspace hydration, MiOS start-page catalog heads, Grok writable executable runtime staging, Cursor/Grok head wrappers, packaged webfont URLs, and -- when code-server is present -- an isolated authenticated code-server start that does not touch the host IDE unit.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/extensions/mios-workspace/extension.js, usr/libexec/mios/mios-mcp-server, usr/libexec/mios/mios-vscode-custom-css, tests/test-ide-container.py
# AI-doc: usr/share/doc/mios/guides/ide.md
"""Candidate IDE parity: workspace roots, start page, native heads, webfonts, code-server."""

from __future__ import annotations

import hashlib
import http.cookiejar
from html.parser import HTMLParser
import importlib.machinery
import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
import unittest.mock
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
MCP = ROOT / "usr/libexec/mios/mios-mcp-server"
BAKE = ROOT / "usr/libexec/mios/mios-vscode-custom-css"
EXT = ROOT / "usr/share/mios/extensions/mios-workspace/extension.js"
HOME_HTML = ROOT / "usr/share/mios/extensions/mios-workspace/home.html"
WORKBENCH = Path("/usr/lib/code-server/lib/vscode/out/vs/code/browser/workbench/workbench.html")
FONT_REGULAR = Path("/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-Regular.otf")
POWERLINE = "\ue0b0"


def ssot() -> dict:
    with open(SSOT, "rb") as fh:
        return tomllib.load(fh)


def load_bake():
    loader = importlib.machinery.SourceFileLoader("mios_vscode_custom_css_parity", str(BAKE))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _FontPreloads(HTMLParser):
    def __init__(self):
        super().__init__()
        self.hrefs = []

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "link" and a.get("rel") == "preload" and a.get("as") == "font":
            self.hrefs.append(a.get("href", ""))


def rendered_font_urls(html, document_url, fonts):
    """Resolve actual rendered preload URLs, never a separate file server."""
    parser = _FontPreloads()
    parser.feed(html)
    origin = urllib.parse.urlsplit(document_url)
    out = []
    for name, weight, data in fonts:
        matches = [href for href in parser.hrefs if href.endswith("/" + name)]
        if len(matches) != 1 or "{{" in matches[0]:
            raise ValueError("missing or unresolved rendered font preload")
        url = urllib.parse.urljoin(document_url, matches[0])
        parsed = urllib.parse.urlsplit(url)
        if ((parsed.scheme, parsed.netloc) != (origin.scheme, origin.netloc)
                or not parsed.path.endswith("/out/vs/code/browser/workbench/" + name)
                or parsed.query or parsed.fragment):
            raise ValueError("font preload is not the same-origin workbench static route")
        out.append((url, data))
    return out


def catalog_from_ssot(data: dict) -> list[str]:
    return [row["name"] for row in data["agent_cli"]["tools"]]


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class IdeLiveParitySource(unittest.TestCase):
    def test_canonical_workspace_repos_are_the_four_ssot_checkouts(self):
        data = ssot()
        names = [row["name"] for row in data["workspace"]["repos"]]
        self.assertEqual(names, ["MiOS", "mios-bootstrap", "-dev-loop", "mios-micro"])
        self.assertNotIn("NanoKVM", names)
        self.assertEqual(data["workspace"]["root"], "/workspaces")
        self.assertEqual(data["workspace"]["code_workspace"], "mios.code-workspace")
        generated = json.loads((ROOT / "mios.code-workspace").read_text())
        self.assertEqual([folder["path"] for folder in generated["folders"]],
                         [".", "../mios-bootstrap", "../-dev-loop", "../mios-micro"])

    def test_start_page_lists_every_ssot_catalog_head(self):
        data = ssot()
        catalog = catalog_from_ssot(data)
        self.assertIn("grok", catalog)
        self.assertIn("cursor-agent", catalog)
        if "jules" in catalog:
            self.assertIn("jules", catalog)
        script = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const start = src.indexOf('function catalogHeads');
const end = src.indexOf('function workspaceRoot');
eval(src.slice(start, end));
process.stdout.write(JSON.stringify(catalogHeads()));
"""
        parsed = json.loads(subprocess.check_output(
            ["node", "-e", script, str(EXT)], text=True,
            env={**os.environ, "MIOS_TOML": str(SSOT), "MIOS_TOML_ROOT": str(ROOT)}))
        self.assertEqual(parsed, catalog)
        self.assertGreater(len(parsed), 1)
        self.assertIn("HEADS", HOME_HTML.read_text())

    def test_head_wrappers_and_launch_specs_follow_ssot(self):
        data = ssot()
        mcp = MCP.read_text()
        wrappers = (ROOT / "usr/libexec/mios/mios-mcp-server").read_text()
        self.assertIn("--launch-agent", wrappers)
        for name in ("grok", "cursor-agent"):
            self.assertIn(name, catalog_from_ssot(data))
            self.assertEqual(data["mcp"]["tmux"]["workspace"]["head"]["prompt_args"][name], ["{prompt}"])
            self.assertIn(f'"{name}": {{', mcp)
        self.assertIn("_stage_writable_grok_runtime", mcp)
        self.assertIn("GROK_AGENT_HOST_RUNTIME_DIR", mcp)

    def test_grok_launch_stages_a_writable_executable_runtime(self):
        tree = __import__("ast").parse(MCP.read_text())
        functions = {node.name: node for node in tree.body if isinstance(node, __import__("ast").FunctionDef)}
        ns: dict = {"os": os, "Path": Path, "shutil": shutil, "subprocess": subprocess}
        exec(compile(__import__("ast").Module([
            functions["_grok_baked_runtime"],
            functions["_runtime_dir_is_executable"],
            functions["_writable_grok_runtime_dir"],
            functions["_make_staged_runtime_usable"],
            functions["_stage_writable_grok_runtime"],
        ], []), "grok-stage", "exec"), ns)
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            baked = base / "prefix/native/grok-2.0.25/runtime"
            digest = baked / ("b" * 64)
            digest.mkdir(parents=True)
            helper = digest / "node"
            helper.write_bytes(b"#!/bin/sh\necho staged\n")
            helper.chmod(0o555)
            baked.chmod(0o555)
            allowed = Path("/var/lib/mios/agent-cli")
            if not (allowed.is_dir() and os.access(allowed, os.W_OK)):
                allowed = Path.home() / ".local/share/mios"
            prefix = allowed / f"grok-parity-{os.getpid()}"
            prefix.mkdir(parents=True, exist_ok=True)
            cache = base / "cache"
            cache.mkdir()
            cfg = {"linux_prefix": str(base / "prefix"),
                   "native_assets": {"grok": {"version": "2.0.25"}},
                   "ide_agents_prefix": str(prefix)}
            row = {"env": {"GROK_AGENT_HOST_RUNTIME_DIR": str(baked)}}
            env = {"XDG_CACHE_HOME": str(cache), "HOME": str(base / "home")}
            try:
                with unittest.mock.patch.dict(os.environ, env, clear=False):
                    os.environ.pop("XDG_RUNTIME_DIR", None)
                    os.environ.pop("GROK_AGENT_HOST_RUNTIME_DIR", None)
                    dest = ns["_stage_writable_grok_runtime"](cfg, row)
                staged = dest / ("b" * 64) / "node"
                self.assertTrue(str(dest.resolve()).startswith(str(prefix.resolve())))
                self.assertTrue(os.access(dest, os.W_OK))
                self.assertTrue(os.access(staged, os.X_OK))
                ran = subprocess.check_output([str(staged)], text=True).strip()
                self.assertEqual(ran, "staged")
                self.assertFalse(str(dest.resolve()).startswith(str((base / "prefix").resolve())))
            finally:
                baked.chmod(0o755)
                shutil.rmtree(prefix, ignore_errors=True)


class IdeLiveParityRuntime(unittest.TestCase):
    def test_missing_font_fails_closed_before_bake(self):
        bake = load_bake()
        with tempfile.TemporaryDirectory(prefix="mios-font-missing-") as tmp:
            missing = str(Path(tmp) / "missing.otf")
            with unittest.mock.patch.object(bake, "WEB_FONT_FACES", [(missing, 400)]):
                with self.assertRaisesRegex(bake.BakeError, "terminal webfont missing"):
                    bake.web_fonts()

    def test_rendered_font_urls_reject_wrong_origin_and_document_route(self):
        bake = load_bake()
        data = b"OTTOsample"
        name = "mios-geist-mono-nerd-400-" + hashlib.sha256(data).hexdigest() + ".otf"
        fonts = [(name, 400, data)]
        document = "https://ide.example.test/portal/editor/?workspace=MiOS"
        base = "/portal/editor/stable-abc/static"
        link = '<link rel="preload" as="font" href="{}">'
        route = base + "/out/vs/code/browser/workbench/" + name
        self.assertEqual(rendered_font_urls(link.format(route), document, fonts),
                         [("https://ide.example.test" + route, data)])
        for wrong in ("mios-webfonts/" + name, "https://other.example.test" + route,
                      bake.WEB_FONT_URL + name):
            with self.assertRaises(ValueError):
                rendered_font_urls(link.format(wrong), document, fonts)

    def test_candidate_cli_entry_points_report_versions(self):
        data = ssot()
        python = data.get("mcp", {}).get("python") or sys.executable
        if not Path(python).exists():
            python = sys.executable
        endpoint = os.environ.get("MIOS_AI_ENDPOINT") or "http://127.0.0.1:8700/v1"
        env = os.environ.copy()
        env["MIOS_AI_ENDPOINT"] = endpoint
        env.setdefault("MIOS_TOML_ROOT", str(ROOT))
        for name in ("grok", "cursor-agent"):
            self.assertIn(name, catalog_from_ssot(data))
            proc = subprocess.run(
                [python, str(MCP), "--launch-agent", name, "--version"],
                capture_output=True, text=True, timeout=90, env=env)
            self.assertEqual(proc.returncode, 0, proc.stderr or proc.stdout)
            self.assertTrue((proc.stdout or proc.stderr).strip())
            if name == "grok":
                self.assertIn("2.0.25", proc.stdout + proc.stderr)
            if name == "cursor-agent":
                self.assertRegex(proc.stdout + proc.stderr, r"\d{4}\.\d{2}\.\d{2}")

    def test_powerline_glyph_shapes_in_the_vendor_webfont(self):
        if not FONT_REGULAR.is_file():
            self.skipTest("vendor GeistMono Nerd Font is not installed")
        shaped = subprocess.run(
            ["hb-shape", str(FONT_REGULAR), POWERLINE],
            capture_output=True, text=True, timeout=10)
        self.assertEqual(shaped.returncode, 0, shaped.stderr)
        self.assertNotIn(".notdef", shaped.stdout)
        self.assertTrue(shaped.stdout.strip())

    def test_bake_packages_requestable_webfont_urls(self):
        if not FONT_REGULAR.is_file() or not WORKBENCH.is_file():
            self.skipTest("code-server workbench or vendor webfont is not installed")
        bake = load_bake()
        with tempfile.TemporaryDirectory(prefix="mios-ide-font-") as temporary:
            target_dir = Path(temporary)
            html = target_dir / "workbench.html"
            js = target_dir / "workbench.js"
            shutil.copy2(WORKBENCH, html)
            shutil.copy2(WORKBENCH.with_name("workbench.js"), js)
            orig_html = WORKBENCH.with_name("workbench.html.mios-orig")
            orig_js = WORKBENCH.with_name("workbench.js.mios-orig")
            if orig_html.is_file():
                shutil.copy2(orig_html, html)
            if orig_js.is_file():
                shutil.copy2(orig_js, js)
            css = ROOT / "usr/share/mios/themes/code-server-terminal.css"
            bake.bake_workbench(str(html), str(css), 0, 0)
            block = html.read_text(errors="replace")
            for name, _weight, data in bake.web_fonts():
                self.assertIn(bake.WEB_FONT_URL + name, block)
                self.assertEqual((target_dir / name).read_bytes(), data)
            self.assertEqual(bake.verify_workbench(str(html), str(css), 0, 0), [])

    def test_isolated_code_server_auth_workspace_webfonts_and_start_page(self):
        code_server = shutil.which("code-server")
        if not code_server or not WORKBENCH.is_file() or not FONT_REGULAR.is_file():
            self.skipTest("exact code-server candidate is not available on this host")
        data = ssot()
        names = [row["name"] for row in data["workspace"]["repos"]]
        bake = load_bake()
        password = "parity-" + hashlib.sha256(os.urandom(16)).hexdigest()[:16]
        port = free_port()
        with tempfile.TemporaryDirectory(prefix="mios-ide-canary-") as temporary:
            base = Path(temporary)
            workspace = base / "workspaces"
            workspace.mkdir()
            folders = []
            for name in names:
                root = workspace / name
                root.mkdir()
                probe = root / ".writable"
                probe.write_text("ok")
                self.assertTrue(os.access(root, os.W_OK))
                folders.append({"name": name, "path": name})
            (workspace / "system").mkdir()
            code_ws = workspace / data["workspace"]["code_workspace"]
            code_ws.write_text(json.dumps({"folders": folders}, indent=2) + "\n")
            user_data = base / "user-data"
            ext_dir = user_data / "extensions" / "mios.mios-workspace-1.0.0"
            ext_dir.mkdir(parents=True)
            for item in ("package.json", "extension.js", "home.html"):
                shutil.copy2(ROOT / "usr/share/mios/extensions/mios-workspace" / item, ext_dir / item)
            # Serve a private copy so the authenticated HTTP response is the baked
            # candidate, not the live host workbench. fapolicyd refuses newly
            # copied interpreters under /tmp, so the executable tree stays in
            # the trusted build prefix.
            private_root = Path(tempfile.mkdtemp(prefix="mios-ide-font-canary-",
                                                 dir="/var/lib/mios/build"))
            self.addCleanup(shutil.rmtree, private_root, True)
            subprocess.check_call(["cp", "-a", "--reflink=auto", "/usr/lib/code-server",
                                   str(private_root / "code-server")])
            private_root = private_root / "code-server"
            html = private_root / "lib/vscode/out/vs/code/browser/workbench/workbench.html"
            js = html.with_name("workbench.js")
            src_html = WORKBENCH.with_name("workbench.html.mios-orig")
            src_js = WORKBENCH.with_name("workbench.js.mios-orig")
            html.unlink()
            js.unlink()
            shutil.copy2(src_html if src_html.is_file() else WORKBENCH, html)
            shutil.copy2(src_js if src_js.is_file() else WORKBENCH.with_name("workbench.js"), js)
            css = ROOT / "usr/share/mios/themes/code-server-terminal.css"
            bake.bake_workbench(str(html), str(css), 0, 0)
            env = os.environ.copy()
            env["PASSWORD"] = password
            proc = subprocess.Popen(
                [str(private_root / "bin/code-server"), "--auth", "password", "--bind-addr", f"127.0.0.1:{port}",
                 "--user-data-dir", str(user_data), "--extensions-dir", str(user_data / "extensions"),
                 "--disable-telemetry", "--disable-update-check", str(code_ws)],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env)
            try:
                jar = http.cookiejar.CookieJar()
                opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
                health = f"http://127.0.0.1:{port}/healthz"
                deadline = time.time() + 30
                last_error = None
                while time.time() < deadline:
                    try:
                        with opener.open(health, timeout=2) as resp:
                            if resp.status == 200:
                                break
                    except Exception as exc:  # noqa: BLE001
                        last_error = exc
                        time.sleep(0.2)
                else:
                    self.fail(f"isolated code-server did not become healthy: {last_error}")
                unauth_body = ""
                unauth_code = None
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=5) as resp:
                        unauth_code = resp.status
                        unauth_body = resp.read().decode("utf-8", "replace")
                except urllib.error.HTTPError as denied:
                    unauth_code = denied.code
                    unauth_body = denied.read().decode("utf-8", "replace")
                self.assertIn(unauth_code, {200, 302, 401})
                self.assertTrue("login" in unauth_body.lower() or unauth_code in {302, 401})
                login = urllib.parse.urlencode({"password": password}).encode()
                req = urllib.request.Request(f"http://127.0.0.1:{port}/login", data=login, method="POST")
                with opener.open(req, timeout=10) as resp:
                    self.assertIn(resp.status, {200, 302})
                with opener.open(f"http://127.0.0.1:{port}/", timeout=10) as resp:
                    body = resp.read().decode("utf-8", "replace")
                    document_url = resp.geturl()
                    self.assertEqual(resp.status, 200)
                    self.assertNotIn('name="password"', body.lower())
                    self.assertTrue("workbench" in body.lower() or "code-server" in body.lower() or "vscode" in body.lower())
                start_page = (ext_dir / "home.html").read_text()
                self.assertIn("Start here", start_page)
                self.assertIn("HEADS", start_page)
                catalog = catalog_from_ssot(data)
                script = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
eval(src.slice(src.indexOf('function catalogHeads'), src.indexOf('function workspaceRoot')));
process.stdout.write(JSON.stringify(catalogHeads()));
"""
                heads = json.loads(subprocess.check_output(
                    ["node", "-e", script, str(ext_dir / "extension.js")], text=True,
                    env={**os.environ, "MIOS_TOML": str(SSOT), "MIOS_TOML_ROOT": str(ROOT)}))
                self.assertEqual(heads, catalog)
                # This code-server instance must actually serve the installed candidate;
                # a separate http.server would only prove local file existence.
                for url, expected in rendered_font_urls(body, document_url, bake.web_fonts()):
                    with opener.open(url, timeout=10) as resp:
                        self.assertEqual(resp.status, 200)
                        self.assertEqual(resp.read(), expected)
                        self.assertEqual(urllib.parse.urlsplit(resp.geturl()).netloc,
                                         urllib.parse.urlsplit(document_url).netloc)
                for name in names:
                    self.assertTrue((workspace / name / ".writable").is_file())
                    self.assertTrue(os.access(workspace / name, os.W_OK))
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()


if __name__ == "__main__":
    unittest.main()
