// AI-hint: The MiOS Portal stylesheet, laid out like Cockpit: a top bar over a resizable sidebar and the page area, one column with an off-canvas drawer at or below [portal.home].phone_max_px, a compact bar on a short (landscape phone) screen, page content centred at most [theme.portal_style].content_max_px wide (ultrawide), container queries on the page, cards and Settings. Dark and light come only from the [colors] tokens agent-pipe's theme projection puts on :root (--bg, --fg, --panel, --accent, --ok, --bad, --warn, --info, --mut); every other shade is derived from them, never a literal. Every size, step, font, mix and breakpoint is a [theme.portal_style] token of the boot data (a --mh-* custom property, styleVars); corners, padding and glass opacity are the [theme.shell] tokens; every --mh-glass surface is the desktop's glass (the hyprglass preset of the boot data: frost, specular streak, bevel ring, fresnel rim, tint), drawn as the Portal chrome draws its panels (portal-autoconfig.cfg.tmpl miosPanelSheet / miosEdgeLight). glassCss is the part every Portal page shares; agent-pipe's portal_glass.glass_css is its port, kept identical by test_mios_portal_home.py.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py (glass_css, style_tokens), /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py (glass_tokens), /usr/share/mios/mios.toml [colors] [theme.shell] [theme.portal_style] [portal.home] [desktop.hyprland.hyprglass]
// AI-functions: styleVar, styleVars, styleOf, styleValid, withVendorStyle, glassLook, glassSurfaces, ACCESS_CSS, glassCss, homeCss

import type { Glass, GlassPigment, GlassTheme, Style, StyleValue } from "./facts.ts";

function bounded(n: number | undefined, low: number, high: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n) : fallback;
}

/** A finite number within [low, high], else the fallback; kept to four decimals. */
function real(n: number | undefined, low: number, high: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n * 1e4) / 1e4 : fallback;
}

/** A [theme.portal_style] key's unit suffix: [CSS unit, the largest value it may take]. No suffix: a plain number up to 16. */
const STYLE_UNITS: [string, string, number][] = [["_px", "px", 4096], ["_rem", "rem", 256], ["_pct", "%", 100], ["_vw", "vw", 100],
  ["_dvh", "dvh", 100], ["_ch", "ch", 256], ["_ms", "ms", 10000]];
const STYLE_KEY = /^[a-z][a-z0-9_]{0,40}$/;
/** A string token: a font stack or a gradient's size and centre; nothing that can end a declaration or a rule. */
const STYLE_TEXT = /^[A-Za-z0-9 ,.'"%()+\-/]{1,160}$/;

/** One token as [custom property, value], or null for a key or value the page does not take. */
export function styleVar(key: string, value: StyleValue): [string, string] | null {
  if (!STYLE_KEY.test(key) || Array.isArray(value)) return null;
  const [suffix, unit, high] = STYLE_UNITS.find(([s]) => key.endsWith(s)) || ["", "", 16];
  const name = "--mh-" + key.slice(0, key.length - suffix.length).replace(/_/g, "-");
  if (typeof value === "string") return !suffix && STYLE_TEXT.test(value) ? [name, value] : null;
  return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= high ? [name, value + unit] : null;
}

/** Every token as custom-property declarations, in the table's order; a list is one property per item (-1, -2, ..). */
export function styleVars(style: Style | undefined): string {
  let out = "";
  for (const [key, value] of Object.entries(style || {})) {
    const suffix = (STYLE_UNITS.find(([s]) => key.endsWith(s)) || [""])[0], stem = key.slice(0, key.length - suffix.length);
    const items: [string, StyleValue][] = Array.isArray(value) ? value.map((v, i) => [stem + "_" + (i + 1) + suffix, v]) : [[key, value]];
    for (const [k, v] of items) {
      const kv = styleVar(k, v);
      if (kv) out += kv[0] + ":" + kv[1] + ";";
    }
  }
  return out;
}

/** [theme.portal_style] of a parsed settings file (the Settings page as a file has no Portal to resolve it). */
export function styleOf(root: unknown): Style | undefined {
  const theme = root && typeof root === "object" ? (root as Record<string, unknown>).theme : undefined;
  const style = theme && typeof theme === "object" ? (theme as Record<string, unknown>).portal_style : undefined;
  if (!style || typeof style !== "object" || Array.isArray(style)) return undefined;
  // A parsed number keeps its spelling ({ raw }); the page takes its value.
  const value = (v: unknown): StyleValue => (v && typeof v === "object" && typeof (v as { raw?: unknown }).raw === "string"
    ? Number((v as { raw: string }).raw.replace(/_/g, "")) : v as StyleValue);
  return Object.fromEntries(Object.entries(style).map(([k, v]) => [k, Array.isArray(v) ? v.map(value) as StyleValue : value(v)]));
}

/** The vendor [theme.portal_style] table as it was when the bundle was built: bundle.ts reads it from
 *  usr/share/mios/mios.toml (the same SSOT) and declares it at the top of home.js, so a host whose installed mios.toml is
 *  older than its Portal (no table, or keys missing) still has every token. Absent when a module is loaded on its own. */
declare const MIOS_VENDOR_STYLE: Style | undefined;

/** A token the page takes: a valid value, or a non-empty list of valid items. */
export function styleValid(key: string, value: StyleValue | undefined): boolean {
  if (value === undefined || value === null) return false;
  if (!Array.isArray(value)) return styleVar(key, value) !== null;
  const suffix = (STYLE_UNITS.find(([s]) => key.endsWith(s)) || [""])[0], stem = key.slice(0, key.length - suffix.length);
  return value.length > 0 && value.every((v, i) => styleVar(stem + "_" + (i + 1) + suffix, v as StyleValue) !== null);
}

/** The boot data's tokens over the build-time vendor table, key by key: a boot value wins when the page takes it,
 *  else the build's; a key only the boot data has is kept after them. `vendor` defaults to the build's table. */
export function withVendorStyle(style: Style | undefined, vendor?: Style): Style {
  const base = vendor || (typeof MIOS_VENDOR_STYLE !== "undefined" ? MIOS_VENDOR_STYLE : undefined) || {};
  const given = style || {};
  const out: Style = {};
  for (const [k, v] of Object.entries(base)) out[k] = styleValid(k, given[k]) ? given[k] : v;
  for (const [k, v] of Object.entries(given)) if (!(k in out)) out[k] = v;
  return out;
}

/** A breakpoint token as a number (a media or container query cannot read a custom property). */
function at(style: Style | undefined, key: string): number | undefined {
  const v = style && style[key];
  return typeof v === "number" && styleVar(key, v) ? v : undefined;
}

/** A palette role at a level: its [colors] name through the theme projection on :root (else the fallback token). */
function pigment(p: GlassPigment | undefined, gain: number, fallback: string): string {
  const name = p && typeof p.name === "string" && /^[a-z][a-z0-9_]{0,40}$/.test(p.name) ? p.name.replace(/_/g, "-") : fallback;
  const pct = Math.round(Math.min(1, real(p && p.alpha, 0, 16, 1) * gain) * 1e4) / 100;
  const colour = name === fallback ? `var(--${name})` : `var(--${name},var(--${fallback}))`;
  return `color-mix(in srgb,${colour} ${pct}%,transparent)`;
}

/** The custom properties of one glass theme, as the desktop draws a window's glass (hyprglass, mios-gen):
 *  --mh-g-filter  the frost: one gaussian of the preset's sigma 4 x blur_strength x sqrt(blur_iterations) DEVICE px
 *                 (frost, from agent-pipe), so it is scaled by --mh-device-px as the Portal chrome scales its panels'
 *                 (--mios-device-px), with the theme's saturation, brightness and contrast;
 *  --mh-g-tint    the preset's tint (palette_tint at tint_alpha) over the shell's fill;
 *  --mh-g-spec    the specular streak, lit from specular_angle (clockwise degrees, 0 = from the top), fading over the
 *                 edge pass width;
 *  --mh-g-edge    the bevel ring (the lit side in palette_bevel at bevel_strength x bevel_alpha, the side across from
 *                 bevel_angle dark at bevel_shadow, over bevel_size px) and the fresnel rim (palette_fresnel at
 *                 fresnel_strength x fresnel_alpha) along the outline.
 *  Every strength is drawn twice, as the compositor draws it (the pane and its edge pass: gain 1 + edge_pass). */
export function glassLook(look: GlassTheme, edgePass: number, edgeWidth: number): string {
  const gain = 1 + real(edgePass, 0, 4, 0);
  const frost = real(look.frost, 0, 256, 0);
  const size = real(look.bevel_size, 0, 64, 0);
  const width = real(edgeWidth, 0, 256, 0) || size;
  const spec = (real(look.specular_angle, 0, 360, 0) + 180) % 360;
  // Give the rim a radial lobe whose center follows the same lighting angle as the desktop.
  const lightAngle = spec * Math.PI / 180;
  const lightX = Math.sin(lightAngle), lightY = Math.cos(lightAngle);
  const rimX = Math.round(50 - 50 * lightX), rimY = Math.round(50 + 50 * lightY);
  const rimDepth = Math.round(width * 3 * 1e3) / 1e3;
  const rimSpan = "calc(100% * 2 / 3)";
  const rimAxes = Math.abs(lightY) >= Math.abs(lightX) ? `${rimSpan} ${rimDepth}px` : `${rimDepth}px ${rimSpan}`;
  const turn = (real(look.bevel_angle, 0, 360, 0) * Math.PI) / 180;
  const off = (v: number) => Math.round(v * (size / 4) * 1e3) / 1e3 + 0;
  const dx = off(-Math.sin(turn)), dy = off(Math.cos(turn)), soft = Math.round((size / 2) * 1e3) / 1e3;
  const lit = pigment({ name: look.bevel && look.bevel.name, alpha: real(look.bevel && look.bevel.alpha, 0, 1, 1) * real(look.bevel_strength, 0, 4, 0) }, gain, "fg");
  const shade = pigment({ name: "bg", alpha: real(look.bevel_shadow, 0, 4, 0) }, gain, "bg");
  const rim = pigment({ name: look.fresnel && look.fresnel.name, alpha: real(look.fresnel && look.fresnel.alpha, 0, 1, 1) * real(look.fresnel_strength, 0, 4, 0) }, gain, "subtle");
  const streak = pigment({ name: look.bevel && look.bevel.name, alpha: real(look.specular_strength, 0, 4, 0) }, gain, "fg");
  return `--mh-g-filter:blur(calc(${frost} * var(--mh-device-px,1px))) saturate(${real(look.saturation, 0, 4, 1)}) brightness(${real(look.brightness, 0, 4, 1)}) contrast(${real(look.contrast, 0, 4, 1)});` +
    `--mh-g-tint:${pigment(look.tint, 1, "bg")};` +
    `--mh-g-spec:linear-gradient(${spec}deg,${streak},transparent ${width}px),radial-gradient(ellipse ${rimAxes} at ${rimX}% ${rimY}%,${rim},transparent);` +
    `--mh-g-edge:inset ${dx}px ${dy}px ${soft}px ${lit},inset ${-dx + 0}px ${-dy + 0}px ${soft}px ${shade},inset 0 0 ${width}px ${rim}`;
}

/** Every selector whose rule paints normal or raised glass: the surfaces that take the desktop's glass. */
export function glassSurfaces(css: string): string[] {
  const out: string[] = [];
  for (const m of css.matchAll(/(?:^|\})([^{}@]+)\{[^}]*background:var\(--mh-(?:glass|raised)\)/g)) {
    for (const sel of m[1].split(",").map((x) => x.trim())) if (sel && !out.includes(sel)) out.push(sel);
  }
  return out;
}

