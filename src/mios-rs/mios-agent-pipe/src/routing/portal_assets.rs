// AI-hint: The Portal's static assets: icons in the configured palette, web app manifest, installed-app head tags, service worker, offline and sign-in pages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py, src/mios-rs/mios-agent-pipe/src/routing/portal_glass.rs, usr/share/mios/portal
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// `purpose` is "any" (the rounded tile), "maskable" (full bleed) or "monochrome" (the bare mark).
/// Without `merged` the palette comes from the layered configuration.
pub fn icon_svg(app: &Arc<App>, merged: Option<&Value>, purpose: &str) -> String {
    todo!("port")
}

/// The "any" icon as a `size` x `size` PNG. It draws at four times the size, so call it off the async threads.
pub fn icon_png(app: &Arc<App>, merged: Option<&Value>, size: u32) -> Result<Vec<u8>, String> {
    todo!("port")
}

/// A file of /usr/share/mios/portal; empty when it cannot be read.
pub fn read_portal_asset(app: &Arc<App>, name: &str) -> Vec<u8> {
    todo!("port")
}

/// The web app manifest as JSON text; without `merged`, the vendor configuration's.
pub fn manifest_json(app: &Arc<App>, merged: Option<&Value>) -> String {
    todo!("port")
}

/// The installed-app tags for the head of a page without the home shell.
pub fn pwa_head(app: &Arc<App>, merged: Option<&Value>) -> String {
    todo!("port")
}

/// The page the service worker shows while the network is gone.
pub fn offline_html(app: &Arc<App>, merged: Option<&Value>) -> String {
    todo!("port")
}

/// The service worker. SHELL is all it keeps: the app shell, nothing a sign-in shows. NEVER lists the prefixes
/// it neither answers nor stores: signed-in data, configuration, terminals, streams, proxied apps and the API.
pub const PORTAL_SW: &str = r#"var C='mios-portal-v26';
var SHELL=["/portal/offline", "/portal/glass.css", "/portal/home.js", "/portal/osk.js", "/portal/icon.svg", "/portal/icon-192.png", "/portal/icon-512.png", "/portal/icon-maskable.svg", "/portal/icon-monochrome.svg", "/portal/manifest.webmanifest"];
var NEVER=["/portal/home.json", "/portal/home/", "/portal/status", "/portal/stats", "/portal/swarm", "/portal/service", "/portal/config", "/portal/desktop", "/portal/proxy", "/portal/term", "/portal/search", "/v1/", "/api/"];
function never(p){return NEVER.some(function(n){return p.indexOf(n)===0;});}
function keep(c,u,r){if(r&&r.status===200&&!r.redirected&&r.type!=='opaqueredirect')return c.put(u,r);}
self.addEventListener('install',function(e){self.skipWaiting();e.waitUntil(caches.open(C).then(function(c){return Promise.all(SHELL.map(function(u){return fetch(u,{credentials:'same-origin',cache:'no-store'}).then(function(r){return keep(c,u,r);}).catch(function(){});}));}).catch(function(){}));});
self.addEventListener('activate',function(e){e.waitUntil(caches.keys().then(function(ks){return Promise.all(ks.map(function(k){return k!==C&&/^mios-portal-v[0-9]+$/.test(k)?caches.delete(k):null;}));}).then(function(){return self.clients.claim();}));});
// Navigations are ALWAYS network (never cached) so the portal HTML can never go stale in an installed PWA and a
// lost phone keeps no copy of a page; without a network the offline page answers. Of the rest only the shell is
// answered here (network first, its last copy offline); everything else, NEVER above first, goes straight out.
self.addEventListener('fetch',function(e){var req=e.request;if(req.method!=='GET')return;var u=new URL(req.url);if(u.origin!==location.origin)return;if(u.pathname==='/portal/home/wallpaper')return;if(req.mode==='navigate'){e.respondWith(fetch(req).catch(function(){return caches.match('/portal/offline',{cacheName:C});}));return;}if(never(u.pathname)||SHELL.indexOf(u.pathname)<0)return;e.respondWith(fetch(req).then(function(r){if(r&&r.status===200&&!r.redirected){var cp=r.clone();caches.open(C).then(function(c){c.put(req,cp);});}return r;}).catch(function(){return caches.match(req,{cacheName:C});}));});
"#;

