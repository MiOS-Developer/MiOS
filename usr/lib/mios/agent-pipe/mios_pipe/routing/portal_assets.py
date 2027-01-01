# AI-hint: Portal STATIC ASSETS -- dashboard style, SVG/PNG icons in the [colors] palette (any, maskable, monochrome), the PWA web manifest from the SSOT ([portal.app] description/shortcuts, [colors].bg), the installed-app head tags, the service worker (app shell only, never signed-in data or streams; an offline page), the message-page CSS, sign-in page (a .mios-glass card on the shared Portal glass), status & goals script and iOS embed test page, split out of portal.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, usr/lib/mios/agent-pipe/test_mios_portal.py, usr/share/mios/portal, usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import functools
import json
import os

import html as _html
import re as _re

_HEX = _re.compile(r"#[0-9A-Fa-f]{6}")
# The icon's three [colors] roles: the tile, the wave and the word mark ([colors].bg, .cursor, .fg; roles_css names
# them --bg, --accent, --fg). The fallback is the vendor palette's, used only when no palette can be read at all.
_ICON_ROLES = (("bg", "#282262"), ("cursor", "#F35C15"), ("fg", "#E7DFD3"))
ICON_PURPOSES = ("any", "maskable", "monochrome")


def _palette(merged=None) -> dict:
    try:
        import mios_toml
        return mios_toml.colors(merged)
    except Exception:  # noqa: BLE001 -- the icon still draws with the vendor palette
        return {}


def _font_sans(merged=None) -> str:
    try:
        from mios_pipe.routing import portal_glass
        font = portal_glass.style_tokens(merged or {}).get("font_sans")
    except Exception:  # noqa: BLE001
        font = None
    return font if isinstance(font, str) and font else "system-ui,sans-serif"


def icon_svg(merged=None, purpose: str = "any") -> str:
    """The Portal's icon in the [colors] palette. any: the rounded tile; maskable: full bleed, the mark inside the
    central 80% safe zone a launcher's mask never cuts; monochrome: the mark alone on transparency (an OS tints it)."""
    c = _palette(merged)
    bg, accent, fg = (c.get(k) if _HEX.fullmatch(str(c.get(k) or "")) else d for k, d in _ICON_ROLES)
    font = _html.escape(_font_sans(merged), quote=True)
    mark = (f'<path d="M48 372 q68 -86 136 0 t136 0 t144 0" stroke="{accent}" stroke-width="26" fill="none"'
            ' stroke-linecap="round"/>'
            f'<text x="256" y="250" font-family="{font}" font-size="208" font-weight="700" fill="{fg}"'
            ' text-anchor="middle">Mi</text>')
    head = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">'
    if purpose == "maskable":
        return head + f'<rect width="512" height="512" fill="{bg}"/><g transform="translate(51.2 51.2) scale(.8)">{mark}</g></svg>'
    if purpose == "monochrome":
        return head + mark.replace(accent, fg) + "</svg>"
    return head + f'<rect width="512" height="512" rx="104" fill="{bg}"/>{mark}</svg>'


_PORTAL_ICON = icon_svg()

# The same mark as icon_svg, drawn as a PNG (Pillow): the desktop launcher, the Gecko branding (mios-portal-tree
# derive_icons), the Windows .ico and the Xbox home tile all take a PNG, so the PNG has to be the SVG's twin in the
# same [colors] palette, never a hand-made file that a palette change leaves behind.
_WAVE = ((48, 372), (116, 286), (184, 372), (252, 458), (320, 372), (388, 286), (464, 372))  # M q t t of icon_svg
_SANS_BOLD = ("Inter-Bold.otf", "Inter-Bold.ttf", "Geist-Bold.otf", "Geist-Bold.ttf", "DejaVuSans-Bold.ttf",
              "LiberationSans-Bold.ttf", "NotoSans-Bold.ttf", "Cantarell-Bold.otf")


