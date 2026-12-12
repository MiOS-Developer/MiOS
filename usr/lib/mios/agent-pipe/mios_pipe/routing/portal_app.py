# AI-hint: GET /portal/desktop?c=<Guacamole client id>: the Portal's full-screen phone desktop. A signed-in page draws this machine's Guacamole stream (through the Portal proxy, same origin) edge to edge, uniformly fitted and centred at screen x devicePixelRatio (capped), re-fitted on rotation and pixel-ratio changes and kept still under the soft keyboard; the Portal signs the owner in to Guacamole (no second login), for the owner's own sign-in only (every other account is refused, fail closed); a small hidden toolbar (back, keyboard, touchpad/direct touch, files, menu, reconnect, full screen, microphone light); and a readable status with Retry when sign-in, the tunnel or the first picture fails instead of a blank page; the status, the toolbar and the gateway's picker are drawn on the shared Portal glass (portal_glass.glass_head: [theme.portal_style] sizes, the desktop's hyprglass glass).
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/test_mios_portal_app.py, /usr/share/mios/mios.toml [portal.app] [guacamole] [ports] [network] [colors], /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py
# AI-functions: app_config, stream_src, guacamole_token, desktop_html, picker_rows, picker_html, owner_signed_in, portal_desktop

from __future__ import annotations

import base64
import html
import json
import re
from typing import Any, Optional
from urllib.parse import quote

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, RedirectResponse, Response

Json = dict[str, Any]

_COLOR = re.compile(r"#[0-9A-Fa-f]{6}(?:[0-9A-Fa-f]{2})?|#[0-9A-Fa-f]{3}")
# A Guacamole client id: base64 of "<id>\0c\0<data source>". The query string arrives decoded, so its '+', '/' and '='
# are plain here; the frame's address encodes them again.
_CID = re.compile(r"[A-Za-z0-9+/]{1,510}={0,2}")
_PATH = re.compile(r"(/[A-Za-z0-9._~-]+)+")
_TOUCH_MODES = ("touchpad", "direct")


def _table(data: Any, *path: str) -> Json:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _text(value: Any, limit: int = 80) -> str:
    return re.sub(r"[<>&\"\x00-\x1f]", "", value)[:limit] if isinstance(value, str) else ""


def _limit(value: Any) -> int:
    return value if type(value) is int and value > 0 else 0


def app_config(merged: Json) -> Json:
    """[portal.app], checked: a missing or unknown value falls back to what never hides anything (no stream limit,
    touchpad) and to fixed, short waits for the sign-in and the first picture."""
    a = _table(merged, "portal", "app")
    title = _text(_table(merged, "portal", "home").get("title")) or "MiOS"
    return {
        "short_name": _text(a.get("short_name"), 24) or title[:24],
        "max_width": _limit(a.get("stream_max_width_px")),
        "max_height": _limit(a.get("stream_max_height_px")),
        "toolbar_hide_ms": _limit(a.get("toolbar_hide_ms")) or 3000,
        "touch_mode": a.get("touch_mode") if a.get("touch_mode") in _TOUCH_MODES else "touchpad",
        "reconnect_s": _limit(a.get("reconnect_s")),
        "sign_in_timeout_s": _limit(a.get("guacamole_sign_in_timeout_s")) or 5,
        "first_frame_s": _limit(a.get("first_frame_s")) or 20,
    }


def stream_src(merged: Json, cid: str) -> Optional[str]:
    """Where the page's frame opens connection `cid`: this machine's Guacamole through the Portal's proxy, so the
    stream is the Portal's own address, behind its sign-in. None for a malformed id or no [ports].guacamole_web."""
    port = _table(merged, "ports").get("guacamole_web")
    path = _table(merged, "guacamole").get("url_path")
    proxy = _table(merged, "guacamole").get("portal_proxy")
    proxy = proxy if isinstance(proxy, str) and _PATH.fullmatch(proxy) else "/portal/proxy"
    if (
        not isinstance(cid, str)
        or not _CID.fullmatch(cid)
        or type(port) is not int
        or not 0 < port < 65536
    ):
        return None
    path = path.rstrip("/") if isinstance(path, str) and _PATH.fullmatch(path.rstrip("/")) else ""
    return f"{proxy}/{port}{path}/#/client/{quote(cid, safe='')}"


