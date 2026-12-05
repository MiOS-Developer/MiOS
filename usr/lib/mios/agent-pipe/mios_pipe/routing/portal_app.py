# AI-hint: The Portal as a phone app: the web app manifest from [portal.app] and [colors], and GET /portal/desktop, a signed-in page drawing one Guacamole stream (through the Portal proxy) over the whole screen at screen x devicePixelRatio, capped, following rotation; the Portal signs the owner in to Guacamole (no second login), and the page adds a small hidden toolbar: keyboard, touchpad or direct touch, files, reconnect, full screen, and a microphone light while the remote app records.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/test_mios_portal_app.py, /usr/share/mios/mios.toml [portal.app] [guacamole] [ports] [colors], /usr/share/doc/mios/guides/phone-full-screen.md
# AI-functions: app_config, manifest_json, stream_src, session_of, guacamole_token, desktop_html, portal_desktop

from __future__ import annotations

import html
import json
import re
from typing import Any, Optional
from urllib.parse import quote

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, RedirectResponse, Response

Json = dict[str, Any]

_DISPLAYS = ("fullscreen", "standalone")
_ORIENTATIONS = ("any", "portrait", "landscape")
_COLOR = re.compile(r"#[0-9A-Fa-f]{6}(?:[0-9A-Fa-f]{2})?|#[0-9A-Fa-f]{3}")
# A Guacamole client id: base64 of "<id>\0c\0<data source>". The query string arrives decoded, so its '+', '/' and '='
# are plain here; the frame's address encodes them again.
_CID = re.compile(r"[A-Za-z0-9+/]{1,510}={0,2}")
_PATH = re.compile(r"(/[A-Za-z0-9._~-]+)+")


def _table(data: Any, *path: str) -> Json:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _text(value: Any, limit: int = 80) -> str:
    return re.sub(r"[<>&\"\x00-\x1f]", "", value)[:limit] if isinstance(value, str) else ""


def _color(palette: Json, key: Any) -> str:
    """A [colors] key's value; an unknown key is the palette's background."""
    c = str(palette.get(_text(key)) or palette.get("bg") or "")
    return c if _COLOR.fullmatch(c) else ""


def _limit(value: Any) -> int:
    return value if type(value) is int and value > 0 else 0


_TOUCH_MODES = ("touchpad", "direct")


def app_config(merged: Json) -> Json:
    """[portal.app] checked: a missing or unknown value falls back to what never hides anything (standalone, any
    orientation, no limit) and the colours to the [colors] palette's background."""
    import mios_toml
    a = _table(merged, "portal", "app")
    palette = mios_toml.colors(merged)
    title = _text(_table(merged, "portal", "home").get("title")) or "MiOS"
    return {"name": _text(a.get("name")) or title, "short_name": _text(a.get("short_name"), 24) or title[:24],
            "display": a.get("display") if a.get("display") in _DISPLAYS else "standalone",
            "orientation": a.get("orientation") if a.get("orientation") in _ORIENTATIONS else "any",
            "theme_color": _color(palette, a.get("theme_color")), "background_color": _color(palette, a.get("background_color")),
            "max_width": _limit(a.get("stream_max_width_px")), "max_height": _limit(a.get("stream_max_height_px")),
            "toolbar_hide_ms": _limit(a.get("toolbar_hide_ms")) or 3000,
            "touch_mode": a.get("touch_mode") if a.get("touch_mode") in _TOUCH_MODES else "touchpad",
            "reconnect_s": _limit(a.get("reconnect_s")),
            "sign_in_timeout_s": _limit(a.get("guacamole_sign_in_timeout_s")) or 5,
            "owner_only": [x for x in (a.get("owner_only_sessions") or []) if isinstance(x, str)] if isinstance(a.get("owner_only_sessions"), list) else []}


def manifest_json(merged: Json) -> str:
    """The web app manifest: what Android's "Install app" and the iPhone's "Add to Home Screen" install."""
    a = app_config(merged)
    doc: Json = {"id": "/", "name": a["name"], "short_name": a["short_name"], "start_url": "/", "scope": "/",
                 "display": a["display"], "orientation": a["orientation"], "description": "MiOS service portal",
                 "icons": [
                     {"src": "/portal/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any"},
                     {"src": "/portal/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any"},
                     {"src": "/portal/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"},
                     {"src": "/portal/icon.svg", "sizes": "any", "type": "image/svg+xml"},
                 ]}
    if a["display"] == "fullscreen":
        doc["display_override"] = ["fullscreen", "standalone"]
    for key in ("theme_color", "background_color"):
        if a[key]:
            doc[key] = a[key]
    return json.dumps(doc, separators=(",", ":"))


