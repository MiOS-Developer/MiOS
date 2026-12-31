// AI-hint: Regression checks for the shared Portal's edge-to-edge iPhone PWA canvas and its SSOT style: every size, step, font, mix and breakpoint of the stylesheet is a [theme.portal_style] token (no px/%/rem literal left in styles.ts or the sign-in page), every --mh-* property the sheet reads is one the SSOT defines, a changed token reaches the CSS and a bad one never does, and the fluid layout rules (resizable sidebar, ultrawide centring, short landscape screens, container queries) are compiled from the SSOT breakpoints.
// AI-related: /usr/lib/mios/ts/portal/styles.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py, /usr/share/mios/mios.toml [theme.portal_style]
// AI-functions: literals, undefinedVars
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { glassCss, homeCss, styleOf, styleVars } from "../../usr/lib/mios/ts/portal/styles.ts";
import { parseToml } from "../../usr/lib/mios/ts/portal/toml.ts";
import type { Style } from "../../usr/lib/mios/ts/portal/facts.ts";

const STYLES = new URL("../../usr/lib/mios/ts/portal/styles.ts", import.meta.url);
const STYLE = styleOf(parseToml(readFileSync(new URL("../../usr/share/mios/mios.toml", import.meta.url), "utf8")).root) as Style;
const login = (): string => {
  const assets = readFileSync(new URL("../../usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py", import.meta.url), "utf8");
  return assets.split('_PORTAL_LOGIN_HTML = r"""', 2)[1]?.split('"""', 1)[0] ?? "";
};

/** Size and percentage literals left in a source: anything but 0, a 1px hairline, 50% (a circle, a centre) and the
 *  whole box (100%, 100vw, 100vh/dvh/lvh, -100%/-200% off screen). */
function literals(source: string): string[] {
  const allowed = new Set(["0px", "1px", "50%", "100%", "-50%", "-100%", "-200%", "100vw", "100vh", "100dvh", "100lvh"]);
  return [...source.matchAll(/-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt)(?![\w-])/g)].map((m) => m[0]).filter((x) => !allowed.has(x));
}

/** The --mh-* custom properties a sheet reads that nothing in it defines. */
function undefinedVars(css: string): string[] {
  const defined = new Set([...css.matchAll(/(--mh-[a-z0-9-]+)\s*:/g)].map((m) => m[1]));
  // Set by the page's script (app.ts setStyle) or with a fallback in the rule itself.
  defined.add("--mh-device-px");
  return [...new Set([...css.matchAll(/var\((--mh-[a-z0-9-]+)/g)].map((m) => m[1]))].filter((v) => !defined.has(v));
}

test("installed Portal expands its common canvas, not the web or embedded viewport", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(css, /html\{background:var\(--c-page\);overscroll-behavior:none\}/);
  assert.match(css, /:root\[data-embed\]\{background:transparent;overscroll-behavior:auto\}/);
  assert.match(css, /--mh-viewport:100vh/);
  assert.match(css, /@supports\(height:100dvh\)\{:root\{--mh-viewport:100dvh\}\}/);
  assert.match(css, /@media\(display-mode:standalone\),\(display-mode:fullscreen\)\{\s*@supports\(height:100lvh\)\{:root:not\(\[data-embed\]\)\{--mh-viewport:100lvh\}\}/);
  assert.match(css, /\.mh-shell\{[^}]*height:var\(--mh-viewport\)\}/);
});

test("header and sidebar float separately on the shared glass, including the phone drawer", () => {
  const css = homeCss(760, { radius: 24, inset: 6, fill: 22, outline: 14 }, STYLE);
  const top = css.match(/\.mh-top\{([^}]+)\}/)?.[1] ?? "";
  const side = css.match(/\.mh-side\{([^}]+)\}/)?.[1] ?? "";
  const glass = css.match(/\n\.mh-top,[^{]*\{([^}]+)\}/)?.[1] ?? "";
  for (const panel of [glass, side]) {
    assert.match(panel, /border:1px solid var\(--mh-line\);border-radius:var\(--mh-rad\)/);
    assert.match(panel, /background:var\(--mh-glass\)/);
  }
  assert.match(top, /margin:var\(--mh-shell-gap\) var\(--mh-shell-gap\) 0/);
  assert.doesNotMatch(top, /overflow:(hidden|clip)|border|background/, "nothing undoes the glass or cuts off the menus");
  assert.match(side, /margin:var\(--mh-shell-gap\) 0 var\(--mh-shell-gap\) var\(--mh-shell-gap\)/);
  assert.match(css, /\.mh-shell\[data-embed="true"\]\{--mh-shell-gap:0px;grid-template-rows:0 minmax\(0,1fr\)/);
  assert.match(css, /\.mh-side\{position:fixed;[^}]*margin:var\(--mh-shell-gap\);/);
  assert.match(css, /\.mh-page\[data-framed\] iframe\{height:calc\([^}]* - var\(--mh-shell-gap\)/);
});