async def guacamole_token(merged: Json, user: str, password: str, timeout: float) -> str:
    """Sign in to this machine's Guacamole as the owner, the way its own login page does (POST <url_path>/api/tokens on
    [network].loopback:[ports].guacamole_web), with the login the Portal itself has. Only the token goes to the browser;
    "" when Guacamole does not take it or does not answer (the page then says so instead of showing Guacamole's login)."""
    import httpx

    port = _table(merged, "ports").get("guacamole_web")
    path = _table(merged, "guacamole").get("url_path")
    loop = _table(merged, "network").get("loopback")
    if (
        not (user and password)
        or type(port) is not int
        or not isinstance(path, str)
        or not _PATH.fullmatch(path.rstrip("/"))
    ):
        return ""
    if not isinstance(loop, str) or not re.fullmatch(r"127\.[0-9.]+|::1|localhost", loop):
        return ""
    host = f"[{loop}]" if ":" in loop else loop
    try:
        async with httpx.AsyncClient(timeout=timeout, follow_redirects=False) as client:
            r = await client.post(
                f"http://{host}:{port}{path.rstrip('/')}/api/tokens",
                data={"username": user, "password": password},
            )
        token = r.json().get("authToken") if r.status_code == 200 else ""
    except (httpx.HTTPError, ValueError, AttributeError):
        return ""
    return token if isinstance(token, str) and re.fullmatch(r"[A-Za-z0-9_-]{16,256}", token) else ""


# Pure functions of the page (no DOM), so test_mios_portal_app.py runs them under node.
# fit: the frame's CSS size for a w x h CSS px canvas at dpr, capped to maxW x maxH device px (0 = no limit), then
# scaled UNIFORMLY back up and centred: never stretched, whatever the rotation.
_FIT_JS = """function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var width=Math.max(1,Math.floor(w*s)),height=Math.max(1,Math.floor(h*s)),scale=Math.min(w/width,h/height);
  return {width:width,height:height,scale:scale,left:(w-width*scale)/2,top:(h-height*scale)/2,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}
function canvasSize(cw,ch,iw,ih,vv,lastW,lastH){
  var w=cw||iw,h=ch||ih;
  if(vv&&vv.scale===1){if(vv.width>0)w=Math.min(w,Math.floor(vv.width));if(vv.height>0)h=Math.min(h,Math.floor(vv.height));}
  else if(vv&&vv.scale>0&&lastW>0&&lastH>0){w=lastW;h=lastH;}
  return {w:w,h:h};
}"""

# keysyms: what Guacamole sends for a typed character: Latin-1 as itself, any other code point as 0x01000000 + it.
_KEYS_JS = """function keysymOf(ch){
  var c=ch.codePointAt(0);
  if(ch==="\\n"||ch==="\\r")return 0xFF0D;
  if(ch==="\\t")return 0xFF09;
  if(c>=0x20&&c<=0x7E||c>=0xA0&&c<=0xFF)return c;
  return 0x01000000|c;
}
function nextMode(mode){return mode==="direct"?"touchpad":"direct";}"""