/** What every Portal page asks of the person's settings, after the glass: prefers-reduced-transparency drops the frost
 *  and the see-through fill for the solid surface (--mh-solid), forced-colors gives every surface the system colours
 *  and an outline, prefers-reduced-motion stops every transition and animation. Shared by glassCss and agent-pipe's
 *  portal_glass.glass_css_of (ACCESS_CSS there), so the sign-in, desktop, terminal and offline pages honour them too. */
export const ACCESS_CSS = `@media (prefers-reduced-transparency:reduce){:root{--mh-glass:var(--mh-solid);--mh-fill-tint:var(--mh-solid);--mh-raised:var(--mh-solid);--mh-backdrop:var(--c-page);--mh-g-edge:0 0 transparent}
*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important}}
@media (forced-colors:active){:root{--mh-glass:Canvas;--mh-solid:Canvas;--mh-line:CanvasText;--mh-hover:Canvas;--mh-raised:Canvas;--mh-backdrop:Canvas}
*,::before,::after{-webkit-backdrop-filter:none!important;backdrop-filter:none!important;box-shadow:none!important}
.mios-glass{border-color:CanvasText}:focus-visible{outline-color:Highlight}}
@media (prefers-reduced-motion:reduce){*,::before,::after{animation:none!important;transition:none!important;scroll-behavior:auto!important}}
`;

/** What every Portal page shares (the home shell, and through agent-pipe's port portal_glass.glass_css the sign-in,
 *  terminal and desktop pages and GET /portal/glass.css): the [theme.shell] corner, padding, fill and outline, every
 *  [theme.portal_style] token, the dark and light roles derived from [colors], the surfaces (--mh-glass, --mh-solid,
 *  --mh-hover, --mh-line, --mh-dim, --mh-shadow), the desktop's glass in both themes, and .mios-glass: one class that
 *  makes any element a glass panel. Every token is bounded, so a bad SSOT value cannot break a rule. */
export function glassCss(glass?: Glass, style?: Style): string {
  const gRad = glass && glass.radius != null ? glass.radius : (style && style.radius_px != null ? style.radius_px : (style && style.rad_px));
  const gInset = glass && glass.inset != null ? glass.inset : (style && style.inset_px);
  const gFill = glass && glass.fill != null ? glass.fill : (style && (style.fill_opacity_pct != null ? style.fill_opacity_pct : style.fill_pct));
  const gLine = glass && glass.outline != null ? glass.outline : (style && (style.outline_opacity_pct != null ? style.outline_opacity_pct : style.outline_pct));
  const rad = bounded(gRad as number, 0, 4096, 20), inset = bounded(gInset as number, 0, 24, 6);
  const fill = bounded(gFill as number, 0, 100, 22), line = bounded(gLine as number, 0, 100, 14);
  const page = bounded(glass?.page, 0, 100, 62);
  const dock = bounded(glass?.dock_height, 0, 128, 56), margin = bounded(glass?.edge_margin, 0, 64, 8);
  // CSS's superellipse parameter is log2(p), not the desktop exponent p itself.
  const corner = Math.round(Math.log2(real(glass?.corner_power, 2, 10, 2)) * 1e4) / 1e4;
  const dark = glass && glass.dark, light = (glass && glass.light) || dark;
  const desk = dark && light
    ? `:root{${glassLook(dark, glass!.edge_pass as number, glass!.edge_width as number)};
--mh-glass:var(--mh-g-spec),linear-gradient(var(--mh-g-tint),var(--mh-g-tint)),var(--mh-fill-tint)}
:root[data-theme=light]{${glassLook(light, glass!.edge_pass as number, glass!.edge_width as number)}}
.mios-glass{box-shadow:var(--mh-g-edge),var(--mh-elevation)}
@supports ((backdrop-filter:blur(1px)) or (-webkit-backdrop-filter:blur(1px))){.mios-glass{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}}
` : "";
  return `
:root{color-scheme:dark;${styleVars(style)}--mh-rad:${rad}px;--mh-inset:${inset}px;--mh-fill:${fill}%;--mh-outline:${line}%;--mh-page-alpha:${page}%;
--mh-dock-height:${dock}px;--mh-edge-margin:${margin}px;--mh-corner-k:${corner};--mh-radius:var(--mh-rad);--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));
--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) var(--mh-link-mix),var(--fg));
--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) var(--mh-bad-mix),var(--fg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-warn-mix),var(--fg));
--c-glow:color-mix(in srgb,var(--accent) var(--mh-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-shade-mix),transparent)}
:root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);
--c-ok:color-mix(in srgb,var(--ok) var(--mh-light-ok-mix),var(--bg));--c-bad:color-mix(in srgb,var(--bad) var(--mh-light-bad-mix),var(--bg));--c-warn:color-mix(in srgb,var(--warn) var(--mh-light-warn-mix),var(--bg));
--c-glow:color-mix(in srgb,var(--info) var(--mh-light-glow-mix),transparent);--c-shade:color-mix(in srgb,var(--bg) var(--mh-light-shade-mix),transparent)}
@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) var(--mh-light-page) calc(c * var(--mh-light-page-chroma)) h);--c-tint:oklch(from var(--fg) var(--mh-light-tint) calc(c * var(--mh-light-tint-chroma)) h)}}
:root{--mh-fill-tint:color-mix(in srgb,var(--c-tint) var(--mh-fill),transparent);--mh-glass:var(--mh-fill-tint);
--mh-solid:color-mix(in srgb,var(--c-tint) var(--mh-solid-mix),var(--c-page));--mh-page-tint:color-mix(in srgb,var(--c-page) var(--mh-page-alpha),transparent);--mh-raised:linear-gradient(var(--mh-page-tint),var(--mh-page-tint)),var(--mh-glass);--mh-backdrop:radial-gradient(var(--mh-backdrop-glows-1),var(--c-glow),transparent var(--mh-backdrop-fade)),radial-gradient(var(--mh-backdrop-glows-2),color-mix(in srgb,var(--panel) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at right var(--mh-backdrop-fade),color-mix(in srgb,var(--ok2,var(--ok)) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse at left var(--mh-solid-mix),color-mix(in srgb,var(--accent) var(--mh-backdrop-panel-mix),transparent),transparent var(--mh-backdrop-fade)),radial-gradient(ellipse farthest-side at left bottom,transparent var(--mh-solid-mix),var(--c-glow) var(--mh-backdrop-fade),transparent calc(var(--mh-backdrop-fade) + var(--mh-inset))),var(--mh-page-tint);
--mh-hover:color-mix(in srgb,var(--c-text) var(--mh-hover-mix),transparent);--mh-line:color-mix(in srgb,var(--c-text) var(--mh-outline),transparent);
--mh-dim:color-mix(in srgb,var(--c-text) var(--mh-dim-mix),var(--c-page));--mh-shadow:var(--c-shade);
--mh-elevation:0 var(--mh-shadow-y) var(--mh-shadow-blur) var(--mh-shadow)}
.mios-glass{background:var(--mh-glass);color:var(--c-text);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
@supports (corner-shape:superellipse(1)){:where(.mios-glass,.mh-top,.mh-ask-row,.mh-ask-row .mh-btn,.mh-drop,.mh-side,.mh-card,.mh-wrap,.mh-banner,.mh-frame){corner-shape:superellipse(var(--mh-corner-k))}}
${desk}${ACCESS_CSS}`;
}

