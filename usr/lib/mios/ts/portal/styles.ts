// AI-hint: The MiOS Portal home stylesheet: a Cockpit-style shell (left navigation with the host switcher, a top bar, the page area) that becomes a single column with an off-canvas drawer at or below [portal.home].phone_max_px. Colours come only from the [colors] tokens agent-pipe's theme projection puts on :root (--bg, --fg, --panel, --accent, --ok, --bad, --warn, --info, --mut, --subtle, --silver); every other shade is derived from them, never a literal.
// AI-related: /usr/lib/mios/ts/portal/render.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py (_portal_theme_css), /usr/share/mios/mios.toml [colors] [portal.home]
// AI-functions: homeCss

/** The stylesheet for a phone breakpoint; the integer is clamped so a bad SSOT value cannot break the rule. */
export function homeCss(phoneMaxPx: number): string {
  const phone = Number.isFinite(phoneMaxPx) && phoneMaxPx >= 320 && phoneMaxPx <= 2000 ? Math.round(phoneMaxPx) : 760;
  return `
:root{--mh-side-w:15.5rem;--mh-top-h:3.25rem;--mh-rad:10px;--mh-gap:14px;
--mh-surface:color-mix(in srgb,var(--panel) 20%,var(--bg));
--mh-surface2:color-mix(in srgb,var(--panel) 36%,var(--bg));
--mh-line:color-mix(in srgb,var(--mut) 22%,transparent);
--mh-dim:color-mix(in srgb,var(--fg) 62%,var(--bg));
--mh-side-bg:var(--bg);--mh-shadow:color-mix(in srgb,var(--bg) 70%,transparent);
--mh-sans:-apple-system,"Segoe UI",system-ui,Roboto,sans-serif;--mh-mono:ui-monospace,"Cascadia Code",Consolas,monospace}
@supports (color:oklch(from currentColor l c h)){:root{--mh-side-bg:oklch(from var(--bg) calc(l * .8) c h)}}
*{box-sizing:border-box}
html,body{height:100%}
body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.45 var(--mh-sans);-webkit-text-size-adjust:100%}
a{color:var(--accent);text-decoration:none}
a:hover{text-decoration:underline}
code,pre{font-family:var(--mh-mono);font-size:12.5px}
.mh-shell{display:grid;grid-template-columns:var(--mh-side-w) minmax(0,1fr);grid-template-rows:var(--mh-top-h) minmax(0,1fr);
grid-template-areas:"side top" "side main";height:100vh;height:100dvh}
.mh-top{grid-area:top;display:flex;align-items:center;gap:12px;padding:0 16px;padding-top:env(safe-area-inset-top);
background:var(--mh-surface);border-bottom:1px solid var(--mh-line);min-width:0}
.mh-brand{font-weight:700;font-size:18px;color:var(--fg);white-space:nowrap}
.mh-brand b{color:var(--accent)}
.mh-crumb{color:var(--mh-dim);font-size:14px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.mh-crumb b{color:var(--fg);font-weight:600}
.mh-spacer{flex:1}
.mh-burger{display:none;align-items:center;justify-content:center;min-width:44px;min-height:44px;margin-left:-8px;
background:transparent;border:0;color:var(--fg);font-size:22px;cursor:pointer}
.mh-search{display:flex;gap:6px}
.mh-search input{width:16rem;max-width:30vw;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:7px 10px;font-size:14px}
.mh-search input:focus{outline:none;border-color:var(--accent)}
.mh-menu{position:relative}
.mh-menu>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:6px;min-height:40px;padding:0 10px;border-radius:8px;color:var(--fg)}
.mh-menu>summary::-webkit-details-marker{display:none}
.mh-menu>summary:hover{background:var(--mh-surface2)}
.mh-menu[open]>summary{background:var(--mh-surface2)}
.mh-drop{position:absolute;right:0;top:calc(100% + 4px);min-width:13rem;z-index:60;background:var(--mh-surface2);
border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:6px;box-shadow:0 12px 32px var(--mh-shadow)}
.mh-drop a,.mh-drop button{display:flex;width:100%;align-items:center;min-height:40px;padding:0 10px;border-radius:7px;
color:var(--fg);background:transparent;border:0;font:inherit;text-align:left;cursor:pointer}
.mh-drop a:hover,.mh-drop button:hover{background:var(--mh-surface);text-decoration:none}
.mh-side{grid-area:side;display:flex;flex-direction:column;min-height:0;overflow-y:auto;background:var(--mh-side-bg);
border-right:1px solid var(--mh-line);padding-bottom:env(safe-area-inset-bottom)}
.mh-hostswitch{position:relative;border-bottom:1px solid var(--mh-line)}
.mh-hostswitch>summary{list-style:none;cursor:pointer;display:flex;align-items:center;gap:10px;padding:12px 14px;min-height:var(--mh-top-h)}
.mh-hostswitch>summary::-webkit-details-marker{display:none}
.mh-hostswitch>summary:hover{background:var(--mh-surface)}
.mh-hostname{display:flex;flex-direction:column;min-width:0;line-height:1.2}
.mh-hostname b{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-hostname small{color:var(--mh-dim);font-size:11.5px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.mh-caret{margin-left:auto;color:var(--mh-dim)}
.mh-hostlist{list-style:none;margin:0;padding:4px 6px 8px;background:var(--mh-surface)}
.mh-hostlist a,.mh-hostlist span.mh-host-item{display:flex;align-items:center;gap:8px;min-height:40px;padding:0 10px;border-radius:7px;color:var(--fg)}
.mh-hostlist a:hover{background:var(--mh-surface2);text-decoration:none}
.mh-hostlist .mh-here{background:var(--mh-surface2)}
.mh-hostlist small{color:var(--mh-dim);margin-left:auto;font-size:11.5px}
.mh-filter{padding:10px 12px}
.mh-filter input{width:100%;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:8px 10px;font-size:14px}
.mh-nav{list-style:none;margin:0;padding:4px 0 12px}
.mh-nav-link{display:flex;align-items:center;gap:10px;min-height:42px;padding:0 18px;color:var(--fg);border-left:3px solid transparent}
.mh-nav-link:hover{background:var(--mh-surface);text-decoration:none}
.mh-nav-link.active{background:var(--mh-surface2);border-left-color:var(--accent);font-weight:600}
.mh-nav-count{margin-left:auto;font-size:11.5px;color:var(--mh-dim)}
.mh-scrim{display:none}
.mh-main{grid-area:main;min-width:0;min-height:0;overflow:auto;-webkit-overflow-scrolling:touch;padding:20px 24px 32px}
.mh-page[hidden]{display:none}
.mh-page-head{display:flex;align-items:center;gap:12px;flex-wrap:wrap;margin:0 0 16px}
.mh-page-head h1{margin:0;font-size:22px;font-weight:600}
.mh-page-head .mh-note{color:var(--mh-dim);font-size:13px}
.mh-section{margin:0 0 22px}
.mh-section>h2{font-size:13px;letter-spacing:.06em;text-transform:uppercase;color:var(--silver);margin:0 0 10px;font-weight:600}
.mh-section>p.mh-doc{margin:-4px 0 10px;color:var(--mh-dim);font-size:13px}
.mh-grid{display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(250px,1fr));align-items:start}
.mh-card{background:var(--mh-surface);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:14px 16px;min-width:0}
.mh-card.down{border-color:color-mix(in srgb,var(--bad) 45%,var(--mh-line))}
.mh-card.off{opacity:.62}
.mh-card h3{margin:0 0 6px;font-size:15px;display:flex;flex-wrap:wrap;align-items:center;gap:6px 8px;min-width:0}
.mh-card h3 span.mh-t{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-status-row{display:flex;align-items:center;justify-content:space-between;gap:8px;font-weight:600;margin-bottom:6px}
.mh-kv{display:flex;gap:8px;font-size:13px;color:var(--mh-dim);margin:3px 0;min-width:0}
.mh-kv b{color:var(--fg);font-weight:500;min-width:5.5rem}
.mh-kv code{overflow-wrap:anywhere}
.mh-meta{display:flex;flex-wrap:wrap;gap:6px 12px;font-size:12px;color:var(--mh-dim);margin-top:8px}
.mh-badge{display:inline-block;max-width:100%;overflow:hidden;text-overflow:ellipsis;vertical-align:middle;font-size:11px;padding:1px 7px;border-radius:999px;border:1px solid var(--mh-line);color:var(--mh-dim);white-space:nowrap}
.mh-badge.ok{color:var(--ok2);border-color:color-mix(in srgb,var(--ok) 50%,transparent)}
.mh-badge.bad{color:var(--bad);border-color:color-mix(in srgb,var(--bad) 50%,transparent)}
.mh-badge.warn{color:var(--warn);border-color:color-mix(in srgb,var(--warn) 50%,transparent)}
.mh-dot{display:inline-block;width:9px;height:9px;border-radius:50%;flex:0 0 auto;background:var(--mut)}
.mh-dot.ok{background:var(--ok2)}
.mh-dot.bad{background:var(--bad)}
.mh-dot.warn{background:var(--warn)}
.mh-dot.muted{background:color-mix(in srgb,var(--mut) 55%,transparent)}
.mh-actions{display:flex;flex-wrap:wrap;gap:8px;margin-top:10px}
.mh-btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;min-height:36px;padding:0 12px;border-radius:8px;
border:1px solid var(--mh-line);background:var(--mh-surface2);color:var(--fg);font:inherit;font-size:13.5px;cursor:pointer;white-space:nowrap}
.mh-btn:hover{border-color:var(--accent);color:var(--accent);text-decoration:none}
.mh-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--bg);font-weight:600}
.mh-btn.primary:hover{background:color-mix(in srgb,var(--accent) 84%,var(--fg));color:var(--bg)}
.mh-btn.danger{border-color:color-mix(in srgb,var(--bad) 60%,transparent)}
.mh-links{display:flex;flex-wrap:wrap;gap:4px 12px;font-size:12px;margin-top:6px}
.mh-links a{color:var(--mh-dim)}
.mh-links a:hover{color:var(--accent)}
.mh-table{width:100%;border-collapse:collapse;font-size:13.5px}
.mh-table th{text-align:left;font-weight:600;color:var(--mh-dim);font-size:12px;padding:6px 8px;border-bottom:1px solid var(--mh-line)}
.mh-table td{padding:8px;border-bottom:1px solid var(--mh-line);vertical-align:middle}
.mh-table td.mh-num{font-variant-numeric:tabular-nums;color:var(--mh-dim)}
.mh-wrap{overflow-x:auto;-webkit-overflow-scrolling:touch}
.mh-sessions{list-style:none;margin:8px 0 0;padding:0}
.mh-sessions li{display:flex;align-items:center;gap:8px;padding:6px 0;border-top:1px solid var(--mh-line);font-size:13.5px;min-width:0}
.mh-sessions li code{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.mh-banner{border:1px solid var(--mh-line);border-left:4px solid var(--warn);background:var(--mh-surface);border-radius:8px;padding:10px 12px;margin:0 0 14px;font-size:13.5px}
.mh-banner.info{border-left-color:var(--info)}
.mh-warning{color:var(--warn);font-size:12.5px;margin-top:6px}
.mh-option{border-top:1px solid var(--mh-line);padding:10px 0}
.mh-option:first-child{border-top:0}
.mh-option-head{display:flex;align-items:center;gap:8px}
.mh-option-head b{min-width:0}
.mh-option-group{font-size:12px;color:var(--mh-dim);margin:12px 0 2px;text-transform:uppercase;letter-spacing:.05em}
.mh-seg{display:inline-flex;border:1px solid var(--mh-line);border-radius:8px;overflow:hidden}
.mh-seg button{min-height:34px;padding:0 12px;background:transparent;border:0;color:var(--fg);font:inherit;font-size:13px;cursor:pointer}
.mh-seg button.active{background:var(--accent);color:var(--bg)}
.mh-hostcard summary{cursor:pointer;list-style:none}
.mh-hostcard summary::-webkit-details-marker{display:none}
.mh-frame{border:1px solid var(--mh-line);border-radius:var(--mh-rad);overflow:hidden;background:var(--mh-surface)}
.mh-frame iframe{display:block;width:100%;height:calc(100dvh - var(--mh-top-h) - 120px);min-height:420px;border:0;background:var(--bg)}
.mh-dock{display:grid;gap:var(--mh-gap)}
.mh-dock .mh-frame iframe{height:min(70dvh,640px)}
.mh-dock-bar{display:flex;align-items:center;gap:8px;padding:6px 10px;font-size:12.5px;color:var(--mh-dim);border-bottom:1px solid var(--mh-line)}
.mh-dock-bar .mh-spacer{flex:1}
.mh-modal{position:fixed;inset:0;z-index:80;display:none;align-items:center;justify-content:center;padding:16px;background:color-mix(in srgb,var(--bg) 70%,transparent)}
.mh-modal.open{display:flex}
.mh-sheet{width:min(760px,100%);max-height:86dvh;overflow:auto;background:var(--mh-surface2);border:1px solid var(--mh-line);border-radius:var(--mh-rad);padding:16px}
.mh-sheet pre{white-space:pre-wrap;max-height:50dvh;overflow:auto;background:var(--bg);padding:10px;border-radius:8px}
.mh-form{display:flex;gap:8px;flex-wrap:wrap}
.mh-form input{flex:1;min-width:12rem;background:var(--bg);color:var(--fg);border:1px solid var(--mh-line);border-radius:8px;padding:9px 12px;font-size:15px}
.mh-empty{color:var(--mh-dim);font-size:13.5px}
.mh-toast{position:fixed;left:50%;bottom:calc(18px + env(safe-area-inset-bottom));transform:translateX(-50%);z-index:90;display:none;
background:var(--mh-surface2);border:1px solid var(--mh-line);border-radius:8px;padding:8px 14px;font-size:13.5px}
.mh-foot{color:var(--mh-dim);font-size:12px;margin-top:24px}
@media (max-width:${phone}px){
.mh-shell{grid-template-columns:minmax(0,1fr);grid-template-areas:"top" "main"}
.mh-top{padding-left:12px;padding-right:8px;gap:8px}
.mh-burger{display:inline-flex}
.mh-search{display:none}
.mh-crumb .mh-sep,.mh-crumb [data-crumb]{display:none}
.mh-side{position:fixed;top:0;bottom:0;left:0;z-index:50;width:min(86vw,var(--mh-side-w));padding-top:env(safe-area-inset-top);
transform:translateX(-100%);transition:transform .2s ease;box-shadow:0 0 40px var(--mh-shadow);visibility:hidden}
.mh-shell[data-nav-open="true"] .mh-side{transform:none;visibility:visible}
.mh-scrim{display:block;position:fixed;inset:0;z-index:40;background:color-mix(in srgb,var(--bg) 62%,transparent);opacity:0;pointer-events:none;transition:opacity .2s}
.mh-shell[data-nav-open="true"] .mh-scrim{opacity:1;pointer-events:auto}
.mh-main{padding:14px 12px calc(20px + env(safe-area-inset-bottom))}
.mh-grid{grid-template-columns:minmax(0,1fr)}
.mh-nav-link,.mh-btn,.mh-drop a,.mh-drop button,.mh-seg button{min-height:44px}
.mh-page-head h1{font-size:20px}
.mh-table .mh-hide-phone{display:none}
}
`;
}