def stream_src(merged: Json, cid: str) -> Optional[str]:
    """Where the page's frame opens connection `cid`: this machine's Guacamole through the Portal's proxy, so the
    stream is the Portal's own address, behind its sign-in. None for a malformed id or no [ports].guacamole_web."""
    port = _table(merged, "ports").get("guacamole_web")
    path = _table(merged, "guacamole").get("url_path")
    proxy = _table(merged, "guacamole").get("portal_proxy")
    proxy = proxy if isinstance(proxy, str) and _PATH.fullmatch(proxy) else "/portal/proxy"
    if not isinstance(cid, str) or not _CID.fullmatch(cid) or type(port) is not int or not 0 < port < 65536:
        return None
    path = path.rstrip("/") if isinstance(path, str) and _PATH.fullmatch(path.rstrip("/")) else ""
    return f"{proxy}/{port}{path}/#/client/{quote(cid, safe='')}"


def session_of(cid: str) -> str:
    """The session type of a Guacamole client id ("<session>@<host>" in base64 of "<id>\\0c\\0<data source>"), "" when
    it is no such id."""
    import base64
    import binascii
    try:
        raw = base64.b64decode(cid + "=" * (-len(cid) % 4), validate=True).decode("utf-8")
    except (binascii.Error, UnicodeDecodeError, ValueError):
        return ""
    name, _, kind = raw.partition("\0")
    return name.partition("@")[0] if kind.startswith("c\0") and "@" in name else ""


async def guacamole_token(merged: Json, user: str, password: str, timeout: float) -> str:
    """Sign in to this machine's Guacamole as the owner, the way its own login page does (POST <url_path>/api/tokens on
    [network].loopback:[ports].guacamole_web), with the login the Portal itself has from mios-credential: the same
    password and the SSOT username Guacamole's file login takes. Only the token goes to the browser; "" when Guacamole
    does not take it (no login rendered yet, another password) or does not answer."""
    import httpx
    port = _table(merged, "ports").get("guacamole_web")
    path = _table(merged, "guacamole").get("url_path")
    loop = _table(merged, "network").get("loopback")
    if not (user and password) or type(port) is not int or not isinstance(path, str) or not _PATH.fullmatch(path.rstrip("/")):
        return ""
    if not isinstance(loop, str) or not re.fullmatch(r"127\.[0-9.]+|::1|localhost", loop):
        return ""
    host = f"[{loop}]" if ":" in loop else loop
    try:
        async with httpx.AsyncClient(timeout=timeout, follow_redirects=False) as client:
            r = await client.post(f"http://{host}:{port}{path.rstrip('/')}/api/tokens",
                                  data={"username": user, "password": password})
        token = r.json().get("authToken") if r.status_code == 200 else ""
    except (httpx.HTTPError, ValueError, AttributeError):
        return ""
    return token if isinstance(token, str) and re.fullmatch(r"[A-Za-z0-9_-]{16,256}", token) else ""


# The size the frame asks for (kept free of the DOM so a test runs it): w, h in CSS px, dpr = devicePixelRatio,
# maxW/maxH in device px (0 = no limit). The frame is drawn at width x height CSS px and stretched by sx, sy to the screen.
_FIT_JS = """function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var width=Math.max(1,Math.floor(w*s)),height=Math.max(1,Math.floor(h*s));
  return {width:width,height:height,sx:w/width,sy:h/height,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}"""


# The page's controls, kept free of the DOM where they can be (a test runs them under node).
# keysyms: what Guacamole sends for a typed character: Latin-1 as itself, any other code point as 0x01000000 + it.
_KEYS_JS = """function keysymOf(ch){
  var c=ch.codePointAt(0);
  if(ch==="\\n"||ch==="\\r")return 0xFF0D;
  if(ch==="\\t")return 0xFF09;
  if(c>=0x20&&c<=0x7E||c>=0xA0&&c<=0xFF)return c;
  return 0x01000000|c;
}
function nextMode(mode){return mode==="direct"?"touchpad":"direct";}"""

# Guacamole's client inside the frame (same origin: the Portal's proxy): the ManagedClient behind its view, found
# through AngularJS scopes, so a button here can type, switch the mouse mode, open its menu or upload a file.
_GUAC_JS = """function findGuac(w){
  try{var ng=w.angular;if(!ng)return null;
    var els=w.document.querySelectorAll("guac-client,.client-view,.client-main,.main,body");
    for(var i=0;i<els.length;i++){var s=ng.element(els[i]).scope();
      for(var d=0;s&&d<12;d++,s=s.$parent){var c=s.client;
        if(c&&c.client&&typeof c.client.sendKeyEvent==="function")return {managed:c,scope:s,ng:ng,doc:w.document};}}
  }catch(e){}
  return null;
}"""


