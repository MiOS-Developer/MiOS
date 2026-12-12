// AI-hint: The MiOS Portal stylesheet, laid out like Cockpit: a top bar over a sidebar and the page area, one column with an off-canvas drawer at or below [portal.home].phone_max_px. Dark and light come only from the [colors] tokens agent-pipe's theme projection puts on :root (--bg, --fg, --panel, --accent, --ok, --bad, --warn, --info, --mut); every other shade is derived from them, never a literal. Corners, padding and glass opacity are the [theme.shell] tokens of the boot data; every --mh-glass surface is the desktop's glass (the hyprglass preset of the boot data: frost, specular streak, bevel ring, fresnel rim, tint), drawn as the Portal chrome draws its panels (portal-autoconfig.cfg.tmpl miosPanelSheet / miosEdgeLight).
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py (glass_tokens), /usr/share/mios/mios.toml [colors] [theme.shell] [portal.home] [desktop.hyprland.hyprglass]
// AI-functions: homeCss, glassLook, glassSurfaces

import type { Glass, GlassPigment, GlassTheme } from "./facts.ts";

function bounded(n: number | undefined, low: number, high: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n) : fallback;
}

/** A finite number within [low, high], else the fallback; kept to four decimals. */
function real(n: number | undefined, low: number, high: number, fallback: number): number {
  return typeof n === "number" && Number.isFinite(n) && n >= low && n <= high ? Math.round(n * 1e4) / 1e4 : fallback;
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
  const turn = (real(look.bevel_angle, 0, 360, 0) * Math.PI) / 180;
  const off = (v: number) => Math.round(v * (size / 4) * 1e3) / 1e3 + 0;
  const dx = off(-Math.sin(turn)), dy = off(Math.cos(turn)), soft = Math.round((size / 2) * 1e3) / 1e3;
  const lit = pigment({ name: look.bevel && look.bevel.name, alpha: real(look.bevel && look.bevel.alpha, 0, 1, 1) * real(look.bevel_strength, 0, 4, 0) }, gain, "fg");
  const shade = pigment({ name: "bg", alpha: real(look.bevel_shadow, 0, 4, 0) }, gain, "bg");
  const rim = pigment({ name: look.fresnel && look.fresnel.name, alpha: real(look.fresnel && look.fresnel.alpha, 0, 1, 1) * real(look.fresnel_strength, 0, 4, 0) }, gain, "subtle");
  const streak = pigment({ name: look.bevel && look.bevel.name, alpha: real(look.specular_strength, 0, 4, 0) }, gain, "fg");
  return `--mh-g-filter:blur(calc(${frost} * var(--mh-device-px,1px))) saturate(${real(look.saturation, 0, 4, 1)}) brightness(${real(look.brightness, 0, 4, 1)}) contrast(${real(look.contrast, 0, 4, 1)});` +
    `--mh-g-tint:${pigment(look.tint, 1, "bg")};` +
    `--mh-g-spec:linear-gradient(${spec}deg,${streak},transparent ${width}px);` +
    `--mh-g-edge:inset ${dx}px ${dy}px ${soft}px ${lit},inset ${-dx + 0}px ${-dy + 0}px ${soft}px ${shade},inset 0 0 ${width}px ${rim}`;
}

/** Every selector whose rule paints var(--mh-glass): the surfaces that take the desktop's glass. */
export function glassSurfaces(css: string): string[] {
  const out: string[] = [];
  for (const m of css.matchAll(/(?:^|\})([^{}@]+)\{[^}]*background:var\(--mh-glass\)/g)) {
    for (const sel of m[1].split(",").map((x) => x.trim())) if (sel && !out.includes(sel)) out.push(sel);
  }
  return out;
}

/** The stylesheet for a phone breakpoint and the glass tokens; each is bounded so a bad SSOT value cannot break a rule. */
export function homeCss(phoneMaxPx: number, glass?: Glass): string {
  const phone = bounded(phoneMaxPx, 320, 2000, 760);
  const rad = bounded(glass && glass.radius, 0, 40, 20), inset = bounded(glass && glass.inset, 0, 24, 6);
  const fill = bounded(glass && glass.fill, 0, 100, 22), line = bounded(glass && glass.outline, 0, 100, 14);
  const dark = glass && glass.dark, light = (glass && glass.light) || dark;
  if (!glass || !dark || !light) return homeSheet(phone, rad, inset, fill, line, "");
  // The desktop's glass on every --mh-glass surface: its layers ride on --mh-glass, the ring and the frost on the
  // surfaces (:where, so a rule that gives a surface its own shadow, the phone drawer's, still wins).
  const surfaces = ":where(" + glassSurfaces(homeSheet(phone, rad, inset, fill, line, "")).join(",") + ")";
  return homeSheet(phone, rad, inset, fill, line, `:root{${glassLook(dark, glass.edge_pass as number, glass.edge_width as number)};
--mh-glass:var(--mh-g-spec),linear-gradient(var(--mh-g-tint),var(--mh-g-tint)),color-mix(in srgb,var(--c-tint) ${fill + 12}%,transparent)}
:root[data-theme=light]{${glassLook(light, glass.edge_pass as number, glass.edge_width as number)}}
${surfaces}{box-shadow:var(--mh-g-edge)}
@supports ((backdrop-filter:blur(1px)) or (-webkit-backdrop-filter:blur(1px))){${surfaces}{-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}}
`);
}