# stageOf: which stage the stream is at, and what to tell the person when it fails, from what the page can see:
# loaded (the frame's page arrived), login (Guacamole shows its own login form), found (its client is there),
# state (its connection state), drawn (its display has a picture), ms (since the frame was asked for), limit (ms).
_STAGE_JS = """function stageOf(s){
  var bad={CLIENT_ERROR:"The desktop refused the connection.",TUNNEL_ERROR:"The connection to the desktop was lost.",DISCONNECTED:"The desktop disconnected."};
  if(s.found&&bad[s.state])return {stage:"tunnel",fail:true,text:bad[s.state]};
  if(s.found&&s.drawn)return {stage:"ok",fail:false,text:""};
  if(s.login)return {stage:"sign-in",fail:true,text:"The Portal could not sign you in to the desktop stream."};
  if(s.ms<s.limit)return {stage:!s.loaded?"page":!s.found?"client":"first-frame",fail:false,text:""};
  if(!s.loaded)return {stage:"page",fail:true,text:"The desktop stream did not load."};
  if(!s.found)return {stage:"client",fail:true,text:"The desktop stream did not start."};
  return {stage:"first-frame",fail:true,text:"The desktop has not sent a picture yet."};
}"""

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

_PAGE_JS = """
var cfg=JSON.parse(document.getElementById("cfg").textContent),$=function(id){return document.getElementById(id);},
    f=$("stream"),view=$("view"),bar=$("bar"),full=$("full"),state=$("state"),raf=0,last="",lastW=0,lastH=0,lastO=0,asked=Date.now(),loaded=false,done=false;
function store(k,v){try{if(v===undefined)return localStorage.getItem(k);localStorage.setItem(k,v);}catch(e){return null;}}
// The canvas is the whole screen (100dvh in a tab, 100lvh as a Home Screen app); the frame is out of flow, so its size
// never feeds back into what is measured. A soft keyboard or a pinch does not resize the desktop.
function size(){raf=0;
  var c=canvasSize(view.clientWidth,view.clientHeight,window.innerWidth,window.innerHeight,window.visualViewport,lastW,lastH),w=c.w,h=c.h;
  if(w<1||h<1)return;
  var o=w>h?1:(h>w?-1:lastO);
  if(document.activeElement===$("kbd")&&w===lastW&&h<lastH&&o===lastO)return;
  lastO=o;lastW=w;lastH=h;
  var dpr=window.devicePixelRatio||1,r=fit(w,h,dpr,cfg.maxW,cfg.maxH),key=w+"x"+h+"@"+dpr;
  if(key===last)return;last=key;
  f.style.width=r.width+"px";f.style.height=r.height+"px";f.style.left=r.left+"px";f.style.top=r.top+"px";
  f.style.transform=r.scale===1?"":"scale("+r.scale+")";
  f.setAttribute("data-pixels",r.pixels.join("x"));}
function later(){if(!raf)raf=requestAnimationFrame(size);}
window.addEventListener("resize",later);
if(window.visualViewport)window.visualViewport.addEventListener("resize",later);
window.addEventListener("orientationchange",function(){later();setTimeout(later,250);setTimeout(later,700);});
if(screen.orientation&&screen.orientation.addEventListener)screen.orientation.addEventListener("change",later);
size();
// The status: what is happening until the first picture, and what failed with a Retry, never a blank page.
function show(text,fail){state.hidden=!text;$("statetext").textContent=text;$("retry").hidden=!fail;state.setAttribute("data-fail",String(!!fail));}
show(cfg.signedIn?"Connecting to the desktop\\u2026":"",false);
function guac(){return findGuac(f.contentWindow);}
function look(){var g=guac(),d=null,login=false;
  try{login=!!f.contentWindow.document.querySelector(".login-ui input[type=password], .login-ui .login-fields");}catch(e){}
  try{d=g&&g.managed.client.getDisplay();}catch(e){d=null;}
  return {loaded:loaded,login:login&&!g,found:!!g,state:g&&g.managed.clientState?g.managed.clientState.connectionState:"",
          drawn:painted(d),ms:Date.now()-asked,limit:cfg.firstFrameS*1000};}
// A size alone is not a picture: Guacamole's layers start transparent, so only a painted pixel counts (a black desktop
// is opaque black, still a picture). The layer is sampled small, through a canvas of this page (same origin).
var probe=document.createElement("canvas");probe.width=probe.height=24;
function painted(d){try{if(!d||!(d.getWidth()>0&&d.getHeight()>0))return false;
  var c=d.getDefaultLayer().getCanvas();if(!c||!c.width||!c.height)return false;
  var x=probe.getContext("2d");x.clearRect(0,0,24,24);x.drawImage(c,0,0,24,24);
  var p=x.getImageData(0,0,24,24).data;for(var i=3;i<p.length;i+=4)if(p[i])return true;}catch(e){}
  return false;}
var watch=setInterval(function(){var st=stageOf(look());document.body.setAttribute("data-stage",st.stage);
  if(st.stage==="ok"){if(!done){done=true;show("",false);showMode();}return;}
  if(st.fail){show(st.text,true);if(st.stage!=="tunnel")clearInterval(watch);}},250);
f.addEventListener("load",function(){loaded=true;watchMic(f.contentWindow);try{f.contentWindow.focus();}catch(e){}});
f.src=cfg.src;
// The toolbar folds to its handle after hideMs without a touch; the handle opens it again.
var timer=0;function wake(){bar.classList.remove("hide");$("handle").setAttribute("aria-expanded","true");clearTimeout(timer);
  timer=setTimeout(function(){bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");},cfg.hideMs);}
bar.addEventListener("pointerdown",wake);$("handle").addEventListener("click",wake);wake();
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
kbd.addEventListener("blur",function(){$("keys").setAttribute("aria-pressed","false");later();});
// Files go to the folder the connection shares; Menu opens Guacamole's menu (downloads, clipboard, input method).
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
$("again").addEventListener("click",again);$("retry").addEventListener("click",again);
function ended(){var s=look();return s.found&&/^(DISCONNECTED|CLIENT_ERROR|TUNNEL_ERROR)$/.test(s.state);}
window.addEventListener("online",function(){if(ended())again();});
document.addEventListener("visibilitychange",function(){if(document.visibilityState==="visible"){later();if(ended())again();}});
if(cfg.reconnectS>0)setInterval(function(){if(document.visibilityState==="visible"&&navigator.onLine!==false&&ended())again();},cfg.reconnectS*1000);
// The microphone light: on while the remote app records (Guacamole opens the microphone only then), off when it stops.
var live=0;function light(){$("mic").hidden=live<=0;}
function watchMic(w){try{var md=w.navigator.mediaDevices;if(!md||md.__mios)return;var gum=md.getUserMedia.bind(md);md.__mios=1;
  md.getUserMedia=function(c){return gum(c).then(function(st){st.getAudioTracks().forEach(function(tr){live++;light();
    tr.addEventListener("ended",function(){live--;light();});var stop=tr.stop.bind(tr);tr.stop=function(){if(tr.readyState!=="ended"){live--;light();}stop();};});return st;});};}catch(e){}}
// A browser tab on Android can still hide its bars; the installed app and the iPhone Home Screen app already have none.
var installed=window.matchMedia("(display-mode: fullscreen), (display-mode: standalone)").matches||navigator.standalone;
if(!installed&&document.fullscreenEnabled&&document.documentElement.requestFullscreen){full.hidden=false;
  full.addEventListener("click",function(){document.documentElement.requestFullscreen({navigationUI:"hide"}).catch(function(){});});
  document.addEventListener("fullscreenchange",function(){full.hidden=!!document.fullscreenElement;later();});}
showMode();
"""