def desktop_html(src: str, cfg: Json, palette: Json, title: str, signed_in: bool = False) -> str:
    """The full-screen page: edge to edge (viewport-fit=cover, black-translucent status bar, the manifest), the
    stream in a frame the size of the screen, and a small toolbar inside the safe area that hides itself to a handle."""
    bg = palette.get("bg") if _COLOR.fullmatch(str(palette.get("bg") or "")) else ""
    fg = palette.get("fg") if _COLOR.fullmatch(str(palette.get("fg") or "")) else ""
    vars_ = "".join(f"--{k}:{v};" for k, v in (("bg", bg), ("fg", fg)) if v)
    color = f'<meta name="theme-color" content="{cfg["theme_color"]}">' if cfg["theme_color"] else ""
    t = html.escape(title)
    data = json.dumps({"src": src, "maxW": cfg["max_width"], "maxH": cfg["max_height"],
                       "hideMs": cfg.get("toolbar_hide_ms", 3000), "mode": cfg.get("touch_mode", "touchpad"),
                       "reconnectS": cfg.get("reconnect_s", 0), "signedIn": bool(signed_in)}).replace("<", "\\u003c")
    return ('<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-visual">'
            f"<title>{t}</title>"
            '<link rel="manifest" href="/portal/manifest.webmanifest">' + color +
            '<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">'
            '<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
            '<link rel="icon" href="/portal/icon.svg"><link rel="apple-touch-icon" href="/portal/icon-192.png">'
            "<style>"
            f":root{{{vars_}color-scheme:dark}}"
            "html,body{margin:0;height:100%;overflow:hidden;overscroll-behavior:none;background:var(--bg,#000);color:var(--fg,#fff);"
            "font:14px/1.4 -apple-system,system-ui,sans-serif;-webkit-text-size-adjust:100%}"
            "#stream{position:fixed;left:0;top:0;width:100vw;height:100vh;border:0;display:block;transform-origin:0 0;background:var(--bg,#000)}"
            "#bar{position:fixed;z-index:2;display:flex;flex-wrap:wrap;gap:6px;max-width:calc(100vw - 24px);"
            "top:calc(env(safe-area-inset-top) + 6px);left:calc(env(safe-area-inset-left) + 6px);transition:opacity .4s}"
            "#bar.hide>:not(#handle){display:none}#bar.hide #handle{opacity:.35}"
            "#bar a,#bar button{all:unset;cursor:pointer;min-width:36px;height:36px;padding:0 10px;border-radius:18px;box-sizing:border-box;"
            "display:flex;align-items:center;justify-content:center;background:color-mix(in srgb,var(--bg,#000) 70%,transparent);"
            "color:var(--fg,#fff);-webkit-backdrop-filter:blur(8px);backdrop-filter:blur(8px)}"
            "#bar [hidden]{display:none}#bar [aria-pressed=true]{outline:2px solid currentColor}"
            "#mic{color:#f55}"
            "#kbd{position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;border:0;padding:0;font-size:16px}"
            "#files{display:none}"
            "</style></head><body>"
            f'<iframe id="stream" title="{t}" allow="clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay" allowfullscreen></iframe>'
            '<div id="bar"><button type="button" id="handle" aria-label="Show the toolbar" aria-expanded="true">&#8943;</button>'
            '<a href="/#/desktops" aria-label="Back to Remote desktops">&#8249; Back</a>'
            '<button type="button" id="keys" aria-label="Keyboard">Keyboard</button>'
            '<button type="button" id="mode" aria-label="Touch mode"></button>'
            '<button type="button" id="filesbtn" aria-label="Upload files">Files</button>'
            '<button type="button" id="menu" aria-label="Guacamole menu: clipboard, files to download, input">Menu</button>'
            '<button type="button" id="again" aria-label="Reconnect">Reconnect</button>'
            '<button type="button" id="full" hidden>Full screen</button>'
            '<span id="mic" hidden role="status">&#9679; Microphone</span></div>'
            '<textarea id="kbd" autocapitalize="off" autocomplete="off" autocorrect="off" spellcheck="false" aria-label="Type into the desktop"></textarea>'
            '<input type="file" id="files" multiple>'
            f'<script type="application/json" id="cfg">{data}</script>'
            "<script>(function(){\"use strict\";\n" + _FIT_JS + "\n" + _KEYS_JS + "\n" + _GUAC_JS + """
var cfg=JSON.parse(document.getElementById("cfg").textContent),f=document.getElementById("stream"),bar=document.getElementById("bar"),
    full=document.getElementById("full"),root=document.documentElement,raf=0,last="",$=function(id){return document.getElementById(id);};
function store(k,v){try{if(v===undefined)return localStorage.getItem(k);localStorage.setItem(k,v);}catch(e){return null;}}
// The layout viewport: the on-screen keyboard does not shrink it (interactive-widget=resizes-visual), so typing never resizes the desktop.
function size(){raf=0;var w=root.clientWidth||window.innerWidth,h=root.clientHeight||window.innerHeight,
    r=fit(w,h,window.devicePixelRatio||1,cfg.maxW,cfg.maxH),key=w+"x"+h+"@"+r.width+"x"+r.height;
  if(key===last)return;last=key;
  f.style.width=r.width+"px";f.style.height=r.height+"px";
  f.style.transform=(r.sx===1&&r.sy===1)?"":"scale("+r.sx+","+r.sy+")";
  f.setAttribute("data-pixels",r.pixels.join("x"));}
function later(){if(!raf)raf=requestAnimationFrame(size);}
window.addEventListener("resize",later);window.addEventListener("orientationchange",function(){setTimeout(later,250);});
if(screen.orientation&&screen.orientation.addEventListener)screen.orientation.addEventListener("change",later);
size();f.src=cfg.src;
// The toolbar folds to its handle after hideMs without a touch; the handle opens it again.
var timer=0;function wake(){bar.classList.remove("hide");$("handle").setAttribute("aria-expanded","true");clearTimeout(timer);
  timer=setTimeout(function(){bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");},cfg.hideMs);}
bar.addEventListener("pointerdown",wake);$("handle").addEventListener("click",wake);wake();
function guac(){return findGuac(f.contentWindow);}
function apply(g){try{g.scope.$applyAsync();}catch(e){}}
// Touchpad: the finger moves the pointer, tap clicks, two fingers scroll, pinch zooms. Direct: the finger is the pointer,
// press and hold is the right click. Both are Guacamole's own touch handling; the choice is kept on this device.
var mode=store("mios.desktop.mode")||cfg.mode;
function showMode(){$("mode").textContent=mode==="direct"?"Direct touch":"Touchpad";
  var g=guac();if(g&&g.managed.clientProperties){g.managed.clientProperties.emulateAbsoluteMouse=(mode==="direct");apply(g);}}
$("mode").addEventListener("click",function(){mode=nextMode(mode);store("mios.desktop.mode",mode);showMode();});
// The phone's own keyboard: a hidden field takes the typing and every character goes to the desktop as its keysym.
var kbd=$("kbd");
$("keys").addEventListener("click",function(){var on=document.activeElement!==kbd;$("keys").setAttribute("aria-pressed",String(on));
  if(on){kbd.value="";kbd.focus();}else kbd.blur();});
function send(k){var g=guac();if(!g)return;g.managed.client.sendKeyEvent(1,k);g.managed.client.sendKeyEvent(0,k);}
kbd.addEventListener("beforeinput",function(e){
  if(e.inputType==="deleteContentBackward"){send(0xFF08);e.preventDefault();return;}
  if(e.inputType==="insertLineBreak"||e.inputType==="insertParagraph"){send(0xFF0D);e.preventDefault();return;}
  if(typeof e.data==="string"&&e.data){Array.from(e.data).forEach(function(c){send(keysymOf(c));});e.preventDefault();}});
kbd.addEventListener("blur",function(){$("keys").setAttribute("aria-pressed","false");});
// Files go to the folder the connection shares (its drive or SFTP: the person's own home); Menu opens Guacamole's
// menu, where that folder's files are downloaded and the clipboard and input method are.
$("filesbtn").addEventListener("click",function(){$("files").click();});
$("files").addEventListener("change",function(){var g=guac(),list=Array.from($("files").files||[]);
  if(!g||!list.length)return;
  try{var MC=g.ng.element(g.doc.body).injector().get("ManagedClient");list.forEach(function(file){MC.uploadFile(g.managed,file);});apply(g);}catch(e){}
  $("files").value="";});
$("menu").addEventListener("click",function(){var g=guac();if(!g)return;
  for(var s=g.scope,d=0;s&&d<12;d++,s=s.$parent){if(s.menu&&typeof s.menu==="object"){s.menu.shown=!s.menu.shown;apply(g);return;}}});
// Reconnect: a fresh page asks for a fresh sign-in; it happens by itself when the network returns or the app comes back
// and the connection has ended.
function again(){location.reload();}
$("again").addEventListener("click",again);
function ended(){var g=guac(),st=g&&g.managed.clientState&&g.managed.clientState.connectionState;
  return st==="DISCONNECTED"||st==="CLIENT_ERROR"||st==="TUNNEL_ERROR";}
window.addEventListener("online",function(){if(ended())again();});
document.addEventListener("visibilitychange",function(){if(document.visibilityState==="visible"&&ended())again();});
if(cfg.reconnectS>0)setInterval(function(){if(document.visibilityState==="visible"&&navigator.onLine!==false&&ended())again();},cfg.reconnectS*1000);
// The microphone light: on while the remote app records (Guacamole opens the microphone only then), off when it stops.
var live=0;function light(){$("mic").hidden=live<=0;}
function watchMic(w){try{var md=w.navigator.mediaDevices;if(!md||md.__mios)return;var gum=md.getUserMedia.bind(md);md.__mios=1;
  md.getUserMedia=function(c){return gum(c).then(function(st){st.getAudioTracks().forEach(function(tr){live++;light();
    tr.addEventListener("ended",function(){live--;light();});var stop=tr.stop.bind(tr);tr.stop=function(){if(tr.readyState!=="ended"){live--;light();}stop();};});return st;});};}catch(e){}}
// A browser tab on Android can still hide its bars; the installed app and the iPhone Home Screen app already have none.
var installed=window.matchMedia("(display-mode: fullscreen), (display-mode: standalone)").matches||navigator.standalone;
if(!installed&&document.fullscreenEnabled&&root.requestFullscreen){full.hidden=false;
  full.addEventListener("click",function(){root.requestFullscreen({navigationUI:"hide"}).catch(function(){});});
  document.addEventListener("fullscreenchange",function(){full.hidden=!!document.fullscreenElement;later();});}
f.addEventListener("load",function(){watchMic(f.contentWindow);try{f.contentWindow.focus();}catch(e){}
  var n=0,t=setInterval(function(){if(guac()||++n>40){clearInterval(t);showMode();}},250);});
showMode();
})();</script></body></html>""")