/// The style of a page that says one thing or offers a few big choices, on the shared glass tokens.
pub const PAGE_CSS: &str = "*{box-sizing:border-box}html{background:var(--c-page)}\
     body.mh-msg{margin:0;min-height:100vh;min-height:100dvh;display:flex;align-items:center;justify-content:center;\
     color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);\
     padding:calc(var(--mh-sp-9) + env(safe-area-inset-top)) calc(var(--mh-sp-9) + env(safe-area-inset-right)) \
     calc(var(--mh-sp-9) + env(safe-area-inset-bottom)) calc(var(--mh-sp-9) + env(safe-area-inset-left));\
     background:var(--mh-backdrop)}\
     .mh-msg main{width:min(var(--mh-home-width),100%);padding:var(--mh-sp-11);display:flex;flex-direction:column;\
     align-items:flex-start;gap:var(--mh-sp-5)}\
     .mh-msg .brand{font-size:var(--mh-fs-brand);font-weight:700}.mh-msg .brand b{color:var(--accent)}\
     .mh-msg h1{margin:0;font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));\
     font-weight:600;line-height:var(--mh-line-height-tight)}\
     .mh-msg p{margin:0;color:var(--mh-dim);max-width:var(--mh-prose)}\
     .mh-msg .row{display:flex;flex-wrap:wrap;gap:var(--mh-sp-5);margin-top:var(--mh-sp-5)}\
     .mh-msg :is(button,.btn){display:inline-flex;align-items:center;justify-content:center;min-height:var(--mh-touch);\
     padding:0 var(--mh-sp-10);border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-hover);\
     color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);font-weight:600;text-decoration:none;cursor:pointer}\
     .mh-msg :is(button,.btn):hover{border-color:var(--c-link)}\
     .mh-msg .primary{background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border-color:transparent;\
     color:var(--bg)}\
     .mh-msg .primary:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}\
     .mh-pill{display:inline-flex;align-items:center;gap:var(--mh-sp-3);font-size:var(--mh-fs-xs);padding:var(--mh-sp-1) \
     var(--mh-sp-5);border-radius:var(--mh-pill);border:1px solid var(--mh-line);color:var(--mh-dim)}\
     .mh-pill::before{content:\"\";width:var(--mh-dot);height:var(--mh-dot);border-radius:50%;background:currentColor}\
     .mh-pill.off{color:var(--c-warn);border-color:color-mix(in srgb,var(--c-warn) var(--mh-down-mix),var(--mh-line))}\
     .mh-pill.bad{color:var(--c-bad);border-color:color-mix(in srgb,var(--c-bad) var(--mh-down-mix),var(--mh-line))}\
     :focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}\
     @media (prefers-reduced-motion:no-preference){.mh-msg :is(button,.btn){transition:background-color var(--mh-motion),\
     border-color var(--mh-motion)}}";

/// The sign-in page; the caller fills in {ERR} and {OTHER}.
pub const PORTAL_LOGIN_HTML: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>MiOS &middot; Sign in</title>
<style>
/* Every colour is a [colors] role and every size a [theme.portal_style] token: the shared Portal glass
   (portal_glass.glass_css) follows this sheet in the head. The card is .mios-glass, the desktop's glass. */
*{box-sizing:border-box}
html{background:var(--c-page)}
body{margin:0;min-height:100vh;min-height:100dvh;display:flex;align-items:center;justify-content:center;color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);
padding:calc(var(--mh-sp-9) + env(safe-area-inset-top)) calc(var(--mh-sp-9) + env(safe-area-inset-right)) calc(var(--mh-sp-9) + env(safe-area-inset-bottom)) calc(var(--mh-sp-9) + env(safe-area-inset-left));
background:var(--mh-backdrop)}
@media(display-mode:standalone),(display-mode:fullscreen){body{min-height:100lvh}}
form{padding:min(var(--mh-sp-11),var(--mh-sp-7) + var(--mh-fluid));width:min(var(--mh-login-width),100%)}
.brand{font-size:var(--mh-fs-hero);font-weight:700;text-align:center}
.brand b{color:var(--accent)}
.sub{text-align:center;color:var(--mh-dim);font-size:var(--mh-fs-sm);letter-spacing:var(--mh-sp-1);
text-transform:uppercase;margin:var(--mh-sp-1) 0 var(--mh-sp-10)}
input{width:100%;min-height:var(--mh-touch);background:var(--mh-hover);color:var(--c-text);border:1px solid var(--mh-line);
border-radius:var(--mh-rad-in);padding:0 var(--mh-sp-7);font:inherit;font-size:var(--mh-fs-lg);margin-bottom:var(--mh-sp-6)}
input::placeholder{color:var(--mh-dim);opacity:1}
input:focus{border-color:var(--c-link);background:var(--mh-fill-tint)}
input:focus:not(:focus-visible){outline:none}
:focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}
button{width:100%;min-height:var(--mh-touch);background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border:0;color:var(--bg);font:inherit;font-weight:700;
border-radius:var(--mh-pill);padding:0 var(--mh-sp-8);cursor:pointer}
button:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}
.other{background:none;border:1px solid var(--mh-line);color:var(--c-text);margin-top:var(--mh-sp-9);font-weight:400}
.other:hover{background:var(--mh-hover)}
.err{background:color-mix(in srgb,var(--c-bad) var(--mh-active-mix),transparent);
border:1px solid var(--c-bad);color:var(--c-text);
border-radius:var(--mh-rad-in);padding:var(--mh-sp-4) var(--mh-sp-6);font-size:var(--mh-fs-note);margin-bottom:var(--mh-sp-7)}
.hint{text-align:center;color:var(--mh-dim);font-size:var(--mh-fs-xs);margin-top:var(--mh-sp-7)}
.sr{position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);white-space:nowrap}
@media (prefers-reduced-motion:no-preference){input,button{transition:background-color var(--mh-motion),border-color var(--mh-motion)}}
</style></head><body>
<form class="mios-glass" method="POST" action="/portal/login">
  <div class="brand">Mi<b>OS</b></div>
  <div class="sub">Portal</div>
  {ERR}
  <label class="sr" for="pw">Password</label>
  <input type="password" id="pw" name="password" placeholder="Password" autofocus
    autocomplete="current-password" required>
  <button type="submit">Sign in</button>
  <div class="hint">Sign in with your MiOS password.</div>
  {OTHER}
