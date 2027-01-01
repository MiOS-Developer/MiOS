#!/usr/bin/env python3
# AI-hint: Verifies crawl4ai keeps Camoufox strict on x86_64 and falls back to Playwright Firefox on aarch64 without dropping _open SSRF private_hosts checks.
# AI-related: usr/lib/mios/crawl4ai/mios-crawl4ai-service.py, usr/share/mios/crawl4ai/Containerfile
"""Unit tests for safe non-x86_64 crawl4ai Firefox fallback."""

from __future__ import annotations

import ast
import asyncio
import logging
from pathlib import Path
import sys
import types
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SERVICE = ROOT / "usr/lib/mios/crawl4ai/mios-crawl4ai-service.py"
CONTAINERFILE = ROOT / "usr/share/mios/crawl4ai/Containerfile"


def _load_funcs(open_mock):
    tree = ast.parse(SERVICE.read_text(encoding="utf-8"), filename=str(SERVICE))
    wanted = {"_crawl_playwright_firefox", "_crawl_camoufox"}
    body = [n for n in tree.body if isinstance(n, ast.AsyncFunctionDef) and n.name in wanted]
    assert {n.name for n in body} == wanted
    mod = ast.Module(body=body, type_ignores=[])
    ns = {"_open": open_mock, "log": logging.getLogger("test-crawl4ai")}
    exec(compile(mod, str(SERVICE), "exec"), ns)
    return ns


class _FakeMarkdownGen:
    def generate_markdown(self, input_html, base_url):
        return types.SimpleNamespace(raw_markdown=f"MD:{input_html}")


class _FakeCamoufoxFail:
    def __init__(self, **kwargs):
        pass

    async def __aenter__(self):
        raise RuntimeError("no prebuild for aarch64")

    async def __aexit__(self, *args):
        return False


class _FakeBrowser:
    def __init__(self):
        self.closed = False

    async def new_page(self):
        return "FAKE_PAGE"

    async def close(self):
        self.closed = True


class _FakePlaywrightCtx:
    def __init__(self, browser):
        self.firefox = types.SimpleNamespace(launch=self._launch)
        self._browser = browser

    async def _launch(self, headless=True):
        assert headless is True
        return self._browser

    async def __aenter__(self):
        return self

    async def __aexit__(self, *args):
        return False


class Crawl4aiArchFallbackTests(unittest.TestCase):
    def _fake_modules(self, browser):
        cam_mod = types.ModuleType("camoufox.async_api")
        cam_mod.AsyncCamoufox = _FakeCamoufoxFail
        cam_pkg = types.ModuleType("camoufox")
        cam_pkg.async_api = cam_mod

        md_mod = types.ModuleType("crawl4ai.markdown_generation_strategy")
        md_mod.DefaultMarkdownGenerator = _FakeMarkdownGen
        c4_pkg = types.ModuleType("crawl4ai")
        c4_pkg.markdown_generation_strategy = md_mod

        pw_mod = types.ModuleType("playwright.async_api")
        pw_mod.async_playwright = lambda: _FakePlaywrightCtx(browser)
        pw_pkg = types.ModuleType("playwright")
        pw_pkg.async_api = pw_mod

        return {
            "camoufox": cam_pkg,
            "camoufox.async_api": cam_mod,
            "crawl4ai": c4_pkg,
            "crawl4ai.markdown_generation_strategy": md_mod,
            "playwright": pw_pkg,
            "playwright.async_api": pw_mod,
        }

    def test_x86_64_fails_closed_without_fallback(self):
        calls = []

        async def fake_open(page, url, private_hosts, timeout):
            calls.append((page, url, tuple(private_hosts), timeout))
            return "<p>ok</p>", "Title"

        ns = _load_funcs(fake_open)
        browser = _FakeBrowser()
        with patch.dict(sys.modules, self._fake_modules(browser)),                 patch("platform.machine", return_value="x86_64"):
            with self.assertRaisesRegex(RuntimeError, "no prebuild"):
                asyncio.run(ns["_crawl_camoufox"]("https://example.com", ("10.0.0.1",)))
        self.assertEqual(calls, [])
        self.assertFalse(browser.closed)

    def test_aarch64_falls_back_and_preserves_ssrf_private_hosts(self):
        calls = []

        async def fake_open(page, url, private_hosts, timeout):
            calls.append((page, url, tuple(private_hosts), timeout))
            return "<p>hello</p>", "ArmTitle"

        ns = _load_funcs(fake_open)
        browser = _FakeBrowser()
        with patch.dict(sys.modules, self._fake_modules(browser)),                 patch("platform.machine", return_value="aarch64"):
            res = asyncio.run(ns["_crawl_camoufox"]("https://example.com", ("127.0.0.1", "169.254.169.254")))
        self.assertTrue(res["ok"])
        self.assertEqual(res["title"], "ArmTitle")
        self.assertEqual(res["markdown"], "MD:<p>hello</p>")
        self.assertTrue(browser.closed)
        self.assertEqual(calls, [("FAKE_PAGE", "https://example.com", ("127.0.0.1", "169.254.169.254"), 45000)])

    def test_containerfile_strict_on_x86_64_only(self):
        src = CONTAINERFILE.read_text(encoding="utf-8")
        self.assertIn('if [ "$(uname -m)" = "x86_64" ]; then', src)
        self.assertIn("python -m camoufox fetch;", src)
        self.assertIn("Playwright Firefox fallback active", src)


if __name__ == "__main__":
    unittest.main()