def desktop_html(src: str, cfg: Json, palette: Json, title: str, signed_in: bool = False, glass: str = "") -> str:
    """The full-screen page: edge to edge (viewport-fit=cover, black-translucent status bar), the stream in a frame
    fitted to the screen, a status line until the first picture, and a small toolbar inside the safe area. glass: the
    shared Portal head (portal_glass.glass_head: [colors] roles, [theme.portal_style] tokens, the desktop's glass),
    which the status and the toolbar are drawn with."""
    bg = palette.get("bg") if _COLOR.fullmatch(str(palette.get("bg") or "")) else ""
    fg = palette.get("fg") if _COLOR.fullmatch(str(palette.get("fg") or "")) else ""
    vars_ = "".join(f"--{k}:{v};" for k, v in (("bg", bg), ("fg", fg)) if v)
    t = html.escape(title)
    data = json.dumps(
        {
            "src": src,
            "maxW": cfg["max_width"],
            "maxH": cfg["max_height"],
            "hideMs": cfg.get("toolbar_hide_ms", 3000),
            "mode": cfg.get("touch_mode", "touchpad"),
            "reconnectS": cfg.get("reconnect_s", 0),
            "firstFrameS": cfg.get("first_frame_s", 20),
            "signedIn": bool(signed_in),
        }
    ).replace("<", "\\u003c")
    return (
        '<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-visual">'
        f"<title>{t}</title>"
        '<link rel="manifest" href="/portal/manifest.webmanifest">'
        '<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-capable" content="yes">'
        '<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
        + glass
        + "<style>"
        f":root{{{vars_}color-scheme:dark}}"
        "html,body{margin:0;height:100%;overflow:hidden;overscroll-behavior:none;background:var(--bg,#000);color:var(--fg,#fff);"
        "font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);-webkit-text-size-adjust:100%;touch-action:none}"
        "#view{position:fixed;left:0;top:0;width:100vw;height:100vh;height:100dvh;overflow:hidden;background:var(--bg,#000)}"
        "@media (display-mode: standalone),(display-mode: fullscreen){#view{height:100vh;height:100lvh}}"
        "#stream{position:absolute;left:0;top:0;width:100%;height:100%;border:0;display:block;transform-origin:0 0;background:var(--bg,#000)}"
        "#state{position:fixed;z-index:3;left:50%;top:50%;transform:translate(-50%,-50%);max-width:calc(100vw - 2 * var(--mh-sp-10));box-sizing:border-box;"
        "padding:var(--mh-sp-8) var(--mh-sp-9);border-radius:var(--mh-rad);text-align:center;background:var(--mh-glass);box-shadow:var(--mh-g-edge);"
        "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
        "#state[hidden]{display:none}#state p{margin:0 0 var(--mh-sp-5)}#state[data-fail=false] p{margin:0}"
        "#retry{all:unset;cursor:pointer;padding:var(--mh-sp-4) var(--mh-sp-9);border-radius:var(--mh-pill);background:var(--c-text);color:var(--c-page);font-weight:600}"
        "#retry[hidden]{display:none}"
        "#bar{position:fixed;z-index:2;display:flex;flex-wrap:wrap;gap:var(--mh-sp-3);max-width:calc(100vw - var(--mh-sp-10));"
        "top:calc(env(safe-area-inset-top) + var(--mh-sp-3));left:calc(env(safe-area-inset-left) + var(--mh-sp-3));transition:opacity .4s}"
        "#bar.hide>:not(#handle){display:none}#bar.hide #handle{opacity:.35}"
        "#bar a,#bar button{all:unset;cursor:pointer;min-width:var(--mh-row);height:var(--mh-row);padding:0 var(--mh-sp-5);border-radius:var(--mh-pill);box-sizing:border-box;"
        "display:flex;align-items:center;justify-content:center;background:var(--mh-glass);box-shadow:var(--mh-g-edge);"
        "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
        "#bar [hidden]{display:none}#bar [aria-pressed=true]{outline:var(--mh-focus) solid currentColor}"
        "#mic{color:var(--c-bad)}"
        "#kbd{position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;border:0;padding:0;font-size:var(--mh-fs-lg)}"
        "#files{display:none}"
        "</style></head><body>"
        '<div id="view">'
        f'<iframe id="stream" title="{t}" allow="clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay" allowfullscreen></iframe>'
        "</div>"
        '<div id="state" role="status" aria-live="polite" hidden><p id="statetext"></p>'
        '<button type="button" id="retry" hidden>Retry</button></div>'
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
        '<script>(function(){"use strict";\n'
        + _FIT_JS
        + "\n"
        + _KEYS_JS
        + "\n"
        + _STAGE_JS
        + "\n"
        + _GUAC_JS
        + _PAGE_JS
        + "})();</script></body></html>"
    )