</form>
<script>
// The glass' frost is in device pixels, as on the Portal home and the desktop page (DPR 3 on an iPhone).
document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");
// Register the SW on the login page too so the app is installable BEFORE auth
// (the login screen is the first thing an unauthenticated visitor sees).
if("serviceWorker" in navigator){navigator.serviceWorker.register("/sw.js",{updateViaCache:"none"}).then(function(r){r.update();}).catch(function(){});}
</script>
</body></html>"#;

/// A page that shows which embedding styles stay in their frame in an installed iOS app.
pub const IOSTEST_HTML: &str = r#"<!DOCTYPE html><html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="apple-mobile-web-app-capable" content="yes">
<title>MiOS iOS embed test</title>
<style>
*{box-sizing:border-box}
body{margin:0;background:#06090d;color:#E7DFD3;font:15px/1.5 -apple-system,system-ui,sans-serif}
header{position:sticky;top:0;background:#0d141d;border-bottom:2px solid #F35C15;padding:12px 16px;z-index:50}
header b{color:#F35C15}
.note{font-size:13px;color:#9fb0c0;padding:10px 16px}
.gap{height:280px;display:flex;align-items:center;justify-content:center;color:#3a4756;font-size:13px;letter-spacing:2px}
.card{margin:0 16px;border:2px solid #1A407F;border-radius:12px;padding:12px;background:#0d141d}
.lbl{font-weight:700;font-size:14px;margin-bottom:8px;color:#E7DFD3}
.lbl span{color:#9fb0c0;font-weight:400;font-size:12px}
/* the "chip frame" the embed must stay inside -- dashed so detachment is obvious */
.frame{border:2px dashed #F35C15;border-radius:8px;height:160px;background:#02040a;position:relative}
.frame iframe,.frame object{width:100%;height:100%;border:0;display:block}
.f-hidden{overflow:hidden}
.f-touch{overflow:auto;-webkit-overflow-scrolling:touch}
.f-contain{overflow:hidden;contain:layout paint}
.tz{transform:translateZ(0)}
.wrap-tz{transform:translateZ(0);overflow:hidden;height:100%;width:100%}
.ctrl{height:100%;display:flex;align-items:center;justify-content:center;font:800 30px sans-serif}
</style></head><body>
<header><b>MiOS</b> &mdash; iOS embed test &nbsp;<span style="font-size:12px;color:#9fb0c0">build A</span></header>
<div class="note">Scroll down slowly inside the <b>installed app</b>. Each lettered card has a dashed-orange frame with a bright box inside. Tell me which letters <b>STAY glued inside their frame</b> as you scroll, and which <b>float / stay fixed on screen / cover other cards</b> (detached). Card&nbsp;A is the control &mdash; it should always stay.</div>

<div class="gap">&#8595; scroll &#8595;</div>

<div class="card"><div class="lbl">CARD A <span>&mdash; plain &lt;div&gt; (control, must STAY)</span></div>
  <div class="frame"><div class="ctrl" style="background:#00e5ff;color:#000">INSIDE A</div></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD B <span>&mdash; &lt;iframe&gt; in overflow:hidden box</span></div>
  <div class="frame f-hidden"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#ff4081;color:#000;font:800 30px sans-serif'>INSIDE B</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD C <span>&mdash; &lt;iframe&gt; in -webkit-overflow-scrolling:touch box (build16)</span></div>
  <div class="frame f-touch"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#76ff03;color:#000;font:800 30px sans-serif'>INSIDE C</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD D <span>&mdash; &lt;iframe&gt; with transform:translateZ(0) (own layer)</span></div>
  <div class="frame f-hidden"><iframe class="tz" srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#ffea00;color:#000;font:800 30px sans-serif'>INSIDE D</body>"></iframe></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD E <span>&mdash; &lt;iframe&gt; inside a translateZ(0) wrapper</span></div>
  <div class="frame f-hidden"><div class="wrap-tz"><iframe srcdoc="<body style='margin:0;height:100%;display:flex;align-items:center;justify-content:center;background:#e040fb;color:#000;font:800 30px sans-serif'>INSIDE E</body>"></iframe></div></div></div>
<div class="gap">&#8595;</div>

<div class="card"><div class="lbl">CARD F <span>&mdash; &lt;object&gt; instead of &lt;iframe&gt;</span></div>
  <div class="frame f-hidden"><object data="data:text/html,<body style='margin:0;height:100%25;display:flex;align-items:center;justify-content:center;background:%23ff6e40;color:%23000;font:800 30px sans-serif'>INSIDE F</body>"></object></div></div>
<div class="gap">&#8595; end &#8595;</div>
</body></html>"#;