NOT_FOR_YOU = ("This browser desktop opens for the owner only: Guacamole has one login here, the owner's, and the "
               "screen of the machine is the owner's alone. Your own desktop opens with an RDP app from Remote desktops.")


async def _person(request: Request) -> int:
    """Whose sign-in this request carries (portal_settings.whose): the owner's uid, another person's, or 0."""
    from mios_pipe.routing import portal_settings
    return await portal_settings.whose(request)


app_router = APIRouter()


@app_router.get("/portal/desktop")
async def portal_desktop(request: Request, c: str = "") -> Response:
    """One browser stream over the whole screen. Needs the Portal sign-in like every other Portal page; the Portal then
    signs the owner in to Guacamole, so the stream opens without a second login."""
    import mios_toml
    from mios_callers import OWNER_UID
    from mios_pipe.routing import portal as _portal, portal_home
    if not _portal._portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    # Another site may link here, but not open a connection by itself: one may disconnect the person at the machine,
    # which the Remote desktops page asks about first. Typed, bookmarked or from the Home Screen is "none".
    if request.headers.get("sec-fetch-site", "none") not in ("none", "same-origin"):
        return RedirectResponse("/#/desktops", status_code=303)
    merged = portal_home._merged()
    src = stream_src(merged, c)
    if src is None:
        return HTMLResponse("<!DOCTYPE html><title>MiOS</title><p>This remote desktop has no browser stream here. "
                            '<a href="/#/desktops">Remote desktops</a></p>', status_code=404,
                            headers={"Cache-Control": "no-store"})
    cfg = app_config(merged)
    if await _person(request) != OWNER_UID:
        return HTMLResponse(f'<!DOCTYPE html><title>MiOS</title><p>{html.escape(NOT_FOR_YOU)} '
                            '<a href="/#/desktops">Remote desktops</a></p>', status_code=403,
                            headers={"Cache-Control": "no-store"})
    token = await guacamole_token(merged, _portal.PORTAL_USER, _portal.PORTAL_PASSWORD, cfg["sign_in_timeout_s"])
    if token:
        src += "?token=" + token
    return HTMLResponse(desktop_html(src, cfg, mios_toml.colors(merged), cfg["short_name"] + " desktop", signed_in=bool(token)),
                        headers={"Cache-Control": "no-store", "Content-Security-Policy": "frame-ancestors 'self'",
                                 "Referrer-Policy": "no-referrer"})