def _bold_font(size: int):
    from PIL import ImageFont
    try:
        import subprocess
        path = subprocess.run(["fc-match", "-f", "%{file}", "sans-serif:bold"], capture_output=True, text=True,
                              timeout=5).stdout.strip()
        if path:
            return ImageFont.truetype(path, size)
    except Exception:  # noqa: BLE001 -- no fontconfig: try the usual files by name
        pass
    for name in _SANS_BOLD:
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            continue
    return ImageFont.load_default(size)


def icon_png(merged=None, size: int = 512) -> bytes:
    """The "any" icon (icon_svg) as a size x size PNG in the [colors] palette, drawn 4x and scaled down."""
    c = _palette(merged)
    bg, accent, fg = (c.get(k) if _HEX.fullmatch(str(c.get(k) or "")) else d for k, d in _ICON_ROLES)
    return _icon_png(bg, accent, fg, int(size))


@functools.lru_cache(maxsize=16)
def _icon_png(bg: str, accent: str, fg: str, size: int) -> bytes:
    import io
    from PIL import Image, ImageDraw
    k = 4 * size / 512
    im = Image.new("RGBA", (4 * size, 4 * size), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((0, 0, 4 * size - 1, 4 * size - 1), radius=round(104 * k), fill=bg)
    pts = []
    for i in range(0, 6, 2):
        (x0, y0), (cx, cy), (x1, y1) = _WAVE[i], _WAVE[i + 1], _WAVE[i + 2]
        for n in range(33):
            t = n / 32
            pts.append((((1 - t) ** 2 * x0 + 2 * (1 - t) * t * cx + t * t * x1) * k,
                        ((1 - t) ** 2 * y0 + 2 * (1 - t) * t * cy + t * t * y1) * k))
    w = round(26 * k)
    d.line(pts, fill=accent, width=w, joint="curve")
    for x, y in (pts[0], pts[-1]):
        d.ellipse((x - w / 2, y - w / 2, x + w / 2, y + w / 2), fill=accent)
    d.text((256 * k, 250 * k), "Mi", font=_bold_font(round(208 * k)), fill=fg, anchor="ms")
    out = io.BytesIO()
    im.resize((size, size), Image.LANCZOS).save(out, "PNG", optimize=True)
    return out.getvalue()


def _read_portal_asset(name: str) -> bytes:
    """Read a baked portal asset (PNG icons) from /usr/share/mios/portal."""
    try:
        with open(os.path.join("/usr/share/mios/portal", name), "rb") as f:
            return f.read()
    except OSError:
        return b""

_PORTAL_ICON_192 = _read_portal_asset("icon-192.png")
_PORTAL_ICON_512 = _read_portal_asset("icon-512.png")


def _tbl(data, *path) -> dict:
    for key in path:
        data = data.get(key) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _words(value, limit: int) -> str:
    return " ".join(value.split())[:limit] if isinstance(value, str) else ""


def manifest(merged=None) -> dict:
    """The web app manifest from the SSOT: the name ([desktop.portal.gecko].name, else [portal.home].title), the short
    name ([portal.app].short_name, else the title), [portal.app].description, the theme and background colour
    ([colors].bg), the icons (PNG 192/512 and the SVG tile for "any", the full-bleed SVG for "maskable", the bare mark for
    "monochrome") and a shortcut per [portal.app].shortcuts id that [portal.home].nav lists (its label, #/<id>).
    display_override puts the Portal's own top bar in the title bar of a desktop install (window-controls-overlay)."""
    if merged is None:
        try:
            import mios_toml
            merged = mios_toml.load_vendor()
        except Exception:  # noqa: BLE001
            merged = {}
    home, app = _tbl(merged, "portal", "home"), _tbl(merged, "portal", "app")
    title = _words(home.get("title"), 40) or "MiOS"
    bg = _palette(merged).get("bg")
    nav = {n.get("id"): _words(n.get("label"), 40) for n in (home.get("nav") or []) if isinstance(n, dict)}
    png = [{"src": f"/portal/icon-{n}.png", "sizes": f"{n}x{n}", "type": "image/png"} for n in (192, 512)]
    shortcuts = [{"name": nav[i], "url": "/#/" + i, "icons": png[:1]}
                 for i in (app.get("shortcuts") or []) if isinstance(i, str) and nav.get(i)]
    out = {
        "id": "/", "name": _words(_tbl(merged, "desktop", "portal", "gecko").get("name"), 40) or title,
        "short_name": _words(app.get("short_name"), 24) or title[:24],
        "description": _words(app.get("description"), 200),
        "lang": "en", "dir": "ltr", "start_url": "/", "scope": "/",
        "display": "standalone", "display_override": ["window-controls-overlay", "standalone"],
        "orientation": "any", "categories": ["productivity", "utilities"],
        "launch_handler": {"client_mode": ["navigate-existing", "auto"]},
        "prefer_related_applications": False,
        "icons": [dict(i, purpose="any") for i in png] + [
            {"src": "/portal/icon.svg", "sizes": "any", "type": "image/svg+xml", "purpose": "any"},
            {"src": "/portal/icon-maskable.svg", "sizes": "any", "type": "image/svg+xml", "purpose": "maskable"},
            {"src": "/portal/icon-monochrome.svg", "sizes": "any", "type": "image/svg+xml", "purpose": "monochrome"}],
        "shortcuts": shortcuts,
    }
    if isinstance(bg, str) and _HEX.fullmatch(bg):
        out["background_color"] = out["theme_color"] = bg
    if not out["description"]:
        out.pop("description")
    return out


def manifest_json(merged=None) -> str:
    return json.dumps(manifest(merged))


_PORTAL_MANIFEST = manifest_json()


# Install the window geometry in the initial HTML. On a Home Screen cold
# launch WebKit can resolve percentages and dvh against a status-bar-short
# viewport before the deferred bundle runs. Sizing only a child cannot grow
# that root. Keep keyboard and safe-area offsets on the interactive content.
INSTALLED_WINDOW_HEAD = (
    '<style id="mios-installed-window">'
    '@media(display-mode:standalone),(display-mode:fullscreen){'
    'html:root:not([data-embed]),html:root:not([data-embed])>body{'
    'margin:0;box-sizing:border-box;height:100vh;min-height:100vh}'
    'html:root:not([data-embed]):not([data-mios-native-backdrop]){'
    'background:var(--mh-backdrop,var(--c-page,var(--bg,Canvas)))}'
    'html:root:not([data-embed]) #mh-root{min-height:100%}'
    'html:root:not([data-embed]) #mh-living-wallpaper{height:100vh}'
    'html:root[data-window-fit]:not([data-embed]):not([data-visual-fit]){--mh-viewport:100vh}'
    'html:root[data-window-fit]:not([data-embed]) body:not(.osk-docked) #view,'
    'html:root[data-window-fit]:not([data-embed]) .mh-over:not([style]){height:100vh;bottom:auto}'
    '}</style>'
)


def pwa_head(merged=None) -> str:
    """The installed-app tags of a Portal page without the home shell: the manifest, the icons (apple-touch-icon for
    iOS), the standalone and status bar tags, and theme-color per colour scheme ([colors].bg dark, .fg light)."""
    c = _palette(merged)
    colour = "".join(f'<meta name="theme-color" media="(prefers-color-scheme: {scheme})" content="{c[k]}">'
                     for scheme, k in (("dark", "bg"), ("light", "fg")) if _HEX.fullmatch(str(c.get(k) or "")))
    return ('<link rel="manifest" href="/portal/manifest.webmanifest">'
            '<link rel="icon" href="/portal/icon.svg" type="image/svg+xml">'
            '<link rel="icon" type="image/png" sizes="192x192" href="/portal/icon-192.png">'
            '<link rel="apple-touch-icon" sizes="192x192" href="/portal/icon-192.png">'
            '<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">'
            '<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
            '<meta name="apple-mobile-web-app-title" content="' + _html.escape(manifest(merged)["short_name"], quote=True) + '">'
            '<meta name="color-scheme" content="dark light">' + colour + INSTALLED_WINDOW_HEAD)


# What the service worker keeps: the app shell, nothing a sign-in shows. /portal/home.js is kept only when it is fetched
# with a session (it is code, no data); the offline page stands in for every page while the network is gone.
SW_SHELL = ("/portal/offline", "/portal/glass.css", "/portal/home.js", "/portal/osk.js", "/portal/icon.svg",
            "/portal/icon-192.png", "/portal/icon-512.png", "/portal/icon-maskable.svg",
            "/portal/icon-monochrome.svg", "/portal/manifest.webmanifest")
# Never answered, kept or replayed by it: signed-in data, the configuration, terminals, desktop streams, proxied apps and
# the API. A prefix: "/portal/home/" is every per-host feed, "/portal/desktop" the stream page and its picker.
SW_NEVER = ("/portal/home.json", "/portal/home/", "/portal/status", "/portal/stats", "/portal/swarm",
            "/portal/service", "/portal/config", "/portal/desktop", "/portal/proxy", "/portal/term", "/portal/search",
            "/v1/", "/api/")

_PORTAL_SW = (
    "var C='mios-portal-v26';\n"
    "var SHELL=" + json.dumps(list(SW_SHELL)) + ";\n"
    "var NEVER=" + json.dumps(list(SW_NEVER)) + ";\n"
    "function never(p){return NEVER.some(function(n){return p.indexOf(n)===0;});}\n"
    "function keep(c,u,r){if(r&&r.status===200&&!r.redirected&&r.type!=='opaqueredirect')return c.put(u,r);}\n"
    "self.addEventListener('install',function(e){self.skipWaiting();"
    "e.waitUntil(caches.open(C).then(function(c){return Promise.all(SHELL.map(function(u){"
    "return fetch(u,{credentials:'same-origin',cache:'no-store'}).then(function(r){return keep(c,u,r);})"
    ".catch(function(){});}));}).catch(function(){}));});\n"
    "self.addEventListener('activate',function(e){e.waitUntil("
    "caches.keys().then(function(ks){return Promise.all(ks.map(function(k){"
    "return k!==C&&/^mios-portal-v[0-9]+$/.test(k)?caches.delete(k):null;}));}).then(function(){"
    "return self.clients.claim();}));});\n"
    "// Navigations are ALWAYS network (never cached) so the portal HTML can never go stale in an installed PWA and a\n"
    "// lost phone keeps no copy of a page; without a network the offline page answers. Of the rest only the shell is\n"
    "// answered here (network first, its last copy offline); everything else, NEVER above first, goes straight out.\n"
    "self.addEventListener('fetch',function(e){var req=e.request;if(req.method!=='GET')return;"
    "var u=new URL(req.url);if(u.origin!==location.origin)return;"
    "if(u.pathname==='/portal/home/wallpaper')return;"
    "if(req.mode==='navigate'){"
    "e.respondWith(fetch(req).catch(function(){return caches.match('/portal/offline',{cacheName:C});}));return;}"
    "if(never(u.pathname)||SHELL.indexOf(u.pathname)<0)return;"
    "e.respondWith(fetch(req).then(function(r){if(r&&r.status===200&&!r.redirected){var cp=r.clone();"
    "caches.open(C).then(function(c){c.put(req,cp);});}return r;})"
    ".catch(function(){return caches.match(req,{cacheName:C});}));});\n")


def offline_html(merged=None) -> str:
    """The page the service worker shows for any page while the network is gone: the shared glass, a clear offline
    state, Try again, and a reload by itself when the connection comes back. Static: no host, no person, no data."""
    from mios_pipe.routing import portal_glass
    try:
        theme = portal_glass.theme_attr(merged or {})
    except Exception:  # noqa: BLE001
        theme = "dark"
    return ('<!DOCTYPE html>\n<html lang="en" data-theme="' + theme + '"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
            "<title>MiOS &middot; Offline</title>" + pwa_head(merged) + portal_glass.glass_head(merged)
            + "<style>" + PAGE_CSS + "</style></head><body class=\"mh-msg\">"
            '<main class="mios-glass" role="status" aria-live="polite">'
            '<div class="brand">Mi<b>OS</b></div><span class="mh-pill off">Offline</span>'
            "<h1>No connection to MiOS</h1>"
            "<p>This device cannot reach the Portal right now. Pages with live data need the connection, so none of "
            "them are kept here.</p>"
            '<div class="row"><button type="button" class="primary" id="again">Try again</button></div></main>'
            '<script>document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");'
            'document.getElementById("again").onclick=function(){location.reload();};'
            'addEventListener("online",function(){location.reload();});</script></body></html>')


# A Portal page without the home shell that says one thing (offline, a refusal, nothing to show) or offers a few big
# choices: one centred .mios-glass card, the sign-in card's type, controls and spacing; every value a token.
PAGE_CSS = (
    "*{box-sizing:border-box}html{background:var(--c-page)}"
    "body.mh-msg{margin:0;min-height:100vh;min-height:100dvh;display:flex;align-items:center;justify-content:center;"
    "color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);"
    "padding:calc(var(--mh-sp-9) + env(safe-area-inset-top)) calc(var(--mh-sp-9) + env(safe-area-inset-right)) "
    "calc(var(--mh-sp-9) + env(safe-area-inset-bottom)) calc(var(--mh-sp-9) + env(safe-area-inset-left));"
    "background:var(--mh-backdrop)}"
    ".mh-msg main{width:min(var(--mh-home-width),100%);padding:var(--mh-sp-11);display:flex;flex-direction:column;"
    "align-items:flex-start;gap:var(--mh-sp-5)}"
    ".mh-msg .brand{font-size:var(--mh-fs-brand);font-weight:700}.mh-msg .brand b{color:var(--accent)}"
    ".mh-msg h1{margin:0;font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));"
    "font-weight:600;line-height:var(--mh-line-height-tight)}"
    ".mh-msg p{margin:0;color:var(--mh-dim);max-width:var(--mh-prose)}"
    ".mh-msg .row{display:flex;flex-wrap:wrap;gap:var(--mh-sp-5);margin-top:var(--mh-sp-5)}"
    ".mh-msg :is(button,.btn){display:inline-flex;align-items:center;justify-content:center;min-height:var(--mh-touch);"
    "padding:0 var(--mh-sp-10);border-radius:var(--mh-pill);border:1px solid var(--mh-line);background:var(--mh-hover);"
    "color:var(--c-text);font:inherit;font-size:var(--mh-fs-md);font-weight:600;text-decoration:none;cursor:pointer}"
    ".mh-msg :is(button,.btn):hover{border-color:var(--c-link)}"
    ".mh-msg .primary{background:color-mix(in srgb,var(--accent) var(--mh-primary-mix),var(--fg));border-color:transparent;"
    "color:var(--bg)}"
    ".mh-msg .primary:hover{background:color-mix(in srgb,var(--accent) var(--mh-primary-hover-mix),var(--fg))}"
    ".mh-pill{display:inline-flex;align-items:center;gap:var(--mh-sp-3);font-size:var(--mh-fs-xs);padding:var(--mh-sp-1) "
    "var(--mh-sp-5);border-radius:var(--mh-pill);border:1px solid var(--mh-line);color:var(--mh-dim)}"
    ".mh-pill::before{content:\"\";width:var(--mh-dot);height:var(--mh-dot);border-radius:50%;background:currentColor}"
    ".mh-pill.off{color:var(--c-warn);border-color:color-mix(in srgb,var(--c-warn) var(--mh-down-mix),var(--mh-line))}"
    ".mh-pill.bad{color:var(--c-bad);border-color:color-mix(in srgb,var(--c-bad) var(--mh-down-mix),var(--mh-line))}"
    ":focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}"
    "@media (prefers-reduced-motion:no-preference){.mh-msg :is(button,.btn){transition:background-color var(--mh-motion),"
    "border-color var(--mh-motion)}}")

_PORTAL_LOGIN_HTML = r"""<!DOCTYPE html>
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
</body></html>"""

_IOSTEST_HTML = r"""<!DOCTYPE html><html lang="en"><head>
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
</body></html>"""

# The status & goals renderer (GET /portal/status.js) is Bun/TS now: usr/lib/mios/ts/portal/status.ts ->
# usr/share/mios/portal/status.js, read by portal_status.STATUS_JS.
