# AI-hint: The Portal as a phone app: the web app manifest from [portal.app] and [colors], and GET /portal/desktop, a signed-in page drawing one Guacamole stream (through the Portal proxy) over the whole screen at screen x devicePixelRatio, capped, following rotation.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/test_mios_portal_app.py, /usr/share/mios/mios.toml [portal.app] [guacamole] [ports] [colors], /usr/share/doc/mios/guides/phone-full-screen.md
# AI-functions: app_config, manifest_json, stream_src, desktop_html, portal_desktop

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
            "max_width": _limit(a.get("stream_max_width_px")), "max_height": _limit(a.get("stream_max_height_px"))}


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
    if not isinstance(cid, str) or not _CID.fullmatch(cid) or type(port) is not int or not 0 < port < 65536:
        return None
    path = path.rstrip("/") if isinstance(path, str) and _PATH.fullmatch(path.rstrip("/")) else ""
    return f"/portal/proxy/{port}{path}/#/client/{quote(cid, safe='')}"


# The size the frame asks for (kept free of the DOM so a test runs it): w, h in CSS px, dpr = devicePixelRatio,
# maxW/maxH in device px (0 = no limit). The frame is drawn at width x height CSS px and stretched by sx, sy to the screen.
_FIT_JS = """function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var width=Math.max(1,Math.floor(w*s)),height=Math.max(1,Math.floor(h*s));
  return {width:width,height:height,sx:w/width,sy:h/height,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}"""


def desktop_html(src: str, cfg: Json, palette: Json, title: str) -> str:
    """The full-screen page: edge to edge (viewport-fit=cover, black-translucent status bar, the manifest), the
    stream in a frame the size of the screen, and the one control kept inside the safe area so it stays tappable."""
    bg = palette.get("bg") if _COLOR.fullmatch(str(palette.get("bg") or "")) else ""
    fg = palette.get("fg") if _COLOR.fullmatch(str(palette.get("fg") or "")) else ""
    vars_ = "".join(f"--{k}:{v};" for k, v in (("bg", bg), ("fg", fg)) if v)
    color = f'<meta name="theme-color" content="{cfg["theme_color"]}">' if cfg["theme_color"] else ""
    t = html.escape(title)
    data = json.dumps({"src": src, "maxW": cfg["max_width"], "maxH": cfg["max_height"]}).replace("<", "\\u003c")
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
            "#bar{position:fixed;z-index:2;display:flex;gap:6px;top:calc(env(safe-area-inset-top) + 6px);left:calc(env(safe-area-inset-left) + 6px);"
            "opacity:.9;transition:opacity .6s}#bar.dim{opacity:.3}"
            "#bar a,#bar button{all:unset;cursor:pointer;min-width:36px;height:36px;padding:0 10px;border-radius:18px;box-sizing:border-box;"
            "display:flex;align-items:center;justify-content:center;background:color-mix(in srgb,var(--bg,#000) 70%,transparent);"
            "color:var(--fg,#fff);-webkit-backdrop-filter:blur(8px);backdrop-filter:blur(8px)}"
            "#bar [hidden]{display:none}"
            "</style></head><body>"
            f'<iframe id="stream" title="{t}" allow="clipboard-read; clipboard-write; fullscreen; keyboard-map" allowfullscreen></iframe>'
            '<div id="bar"><a href="/#/desktops" aria-label="Back to Remote desktops">&#8249; Back</a>'
            '<button type="button" id="full" hidden>Full screen</button></div>'
            f'<script type="application/json" id="cfg">{data}</script>'
            "<script>(function(){\"use strict\";\n" + _FIT_JS + """
var cfg=JSON.parse(document.getElementById("cfg").textContent),f=document.getElementById("stream"),bar=document.getElementById("bar"),
    full=document.getElementById("full"),root=document.documentElement,raf=0,last="";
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
var timer=0;function wake(){bar.classList.remove("dim");clearTimeout(timer);timer=setTimeout(function(){bar.classList.add("dim");},3000);}
bar.addEventListener("pointerdown",wake);wake();
// A browser tab on Android can still hide its bars; the installed app and the iPhone Home Screen app already have none.
var installed=window.matchMedia("(display-mode: fullscreen), (display-mode: standalone)").matches||navigator.standalone;
if(!installed&&document.fullscreenEnabled&&root.requestFullscreen){full.hidden=false;
  full.addEventListener("click",function(){root.requestFullscreen({navigationUI:"hide"}).catch(function(){});});
  document.addEventListener("fullscreenchange",function(){full.hidden=!!document.fullscreenElement;later();});}
f.addEventListener("load",function(){try{f.contentWindow.focus();}catch(e){}});
})();</script></body></html>""")


app_router = APIRouter()


@app_router.get("/portal/desktop")
async def portal_desktop(request: Request, c: str = "") -> Response:
    """One browser stream over the whole screen. Needs the Portal sign-in like every other Portal page."""
    import mios_toml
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
    return HTMLResponse(desktop_html(src, cfg, mios_toml.colors(merged), cfg["short_name"] + " desktop"),
                        headers={"Cache-Control": "no-store", "Content-Security-Policy": "frame-ancestors 'self'"})