/** The sheet itself; `glass` (the desktop's glass, or nothing) goes before the motion and phone blocks. */
function homeSheet(phone: number, rad: number, inset: number, fill: number, line: number, glass: string): string {
  return `
:root{color-scheme:dark;--mh-side-w:16rem;--mh-top-h:3.5rem;--mh-rad:${rad}px;--mh-inset:${inset}px;--mh-gap:16px;
--c-page:var(--bg);--c-text:var(--fg);--c-tint:var(--panel);--c-link:color-mix(in srgb,var(--accent) 62%,var(--fg));
--c-ok:var(--ok2,var(--ok));--c-bad:color-mix(in srgb,var(--bad) 50%,var(--fg));--c-warn:color-mix(in srgb,var(--warn) 74%,var(--fg));
--c-glow:color-mix(in srgb,var(--accent) 13%,transparent);--c-shade:color-mix(in srgb,var(--bg) 60%,transparent)}
:root[data-theme=light]{color-scheme:light;--c-page:var(--fg);--c-text:var(--bg);--c-tint:var(--c-page);--c-link:var(--panel);
--c-ok:color-mix(in srgb,var(--ok) 82%,var(--bg));--c-bad:color-mix(in srgb,var(--bad) 78%,var(--bg));--c-warn:color-mix(in srgb,var(--warn) 58%,var(--bg));
--c-glow:color-mix(in srgb,var(--info) 14%,transparent);--c-shade:color-mix(in srgb,var(--bg) 16%,transparent)}
@supports (color:oklch(from currentColor l c h)){:root[data-theme=light]{--c-page:oklch(from var(--fg) .94 calc(c*.6) h);--c-tint:oklch(from var(--fg) .995 calc(c*.2) h)}}
:root{--mh-glass:color-mix(in srgb,var(--c-tint) ${fill + 12}%,transparent);--mh-solid:color-mix(in srgb,var(--c-tint) 34%,var(--c-page));
--mh-hover:color-mix(in srgb,var(--c-text) 9%,transparent);--mh-line:color-mix(in srgb,var(--c-text) ${line}%,transparent);
--mh-dim:color-mix(in srgb,var(--c-text) 74%,var(--c-page));--mh-shadow:var(--c-shade);
--mh-sans:-apple-system,"Segoe UI",system-ui,Roboto,sans-serif;--mh-mono:ui-monospace,"Cascadia Code",Consolas,monospace}
*{box-sizing:border-box}
html,body{height:100%}
/* Paint the home-indicator region with the same canvas as the app. The grid
   fills the viewport; only scrollable content and controls get safe padding. */
html{background:var(--c-page);overscroll-behavior:none}
:root[data-embed]{background:transparent;overscroll-behavior:auto}
:root{--mh-viewport:100vh;--mh-safe-bottom:env(safe-area-inset-bottom,0px);--mh-safe-left:env(safe-area-inset-left,0px);--mh-safe-right:env(safe-area-inset-right,0px)}
@supports(height:100dvh){:root{--mh-viewport:100dvh}}
@media(display-mode:standalone),(display-mode:fullscreen){
@supports(height:100lvh){:root:not([data-embed]){--mh-viewport:100lvh}}
}
*{scrollbar-width:thin;scrollbar-color:color-mix(in srgb,var(--c-text) 30%,transparent) transparent}
::placeholder{color:var(--mh-dim);opacity:1}
body{margin:0;background:radial-gradient(60rem 30rem at 12% -8%,var(--c-glow),transparent 65%),radial-gradient(54rem 34rem at 100% 0%,color-mix(in srgb,var(--panel) 30%,transparent),transparent 62%),var(--c-page);
color:var(--c-text);font:15px/1.5 var(--mh-sans);-webkit-text-size-adjust:100%}
:root[data-embed] body{background:none}
h1,h2,h3,p{margin:0}
a{color:var(--c-link);text-decoration:none}
a:hover{text-decoration:underline}
:focus-visible{outline:2px solid var(--c-link);outline-offset:2px}
h1:focus,main:focus{outline:none}
[hidden]{display:none!important}
code,pre{font-family:var(--mh-mono);font-size:12.5px;overflow-wrap:anywhere}
.mh-shell{display:grid;grid-template-columns:var(--mh-side-w) minmax(0,1fr);grid-template-rows:auto minmax(0,1fr);
grid-template-areas:"top top" "side main";height:var(--mh-viewport)}
.mh-shell[data-nav-hidden="true"],.mh-shell[data-embed="true"]{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-shell[data-nav-hidden="true"] .mh-side,.mh-shell[data-embed="true"] :is(.mh-top,.mh-side,.mh-scrim,.mh-page-head){display:none}
.mh-shell[data-embed="true"]{grid-template-rows:0 minmax(0,1fr)}
.mh-skip{position:fixed;left:12px;top:-60px;z-index:99;padding:10px 14px;background:var(--c-page);border-radius:8px}
.mh-skip:focus{top:8px}
.mh-top{grid-area:top;display:flex;align-items:center;gap:8px;min-height:var(--mh-top-h);padding:env(safe-area-inset-top) calc(12px + var(--mh-safe-right)) 0 calc(8px + var(--mh-safe-left));
border-bottom:1px solid var(--mh-line);background:var(--mh-glass);min-width:0;position:relative;z-index:60}
.mh-brand{font-weight:700;font-size:18px;color:var(--c-text);white-space:nowrap;padding-right:8px}
.mh-brand b{color:var(--accent)}
.mh-spacer{flex:1}
.mh-burger{display:inline-flex;align-items:center;justify-content:center;min-width:44px;min-height:44px;background:transparent;border:0;border-radius:999px;color:var(--c-text);font-size:20px;cursor:pointer}
.mh-burger:hover,.mh-menu>summary:hover,.mh-menu[open]>summary{background:var(--mh-hover)}
.mh-menu{position:relative;min-width:0}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:8px;min-height:44px;padding:0 12px;border-radius:999px}
.mh-menu>summary::-webkit-details-marker,.mh-hostcard>summary::-webkit-details-marker{display:none}
.mh-drop{position:absolute;right:0;top:calc(100% + 6px);min-width:15rem;max-height:75dvh;overflow:auto;z-index:70;background:var(--mh-solid);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:calc(var(--mh-inset) + 2px);box-shadow:0 14px 36px var(--mh-shadow)}
.mh-hostswitch .mh-drop{left:0;right:auto;width:21rem;max-width:calc(100vw - 24px)}
.mh-drop h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 10px}
.mh-drop>a,.mh-drop>button{display:flex;width:100%;align-items:center;min-height:42px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text);background:transparent;border:0;font:inherit;cursor:pointer}
.mh-drop>a:hover,.mh-drop>button:hover{background:var(--mh-hover);text-decoration:none}
.mh-drop .mh-seg{margin:2px 4px 8px}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:1.2}
.mh-hostname :is(b,small){white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small,.mh-hostlist small,.mh-caret,.mh-nav-link small{color:var(--mh-dim);font-size:12px}
.mh-hostlist,.mh-nav ul,.mh-sessions,.mh-notices,.mh-recent,.mh-results{list-style:none;margin:0;padding:0}
.mh-host-item{display:flex;align-items:center;gap:10px;min-height:44px;padding:0 12px;border-radius:calc(var(--mh-rad) - var(--mh-inset));color:var(--c-text)}
.mh-host-item:hover{background:var(--mh-hover);text-decoration:none}
.mh-host-item[aria-current]{background:var(--mh-hover);font-weight:600}
.mh-host-item small{margin-left:auto;font-weight:400}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;border-right:1px solid var(--mh-line);background:var(--mh-glass);padding-bottom:env(safe-area-inset-bottom)}
.mh-filter{padding:14px 12px 6px;position:sticky;top:0}
.mh-filter input,.mh-form input,.mh-form select{width:100%;min-height:40px;background:var(--c-page);color:var(--c-text);border:1px solid var(--mh-line);border-radius:999px;padding:0 16px;font:inherit;font-size:14px}
.mh-nav{padding:4px 8px 16px}
.mh-nav-group{margin-top:10px}
.mh-nav-group h2{font-size:12.5px;font-weight:600;color:var(--mh-dim);padding:6px 12px 4px}
.mh-nav-link{display:flex;align-items:center;gap:10px;min-height:36px;padding:0 12px;color:var(--c-text);border-radius:999px}
.mh-nav-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-nav-link.active{background:color-mix(in srgb,var(--accent) 26%,transparent);font-weight:600}
.mh-nav-link small{margin-left:auto}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;padding:24px calc(28px + var(--mh-safe-right)) calc(36px + var(--mh-safe-bottom)) calc(28px + var(--mh-safe-left))}
.mh-page[data-all] [data-self]{display:none}
.mh-page-head{display:flex;align-items:center;gap:6px 14px;flex-wrap:wrap;margin:0 0 18px}
.mh-page-head h1{font-size:26px;font-weight:600;line-height:1.2}
.mh-head{display:contents}
.mh-note{color:var(--mh-dim);font-size:14px}
.mh-section{margin:0 0 26px}
.mh-section>h2{font-size:17px;font-weight:600;margin:0 0 10px}
.mh-doc{margin:-6px 0 12px;color:var(--mh-dim);font-size:13.5px;max-width:75ch}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,300px),1fr));align-items:start}
.mh-grid.wide{grid-template-columns:repeat(auto-fit,minmax(min(100%,400px),1fr));align-items:stretch}
.mh-grid+.mh-section,.mh-actions+.mh-grid{margin-top:26px}
.mh-actions+:is(.mh-grid,.mh-hostcard){margin-top:14px;align-items:start}
.mh-card{background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:16px 18px;min-width:0}
.mh-card.full{grid-column:1/-1}
.mh-card>h2{font-size:17px;font-weight:600;margin:0 0 12px}
.mh-card.down{border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card.off :is(h3,.mh-kv,.mh-meta){opacity:.75}
.mh-card.mh-hit{outline:2px solid var(--accent);outline-offset:2px}
.mh-card h3,.mh-status-row{margin:0 0 6px;font-size:15.5px;font-weight:600;display:flex;align-items:center;gap:8px;min-width:0}
.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-pin{margin-left:auto;min-height:30px;padding:0 10px;border:0;border-radius:999px;background:transparent;color:var(--mh-dim);font:inherit;font-size:12.5px;font-weight:400;cursor:pointer}
.mh-pin:hover,.mh-pin[aria-pressed=true]{background:var(--mh-hover);color:var(--c-text)}
.mh-off{font-size:14px;margin:4px 0;color:var(--mh-dim)}
.mh-off b,.mh-warning{color:var(--c-bad)}
.mh-warning{font-size:13px;margin-top:6px}
.mh-kv{display:flex;gap:10px;font-size:14px;margin:5px 0;min-width:0}
.mh-kv b{font-weight:400;color:var(--mh-dim);min-width:7rem;flex:none}
.mh-kv code{font-family:inherit;font-size:inherit}
.mh-meta{display:flex;flex-wrap:wrap;align-items:center;gap:6px 12px;font-size:12.5px;color:var(--mh-dim);margin-top:6px}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:12px;font-weight:400;padding:1px 9px;border-radius:999px;border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--c-ok)}
.mh-badge.bad{color:var(--c-bad)}
.mh-badge.warn{color:var(--c-warn)}
.mh-dot{display:inline-block;width:9px;height:9px;border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--c-ok)}
.mh-dot.bad{background:var(--c-bad)}
.mh-dot.warn{background:var(--c-warn)}
.mh-dot.muted{background:transparent;border:2px solid var(--mh-dim)}
.mh-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:12px}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;min-height:38px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:14px;cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--c-link);text-decoration:none}
.mh-btn.primary{background:color-mix(in srgb,var(--accent) 84%,var(--fg));border-color:transparent;color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) 70%,var(--fg))}
.mh-btn.danger{border-color:var(--c-bad)}
.mh-links{display:flex;flex-wrap:wrap;gap:4px 14px;font-size:12.5px;margin-top:10px}
.mh-state{border:1px dashed var(--mh-line);border-radius:var(--mh-rad);padding:18px 20px;font-size:14px;color:var(--mh-dim)}
.mh-state h3{font-size:15.5px;font-weight:600;color:var(--c-text)}
.mh-state p{margin-top:4px}
.mh-state:is(.off,.error){border-style:solid;border-color:color-mix(in srgb,var(--c-bad) 45%,var(--mh-line))}
.mh-card .mh-state,.mh-foot .mh-state{padding:0;border:0}
.mh-frame>.mh-state{border:0}
.mh-wrap{position:relative;overflow-x:auto;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad)}
.mh-table{width:100%;border-collapse:collapse;font-size:14px}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:13px;padding:10px 16px}
.mh-table td{padding:10px 16px;border-top:1px solid var(--mh-line);vertical-align:middle;font-variant-numeric:tabular-nums}
.mh-notices li,.mh-sessions li{display:flex;align-items:center;gap:10px;padding:8px 0;border-top:1px solid var(--mh-line);font-size:14px;min-width:0}
.mh-notices li:first-child{border-top:0}
.mh-notices li span:not(.mh-dot){flex:1}
.mh-ok{display:flex;align-items:center;gap:10px}
.mh-meter{display:grid;grid-template-columns:1fr auto;gap:4px 10px;font-size:14px;margin:0 0 10px}
.mh-meter b{font-weight:400;color:var(--mh-dim)}
.mh-meter b:empty{display:none}
.mh-meter progress{grid-column:1/-1;width:100%;min-width:7rem;height:8px;appearance:none;border:0;border-radius:4px;overflow:hidden;background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-bar{background:var(--mh-hover)}
.mh-meter progress::-webkit-progress-value{background:var(--c-ok);border-radius:4px}
.mh-meter progress::-moz-progress-bar{background:var(--c-ok);border-radius:4px}
.mh-meter.warn progress::-webkit-progress-value{background:var(--c-warn)}
.mh-meter.warn progress::-moz-progress-bar{background:var(--c-warn)}
.mh-meter.bad progress::-webkit-progress-value{background:var(--c-bad)}
.mh-meter.bad progress::-moz-progress-bar{background:var(--c-bad)}
.mh-charts{display:grid;gap:18px 28px;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr))}
.mh-chart-head{display:flex;justify-content:space-between;gap:10px;font-size:14px;margin-bottom:4px;font-variant-numeric:tabular-nums}
.mh-chart-head b{font-weight:400;color:var(--mh-dim)}
.mh-chart svg{display:block;width:100%;height:76px;border-bottom:1px solid var(--mh-line)}
.mh-line{fill:none;stroke:var(--c-link);stroke-width:2;vector-effect:non-scaling-stroke;stroke-linejoin:round}
.mh-area{fill:var(--c-link);opacity:.14}
.mh-banner{border:1px solid var(--mh-line);background:var(--mh-glass);border-radius:var(--mh-rad);padding:12px 16px;margin:0 0 16px;font-size:14px}
.mh-option{border-top:1px solid var(--mh-line);padding:10px 0}
.mh-option-head{display:flex;align-items:center;gap:8px}
.mh-addrs{list-style:none;margin:10px 0 0;padding:0;display:grid;gap:6px;font-size:13px}
.mh-addrs li{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;min-width:0}
.mh-addrs b{font-weight:400;color:var(--mh-dim);min-width:7rem;flex:none}
.mh-addrs code{overflow-wrap:anywhere;min-width:0;flex:1 1 12rem;user-select:all;-webkit-user-select:all}
.mh-addrs .mh-copy{min-height:30px;padding:0 12px;font-size:13px}
.mh-qrbox{flex-basis:100%}.mh-qrbox summary{cursor:pointer;color:var(--mh-dim)}
.mh-qr{display:block;width:min(240px,70vw);height:auto;margin:6px 0;border-radius:6px}
.mh-qrjoin .mh-qr{width:min(280px,80vw)}
.mh-steps{display:grid;grid-template-columns:minmax(1.5rem,max-content) 1fr;gap:6px 12px;margin:12px 0 0;font-size:13px}
.mh-steps dt{color:var(--mh-dim)}.mh-steps dd{margin:0;min-width:0}
.mh-option-group{font-size:13px;font-weight:600;color:var(--mh-dim);margin:12px 0 4px}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:999px;padding:3px;background:var(--mh-glass)}
.mh-seg :is(button,span){display:flex;align-items:center;min-height:34px;padding:0 16px;border:0;border-radius:999px;background:transparent;color:var(--c-text);font:inherit;font-size:14px;cursor:pointer}
.mh-seg :is([aria-pressed=true],input:checked+span){background:var(--c-text);color:var(--c-page)}
.mh-seg input{position:absolute;opacity:0;pointer-events:none}
.mh-seg input:focus-visible+span{outline:2px solid var(--c-link);outline-offset:2px}
.mh-hostcard>summary{cursor:pointer;list-style:none}
.mh-hostcard>summary h3::after{content:"\\25BE";margin-left:auto;color:var(--mh-dim)}
.mh-hostcard[open]>summary h3::after{content:"\\25B4"}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-glass)}
.mh-frame iframe{display:block;width:100%;height:min(52dvh,520px);border:0}
.mh-frame.tall iframe{height:calc(var(--mh-viewport) - var(--mh-top-h) - 130px);min-height:420px}
.mh-page[data-framed] [data-peer-frame]{border:0;border-radius:0;background:none;box-shadow:none;-webkit-backdrop-filter:none;backdrop-filter:none;margin:0 -28px -36px}
.mh-page[data-framed] iframe{height:calc(var(--mh-viewport) - var(--mh-top-h) - 78px)}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock-bar{display:flex;align-items:center;gap:10px;padding:8px 14px;font-size:13.5px;border-bottom:1px solid var(--mh-line)}
.mh-card pre{white-space:pre-wrap;max-height:55dvh;overflow:auto;background:var(--c-page);padding:12px 14px;border-radius:calc(var(--mh-rad) - var(--mh-inset));margin:12px 0 0}
.mh-form{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin:0 0 16px}
.mh-form :is(input,select){flex:1;min-width:12rem;max-width:34rem}
.mh-empty{color:var(--mh-dim);font-size:14px}
.mh-home{max-width:46rem;margin:0 auto;padding-top:9vh;display:grid;grid-template-columns:minmax(0,1fr);gap:18px}
.mh-home h1{font-size:30px;font-weight:600;line-height:1.2;text-align:center;text-wrap:balance}
.mh-ask{display:grid;grid-template-columns:minmax(0,1fr);gap:14px;justify-items:center}
.mh-ask-row{display:flex;gap:8px;width:100%;padding:8px;border:1px solid var(--mh-line);border-radius:999px;background:var(--mh-solid);box-shadow:0 12px 34px var(--mh-shadow)}
.mh-ask-row:focus-within{border-color:var(--c-link)}
.mh-ask-row input{flex:1;min-width:0;min-height:48px;padding:0 18px;border:0;background:transparent;color:var(--c-text);font:inherit;font-size:18px;outline:none}
.mh-ask-row .mh-btn{min-height:48px;padding:0 24px;font-size:16px}
.mh-chips{display:flex;flex-wrap:wrap;gap:8px}
.mh-chip{display:inline-flex;align-items:center;min-height:40px;padding:0 16px;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-glass);color:var(--c-text);font-size:14px}
.mh-chip.off{color:var(--mh-dim)}
.mh-recent button{display:flex;align-items:center;gap:12px;width:100%;min-height:44px;padding:0 12px;border:0;border-radius:12px;background:transparent;color:var(--c-text);font:inherit;text-align:left;cursor:pointer}
.mh-recent button:hover{background:var(--mh-hover)}
.mh-recent small{color:var(--mh-dim);min-width:3.4rem}
.mh-recent span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-results li{padding:12px 0;border-top:1px solid var(--mh-line)}
.mh-results a{font-size:16.5px}
.mh-results small{display:block;color:var(--mh-dim)}
.mh-results p{font-size:14px;margin-top:2px}
.mh-toast{position:fixed;left:50%;bottom:calc(18px + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;opacity:0;pointer-events:none;
background:var(--mh-solid);border:1px solid var(--mh-line);border-radius:999px;padding:9px 18px;font-size:14px}
.mh-toast.open{opacity:1}
.mh-main:has([data-framed]:not([hidden])) .mh-foot{display:none}
.mh-foot{color:var(--mh-dim);font-size:12.5px;margin-top:24px}
.mh-file{flex:1;padding-left:10px}
.mh-settings{container-type:inline-size}
.mh-set-grid{display:grid;grid-template-columns:minmax(0,1fr);gap:0 28px;align-items:start}
.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){width:100%;min-height:40px;background:var(--c-page);color:var(--c-text);border:1px solid var(--mh-line);border-radius:calc(var(--mh-rad) - var(--mh-inset));padding:8px 14px;font:inherit;font-size:14px}
.mh-set-top input{border-radius:999px;padding:0 16px}
.mh-set-body:focus{outline:none}
.mh-control textarea{resize:vertical;line-height:1.45}
.mh-control .mh-code{font-family:var(--mh-mono);font-size:12.5px}
.mh-set-nav{margin:12px 0 16px;min-width:0}
.mh-set-nav>ul{display:none;list-style:none;margin:0;padding:0}
.mh-set-nav .mh-drop{left:0;right:0}
.mh-set-nav .mh-drop ul{list-style:none;margin:0;padding:0}
.mh-set-nav summary{justify-content:space-between;border:1px solid var(--mh-line);font-weight:600;background:var(--mh-glass)}
.mh-set-body{container-type:inline-size;min-width:0;display:grid;grid-template-columns:minmax(0,1fr);gap:var(--mh-gap)}
.mh-set-title{font-size:21px;font-weight:600}
.mh-set-title:focus{outline:none}
.mh-set-title+.mh-doc{margin:-10px 0 0}
.mh-set-h{font-size:17px;font-weight:600;margin:10px 0 -4px}
.mh-setcard{padding-bottom:6px}
.mh-setcard>h2{display:flex;align-items:center;gap:12px}
.mh-setcard>h2 .mh-link{margin-left:auto;font-weight:400}
.mh-crumbs{display:flex;flex-wrap:wrap;gap:4px 0;font-size:14px}
.mh-crumbs a{padding:4px 0}
.mh-crumbs a:not(:last-child)::after{content:"\\203A";color:var(--mh-dim);padding:0 8px}
.mh-field{display:grid;grid-template-columns:minmax(0,1fr);gap:8px 24px;padding:14px 0;border-top:1px solid var(--mh-line)}
.mh-setcard>.mh-field:first-child,.mh-setcard>h2+.mh-field,.mh-setcard>.mh-doc+.mh-field{border-top:0;padding-top:4px}
.mh-about label{font-weight:600;font-size:14.5px;overflow-wrap:anywhere}
.mh-about small{display:block;color:var(--mh-dim);font-size:12.5px}
.mh-about p{color:var(--mh-dim);font-size:13.5px;max-width:68ch;overflow-wrap:anywhere}
.mh-more{font-size:13px;color:var(--mh-dim);max-width:68ch;overflow-wrap:anywhere}
.mh-more>summary{cursor:pointer;width:max-content;min-height:24px}
.mh-control{min-width:0}
.mh-set-state{display:flex;flex-wrap:wrap;align-items:center;gap:4px 12px;font-size:13px}
.mh-set-state>*{margin-top:6px}
.mh-link{border:0;background:none;color:var(--c-link);font:inherit;font-size:13px;min-height:28px;padding:0;cursor:pointer}
.mh-link:hover{text-decoration:underline}
.mh-switch{appearance:none;flex:none;width:46px;height:26px;margin:4px 0;border-radius:999px;border:1px solid var(--mh-line);background:var(--mh-hover);cursor:pointer;position:relative;vertical-align:middle}
.mh-switch::before{content:"";position:absolute;top:3px;left:3px;width:18px;height:18px;border-radius:50%;background:var(--mh-dim)}
.mh-switch:checked{background:var(--c-link)}
.mh-switch:checked::before{left:23px;background:var(--c-page)}
.mh-color{display:flex;align-items:center;gap:12px}
.mh-color input{width:56px;height:36px;padding:3px;border:1px solid var(--mh-line);border-radius:10px;background:transparent;cursor:pointer}
.mh-palettes{display:flex;flex-wrap:wrap;gap:8px;margin:0 0 12px}
.mh-palettes button{display:flex;align-items:center;gap:10px;min-height:44px;padding:0 14px;border:1px solid var(--mh-line);border-radius:999px;background:var(--mh-hover);color:var(--c-text);font:inherit;font-size:14px;cursor:pointer}
.mh-palettes button[aria-pressed=true]{border-color:var(--c-link);font-weight:600}
.mh-swatches{display:flex}
.mh-swatches i{width:14px;height:14px;border-radius:50%;margin-right:-4px;border:1px solid var(--mh-line)}
.mh-apps fieldset{border:0;margin:0 0 10px;padding:0;display:grid;gap:0 18px;grid-template-columns:repeat(auto-fill,minmax(min(100%,17rem),1fr))}
.mh-apps legend{font-size:13px;font-weight:600;color:var(--mh-dim);padding:6px 0}
.mh-tick{display:flex;gap:10px;align-items:flex-start;padding:7px 0;font-size:14px;cursor:pointer}
.mh-tick input{flex:none;width:18px;height:18px;margin-top:2px;accent-color:var(--c-link)}
.mh-tick small{display:block;color:var(--mh-dim)}
.mh-others,.mh-part{display:grid;gap:6px;font-size:14px}
.mh-row{border:1px solid var(--mh-line);border-radius:calc(var(--mh-rad) - var(--mh-inset));padding:0 14px;margin-bottom:8px}
.mh-row>summary{min-height:42px;display:flex;align-items:center;cursor:pointer;font-size:14px;font-weight:600}
.mh-row[open]{padding-bottom:14px}
.mh-part{margin-bottom:10px}
@media (pointer:coarse){.mh-set-top input,.mh-control :is(input:not([type=checkbox],[type=color]),select,textarea),.mh-others textarea,.mh-part input:not([type=checkbox]){font-size:16px;min-height:44px}
.mh-more>summary,.mh-crumbs a{padding:8px 0}
.mh-link{min-height:40px}
.mh-tick{padding:10px 0}}
.mh-set-links{list-style:none;margin:0;padding:0;background:var(--mh-glass);border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden}
.mh-set-links li+li{border-top:1px solid var(--mh-line)}
.mh-set-link{display:flex;align-items:center;gap:14px;min-height:54px;padding:8px 18px;color:var(--c-text)}
.mh-set-link:hover{background:var(--mh-hover);text-decoration:none}
.mh-set-link>span:first-child{flex:1;min-width:0}
.mh-set-link b{font-weight:600;font-size:14.5px}
.mh-set-link small{display:block;color:var(--mh-dim);font-size:13px;overflow-wrap:anywhere}
.mh-set-link .mh-count{white-space:nowrap}
.mh-profile{display:flex;flex-wrap:wrap;align-items:center;gap:16px 20px}
.mh-profile>div:nth-child(2){flex:1 1 14rem;min-width:0}
.mh-profile h2{font-size:21px;font-weight:600;overflow-wrap:anywhere}
.mh-profile p{color:var(--mh-dim);font-size:14px}
.mh-avatar{display:grid;place-items:center;width:56px;height:56px;border-radius:calc(var(--mh-rad) - var(--mh-inset));background:color-mix(in srgb,var(--accent) 84%,var(--fg));color:var(--bg);font-size:26px;font-weight:700}
.mh-essentials{display:flex;flex-wrap:wrap;align-items:center;gap:12px 20px;font-size:14px}
:is(.mh-essentials,.mh-guide) progress{display:block;width:100%;min-width:11rem;height:8px;margin-top:6px;appearance:none;border:0;border-radius:4px;overflow:hidden;background:var(--mh-hover)}
:is(.mh-essentials,.mh-guide) progress::-webkit-progress-bar{background:var(--mh-hover)}
:is(.mh-essentials,.mh-guide) progress::-webkit-progress-value{background:var(--c-ok)}
:is(.mh-essentials,.mh-guide) progress::-moz-progress-bar{background:var(--c-ok)}
.mh-set-foot{position:sticky;bottom:calc(-36px - var(--mh-safe-bottom));z-index:20;margin-top:16px;min-width:0}
.mh-savebar,.mh-problems{display:flex;flex-wrap:wrap;align-items:center;gap:8px 10px;padding:10px 12px 10px 18px;background:var(--mh-solid);border:1px solid var(--mh-line);border-radius:var(--mh-rad);box-shadow:0 8px 30px var(--mh-shadow);font-size:14px}
.mh-savebar{flex-wrap:nowrap;padding-bottom:calc(10px + env(safe-area-inset-bottom))}
.mh-savebar a{flex:1;min-width:0}
.mh-problems{display:block;margin-bottom:8px;border-color:var(--c-bad);max-height:40vh;overflow:auto}
.mh-problems ul{margin:4px 0 0;padding-left:20px}
@container (min-width:560px){.mh-field:not(.wide){grid-template-columns:minmax(0,1fr) minmax(0,21rem);align-items:start}}
@container (min-width:840px){.mh-set-grid{grid-template-columns:14rem minmax(0,62rem)}
.mh-set-top{grid-column:2;margin-bottom:16px}
.mh-set-nav{grid-row:1/span 3;grid-column:1;margin:0;position:sticky;top:0}
.mh-set-nav>ul{display:block}
.mh-set-nav>details{display:none}
.mh-set-body,.mh-set-foot{grid-column:2}}
${glass}@media (prefers-reduced-motion:no-preference){.mh-toast{transition:opacity .2s}.mh-side{transition:transform .2s ease}}
@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-top{padding-left:calc(4px + var(--mh-safe-left));padding-right:calc(6px + var(--mh-safe-right));gap:2px}
.mh-burger{display:inline-flex}
.mh-brand{display:none}
.mh-hostswitch{flex:1}
.mh-top>.mh-spacer{display:none}
.mh-user>summary{max-width:8rem}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:80;width:min(86vw,20rem);padding-top:env(safe-area-inset-top);padding-left:var(--mh-safe-left);
transform:translateX(-100%);visibility:hidden;background:var(--mh-solid);box-shadow:0 0 40px var(--mh-shadow)}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-shell[data-nav-open="true"] .mh-scrim{display:block;position:fixed;inset:0;z-index:75;background:color-mix(in srgb,var(--bg) 62%,transparent)}
.mh-main{padding:16px calc(14px + var(--mh-safe-right)) calc(24px + var(--mh-safe-bottom)) calc(14px + var(--mh-safe-left))}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop>a,.mh-drop>button,.mh-pin,.mh-seg :is(button,span){min-height:44px}
.mh-page-head h1{font-size:23px}
.mh-set-foot{bottom:calc(-24px - env(safe-area-inset-bottom))}
.mh-home{padding-top:2vh;gap:14px}
.mh-home h1{font-size:23px}
.mh-ask-row .mh-btn{padding:0 18px}
.mh-table thead{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)}
.mh-table :is(tr,td){display:block}
.mh-table tr{padding:10px 14px;border-top:1px solid var(--mh-line)}
.mh-table td{padding:3px 0;border:0}
.mh-table td:empty{display:none}
.mh-table td+td:not(:empty){display:flex;flex-wrap:wrap;align-items:center;gap:0 10px}
.mh-table td+td::before{content:attr(data-label);color:var(--mh-dim);min-width:6rem}
.mh-page[data-framed] [data-peer-frame]{margin:0 -14px -24px}
}
`;
}