def picker_rows(merged: Json, bindings: set) -> list[tuple[str, str]]:
    """This machine's Guacamole connections the Portal can open full screen, as (label, /portal/desktop?c= link), sorted:
    the secret-free catalogue (portal_guacamole.guacamole_bindings) gives each id and datasource; the link carries
    Guacamole's client id (base64 of id NUL "c" NUL datasource), the one /portal/desktop opens."""
    out = []
    for ident, source in sorted(bindings):
        cid = base64.b64encode(f"{ident}\0c\0{source}".encode()).decode()
        if stream_src(merged, cid) is not None:
            out.append((ident, "/portal/desktop?c=" + quote(cid, safe="")))
    return out


def picker_html(rows: list[tuple[str, str]], fallback: str, palette: Json, title: str, glass: str = "") -> str:
    """The desktop gateway's own page: one big button per connection (a .mios-glass panel), each opening the Portal's
    full-screen desktop, and Guacamole's own page through the Portal as the fallback for other browsers. glass: the
    shared Portal head (portal_glass.glass_head)."""
    bg = palette.get("bg") if _COLOR.fullmatch(str(palette.get("bg") or "")) else ""
    fg = palette.get("fg") if _COLOR.fullmatch(str(palette.get("fg") or "")) else ""
    vars_ = "".join(f"--{k}:{v};" for k, v in (("bg", bg), ("fg", fg)) if v)
    items = "".join(f'<li><a class="go mios-glass" href="{html.escape(href, quote=True)}">{html.escape(label)}</a></li>' for label, href in rows)
    body = (f'<ul>{items}</ul>' if items else
            "<p>No desktop on this machine opens in the browser right now.</p>")
    alt = (f'<a href="{html.escape(fallback, quote=True)}">Guacamole in the browser</a> &middot; ' if fallback else "")
    return (
        '<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
        f"<title>{html.escape(title)}</title>"
        '<link rel="manifest" href="/portal/manifest.webmanifest">'
        '<meta name="apple-mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">'
        + glass
        + f"<style>:root{{{vars_}color-scheme:dark}}"
        "body{margin:0;min-height:100vh;min-height:100dvh;background:var(--bg,#000);color:var(--fg,#fff);font:var(--mh-fs-xl)/var(--mh-line-height) var(--mh-font-sans);"
        "padding:max(var(--mh-sp-10),env(safe-area-inset-top)) max(var(--mh-sp-9),env(safe-area-inset-right)) max(var(--mh-sp-10),env(safe-area-inset-bottom)) max(var(--mh-sp-9),env(safe-area-inset-left));box-sizing:border-box}"
        "h1{font-size:var(--mh-fs-2xl);margin:0 0 var(--mh-sp-8)}ul{list-style:none;margin:0;padding:0;display:grid;gap:var(--mh-sp-5);grid-template-columns:repeat(auto-fill,minmax(min(100%,var(--mh-card-min)),1fr))}"
        ".go{display:flex;align-items:center;min-height:var(--mh-hero);padding:var(--mh-sp-8) var(--mh-sp-9);text-decoration:none;color:var(--c-text,#fff);font-weight:600}"
        "p{opacity:var(--mh-off-opacity)}.alt{margin-top:var(--mh-sp-10);font-size:var(--mh-fs-md)}.alt a{color:inherit}</style></head><body>"
        f"<h1>{html.escape(title)}</h1>{body}"
        f'<p class="alt">{alt}<a href="/#/desktops">Remote desktops</a></p></body></html>'
    )


