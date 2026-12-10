// AI-hint: Regression checks for the shared Portal's edge-to-edge iPhone PWA canvas.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { homeCss } from "../../usr/lib/mios/ts/portal/styles.ts";

test("installed Portal expands its common canvas, not the web or embedded viewport", () => {
  const css = homeCss(760);
  assert.match(css, /html\{background:var\(--c-page\);overscroll-behavior:none\}/);
  assert.match(css, /:root\[data-embed\]\{background:transparent;overscroll-behavior:auto\}/);
  assert.match(css, /--mh-viewport:100vh/);
  assert.match(css, /@supports\(height:100dvh\)\{:root\{--mh-viewport:100dvh\}\}/);
  assert.match(css, /@media\(display-mode:standalone\),\(display-mode:fullscreen\)\{\s*@supports\(height:100lvh\)\{:root:not\(\[data-embed\]\)\{--mh-viewport:100lvh\}\}/);
  assert.match(css, /\.mh-shell\{[^}]*height:var\(--mh-viewport\)\}/);
});

test("long pages can scroll to controls above the bottom and landscape safe areas", () => {
  const css = homeCss(760);
  assert.match(css, /\.mh-main\{[^}]*overflow:auto;[^}]*padding:[^}]*var\(--mh-safe-right\)[^}]*var\(--mh-safe-bottom\)[^}]*var\(--mh-safe-left\)/);
  assert.match(css, /\.mh-top\{[^}]*padding:env\(safe-area-inset-top\)[^}]*var\(--mh-safe-right\)[^}]*var\(--mh-safe-left\)/);
  assert.match(css, /\.mh-savebar\{[^}]*padding-bottom:calc\(10px \+ env\(safe-area-inset-bottom\)\)/);
});

test("sign-in covers the PWA viewport without losing padding around its form", () => {
  const assets = readFileSync(new URL("../../usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py", import.meta.url), "utf8");
  const login = assets.split('_PORTAL_LOGIN_HTML = r"""', 2)[1]?.split('"""', 1)[0] ?? "";
  assert.match(login, /viewport-fit=cover/);
  assert.match(login, /html\{background:var\(--bg\)\}/);
  assert.match(login, /@media\(display-mode:standalone\),\(display-mode:fullscreen\)\{body\{min-height:100lvh\}\}/);
  assert.match(login, /padding:[^;]*env\(safe-area-inset-bottom\)/);
});