/** The home shell's stylesheet for a phone breakpoint, the glass tokens and the [theme.portal_style] tokens. */
export function homeCss(phoneMaxPx: number, glass?: Glass, style?: Style): string {
  const phone = bounded(phoneMaxPx, 320, 2000, 760);
  const sheet = homeSheet(phone, style, "");
  if (!glass || !glass.dark) return glassCss(glass, style) + sheet;
  // The desktop's glass on every --mh-glass surface: its layers ride on --mh-glass, the ring and the frost on the
  // surfaces (:where, so a rule that gives a surface its own shadow, the phone drawer's, still wins).
  const surfaces = ":where(" + glassSurfaces(sheet).join(",") + ")";
  return glassCss(glass, style) + homeSheet(phone, style, `${surfaces}{box-shadow:var(--mh-g-edge)}
@supports ((backdrop-filter:blur(1px)) or (-webkit-backdrop-filter:blur(1px))){${surfaces}{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}}
`);
}

/** The sheet itself; `glass` (the desktop's glass on the surfaces, or nothing) goes before the motion and phone blocks.
 *  Steps are var(--mh-sp-N) ([theme.portal_style].sp_px), sizes and mixes their own --mh-* tokens. */
function homeSheet(phone: number, style: Style | undefined, glass: string): string {
  const short = at(style, "short_at_px"), split = at(style, "split_at_px"), wide = at(style, "settings_at_px"), narrow = at(style, "narrow_at_px");
  return `*{box-sizing:border-box}
html,body{height:100%}
html{background:var(--c-page);overscroll-behavior:none}
:root[data-embed]{background:transparent;overscroll-behavior:auto}
:root[data-mios-native-backdrop="true"],:root[data-mios-native-backdrop="true"] body{background:transparent;background-image:none}
:where(:root){--mh-g-edge:0 0 transparent}
:root{--mios-native-backdrop-contract:1;--mh-viewport:100vh;--mh-screen-top:env(safe-area-inset-top,0px);--mh-screen-bottom:env(safe-area-inset-bottom,0px);--mh-safe-top:env(safe-area-inset-top,0px);--mh-safe-bottom:env(safe-area-inset-bottom,0px);--mh-safe-left:env(safe-area-inset-left,0px);--mh-safe-right:env(safe-area-inset-right,0px)}
@supports(height:100dvh){:root{--mh-viewport:100dvh}}
@media(display-mode:standalone),(display-mode:fullscreen){
@supports(height:100lvh){:root:not([data-embed]){--mh-viewport:100lvh}}
}
*{scrollbar-width:thin;scrollbar-color:color-mix(in srgb,var(--c-text) var(--mh-scrollbar-mix),transparent) transparent}
::placeholder{color:var(--mh-dim);opacity:1}
body{margin:0;background:var(--mh-backdrop);
color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);-webkit-text-size-adjust:100%}
/* Wallpaper is a noninteractive scene behind content, not a frosted or opaque page panel. */
#mh-root{position:relative;z-index:1}
#mh-living-wallpaper{position:fixed;inset:0;width:100%;height:100%;border:0;z-index:0;pointer-events:none;opacity:0}
#mh-living-wallpaper[data-ready]{opacity:1}
:root[data-embed] body{background:none}
:root[data-mios-native-backdrop="true"] #mh-living-wallpaper,:root[data-embed] #mh-living-wallpaper{display:none}
@media (prefers-reduced-motion:reduce),(prefers-reduced-transparency:reduce),(forced-colors:active){
#mh-living-wallpaper{display:none}}
@media (prefers-reduced-motion:reduce){
:root[data-mios-native-backdrop="true"],:root[data-mios-native-backdrop="true"] body{background:transparent;background-image:none}}
@media (prefers-reduced-transparency:reduce){
:root:not([data-embed]),:root:not([data-embed]) body{background:var(--c-page)}}
@media (forced-colors:active){
:root:not([data-embed]),:root:not([data-embed]) body{background:Canvas}}
h1,h2,h3,p{margin:0}
a{color:var(--c-link);text-decoration:none}
a:hover{text-decoration:underline}
:focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}
h1:focus,main:focus{outline:none}
[hidden]{display:none!important}
code,pre{font-family:var(--mh-font-mono);font-size:var(--mh-fs-sm);overflow-wrap:anywhere}
.mh-shell{--mh-shell-gap:var(--mh-sp-4);display:grid;grid-template-columns:auto minmax(0,1fr);grid-template-rows:auto minmax(0,1fr);
grid-template-areas:"top top" "side main";height:var(--mh-viewport)}
.mh-shell[data-nav-hidden="true"],.mh-shell[data-embed="true"]{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-nav-hidden="true"] .mh-side,.mh-shell[data-embed="true"] :is(.mh-top,.mh-side,.mh-scrim,.mh-page-head){display:none}
.mh-shell[data-embed="true"]{--mh-shell-gap:0px;grid-template-rows:0 minmax(0,1fr)}
.mh-shell[data-portal-dock]{grid-template-rows:auto minmax(0,1fr) auto;grid-template-areas:"top top" "side main" "dock dock"}
.mh-shell[data-portal-dock][data-nav-hidden="true"]{grid-template-areas:"top" "main" "dock"}
.mh-shell[data-portal-dock][data-embed="true"]{grid-template-rows:0 minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-embed="true"] .mh-portal-dock,:root[data-mios-native-dock="true"] .mh-portal-dock{display:none}
[data-native-menu]{display:contents}
:root[data-mios-native-dock="true"] .mh-shell[data-portal-dock]:not([data-embed="true"]){grid-template-rows:auto minmax(0,1fr);grid-template-areas:"top top" "side main"}
:root[data-mios-native-dock="true"] .mh-shell[data-portal-dock][data-nav-hidden="true"]:not([data-embed="true"]){grid-template-areas:"top" "main"}
.mh-portal-dock{grid-area:dock;justify-self:center;display:flex;align-items:center;gap:var(--mh-inset);padding:var(--mh-inset);max-width:calc(100% - 2 * var(--mh-edge-margin));min-height:var(--mh-dock-height);border-radius:var(--mh-rad);background:var(--mh-glass);margin:var(--mh-edge-margin) max(var(--mh-edge-margin),var(--mh-safe-right)) calc(var(--mh-edge-margin) + env(safe-area-inset-bottom)) max(var(--mh-edge-margin),var(--mh-safe-left))}
.mh-portal-dock :is(a,button){display:inline-flex;align-items:center;justify-content:center;min-height:var(--mh-touch);min-width:var(--mh-touch);padding:0 var(--mh-sp-5);background:transparent;color:var(--c-text);font:inherit;font-size:var(--mh-fs-sm);border:0;border-radius:var(--mh-rad-in);cursor:pointer}
.mh-portal-dock svg,[data-native-menu] .mh-burger svg{width:var(--mh-fs-icon);height:var(--mh-fs-icon);pointer-events:none}
.mh-portal-dock :is(a,button):hover{background:var(--mh-hover);text-decoration:none}
.mh-skip{position:fixed;left:var(--mh-sp-6);top:0;transform:translateY(-200%);z-index:99;padding:var(--mh-sp-5) var(--mh-sp-7);background:var(--mh-raised);border-radius:var(--mh-rad-in)}
.mh-skip:focus{transform:translateY(var(--mh-sp-4))}
.mh-ask-row,.mh-card{background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
.mh-top{grid-area:top;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);display:flex;align-items:center;gap:var(--mh-sp-4);min-height:calc(var(--mh-top-height) + var(--mh-safe-top));padding:env(safe-area-inset-top) calc(var(--mh-sp-6) + var(--mh-safe-right)) 0 calc(var(--mh-sp-4) + var(--mh-safe-left));
margin:var(--mh-shell-gap) var(--mh-shell-gap) 0;min-width:0;position:relative;z-index:60}
.mh-brand{font-weight:700;font-size:var(--mh-fs-brand);color:var(--c-text);white-space:nowrap;padding-right:var(--mh-sp-4)}
.mh-brand b{color:var(--accent)}
.mh-spacer{flex:1}
[data-native-menu] .mh-burger{display:inline-flex;align-items:center;justify-content:center;min-width:var(--mh-touch);min-height:var(--mh-touch);background:transparent;border:0;border-radius:var(--mh-pill);color:var(--c-text);font-size:var(--mh-fs-icon);cursor:pointer}

.mh-caret{flex:none;width:var(--mh-sp-3);height:var(--mh-sp-3);border-right:var(--mh-focus) solid currentColor;border-bottom:var(--mh-focus) solid currentColor;transform:rotate(45deg)}
.mh-menu[open]>summary .mh-caret{transform:rotate(225deg)}
[data-native-menu] .mh-burger:hover,.mh-menu>summary:hover,.mh-menu[open]>summary{background:var(--mh-hover)}
.mh-menu{position:relative;min-width:0}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:var(--mh-sp-4);min-height:var(--mh-touch);padding:0 var(--mh-sp-6);border-radius:var(--mh-pill)}
.mh-menu>summary::-webkit-details-marker,.mh-hostcard>summary::-webkit-details-marker{display:none}
.mh-drop{position:absolute;right:0;top:calc(100% + var(--mh-sp-3));min-width:var(--mh-menu-width);max-height:var(--mh-popover-max);overflow:auto;z-index:70;background:var(--mh-raised);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:calc(var(--mh-inset) + var(--mh-sp-1));box-shadow:var(--mh-g-edge,0 0 transparent),var(--mh-elevation)}
.mh-hostswitch .mh-drop{left:0;right:auto;width:var(--mh-switcher-width);max-width:calc(100vw - var(--mh-sp-10))}
.mh-drop h2{font-size:var(--mh-fs-sm);font-weight:600;color:var(--mh-dim);padding:var(--mh-sp-3) var(--mh-sp-5)}
.mh-drop>a,.mh-drop>button{display:flex;width:100%;align-items:center;min-height:var(--mh-touch);padding:0 var(--mh-sp-6);border-radius:var(--mh-rad-in);color:var(--c-text);background:transparent;border:0;font:inherit;cursor:pointer}
.mh-drop>a:hover,.mh-drop>button:hover{background:var(--mh-hover);text-decoration:none}
.mh-drop .mh-seg{margin:var(--mh-sp-1) var(--mh-sp-2) var(--mh-sp-4)}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:var(--mh-line-height-tight)}
.mh-hostname :is(b,small){white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small,.mh-hostlist small,.mh-caret,.mh-nav-link small{color:var(--mh-dim);font-size:var(--mh-fs-xs)}
.mh-hostlist,.mh-nav ul,.mh-sessions,.mh-notices,.mh-recent,.mh-results{list-style:none;margin:0;padding:0}
.mh-host-item{display:flex;align-items:center;gap:var(--mh-sp-5);min-height:var(--mh-touch);padding:0 var(--mh-sp-6);border-radius:var(--mh-rad-in);color:var(--c-text)}
.mh-host-item:hover{background:var(--mh-hover);text-decoration:none}
.mh-host-item[aria-current]{background:var(--mh-hover);font-weight:600}
.mh-host-item small{margin-left:auto;font-weight:400}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;
margin:var(--mh-shell-gap) 0 var(--mh-shell-gap) var(--mh-shell-gap);border:1px solid var(--mh-line);border-radius:var(--mh-rad);background:var(--mh-glass);padding-bottom:env(safe-area-inset-bottom);
width:var(--mh-side-width);min-width:var(--mh-side-min);max-width:var(--mh-side-max);resize:horizontal}
.mh-filter{padding:var(--mh-sp-7) var(--mh-sp-6) var(--mh-sp-3);position:sticky;top:0}
.mh-filter input,.mh-form input,.mh-form select{width:100%;min-height:var(--mh-field);background:var(--mh-hover);color:var(--c-text);border:1px solid var(--mh-line);border-radius:var(--mh-pill);padding:0 var(--mh-sp-8);font:inherit;font-size:var(--mh-fs-md)}
.mh-nav{padding:var(--mh-sp-2) var(--mh-sp-4) var(--mh-sp-8)}
.mh-nav-group{margin-top:var(--mh-sp-5)}
.mh-nav-group h2{font-size:var(--mh-fs-sm);font-weight:600;color:var(--mh-dim);padding:var(--mh-sp-3) var(--mh-sp-6) var(--mh-sp-2)}
.mh-nav-link{display:flex;align-items:center;gap:var(--mh-sp-5);min-height:var(--mh-row);padding:0 var(--mh-sp-6);color:var(--c-text);border-radius:var(--mh-pill)}
.mh-nav-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-nav-link.active{background:color-mix(in srgb,var(--accent) var(--mh-active-mix),transparent);font-weight:600}
.mh-nav-link small{margin-left:auto}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;container:page/inline-size;
--mh-pad-x:var(--mh-sp-11);--mh-pad-top:var(--mh-sp-10);--mh-pad-bottom:var(--mh-sp-12);--mh-pad-side:max(var(--mh-pad-x),(100% - var(--mh-content-max)) / 2);
padding:var(--mh-pad-top) calc(var(--mh-pad-side) + var(--mh-safe-right)) calc(var(--mh-pad-bottom) + var(--mh-safe-bottom)) calc(var(--mh-pad-side) + var(--mh-safe-left))}
.mh-page[data-all] [data-self]{display:none}
.mh-page-head{display:flex;align-items:center;gap:var(--mh-sp-3) var(--mh-sp-7);flex-wrap:wrap;margin:0 0 var(--mh-sp-9)}
.mh-page-head h1{font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));font-weight:600;line-height:var(--mh-line-height-tight)}
.mh-head{display:contents}
.mh-note{color:var(--mh-dim);font-size:var(--mh-fs-md)}
.mh-section{margin:0 0 var(--mh-sp-10)}
.mh-section>h2{font-size:var(--mh-fs-xl);font-weight:600;margin:0 0 var(--mh-sp-5)}
.mh-doc{margin:calc(-1 * var(--mh-sp-3)) 0 var(--mh-sp-6);color:var(--mh-dim);font-size:var(--mh-fs-note);max-width:var(--mh-measure)}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,var(--mh-card-min)),1fr));align-items:start}
.mh-grid.wide{grid-template-columns:repeat(auto-fit,minmax(min(100%,var(--mh-card-wide-min)),1fr));align-items:stretch}
.mh-grid+.mh-section,.mh-actions+.mh-grid{margin-top:var(--mh-sp-10)}
.mh-actions+:is(.mh-grid,.mh-hostcard){margin-top:var(--mh-sp-7);align-items:start}
.mh-card{padding:var(--mh-sp-8) var(--mh-sp-9);min-width:0;container:card/inline-size}
.mh-card.full{grid-column:1/-1}
.mh-card>h2{font-size:var(--mh-fs-xl);font-weight:600;margin:0 0 var(--mh-sp-6)}
.mh-card.down{border-color:color-mix(in srgb,var(--c-bad) var(--mh-down-mix),var(--mh-line))}
.mh-card.off :is(h3,.mh-kv,.mh-meta){opacity:var(--mh-off-opacity)}
.mh-card.mh-hit{outline:var(--mh-focus) solid var(--accent);outline-offset:var(--mh-focus)}
.mh-card h3,.mh-status-row{margin:0 0 var(--mh-sp-3);font-size:var(--mh-fs-lg);font-weight:600;display:flex;align-items:center;gap:var(--mh-sp-4);min-width:0}
.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-pin{margin-left:auto;min-height:var(--mh-compact);padding:0 var(--mh-sp-5);border:0;border-radius:var(--mh-pill);background:transparent;color:var(--mh-dim);font:inherit;font-size:var(--mh-fs-sm);font-weight:400;cursor:pointer}
.mh-pin:hover,.mh-pin[aria-pressed=true]{background:var(--mh-hover);color:var(--c-text)}
.mh-off{font-size:var(--mh-fs-md);margin:var(--mh-sp-2) 0;color:var(--mh-dim)}
.mh-off b,.mh-warning{color:var(--c-bad)}
.mh-warning{font-size:var(--mh-fs-note);margin-top:var(--mh-sp-3)}
.mh-kv{display:flex;gap:var(--mh-sp-5);font-size:var(--mh-fs-md);margin:var(--mh-sp-2) 0;min-width:0}
.mh-kv b{font-weight:400;color:var(--mh-dim);min-width:var(--mh-label-width);flex:none}
.mh-kv code{font-family:inherit;font-size:inherit}
.mh-meta{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-3) var(--mh-sp-6);font-size:var(--mh-fs-sm);color:var(--mh-dim);margin-top:var(--mh-sp-3)}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:var(--mh-fs-xs);font-weight:400;padding:1px var(--mh-sp-5);border-radius:var(--mh-pill);border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--c-ok)}
.mh-badge.bad{color:var(--c-bad)}
.mh-badge.warn{color:var(--c-warn)}
.mh-dot{display:inline-block;width:var(--mh-dot);height:var(--mh-dot);border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--c-ok)}
.mh-dot.bad{background:var(--c-bad)}
.mh-dot.warn{background:var(--c-warn)}
.mh-dot.muted{background:transparent;border:var(--mh-focus) solid var(--mh-dim)}
.mh-actions{display:flex;flex-wrap:wrap;gap:var(--mh-sp-4);margin-top:var(--mh-sp-6)}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;min-height:var(--mh-control);padding:0 var(--mh-sp-8);border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--c-link);text-decoration:none}
.mh-btn.primary{background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border-color:transparent;color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}
.mh-btn.danger{border-color:var(--c-bad)}
.mh-links{display:flex;flex-wrap:wrap;gap:var(--mh-sp-2) var(--mh-sp-7);font-size:var(--mh-fs-sm);margin-top:var(--mh-sp-5)}
.mh-state{border:1px dashed var(--mh-line);border-radius:var(--mh-rad);padding:var(--mh-sp-9) var(--mh-sp-9);font-size:var(--mh-fs-md);color:var(--mh-dim)}
.mh-state h3{font-size:var(--mh-fs-lg);font-weight:600;color:var(--c-text)}
.mh-state p{margin-top:var(--mh-sp-2)}
.mh-state:is(.off,.error){border-style:solid;border-color:color-mix(in srgb,var(--c-bad) var(--mh-down-mix),var(--mh-line))}
.mh-card .mh-state,.mh-foot .mh-state{padding:0;border:0}
.mh-frame>.mh-state{border:0}
.mh-wrap{position:relative;overflow-x:auto;container:table/inline-size;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
.mh-table{width:100%;border-collapse:collapse;font-size:var(--mh-fs-md)}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:var(--mh-fs-note);padding:var(--mh-sp-5) var(--mh-sp-8)}
.mh-table td{padding:var(--mh-sp-5) var(--mh-sp-8);border-top:1px solid var(--mh-line);vertical-align:middle;font-variant-numeric:tabular-nums}
.mh-notices li,.mh-sessions li{display:flex;align-items:center;gap:var(--mh-sp-5);padding:var(--mh-sp-4) 0;border-top:1px solid var(--mh-line);font-size:var(--mh-fs-md);min-width:0}
.mh-notices li:first-child{border-top:0}
.mh-notices li span:not(.mh-dot){flex:1}
.mh-ok{display:flex;align-items:center;gap:var(--mh-sp-5)}
.mh-meter{display:grid;grid-template-columns:1fr auto;gap:var(--mh-sp-2) var(--mh-sp-5);font-size:var(--mh-fs-md);margin:0 0 var(--mh-sp-5)}
.mh-meter b{font-weight:400;color:var(--mh-dim)}
.mh-meter b:empty{display:none}
:is(.mh-meter,.mh-essentials,.mh-guide) progress{grid-column:1/-1;display:block;width:100%;min-width:var(--mh-label-width);height:var(--mh-meter);appearance:none;border:0;border-radius:var(--mh-meter);overflow:hidden;background:var(--mh-hover)}
:is(.mh-essentials,.mh-guide) progress{margin-top:var(--mh-sp-3)}
:is(.mh-meter,.mh-essentials,.mh-guide) progress::-webkit-progress-bar{background:var(--mh-hover)}
:is(.mh-meter,.mh-essentials,.mh-guide) progress::-webkit-progress-value{background:var(--c-ok);border-radius:var(--mh-meter)}
:is(.mh-meter,.mh-essentials,.mh-guide) progress::-moz-progress-bar{background:var(--c-ok);border-radius:var(--mh-meter)}
.mh-meter.warn progress::-webkit-progress-value{background:var(--c-warn)}
.mh-meter.warn progress::-moz-progress-bar{background:var(--c-warn)}
.mh-meter.bad progress::-webkit-progress-value{background:var(--c-bad)}
.mh-meter.bad progress::-moz-progress-bar{background:var(--c-bad)}
.mh-charts{display:grid;gap:var(--mh-sp-9) var(--mh-sp-11);grid-template-columns:repeat(auto-fit,minmax(min(100%,var(--mh-chart-min)),1fr))}
.mh-chart-head{display:flex;justify-content:space-between;gap:var(--mh-sp-5);font-size:var(--mh-fs-md);margin-bottom:var(--mh-sp-2);font-variant-numeric:tabular-nums}
.mh-chart-head b{font-weight:400;color:var(--mh-dim)}
.mh-chart svg{display:block;width:100%;height:var(--mh-chart);border-bottom:1px solid var(--mh-line)}
.mh-line{fill:none;stroke:var(--c-link);stroke-width:var(--mh-focus);vector-effect:non-scaling-stroke;stroke-linejoin:round}
.mh-area{fill:var(--c-link);opacity:var(--mh-area-mix)}
.mh-banner{border:1px solid var(--mh-line);background:var(--mh-glass);border-radius:var(--mh-rad);padding:var(--mh-sp-6) var(--mh-sp-8);margin:0 0 var(--mh-sp-8);font-size:var(--mh-fs-md)}
.mh-option{border-top:1px solid var(--mh-line);padding:var(--mh-sp-5) 0}
.mh-option-head{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-2) var(--mh-sp-4)}
.mh-option-head b{min-width:0;overflow-wrap:anywhere}
.mh-option-head .mh-badge{flex:none;max-width:none}
.mh-addrs{list-style:none;margin:var(--mh-sp-5) 0 0;padding:0;display:grid;gap:var(--mh-sp-3);font-size:var(--mh-fs-note)}
.mh-addrs li{display:grid;grid-template-columns:var(--mh-label-width) minmax(0,1fr);align-items:center;gap:var(--mh-sp-3) var(--mh-sp-5);min-width:0}
.mh-addrs b{font-weight:400;color:var(--mh-dim);min-width:0}
.mh-addr{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-3);min-width:0}
.mh-addr code{flex:1 1 var(--mh-input-min);min-width:0;padding:var(--mh-sp-3) var(--mh-sp-5);border:1px solid var(--mh-line);border-radius:var(--mh-rad-in);
background:color-mix(in srgb,var(--c-page) var(--mh-solid-mix),transparent);line-height:var(--mh-line-height-tight);overflow-wrap:anywhere;user-select:all;-webkit-user-select:all}
.mh-addr .mh-badge{flex:none}
.mh-addrs .mh-copy{flex:none;min-height:var(--mh-compact);padding:0 var(--mh-sp-6);font-size:var(--mh-fs-note)}
.mh-qrbox{grid-column:2;min-width:0}.mh-qrbox summary{color:var(--mh-dim)}
.mh-qr{display:block;width:min(var(--mh-qr),var(--mh-qr-max));height:auto;margin:var(--mh-sp-3) 0;border-radius:var(--mh-rad-in)}
.mh-qrjoin .mh-qr{width:min(var(--mh-qr-join),var(--mh-qr-max))}
.mh-steps{display:grid;grid-template-columns:minmax(var(--mh-sp-10),max-content) 1fr;gap:var(--mh-sp-3) var(--mh-sp-6);margin:var(--mh-sp-6) 0 0;font-size:var(--mh-fs-note)}
.mh-steps dt{color:var(--mh-dim)}.mh-steps dd{margin:0;min-width:0}
.mh-option-group{font-size:var(--mh-fs-note);font-weight:600;color:var(--mh-dim);margin:var(--mh-sp-6) 0 var(--mh-sp-2)}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:var(--mh-pill);padding:var(--mh-sp-1);background:var(--mh-glass)}
.mh-seg :is(button,span){display:flex;align-items:center;min-height:var(--mh-row);padding:0 var(--mh-sp-8);border:0;border-radius:var(--mh-pill);background:transparent;color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);cursor:pointer}
.mh-seg :is([aria-pressed=true],input:checked+span){background:var(--c-text);color:var(--c-page)}
.mh-seg input{position:absolute;opacity:0;pointer-events:none}
.mh-seg input:focus-visible+span{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}
.mh-hostcard>summary{cursor:pointer;list-style:none}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-glass)}
.mh-frame iframe{display:block;width:100%;height:min(var(--mh-frame),var(--mh-frame-max));border:0}
.mh-frame.tall iframe{height:calc(var(--mh-viewport) - var(--mh-top-height) - var(--mh-shell-gap) - var(--mh-frame-chrome));min-height:var(--mh-frame-min)}
.mh-page[data-framed] [data-peer-frame]{border:0;border-radius:0;background:none;box-shadow:none;-webkit-backdrop-filter:none;backdrop-filter:none;margin:0 calc(-1 * var(--mh-pad-x)) calc(-1 * var(--mh-pad-bottom))}
.mh-page[data-framed] iframe{height:calc(var(--mh-viewport) - var(--mh-top-height) - var(--mh-shell-gap) - var(--mh-framed-chrome))}
/* A phone session leaves room for the frame controls while typing, even in a standalone PWA. */
:root[data-visual-fit] .mh-frame.tall iframe{min-height:0}
:root[data-visual-fit] .mh-frame[data-term] iframe{max-height:calc(var(--mh-viewport) - var(--mh-top-height) - var(--mh-shell-gap) - var(--mh-frame-chrome))}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock-bar{display:flex;align-items:center;gap:var(--mh-sp-5);padding:var(--mh-sp-4) var(--mh-sp-7);font-size:var(--mh-fs-note);border-bottom:1px solid var(--mh-line)}
.mh-card pre{white-space:pre-wrap;max-height:var(--mh-pane-max);overflow:auto;background:var(--mh-hover);padding:var(--mh-sp-6) var(--mh-sp-7);border-radius:var(--mh-rad-in);margin:var(--mh-sp-6) 0 0}
.mh-form{display:flex;align-items:center;gap:var(--mh-sp-5);flex-wrap:wrap;margin:0 0 var(--mh-sp-8)}
.mh-form :is(input,select){flex:1;min-width:var(--mh-input-min);max-width:var(--mh-input-max)}
.mh-empty{color:var(--mh-dim);font-size:var(--mh-fs-md)}
.mh-home{max-width:var(--mh-home-width);margin:0 auto;padding-top:var(--mh-home-top);display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-sp-9)}
.mh-home h1{font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid) * 2),var(--mh-fs-hero));font-weight:600;line-height:var(--mh-line-height-tight);text-align:center;text-wrap:balance}
.mh-ask{display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-sp-7);justify-items:center}
.mh-ask-row{display:flex;align-items:center;gap:var(--mh-inset);width:100%;padding:var(--mh-inset)}
.mh-ask-row:focus-within{border-color:var(--c-link)}
.mh-ask-row input{flex:1;min-width:0;min-height:max(var(--mh-hero),var(--mh-touch));padding:0 var(--mh-sp-9);border:0;background:transparent;color:var(--c-text);font:inherit;font-size:var(--mh-fs-brand);outline:none}
.mh-ask-row input::placeholder{color:var(--mh-dim);opacity:1}
.mh-ask-row .mh-btn{min-height:max(var(--mh-hero),var(--mh-touch));border-radius:var(--mh-rad-in);padding:0 var(--mh-sp-10);font-size:var(--mh-fs-lg)}
.mh-chips{display:flex;flex-wrap:wrap;gap:var(--mh-sp-4)}
.mh-chip{display:inline-flex;align-items:center;min-height:var(--mh-field);padding:0 var(--mh-sp-8);border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-glass);color:var(--c-text);font-size:var(--mh-fs-md)}
.mh-chip.off{color:var(--mh-dim)}
.mh-recent button{display:flex;align-items:center;gap:var(--mh-sp-6);width:100%;min-height:var(--mh-touch);padding:0 var(--mh-sp-6);border:0;border-radius:var(--mh-rad-in);background:transparent;color:var(--c-text);font:inherit;text-align:left;cursor:pointer}
.mh-recent button:hover{background:var(--mh-hover)}
.mh-recent small{color:var(--mh-dim);min-width:var(--mh-hero)}
.mh-recent span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-results li{padding:var(--mh-sp-6) 0;border-top:1px solid var(--mh-line)}
.mh-results a{font-size:var(--mh-fs-lg)}
.mh-results small{display:block;color:var(--mh-dim)}
.mh-results p{font-size:var(--mh-fs-md);margin-top:var(--mh-sp-1)}
.mh-toast{position:fixed;left:50%;bottom:calc(var(--mh-sp-9) + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;opacity:0;pointer-events:none;
background:var(--mh-raised);border:1px solid var(--mh-line);border-radius:var(--mh-pill);padding:var(--mh-sp-5) var(--mh-sp-9);font-size:var(--mh-fs-md);box-shadow:var(--mh-g-edge,0 0 transparent),var(--mh-elevation)}
.mh-toast.open{opacity:1}
/* Another machine's desktop over the whole page: below its bar until that machine answers, then edge to edge. The
   padding is the safe area, which app.ts also tells the frame. */
.mh-over{position:fixed;inset:0 0 auto;height:var(--mh-viewport);box-sizing:border-box;z-index:98;display:flex;flex-direction:column;overflow:hidden;color:var(--c-text);background:var(--c-page);padding:var(--mh-safe-top) var(--mh-safe-right) var(--mh-safe-bottom) var(--mh-safe-left)}
:root[data-window-fit] .mh-over{inset:0;height:auto}
.mh-display-check{position:fixed;inset:0;z-index:101;box-sizing:border-box;pointer-events:none;
padding:env(safe-area-inset-top,0px) env(safe-area-inset-right,0px) env(safe-area-inset-bottom,0px) env(safe-area-inset-left,0px);
display:flex;align-items:center;justify-content:center}
.mh-display-check section{pointer-events:auto;max-block-size:calc(100% - 2 * var(--mh-sp-6));max-width:100%;overflow:auto;margin:var(--mh-sp-6);border-radius:var(--mh-rad);
background:var(--mh-raised);color:var(--c-text);padding:var(--mh-sp-6);box-shadow:var(--mh-g-edge)}
.mh-display-check pre{white-space:pre-wrap;overflow-wrap:anywhere;font-size:var(--mh-fs-sm);margin:0 0 var(--mh-sp-5)}
.mh-edge-shell,.mh-edge-fixed{position:absolute;width:50%;height:var(--mh-sp-3);pointer-events:none}
.mh-edge-shell{left:0;transform:translateY(-100%);background:var(--accent)}
.mh-edge-fixed{right:0;bottom:0;background:var(--ok)}
.mh-over iframe{flex:1;min-height:0;width:100%;border:0;display:block;background:var(--c-page)}
.mh-over[data-ready] iframe{position:absolute;inset:0;height:100%}
.mh-over-bar{display:flex;align-items:center;gap:var(--mh-sp-4);margin:var(--mh-sp-3);padding:var(--mh-sp-4) var(--mh-sp-6);background:var(--mh-raised);border:1px solid var(--mh-line);border-radius:var(--mh-rad-in)}
.mh-over-bar p{flex:1;min-width:0;margin:0}
.mh-over[data-ready] .mh-over-bar{display:none}
.mh-main:has([data-framed]:not([hidden])) .mh-foot{display:none}
.mh-foot{color:var(--mh-dim);font-size:var(--mh-fs-sm);margin-top:var(--mh-sp-10)}
.mh-file{flex:1;padding-left:var(--mh-sp-5)}
.mh-settings{container-type:inline-size}
.mh-set-grid{display:grid;grid-template-columns:minmax(0,1fr);gap:0 var(--mh-sp-11);align-items:start}
.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){width:100%;min-height:var(--mh-field);background:var(--mh-hover);color:var(--c-text);border:1px solid var(--mh-line);border-radius:var(--mh-rad-in);padding:var(--mh-sp-4) var(--mh-sp-7);font:inherit;font-size:var(--mh-fs-md)}
.mh-set-top input{border-radius:var(--mh-pill);padding:0 var(--mh-sp-8)}
.mh-set-body:focus{outline:none}
.mh-control textarea{resize:vertical;line-height:var(--mh-line-height)}
.mh-control .mh-code{font-family:var(--mh-font-mono);font-size:var(--mh-fs-sm)}
.mh-set-nav{margin:var(--mh-sp-6) 0 var(--mh-sp-8);min-width:0}
.mh-set-nav>ul{display:none;list-style:none;margin:0;padding:0}
.mh-set-nav .mh-drop{left:0;right:0}
.mh-set-nav .mh-drop ul{list-style:none;margin:0;padding:0}
.mh-set-nav summary{justify-content:space-between;border:1px solid var(--mh-line);font-weight:600;background:var(--mh-glass)}
.mh-set-body{container-type:inline-size;min-width:0;display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-gap)}
.mh-set-title{font-size:var(--mh-fs-2xl);font-weight:600}
.mh-set-title:focus{outline:none}
.mh-set-title+.mh-doc{margin:calc(-1 * var(--mh-sp-5)) 0 0}
.mh-set-h{font-size:var(--mh-fs-xl);font-weight:600;margin:var(--mh-sp-5) 0 calc(-1 * var(--mh-sp-2))}
.mh-setcard{padding-bottom:var(--mh-sp-3)}
.mh-setcard>h2{display:flex;align-items:center;gap:var(--mh-sp-6)}
.mh-setcard>h2 .mh-link{margin-left:auto;font-weight:400}
.mh-crumbs{display:flex;flex-wrap:wrap;gap:var(--mh-sp-2) 0;font-size:var(--mh-fs-md)}
.mh-crumbs a{padding:var(--mh-sp-2) 0}
.mh-crumbs a:not(:last-child)::after{content:"\\203A";color:var(--mh-dim);padding:0 var(--mh-sp-4)}
.mh-field{display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-sp-4) var(--mh-sp-10);padding:var(--mh-sp-7) 0;border-top:1px solid var(--mh-line)}
.mh-setcard>.mh-field:first-child,.mh-setcard>h2+.mh-field,.mh-setcard>.mh-doc+.mh-field{border-top:0;padding-top:var(--mh-sp-2)}
.mh-about label{font-weight:600;font-size:var(--mh-fs-md);overflow-wrap:anywhere}
.mh-about small{display:block;color:var(--mh-dim);font-size:var(--mh-fs-sm)}
.mh-about p{color:var(--mh-dim);font-size:var(--mh-fs-note);max-width:var(--mh-prose);overflow-wrap:anywhere}
.mh-more{font-size:var(--mh-fs-note);color:var(--mh-dim);max-width:var(--mh-prose);overflow-wrap:anywhere}
.mh-more>summary{cursor:pointer;width:max-content;min-height:var(--mh-sp-10)}
.mh-control{min-width:0}
.mh-set-state{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-2) var(--mh-sp-6);font-size:var(--mh-fs-note)}
.mh-set-state>*{margin-top:var(--mh-sp-3)}
.mh-link{border:0;background:none;color:var(--c-link);font:inherit;font-size:var(--mh-fs-note);min-height:var(--mh-compact);padding:0;cursor:pointer}
.mh-link:hover{text-decoration:underline}
.mh-switch{appearance:none;flex:none;width:var(--mh-switch-width);height:var(--mh-switch-height);margin:var(--mh-sp-2) 0;border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-hover);cursor:pointer;position:relative;vertical-align:middle}
.mh-switch::before{content:"";position:absolute;top:var(--mh-sp-1);left:var(--mh-sp-1);width:calc(var(--mh-switch-height) - 2 * var(--mh-sp-2));height:calc(var(--mh-switch-height) - 2 * var(--mh-sp-2));border-radius:50%;background:var(--mh-dim)}
.mh-switch:checked{background:var(--c-link)}
.mh-switch:checked::before{left:calc(var(--mh-switch-width) - var(--mh-switch-height) + var(--mh-sp-1));background:var(--c-page)}
.mh-color{display:flex;align-items:center;gap:var(--mh-sp-6)}
.mh-color input{width:var(--mh-avatar);height:var(--mh-row);padding:var(--mh-sp-1);border:1px solid var(--mh-line);border-radius:var(--mh-rad-in);background:transparent;cursor:pointer}
.mh-palettes{display:flex;flex-wrap:wrap;gap:var(--mh-sp-4);margin:0 0 var(--mh-sp-6)}
.mh-palettes button{display:flex;align-items:center;gap:var(--mh-sp-5);min-height:var(--mh-touch);padding:0 var(--mh-sp-7);border:1px solid var(--mh-line);border-radius:var(--mh-pill);background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);cursor:pointer}
.mh-palettes button[aria-pressed=true]{border-color:var(--c-link);font-weight:600}
.mh-swatches{display:flex}
.mh-swatches i{width:var(--mh-swatch);height:var(--mh-swatch);border-radius:50%;margin-right:calc(-1 * var(--mh-sp-2));border:1px solid var(--mh-line)}
.mh-apps fieldset{border:0;margin:0 0 var(--mh-sp-5);padding:0;display:grid;gap:0 var(--mh-sp-9);grid-template-columns:repeat(auto-fill,minmax(min(100%,var(--mh-tile-min)),1fr))}
.mh-apps legend{font-size:var(--mh-fs-note);font-weight:600;color:var(--mh-dim);padding:var(--mh-sp-3) 0}
.mh-tick{display:flex;gap:var(--mh-sp-5);align-items:flex-start;padding:var(--mh-sp-4) 0;font-size:var(--mh-fs-md);cursor:pointer}
.mh-tick input{flex:none;width:var(--mh-check);height:var(--mh-check);margin-top:var(--mh-sp-1);accent-color:var(--c-link)}
.mh-tick small{display:block;color:var(--mh-dim)}
.mh-others,.mh-part{display:grid;gap:var(--mh-sp-3);font-size:var(--mh-fs-md)}
.mh-row{border:1px solid var(--mh-line);border-radius:var(--mh-rad-in);padding:0 var(--mh-sp-7);margin-bottom:var(--mh-sp-4)}
.mh-row>summary{min-height:var(--mh-touch);display:flex;align-items:center;cursor:pointer;font-size:var(--mh-fs-md);font-weight:600}
.mh-row[open]{padding-bottom:var(--mh-sp-7)}
.mh-part{margin-bottom:var(--mh-sp-5)}
@media (pointer:coarse){.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){font-size:var(--mh-fs-lg);min-height:var(--mh-touch)}
.mh-more>summary,.mh-crumbs a{padding:var(--mh-sp-4) 0}
.mh-link{min-height:var(--mh-field)}
.mh-tick{padding:var(--mh-sp-5) 0}
.mh-side{resize:none}}
.mh-set-links{list-style:none;margin:0;padding:0;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden}
.mh-set-links li+li{border-top:1px solid var(--mh-line)}
.mh-set-link{display:flex;align-items:center;gap:var(--mh-sp-7);min-height:var(--mh-hero);padding:var(--mh-sp-4) var(--mh-sp-9);color:var(--c-text)}
.mh-set-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-set-link>span:first-child{flex:1;min-width:0}
.mh-set-link b{font-weight:600;font-size:var(--mh-fs-md)}
.mh-set-link small{display:block;color:var(--mh-dim);font-size:var(--mh-fs-note);overflow-wrap:anywhere}
.mh-set-link .mh-count{white-space:nowrap}
.mh-profile{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-8) var(--mh-sp-9)}
.mh-profile>div:nth-child(2){flex:1 1 var(--mh-settings-nav);min-width:0}
.mh-profile h2{font-size:var(--mh-fs-2xl);font-weight:600;overflow-wrap:anywhere}
.mh-profile p{color:var(--mh-dim);font-size:var(--mh-fs-md)}
.mh-avatar{display:grid;place-items:center;width:var(--mh-avatar);height:var(--mh-avatar);border-radius:var(--mh-rad-in);background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));color:var(--bg);font-size:var(--mh-fs-h1);font-weight:700}
.mh-essentials{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-6) var(--mh-sp-9);font-size:var(--mh-fs-md)}
.mh-set-foot{position:sticky;bottom:calc(-1 * (var(--mh-pad-bottom) + var(--mh-safe-bottom)));z-index:20;margin-top:var(--mh-sp-8);min-width:0}
.mh-savebar,.mh-problems{display:flex;flex-wrap:wrap;align-items:center;gap:var(--mh-sp-4) var(--mh-sp-5);padding:var(--mh-sp-5) var(--mh-sp-6) var(--mh-sp-5) var(--mh-sp-9);background:var(--mh-raised);border:1px solid var(--mh-line);border-radius:var(--mh-rad);box-shadow:var(--mh-g-edge,0 0 transparent),var(--mh-elevation);font-size:var(--mh-fs-md)}
.mh-savebar{flex-wrap:nowrap;padding-bottom:calc(var(--mh-sp-5) + env(safe-area-inset-bottom))}
.mh-savebar a{flex:1;min-width:0}
.mh-problems{display:block;margin-bottom:var(--mh-sp-4);border-color:var(--c-bad);max-height:var(--mh-pane-max);overflow:auto}
.mh-problems ul{margin:var(--mh-sp-2) 0 0;padding-left:var(--mh-sp-9)}
.mh-btn.danger{background:color-mix(in srgb,var(--c-bad) var(--mh-hover-mix),transparent)}
.mh-btn.danger:hover{border-color:var(--c-bad)}
.mh-btn:active{background:color-mix(in srgb,var(--c-text) calc(2 * var(--mh-hover-mix)),transparent)}
.mh-btn.primary:active{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}
.mh-btn:is(:disabled,[aria-disabled=true]){opacity:var(--mh-off-opacity);cursor:not-allowed;border-color:var(--mh-line)}
:where(.mh-main,.mh-drop) select:not([multiple],[size]){-webkit-appearance:none;appearance:none;cursor:pointer;padding-right:calc(var(--mh-sp-10) + var(--mh-sp-5));
background-image:linear-gradient(45deg,transparent 50%,var(--mh-dim) 50%),linear-gradient(135deg,var(--mh-dim) 50%,transparent 50%);
background-size:var(--mh-sp-3) var(--mh-sp-3);background-repeat:no-repeat;background-position:calc(100% - var(--mh-sp-10)) 50%,calc(100% - var(--mh-sp-10) + var(--mh-sp-3)) 50%}
:where(.mh-main,.mh-filter) :is(input:not([type=checkbox],[type=radio],[type=color],[type=range]),select,textarea):is(:hover,:focus){border-color:var(--c-link)}
:where(.mh-main) details:not(.mh-menu,.mh-hostcard,.mh-set-nav details)>summary{list-style:none;display:flex;align-items:center;gap:var(--mh-sp-5);cursor:pointer;width:max-content;max-width:100%;border-radius:var(--mh-rad-in)}
:where(.mh-main) details>summary::-webkit-details-marker{display:none}
:where(.mh-main) details:not(.mh-menu,.mh-hostcard,.mh-set-nav details)>summary::before,.mh-hostcard>summary h3::after{content:"";flex:none;width:var(--mh-sp-3);height:var(--mh-sp-3);
border-right:var(--mh-focus) solid currentColor;border-bottom:var(--mh-focus) solid currentColor;transform:rotate(-45deg);opacity:var(--mh-off-opacity)}
:where(.mh-main) details[open]:not(.mh-menu,.mh-hostcard,.mh-set-nav details)>summary::before{transform:rotate(45deg)}
.mh-row>summary{width:100%}
.mh-hostcard>summary h3::after{margin-left:auto;transform:translateY(calc(-1 * var(--mh-sp-1))) rotate(45deg)}
.mh-hostcard[open]>summary h3::after{transform:translateY(var(--mh-sp-1)) rotate(-135deg)}
.mh-offline{position:fixed;left:50%;top:calc(var(--mh-top-height) + var(--mh-safe-top) + var(--mh-sp-4));transform:translateX(-50%);z-index:85;display:flex;align-items:center;gap:var(--mh-sp-4);
max-width:calc(100vw - 2 * var(--mh-sp-7));padding:var(--mh-sp-3) var(--mh-sp-8);border-radius:var(--mh-pill);border:1px solid color-mix(in srgb,var(--c-warn) var(--mh-down-mix),var(--mh-line));
background:var(--mh-raised);box-shadow:var(--mh-g-edge,0 0 transparent),var(--mh-elevation);font-size:var(--mh-fs-md)}
.mh-offline::before{content:"";flex:none;width:var(--mh-dot);height:var(--mh-dot);border-radius:50%;background:var(--c-warn)}
@media (display-mode:window-controls-overlay){.mh-top{-webkit-app-region:drag;app-region:drag;min-height:max(var(--mh-top-height),env(titlebar-area-height,0px));
padding-left:max(calc(var(--mh-sp-4) + var(--mh-safe-left)),env(titlebar-area-x,0px));padding-right:max(calc(var(--mh-sp-6) + var(--mh-safe-right)),calc(100vw - env(titlebar-area-x,0px) - env(titlebar-area-width,100vw)))}
.mh-top :is(a,button,summary,input,select,details,.mh-drop){-webkit-app-region:no-drag;app-region:no-drag}}
${split === undefined ? "" : `@container (min-width:${split}px){.mh-field:not(.wide){grid-template-columns:minmax(0,1fr) minmax(0,var(--mh-field-width));align-items:start}}\n`}${wide === undefined ? "" : `@container (min-width:${wide}px){.mh-set-grid{grid-template-columns:var(--mh-settings-nav) minmax(0,var(--mh-settings-body))}
.mh-set-top{grid-column:2;margin-bottom:var(--mh-sp-8)}
.mh-set-nav{grid-row:1/span 3;grid-column:1;margin:0;position:sticky;top:0}
.mh-set-nav>ul{display:block}
.mh-set-nav>details{display:none}
.mh-set-body,.mh-set-foot{grid-column:2}}\n`}${split === undefined ? "" : `@container table (max-width:${split}px){
.mh-table thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
.mh-table :is(tbody,tr,td){display:block}
.mh-table tr{padding:var(--mh-sp-5) var(--mh-sp-7);border-top:1px solid var(--mh-line)}
.mh-table tr:first-child{border-top:0}
.mh-table td{padding:var(--mh-sp-1) 0;border:0}
.mh-table td:first-child{font-weight:600}
.mh-table td:empty{display:none}
.mh-table td+td:not(:empty){display:flex;align-items:center;gap:0 var(--mh-sp-5);min-width:0;overflow-wrap:anywhere}
.mh-table td+td::before{content:attr(data-label);color:var(--mh-dim);flex:0 0 var(--mh-label-width)}}
`}${narrow === undefined ? "" : `@container card (max-width:${narrow}px){.mh-kv{flex-direction:column;gap:0}.mh-kv b{min-width:0}.mh-addrs li{grid-template-columns:minmax(0,1fr)}.mh-addr code{flex-basis:100%}.mh-qrbox{grid-column:1}}\n`}${glass}@media (prefers-reduced-motion:no-preference){.mh-toast{transition:opacity var(--mh-motion)}.mh-side{transition:transform var(--mh-motion) ease}
.mh-btn,.mh-nav-link,.mh-seg :is(button,span),.mh-drop>a,.mh-drop>button,:where(.mh-main) :is(input,select,textarea){transition:background-color var(--mh-motion),border-color var(--mh-motion),color var(--mh-motion)}
:where(.mh-main) summary::before,.mh-hostcard>summary h3::after{transition:transform var(--mh-motion) ease}}
${short === undefined ? "" : `@media (max-height:${short}px) and (orientation:landscape){
:root{--mh-top-height:var(--mh-top-compact)}
.mh-main{--mh-pad-top:var(--mh-sp-4);--mh-pad-bottom:var(--mh-sp-8)}
.mh-page-head{margin-bottom:var(--mh-sp-5)}
.mh-home{padding-top:var(--mh-home-top-short);gap:var(--mh-sp-5)}
.mh-frame.tall iframe{min-height:0}
}\n`}@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-portal-dock]:not([data-embed="true"]){grid-template-areas:"top" "main" "dock"}
:root[data-mios-native-dock="true"] .mh-shell[data-portal-dock]:not([data-embed="true"]){grid-template-areas:"top" "main"}
.mh-top{padding-left:calc(var(--mh-sp-2) + var(--mh-safe-left));padding-right:calc(var(--mh-sp-3) + var(--mh-safe-right));gap:var(--mh-sp-1)}
[data-native-menu] .mh-burger{display:inline-flex}
.mh-brand{display:none}
.mh-hostswitch{flex:1;position:static}
.mh-hostswitch .mh-drop{max-width:100%}
.mh-top>.mh-spacer{display:none}
.mh-user>summary{max-width:var(--mh-label-width)}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:80;margin:var(--mh-shell-gap);width:min(var(--mh-drawer-max),var(--mh-drawer-width));min-width:0;max-width:none;resize:none;padding-top:env(safe-area-inset-top);padding-left:var(--mh-safe-left);
transform:translateX(-100%);visibility:hidden;background:var(--mh-raised);box-shadow:var(--mh-g-edge,0 0 transparent),var(--mh-elevation)}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-shell[data-nav-open="true"] :is(.mh-top,.mh-main){filter:blur(var(--mh-inset))}
@media (prefers-reduced-transparency:reduce),(forced-colors:active){.mh-shell[data-nav-open="true"] :is(.mh-top,.mh-main){filter:none}}
.mh-shell[data-nav-open="true"] .mh-scrim{display:block;position:fixed;inset:0;z-index:75;background:color-mix(in srgb,var(--bg) var(--mh-scrim-mix),transparent)}
.mh-main{--mh-pad-x:var(--mh-sp-7);--mh-pad-top:var(--mh-sp-8);--mh-pad-bottom:var(--mh-sp-10)}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop>a,.mh-drop>button,.mh-pin,.mh-seg :is(button,span){min-height:var(--mh-touch)}
.mh-home{padding-top:var(--mh-home-top-short);gap:var(--mh-sp-7)}
.mh-ask-row input{padding:0 var(--mh-sp-5)}
.mh-ask-row .mh-btn{padding:0 var(--mh-sp-7)}
}
`;
}