test("long pages can scroll to controls above the bottom and landscape safe areas", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(css, /\.mh-main\{[^}]*overflow:auto;[^}]*padding:[^}]*var\(--mh-safe-right\)[^}]*var\(--mh-safe-bottom\)[^}]*var\(--mh-safe-left\)/);
  assert.match(css, /\.mh-top\{[^}]*padding:env\(safe-area-inset-top\)[^}]*var\(--mh-safe-right\)[^}]*var\(--mh-safe-left\)/);
  assert.match(css, /\.mh-savebar\{[^}]*padding-bottom:calc\(var\(--mh-sp-5\) \+ env\(safe-area-inset-bottom\)\)/);
});

test("sign-in covers the PWA viewport without losing padding around its form, on the shared glass", () => {
  const page = login();
  assert.match(page, /viewport-fit=cover/);
  assert.match(page, /html\{background:var\(--c-page\)\}/);
  assert.match(page, /@media\(display-mode:standalone\),\(display-mode:fullscreen\)\{body\{min-height:100lvh\}\}/);
  assert.match(page, /padding:[^;]*env\(safe-area-inset-bottom\)/);
  assert.match(page, /<form class="mios-glass"/, "the card is the desktop's glass");
  assert.ok(!/#[0-9A-Fa-f]{3,8}\b/.test(page), "no colour literal: the [colors] roles arrive with the shared glass");
});

test("positive: no size or percentage literal is left in the stylesheet", () => {
  assert.deepEqual(literals(readFileSync(STYLES, "utf8")), []);
});

test("positive: no size or percentage literal is left in the sign-in page", () => {
  assert.match(login(), /<style/, "the page was found");
  assert.deepEqual(literals(login()), []);
});

test("negative: a literal brought back is found", () => {
  const src = readFileSync(STYLES, "utf8");
  for (const [from, to] of [["gap:var(--mh-gap)", "gap:16px"], ["var(--mh-fs-md)", "14px"], ["var(--mh-hover-mix)", "9%"], ["var(--mh-side-width)", "16rem"]]) {
    assert.ok(src.includes(from), from);
    assert.notDeepEqual(literals(src.replace(from, to)), [], to);
  }
});

test("positive: every --mh-* property the sheet reads is defined by the SSOT tokens", () => {
  const glass = { radius: 20, inset: 6, fill: 22, outline: 14 };
  assert.deepEqual(undefinedVars(homeCss(760, glass, STYLE)), []);
  assert.deepEqual(undefinedVars(glassCss(glass, STYLE) + login()), [], "the sign-in page reads only shared tokens");
  // The bevel ring has a neutral default (zero specificity) without the desktop glass; the desktop look still wins.
  assert.match(homeCss(760, undefined, STYLE), /--mh-g-edge:0 0 transparent/);
  assert.deepEqual(undefinedVars("a{box-shadow:var(--mh-g-edge,0 0 transparent)}"), ["--mh-g-edge"], "a fallback does not hide an undefined token");
});

test("negative: a token missing from the SSOT leaves its property undefined, and the check sees it", () => {
  for (const key of ["gap_px", "touch_px", "sp_px", "font_sans", "hover_mix_pct"]) {
    const less = { ...STYLE };
    delete less[key];
    assert.notDeepEqual(undefinedVars(homeCss(760, undefined, less)), [], key);
  }
});

test("a changed [theme.portal_style] value reaches the CSS; a bad one never does", () => {
  const base = homeCss(760, undefined, STYLE);
  assert.match(base, /--mh-gap:16px;/);
  assert.match(base, /--mh-sp-1:2px;--mh-sp-2:4px;/);
  assert.match(base, /--mh-backdrop-glows-1:60rem 30rem at 12% -8%;/);
  const changed = homeCss(760, undefined, { ...STYLE, gap_px: 22, font_sans: "Inter,sans-serif", sp_px: [3, 5] });
  assert.notEqual(changed, base);
  assert.match(changed, /--mh-gap:22px;/);
  assert.match(changed, /--mh-font-sans:Inter,sans-serif;/);
  assert.match(changed, /--mh-sp-1:3px;--mh-sp-2:5px;/);
  assert.equal(styleVars({ gap_px: -1, hover_mix_pct: 140, font_sans: "x;}body{display:none", side_width_rem: "16rem", Bad: 1 }), "", "out of range, an escape and a wrong type are dropped");
  assert.equal(styleVars({ line_height: 1.5, motion_ms: 200 }), "--mh-line-height:1.5;--mh-motion:200ms;");
});

test("fluid layout: resizable sidebar, ultrawide centring, short screens and container queries from the SSOT breakpoints", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(css, /\.mh-side\{[^}]*width:var\(--mh-side-width\);min-width:var\(--mh-side-min\);max-width:var\(--mh-side-max\);resize:horizontal\}/);
  assert.match(css, /\.mh-main\{[^}]*container:page\/inline-size;[^}]*--mh-pad-side:max\(var\(--mh-pad-x\),\(100% - var\(--mh-content-max\)\) \/ 2\)/);
  assert.match(css, /@media \(max-height:520px\) and \(orientation:landscape\)\{\s*:root\{--mh-top-height:var\(--mh-top-compact\)\}/);
  assert.match(css, /@container \(min-width:560px\)\{\.mh-field/);
  assert.match(css, /@container \(min-width:840px\)\{\.mh-set-grid/);
  assert.match(css, /@container card \(max-width:360px\)\{\.mh-kv\{flex-direction:column/);
  assert.match(css, /\.mh-page-head h1\{font-size:clamp\(var\(--mh-fs-2xl\),calc\(var\(--mh-fs-xl\) \+ var\(--mh-fluid\)\),var\(--mh-fs-h1\)\)/);
  const moved = homeCss(760, undefined, { ...STYLE, short_at_px: 600, split_at_px: 500 });
  assert.match(moved, /@media \(max-height:600px\)/);
  assert.match(moved, /@container \(min-width:500px\)/);
  assert.doesNotMatch(moved, /max-height:520px|min-width:560px/);
  assert.doesNotMatch(homeCss(760), /@container|max-height:\d/, "without the SSOT no breakpoint is invented");
});

test("tables stack into cards by their own container width (split_at_px), not the phone breakpoint", () => {
  const css = homeCss(760, undefined, STYLE);
  assert.match(css, /\.mh-wrap\{[^}]*container:table\/inline-size/);
  assert.match(css, /@container table \(max-width:560px\)\{\s*\.mh-table thead\{position:absolute[^}]*clip-path:inset\(50%\)\}\s*\.mh-table :is\(tbody,tr,td\)\{display:block\}/);
  const phone = css.split("@media (max-width:760px){", 2)[1] ?? "";
  assert.doesNotMatch(phone, /\.mh-table/, "the phone block no longer decides it: a narrow card on a wide screen stacks too");
  const moved = homeCss(760, undefined, { ...STYLE, split_at_px: 480 });
  assert.match(moved, /@container table \(max-width:480px\)/);
  assert.doesNotMatch(homeCss(760), /@container table/, "without the SSOT breakpoint no table stacks");
});

test("every Portal page honours reduced transparency, forced colours and reduced motion after its glass", () => {
  const css = glassCss(undefined, STYLE);
  const at = (q: string) => css.indexOf("@media (" + q);
  for (const q of ["prefers-reduced-transparency:reduce", "forced-colors:active", "prefers-reduced-motion:reduce"]) assert.ok(at(q) > 0, q);
  assert.ok(at("prefers-reduced-transparency:reduce") > css.indexOf(".mios-glass{background:var(--mh-glass)"), "after the glass, so it wins");
  assert.match(css, /prefers-reduced-transparency:reduce\)\{:root\{--mh-glass:var\(--mh-solid\)/);
  assert.match(css, /backdrop-filter:none!important/);
});