NOT_FOR_YOU = ("This browser desktop opens for the owner only: the Portal signs in to it with the owner's Guacamole "
               "login, which no other account inherits. Your own desktop opens with an RDP app from Remote desktops.")
NO_ANSWER = "The Portal could not check your sign-in just now. Try again in a moment."


async def owner_signed_in(request: Request) -> Optional[bool]:
    """Whether this request carries the OWNER's own Portal sign-in (auth._signed_in: a person's session, uid
    OWNER_UID). Another person, an administrator who is not the owner, a tailnet identity or caller key with no person
    behind it: False. None when the login database gives no answer. Fails closed on anything unexpected."""
    from mios_callers import OWNER_UID
    from mios_pipe import auth
    try:
        session = await auth._signed_in(request)
    except Exception:  # noqa: BLE001 -- an answer that does not come is not a yes
        return None
    if session is None:
        return None
    return isinstance(session, dict) and type(session.get("uid")) is int and session["uid"] == OWNER_UID


app_router = APIRouter()


@app_router.get("/portal/desktop")
async def portal_desktop(request: Request, c: str = "") -> Response:
    """One browser stream over the whole screen, for the owner's own Portal sign-in only: the Portal then signs in to
    Guacamole with the owner's login, so no other account (administrator, other person, tailnet identity or caller key)
    may inherit it; they get a refusal, never the token."""
    import mios_toml
    from mios_pipe.routing import portal as _portal, portal_glass, portal_home

    if not _portal._portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    # Another site may link here, but not open a connection by itself: one may disconnect the person at the machine,
    # which the Remote desktops page asks about first. Typed, bookmarked or from the Home Screen is "none".
    if request.headers.get("sec-fetch-site", "none") not in ("none", "same-origin"):
        return RedirectResponse("/#/desktops", status_code=303)
    merged = portal_home._merged()
    if not c:
        # No connection named: the gateway's own page, a full-screen button per desktop of this machine (owner only,
        # like the stream), and Guacamole's own page through the Portal for other browsers.
        owner = await owner_signed_in(request)
        if owner is not True:
            return HTMLResponse(
                f"<!DOCTYPE html><title>MiOS</title><p>{html.escape(NO_ANSWER if owner is None else NOT_FOR_YOU)} "
                '<a href="/#/desktops">Remote desktops</a></p>',
                status_code=503 if owner is None else 403,
                headers={"Cache-Control": "no-store"},
            )
        from mios_pipe.routing.portal_guacamole import guacamole_bindings
        home = stream_src(merged, base64.b64encode(b"x\0c\0x").decode())
        fallback = home.split("#", 1)[0] if home else ""
        return HTMLResponse(
            picker_html(picker_rows(merged, guacamole_bindings(merged)), fallback, mios_toml.colors(merged),
                        app_config(merged)["short_name"] + " desktops", portal_glass.glass_head(merged)),
            headers={"Cache-Control": "no-store", "Referrer-Policy": "no-referrer"},
        )
    src = stream_src(merged, c)
    if src is None:
        return HTMLResponse(
            "<!DOCTYPE html><title>MiOS</title><p>This remote desktop has no browser stream here. "
            '<a href="/#/desktops">Remote desktops</a></p>',
            status_code=404,
            headers={"Cache-Control": "no-store"},
        )
    owner = await owner_signed_in(request)
    if owner is not True:
        return HTMLResponse(
            f"<!DOCTYPE html><title>MiOS</title><p>{html.escape(NO_ANSWER if owner is None else NOT_FOR_YOU)} "
            '<a href="/#/desktops">Remote desktops</a></p>',
            status_code=503 if owner is None else 403,
            headers={"Cache-Control": "no-store"},
        )
    cfg = app_config(merged)
    token = await guacamole_token(
        merged, _portal.PORTAL_USER, _portal.PORTAL_PASSWORD, cfg["sign_in_timeout_s"]
    )
    if token:
        src += "?token=" + token       # read by Guacamole's hash route, as the earlier phone viewer did
    return HTMLResponse(
        desktop_html(
            src,
            cfg,
            mios_toml.colors(merged),
            cfg["short_name"] + " desktop",
            signed_in=bool(token),
            glass=portal_glass.glass_head(merged),
        ),
        headers={
            "Cache-Control": "no-store",
            "Content-Security-Policy": "frame-ancestors 'self'",
            "Referrer-Policy": "no-referrer",
        },
    )
