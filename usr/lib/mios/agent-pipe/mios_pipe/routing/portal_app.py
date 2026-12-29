# AI-hint: GET /portal/desktop?c=<Guacamole client id>: the Portal's full-screen phone desktop. A signed-in page draws this machine's Guacamole stream (through the Portal proxy, same origin) edge to edge, uniformly fitted and centred at screen x devicePixelRatio (capped), re-fitted on rotation and pixel-ratio changes and kept still under the soft keyboard; the Portal signs the owner in to Guacamole (no second login), for the owner's own sign-in only (every other account is refused, fail closed); a toolbar that folds to its handle (back, keyboard, touchpad/direct touch, More: files, menu, reconnect, full screen; microphone light), top-left or top-centre per [portal.app].toolbar, folding its rarer buttons into a glass menu on a phone or short screen; and a readable status with Retry when sign-in, the tunnel or the first picture fails instead of a blank page. Everything is drawn on the shared Portal glass (portal_glass.glass_head: [theme.portal_style] tokens, the desktop's hyprglass glass, frost scaled to device pixels by --mh-device-px, light or dark per [theme].mode), no literal size, blur or colour; over the stream the glass is laid on the opaque menu tint (--mh-solid) so it reads over a white desktop too. The Keyboard button offers the glass on-screen keyboard or the device's own (hidden field). GET /portal/osk.js serves the keyboard as a framework-free module, window.MiosOsk: mount(container, {send(keysym, pressed), onAction?, onLayout?, dvh?, px?, repeat?, floatAt?, storage?}) -> {el, engine, show, hide, toggle, visible, layout, destroy}; engine(send, opts) is the DOM-less keyboard; KEYSYMS, LAYERS (abc, sym, fn), LABELS, DEFAULTS ([portal.app] osk_dvh, osk_px, repeat_ms, float breakpoint [portal.home].phone_max_px). It has letters, digits, symbols, F1-F12, Esc, Tab, Enter, Backspace, Del, Ins, Home/End/PgUp/PgDn, arrows, PrtSc, Menu, Caps, sticky Ctrl/Alt/Super/Shift (tap: next key, tap again: lock, again: off; pressed around the key, released in reverse), Ctrl+Alt+Del, key repeat on hold, X11 keysyms; docked full width on a phone (the stream is fitted above it), floating on a tablet or computer; resizable by its grip (height) and side (width), kept in localStorage; it never takes the focus. ?embed=1 from a frame of the same origin (Sec-Fetch-Dest iframe, Sec-Fetch-Site same-origin; frame-ancestors 'self'): the view-only tile, only the fitted stream and a small glass pill, the view inert so no pointer or key reaches the desktop, a click posts {type: 'mios-desktop-open', href} to the framing page.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, /usr/lib/mios/ts/portal/desktops.ts, /usr/lib/mios/agent-pipe/test_mios_portal_app.py, usr/share/mios/mios.toml, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py
# AI-functions: app_config, stream_src, guacamole_token, osk_js, desktop_html, picker_rows, picker_html, message_html, owner_signed_in, embedded, portal_osk_js, portal_desktop

from __future__ import annotations

import base64
import html
import json
import re
from typing import Any, Optional
from urllib.parse import quote

from fastapi import APIRouter, Request
from fastapi.responses import HTMLResponse, RedirectResponse, Response

from mios_pipe.routing import portal_assets
from mios_pipe.routing.portal_glyphs_generated import MIC_ACTIVE_GLYPH

Json = dict[str, Any]

_COLOR = re.compile(r"#[0-9A-Fa-f]{6}(?:[0-9A-Fa-f]{2})?|#[0-9A-Fa-f]{3}")
# A Guacamole client id: base64 of "<id>\0c\0<data source>". The query string arrives decoded, so its '+', '/' and '='
# are plain here; the frame's address encodes them again.
_CID = re.compile(r"[A-Za-z0-9+/]{1,510}={0,2}")
_PATH = re.compile(r"(/[A-Za-z0-9._~-]+)+")
_TOUCH_MODES = ("touchpad", "direct")
_PLACES = ("top-left", "top-center")


def _table(data: Any, *path: str) -> Json:
    for part in path:
        data = data.get(part) if isinstance(data, dict) else None
    return data if isinstance(data, dict) else {}


def _text(value: Any, limit: int = 80) -> str:
    return re.sub(r"[<>&\"\x00-\x1f]", "", value)[:limit] if isinstance(value, str) else ""


def _limit(value: Any) -> int:
    return value if type(value) is int and value > 0 else 0


_VENDOR: list[Json] = []


def _vendor() -> Json:
    """The vendor tier, read once: what an overlay value that does not pass falls back to."""
    if not _VENDOR:
        import mios_toml
        try:
            _VENDOR.append(mios_toml.load_vendor())
        except Exception:  # noqa: BLE001 -- no vendor file: the built-ins below
            return {}
    return _VENDOR[0]


def _ints(value: Any, n: int, low: int, high: int, ordered: bool) -> Optional[list[int]]:
    """A list of n whole numbers in [low, high]; ordered: [default, min, max] with min <= default <= max."""
    if not isinstance(value, list) or len(value) != n or any(type(v) is not int or not low <= v <= high for v in value):
        return None
    return list(value) if not ordered or value[1] <= value[0] <= value[2] else None


# The last resort when neither the layered nor the vendor [portal.app] has a usable value (the vendor's own values).
_SAFE_OSK = {"osk_dvh": [38, 22, 72], "osk_px": [980, 420, 1680], "repeat_ms": [450, 45]}
_OSK_CHECK = {"osk_dvh": (3, 10, 100, True), "osk_px": (3, 240, 4096, True), "repeat_ms": (2, 10, 2000, False)}


def _osk_value(merged: Json, key: str) -> list[int]:
    n, low, high, ordered = _OSK_CHECK[key]
    for tier in (merged, _vendor()):
        got = _ints(_table(tier, "portal", "app").get(key), n, low, high, ordered)
        if got:
            return got
    return list(_SAFE_OSK[key])


def _layered_int(merged: Json, path: tuple[str, ...], key: str, low: int, high: int, safe: int) -> int:
    for tier in (merged, _vendor()):
        v = _table(tier, *path).get(key)
        if type(v) is int and low <= v <= high:
            return v
    return safe


def app_config(merged: Json) -> Json:
    """[portal.app], checked: a missing or unknown value falls back to what never hides anything (no stream limit,
    touchpad), to fixed, short waits for the sign-in and the first picture, and for the glass keyboard and the toolbar
    to the vendor's [portal.app]. phone_max ([portal.home].phone_max_px) and short_at ([theme.portal_style].short_at_px)
    decide when the toolbar shows every button and when the keyboard floats instead of docking."""
    from mios_pipe.routing import portal_glass

    a = _table(merged, "portal", "app")
    title = _text(_table(merged, "portal", "home").get("title")) or "MiOS"
    place = a.get("toolbar") if a.get("toolbar") in _PLACES else _table(_vendor(), "portal", "app").get("toolbar")
    short = portal_glass.style_tokens(merged).get("short_at_px")
    return {
        "short_name": _text(a.get("short_name"), 24) or title[:24],
        "max_width": _limit(a.get("stream_max_width_px")),
        "max_height": _limit(a.get("stream_max_height_px")),
        "toolbar_hide_ms": _limit(a.get("toolbar_hide_ms")) or 3000,
        "touch_mode": a.get("touch_mode") if a.get("touch_mode") in _TOUCH_MODES else "touchpad",
        "reconnect_s": _limit(a.get("reconnect_s")),
        "sign_in_timeout_s": _limit(a.get("guacamole_sign_in_timeout_s")) or 5,
        "first_frame_s": _limit(a.get("first_frame_s")) or 20,
        "toolbar": place if place in _PLACES else _PLACES[0],
        "osk": {"dvh": _osk_value(merged, "osk_dvh"), "px": _osk_value(merged, "osk_px"),
                "repeat": _osk_value(merged, "repeat_ms")},
        "logical_short": _layered_int(merged, ("desktop","scaling"), "min_logical_short_px", 1, 4096, 360),
        "phone_max": _layered_int(merged, ("portal", "home"), "phone_max_px", 240, 4096, 760),
        "short_at": int(short) if type(short) in (int, float) and short > 0 else 520,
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
# scaled UNIFORMLY back up and centred: never stretched, whatever the rotation. A capped size is even in both
# directions: a desktop can only draw at scale 2 when both divide by 2, so 735 px wide would leave its apps at 1.5.
# Keep the Android client fallback in sync while hosted upgrades drain.
_PHONE_GRID_JS = """function phoneGrid(w,h,dpr,maxW,maxH,minShort,previous){
  // The client truncates the child viewport times DPR before sending the
  // resize. Test both resulting axes against the compositor's 1/120 grid.
  if(![w,h,dpr,minShort].every(function(n){return Number.isFinite(n)&&n>0;})||
      minShort>4096||dpr>8||Math.max(w,h)>16384)return null;
  var portrait=h>=w,short=Math.min(w,h),long=Math.max(w,h);
  var capW=Math.min(w,(maxW>0?maxW:4096)/dpr),capH=Math.min(h,(maxH>0?maxH:4096)/dpr);
  var end=Math.floor(Math.min(portrait?capW:capH,(portrait?capH:capW)*short/long));
  var target=Math.max(minShort,Math.min(short*7/8,minShort*1.25)),best=null,score=Infinity;
  function divides(n,k){return n*120%k===0;}
  function candidate(a,b){
    var iw=portrait?a:b,ih=portrait?b:a;
    if(iw<1||ih<1||iw>capW||ih>capH)return;
    var rw=Math.floor(iw*dpr),rh=Math.floor(ih*dpr),small=Math.min(rw,rh);
    if(small<2||rw%2||rh%2||Math.max(rw,rh)>4096)return;
    var k=Math.max(120,Math.min(300,Math.floor(small*120/minShort)));
    while(k>120&&(!divides(rw,k)||!divides(rh,k)))k--;
    if(k%60!==0||!divides(rw,k)||!divides(rh,k))return;
    // The head may still be at the previous client's scale when this mode
    // arrives. Prefer sizes also clean at 1.5x and 2x. Never send a mode
    // incompatible with the previous scale in this session.
    if(previous&&(!divides(rw,previous)||!divides(rh,previous)))return;
    var logical=small*120/k,scale=Math.min(w/iw,h/ih);
    var gap=Math.max(w-iw*scale,h-ih*scale),error=Math.abs(rw*h-rh*w)/small;
    var penalty=(!divides(rw,180)||!divides(rh,180)?2:0)+
      (logical<minShort?2*short:0)+(logical>short*1.1?short:0);
    var cost=penalty+Math.abs(logical-target)+gap*16+error*4+(k===120?short/6:Math.abs(k-180)/12);
    if(cost>=score)return;
    score=cost;
    best={width:iw,height:ih,scale:scale,left:(w-iw*scale)/2,top:(h-ih*scale)/2,
      pixels:[rw,rh],scale120:k};
  }
  for(var a=end;a>0;a--){
    var b=Math.round(a*long/short);
    candidate(a,b);
    if(!best||score>short/2){
      candidate(a,b-1);candidate(a,b+1);candidate(a,b-2);candidate(a,b+2);
    }
  }
  // If no common raster exists for a transient window, callers retain
  // their last checked frame until the resize settles.
  return best;
}
// Rotation can cross the phone breakpoint for one layout (both sides
// report the old long side). Leave the mobile grid only on a stable resize.
function phoneWindow(state,notify,limit){
  if(Math.min(window.innerWidth,window.innerHeight)<=limit){
    clearTimeout(state.leave);state.leave=null;state.wide=false;return true;
  }
  if(!state.frame||state.wide)return false;
  if(!state.leave)state.leave=setTimeout(function(){state.wide=true;notify();},250);
  return true;
}
// Changing status bars, IME animation and rotation can send dozens of sizes.
// While the viewport is in motion, fit only the last verified raster locally.
function settledGrid(state,notify,w,h,dpr,maxW,maxH,minShort){
  var id=[Math.round(w*64),Math.round(h*64),dpr,maxW,maxH,minShort].join(":");
  var old=state.frame;
  if(!old||id===state.ready){
    var next=phoneGrid(w,h,dpr,maxW,maxH,minShort,old&&old.scale120);
    if(next)state.frame=next;
    state.applied=id;state.ready=null;state.pending=null;
  }else if(id===state.applied){
    clearTimeout(state.timer);state.pending=null;state.ready=null;
  }else if(state.pending!==id){
    clearTimeout(state.timer);state.pending=id;state.ready=null;
    state.timer=setTimeout(function(){state.ready=id;notify();},250);
  }
  var frame=state.frame;
  if(!frame)return null;
  var scale=Math.min(w/frame.width,h/frame.height);
  return Object.assign({},frame,{scale:scale,left:(w-frame.width*scale)/2,top:(h-frame.height*scale)/2});
}"""
_FIT_JS = _PHONE_GRID_JS + "\n" + """function fit(w,h,dpr,maxW,maxH){
  var s=1;
  if(maxW>0&&w*dpr>maxW)s=Math.min(s,maxW/(w*dpr));
  if(maxH>0&&h*dpr>maxH)s=Math.min(s,maxH/(h*dpr));
  var step=s<1?2:1,width=Math.max(1,step*Math.floor(w*s/step)),height=Math.max(1,step*Math.floor(h*s/step)),scale=Math.max(w/width,h/height);
  return {width:width,height:height,scale:scale,left:(w-width*scale)/2,top:(h-height*scale)/2,pixels:[Math.round(width*dpr),Math.round(height*dpr)]};
}
// Fit a standalone frame without cutting off the edges. CSS may use
// fractional sizes, but the child window rounds its viewport to whole pixels.
// Prefer a nearby even raster for compositors running at scale two.
function wholeFrame(w,h,dpr,r){
  if(r.scale<=1)return r;
  var longest=Math.max(w,h),limit=Math.floor(longest/r.scale),scale=r.scale;
  for(var n=limit;n>limit/2;n--){
    var s=longest/n,px=Math.floor(Math.round(w/s)*dpr),py=Math.floor(Math.round(h/s)*dpr);
    if(px>0&&py>0&&px%2===0&&py%2===0){scale=s;break;}
  }
  var width=w/scale,height=h/scale;
  return {width:width,height:height,left:0,top:0,scale:scale,
    pixels:[Math.floor(Math.round(width)*dpr),Math.floor(Math.round(height)*dpr)]};
}
function canvasSize(cw,ch,iw,ih,vv,lastW,lastH,safeHeight){
  var w=cw||iw,h=ch||ih;
  // While the phone turns, page and visual viewport change one after the other. Their widths differ then, and the
  // smaller of each side would make a square desktop: go by the page until both agree.
  if(vv&&vv.scale===1&&Math.abs(vv.width-w)>2)return {w:w,h:h};
  if(vv&&vv.scale===1){
    // A standalone WebKit viewport can omit the notch and home indicator even
    // with viewport-fit=cover. The frame paints through those insets. Only a
    // larger reduction (e.g. a keyboard) should resize the remote desktop.
    if(vv.width>0)w=Math.min(w,Math.ceil(vv.width));
    if(vv.height>0&&h-vv.height>(safeHeight||0)+1)h=Math.min(h,Math.ceil(vv.height));
  }
  else if(vv&&vv.scale>0&&lastW>0&&lastH>0){w=lastW;h=lastH;}
  return {w:w,h:h};
}
// iOS can pan the layout viewport when the native keyboard opens. Keep the
// fitted frame inside the actual visible rectangle without chasing pinch zoom.
function canvasOrigin(cw,ch,c,vv,lastX,lastY){
  if(!vv)return {x:0,y:0};
  if(vv.scale!==1)return {x:lastX||0,y:lastY||0};
  var x=Number.isFinite(vv.offsetLeft)?vv.offsetLeft:0,y=Number.isFinite(vv.offsetTop)?vv.offsetTop:0;
  return {x:Math.max(0,Math.min(x,Math.max(0,cw-c.w))),y:Math.max(0,Math.min(y,Math.max(0,ch-c.h)))};
}
// Display geometry is based on the framebuffer Guacamole actually reports, not the requested viewport.
function displayLayout(vw,vh,rw,rh){
  if(![vw,vh,rw,rh].every(function(n){return Number.isFinite(n)&&n>0;}))return null;
  var fitScale=Math.min(vw/rw,vh/rh),fillScale=Math.max(vw/rw,vh/rh);
  return {fit:fitScale,fill:fillScale,matched:Math.abs(vw-rw*fitScale)<=2&&Math.abs(vh-rh*fitScale)<=2};
}
// Guacamole 1.6's ManagedClient properties own scale and scrolling, including pointer coordinates.
// Only an explicit Fill choice disables its default auto-fit. Never stretch either dimension.
function setGuacLayout(props,geometry,fill){
  if(!props||!geometry)return false;
  if(!fill){props.autoFit=true;return true;}
  if(!Number.isFinite(props.minScale)||!Number.isFinite(props.maxScale)||props.minScale<=0||props.maxScale<props.minScale){props.autoFit=true;return false;}
  props.autoFit=false;props.scale=Math.max(props.minScale,Math.min(geometry.fill,props.maxScale));
  return true;
}
function standaloneMode(w){
  return !!(w.navigator.standalone||w.matchMedia("(display-mode: fullscreen), (display-mode: standalone)").matches);
}
function immersiveDefault(installed,mobile){return !!(installed&&mobile);}
"""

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
  if(s.asks)return {stage:"prompt",fail:false,text:""};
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

# The page's own CSS. Every size, radius, font, mix and motion is a shared Portal variable (portal_glass.glass_head:
# [theme.portal_style] and the desktop's hyprglass glass); no literal size, blur or colour is written here.
# test_mios_portal_app.py scans this string, the OSK's CSS and the rendered page for literals.
_PAGE_CSS = (
    ":root{color-scheme:dark}"
    # Raised glass adds the web page tint over busy frames and keeps the stream itself unmodified.
    "html,body{margin:0;height:100%;overflow:hidden;overscroll-behavior:none;background:var(--bg);color:var(--fg);"
    "font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);-webkit-text-size-adjust:100%;touch-action:none}"
    "#view{position:fixed;left:0;top:0;width:100vw;height:100vh;height:100dvh;overflow:hidden;background:var(--bg);"
    "--screen-top:env(safe-area-inset-top,0px);--screen-bottom:env(safe-area-inset-bottom,0px)}"
    "body.osk-docked #view{height:calc(100vh - var(--mios-osk-h));height:calc(100dvh - var(--mios-osk-h))}"
    "@media (display-mode: standalone),(display-mode: fullscreen){#view{height:100vh;height:100lvh}"
    "body.osk-docked #view{height:calc(100lvh - var(--mios-osk-h))}}"
    # Android reports its actual control clearance. Resize the stream itself
    # so Guacamole renegotiates the framebuffer above any native dock. A PWA
    # has no native dock and continues to paint its whole installed viewport.
    ":root[data-mios-native-dock=true] body:not([data-embed]) #view{"
    "top:var(--mios-safe-top,env(safe-area-inset-top));right:var(--mios-safe-right,env(safe-area-inset-right));"
    "left:var(--mios-safe-left,env(safe-area-inset-left));bottom:var(--mios-safe-bottom,env(safe-area-inset-bottom));width:auto;height:auto}"
    ":root[data-mios-native-dock=true] body.osk-docked:not([data-embed]) #view{"
    "bottom:max(var(--mios-safe-bottom,env(safe-area-inset-bottom)),var(--mios-osk-h,0px))}"
    # Native desktop mode has no browser dock. System bars overlay the image;
    # the safe-area variables continue to protect the handle, menus and keys.
    ":root[data-mios-native-desktop] body:not([data-embed]) #view{inset:0;width:auto;height:auto}"
    ":root[data-mios-native-desktop] body.osk-docked:not([data-embed]) #view{top:0;right:0;left:0;bottom:var(--mios-osk-h)}"
    # Bound standalone pages to the actual window, including split-screen.
    # Safe areas belong to the HUD, never a second inset around the stream.
    ":root[data-window-fit] body:not(.osk-docked) #view{inset:0;width:auto;height:auto}"
    "#stream{position:absolute;left:0;top:0;width:100%;height:100%;border:0;display:block;transform-origin:0 0;background:var(--bg)}"
    "#state{position:fixed;z-index:3;left:50%;top:50%;transform:translate(-50%,-50%);max-width:calc(100vw - 2 * var(--mh-sp-10));box-sizing:border-box;"
    "padding:var(--mh-sp-8) var(--mh-sp-9);border-radius:var(--mh-rad);text-align:center;background:var(--mh-raised);box-shadow:var(--mh-g-edge);"
    "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
    "#state[hidden]{display:none}#state p{margin:0 0 var(--mh-sp-5)}#state[data-fail=false] p{margin:0}"
    "#retry{all:unset;cursor:pointer;padding:var(--mh-sp-4) var(--mh-sp-9);border-radius:var(--mh-pill);background:var(--c-text);color:var(--c-page);font-weight:600}"
    "#retry[hidden]{display:none}"
    # The toolbar: glass capsules that wrap inside the safe area; on a phone or a short screen the rarer buttons fold
    # into the More menu (body[data-wide] is set from [portal.home].phone_max_px and [theme.portal_style].short_at_px).
    "#bar{position:fixed;z-index:5;display:flex;flex-wrap:wrap;align-items:flex-start;gap:var(--mh-sp-3);"
    "max-width:calc(var(--mios-visible-width,100vw) - var(--mios-safe-left,env(safe-area-inset-left)) - var(--mios-safe-right,env(safe-area-inset-right)) - 2 * var(--mh-sp-3));"
    "top:calc(var(--mios-view-y,0px) + var(--mios-safe-top,env(safe-area-inset-top)) + var(--mh-sp-3));"
    "left:calc(var(--mios-view-x,0px) + var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3))}"
    "body[data-wide] #bar[data-place=top-center]{left:calc(var(--mios-view-x,0px) + var(--mios-visible-width,100vw) / 2);transform:translateX(-50%)}"
    "#bar.hide>:not(#handle){display:none}#bar.hide #handle{opacity:var(--mh-fold-opacity)}"
    # On a phone the folded handle leaves the desktop's own top bar free: it waits at the right edge, halfway down.
    "body:not([data-wide]) #bar.hide{top:calc(var(--mios-view-y,0px) + var(--mios-visible-height,100vh) / 2 - var(--mh-touch) / 2);left:auto;"
    "right:calc(var(--mios-safe-right,env(safe-area-inset-right)) + var(--mh-sp-1))}"
    "@media (prefers-reduced-motion: no-preference){#bar #handle{transition:opacity var(--mh-motion)}}"
    "#bar a,#bar button{all:unset;cursor:pointer;min-width:var(--mh-row);height:var(--mh-row);padding:0 var(--mh-sp-5);border-radius:var(--mh-pill);box-sizing:border-box;"
    "display:flex;align-items:center;justify-content:center;white-space:nowrap;background:var(--mh-raised);box-shadow:var(--mh-g-edge);"
    "color:var(--c-text);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
    "@media (pointer: coarse){#bar a,#bar button{min-width:var(--mh-touch);height:var(--mh-touch)}}"
    "#bar [hidden]{display:none}#bar [aria-pressed=true],#bar [aria-expanded=true]:not(#handle){outline:var(--mh-focus) solid var(--c-link)}"
    "#bar a:focus-visible,#bar button:focus-visible{outline:var(--mh-focus) solid var(--c-link)}"
    ".grp{position:relative;display:flex}"
    ".menu{position:absolute;z-index:6;top:calc(100% + var(--mh-sp-3));left:0;display:flex;flex-direction:column;gap:var(--mh-sp-2);"
    "min-width:var(--mh-menu-width);max-height:min(var(--mh-popover-max),var(--mios-menu-space,var(--mh-popover-max)));overflow:auto;box-sizing:border-box;padding:var(--mh-sp-3);border-radius:var(--mh-rad);"
    "background:var(--mh-raised);box-shadow:var(--mh-g-edge),var(--mh-elevation);-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
    "body:not([data-wide]) #bar .menu[data-menu-overlay]{position:fixed;top:calc(var(--mios-view-y,0px) + var(--mios-safe-top,env(safe-area-inset-top)) + var(--mh-sp-3));"
    "left:calc(var(--mios-view-x,0px) + var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3));"
    "max-width:calc(var(--mios-visible-width,100vw) - var(--mios-safe-left,env(safe-area-inset-left)) - var(--mios-safe-right,env(safe-area-inset-right)) - 2 * var(--mh-sp-3))}"
    ".menu[hidden]{display:none}#bar .menu button{justify-content:flex-start;background:var(--mh-hover);box-shadow:none;-webkit-backdrop-filter:none;backdrop-filter:none}"
    "#more{display:none}#more.open{display:flex}body[data-wide] #more{display:contents}body[data-wide] #morebtn{display:none}"
    # Unfolded into the bar on a wide screen, the More buttons are bar buttons again (the same glass capsule).
    "body[data-wide] #bar #more button{background:var(--mh-raised);box-shadow:var(--mh-g-edge);"
    "-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter)}"
    "#mic{color:var(--c-bad);align-self:center;padding:0 var(--mh-sp-4)}"
    "#mic svg{width:var(--mh-fs-icon);height:var(--mh-fs-icon);vertical-align:middle}"
    "#kbd{position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;border:0;padding:0;font-size:var(--mh-fs-lg)}"
    "#files{display:none}"
    # View-only embed (a live tile on another Portal page of this origin): the stream only, no input reaches it, and a
    # small glass pill until the first picture.
    "body[data-embed]{cursor:pointer}body[data-embed] #stream{pointer-events:none}body[data-embed] #retry{display:none}"
    "body[data-embed] #state{left:var(--mh-sp-4);top:auto;bottom:var(--mh-sp-4);transform:none;max-width:calc(100% - 2 * var(--mh-sp-4));"
    "padding:var(--mh-sp-2) var(--mh-sp-5);border-radius:var(--mh-pill);font-size:var(--mh-fs-xs);text-align:start}"
    "body[data-embed] #state p{margin:0}"
)

# The page script that every mode runs: fit the stream, say what is happening until the first picture, reconnect.
_PAGE_JS = """
var cfg=JSON.parse(document.getElementById("cfg").textContent),$=function(id){return document.getElementById(id);},
    f=$("stream"),view=$("view"),state=$("state"),kbd=$("kbd"),raf=0,last="",lastW=0,lastH=0,lastX=0,lastY=0,lastRemote="",asked=Date.now(),loaded=false,done=false,
    onReady=function(){},onFit=function(){},onRemote=function(){},onFrame=function(){};
function store(k,v){try{if(v===undefined)return localStorage.getItem(k);localStorage.setItem(k,v);}catch(e){return null;}}
// The glass' frost is in device pixels, as the desktop and the Portal home draw it (--mh-device-px, set on each fit).
// The canvas is the whole screen (100dvh in a tab, 100lvh as a Home Screen app) less a docked glass keyboard; the frame
// is out of flow, so its size never feeds back into what is measured. A device keyboard reduces the visual viewport. A pinch keeps the last canvas.
function nudgeFrame(){if(cfg.embed)return;try{var w=f.contentWindow;if(loaded&&w&&w.Event)w.dispatchEvent(new w.Event("resize"));}catch(e){}}
function editing(doc){
  try{
    var n=doc.activeElement;
    if(n&&n.tagName==="IFRAME")n=n.contentDocument.activeElement;
    return !!(n&&(n.isContentEditable||n.matches("input,textarea,select")));
  }catch(e){return true;}
}
// The Android WebView may commit after Guacamole's first size request.
// Preflight WebView requests on the first frame as well as later
// resizes. This is only a layout hint, never an authorization decision.
var earlyGrid=!cfg.embed&&window.top===window&&/Android/i.test(navigator.userAgent)&&
    /[; ]wv[); ]/i.test(navigator.userAgent);
var phoneState={},canLoad=false,largeControls=false;
function size(){raf=0;
  var installedWindow=!cfg.embed&&standaloneMode(window)&&window.top===window&&
      !document.documentElement.hasAttribute("data-mios-native-dock");
  document.documentElement.toggleAttribute("data-window-fit",installedWindow);
  var cw=view.clientWidth||window.innerWidth,ch=view.clientHeight||window.innerHeight;
  var css=getComputedStyle(view),edge=standaloneMode(window)||document.documentElement.hasAttribute("data-mios-native-dock"),
      safe=edge?(parseFloat(css.getPropertyValue("--screen-top"))||0)+(parseFloat(css.getPropertyValue("--screen-bottom"))||0):0;
  var visible=window.visualViewport;
  // Some standalone clients report zero safe-area values and a shorter visual
  // viewport. Only use additional space demonstrably inside this window. A
  // physically smaller host or a covered/zoomed window must not be enlarged.
  if(installedWindow&&visible&&visible.scale===1&&visible.height>0&&ch>visible.height&&
      Math.abs(visible.width-cw)<=2&&!visible.offsetTop&&!visible.offsetLeft&&!editing(document)&&
      !document.body.classList.contains("osk-docked")&&
      !(navigator.virtualKeyboard&&navigator.virtualKeyboard.boundingRect&&navigator.virtualKeyboard.boundingRect.height)){
    var hit=document.elementFromPoint(cw/2,ch-1);
    if(hit&&view.contains(hit))safe=Math.max(safe,ch-visible.height);
  }
  var c=canvasSize(cw,ch,window.innerWidth,window.innerHeight,visible,lastW,lastH,safe),w=c.w,h=c.h;
  var origin=canvasOrigin(cw,ch,c,window.visualViewport,lastX,lastY);
  if(document.body.classList.contains("osk-docked")&&(!window.visualViewport||window.visualViewport.scale===1)){
    var panel=document.querySelector(".mios-osk:not([hidden])");
    if(panel)h=Math.min(h,Math.max(1,Math.floor(panel.getBoundingClientRect().top-origin.y)));
  }
  if(w<1||h<1)return;
  lastW=w;lastH=h;lastX=origin.x;lastY=origin.y;
  var dpr=window.devicePixelRatio||1,rect=view.getBoundingClientRect(),vv=window.visualViewport,
      nativePhone=!cfg.embed&&(earlyGrid||document.documentElement.hasAttribute("data-mios-native-desktop"))&&
        phoneWindow(phoneState,later,cfg.phoneMax);
  if(vv&&vv.scale!==1&&phoneState.frame&&nativePhone)return;
  var gw=Math.abs(rect.width-w)<1?rect.width:w,gh=Math.abs(rect.height-h)<1?rect.height:h,
      maxW=cfg.maxW,maxH=cfg.maxH;
  // A Guacamole size acknowledgement does not include the compositor scale.
  // A user can request a touch-sized raster even if the host stays at 1x.
  // Keep enough room for the entire picture, without zooming pointer input.
  if(nativePhone&&largeControls){
    var limit=Math.floor(cfg.logicalShort*1.25)-1;
    if(gw<=gh)maxW=Math.min(maxW||limit,limit);
    else maxH=Math.min(maxH||limit,limit);
  }
  var grid=nativePhone&&settledGrid(phoneState,later,gw,gh,dpr,maxW,maxH,cfg.logicalShort);
  if($("touchsize"))$("touchsize").hidden=!nativePhone;
  if(!nativePhone){clearTimeout(phoneState.timer);clearTimeout(phoneState.leave);phoneState={};}
  else if(!grid)return; // wait for a measurable viewport before attaching the stream
  var r=grid||fit(w,h,dpr,cfg.maxW,cfg.maxH),
      key=w+"x"+h+"@"+dpr+"@"+origin.x+","+origin.y+"@"+(grid?r.pixels.join("x"):"auto");
  if(installedWindow&&!grid)r=wholeFrame(w,h,dpr,r);
  if(key===last)return;last=key;
  document.documentElement.style.setProperty("--mh-device-px",1/dpr+"px");
  document.documentElement.style.setProperty("--mios-view-x",origin.x+"px");
  document.documentElement.style.setProperty("--mios-view-y",origin.y+"px");
  document.documentElement.style.setProperty("--mios-visible-width",w+"px");
  document.documentElement.style.setProperty("--mios-visible-height",h+"px");
  f.style.width=r.width+"px";f.style.height=r.height+"px";f.style.left=(origin.x+r.left)+"px";f.style.top=(origin.y+r.top)+"px";
  f.style.transform=r.scale===1?"":"scale("+r.scale+")";
  if(grid)f.dataset.plannedScale120=String(grid.scale120);
  else delete f.dataset.plannedScale120;
  f.setAttribute("data-pixels",r.pixels.join("x"));onFit();nudgeFrame();
  if(canLoad&&!f.hasAttribute("src"))f.src=cfg.src;}
function later(){if(!raf)raf=requestAnimationFrame(size);}
window.addEventListener("resize",later);
if(window.visualViewport){window.visualViewport.addEventListener("resize",later);window.visualViewport.addEventListener("scroll",later);}
if(typeof ResizeObserver==="function")new ResizeObserver(later).observe(view);
window.addEventListener("pageshow",later);
window.addEventListener("focus",later);
document.addEventListener("focusin",later);
document.addEventListener("focusout",later);
if(typeof MutationObserver==="function")new MutationObserver(later).observe(document.documentElement,{attributes:true,attributeFilter:["data-mios-native-dock","data-mios-native-desktop"]});
window.addEventListener("orientationchange",function(){later();setTimeout(later,250);setTimeout(later,700);});
if(screen.orientation&&screen.orientation.addEventListener)screen.orientation.addEventListener("change",later);
size();
// The status: what is happening until the first picture, and what failed with a Retry, never a blank page.
function show(text,fail){state.hidden=!text;$("statetext").textContent=text;$("retry").hidden=!fail;state.setAttribute("data-fail",String(!!fail));}
show(cfg.signedIn?"Connecting to the desktop\\u2026":"",false);
function guac(){return findGuac(f.contentWindow);}
function look(){var g=guac(),d=null,login=false,remote="";
  try{login=!!f.contentWindow.document.querySelector(".login-ui input[type=password], .login-ui .login-fields");}catch(e){}
  try{d=g&&g.managed.client.getDisplay();if(d)remote=d.getWidth()+"x"+d.getHeight();}catch(e){d=null;}
  // The machine asks for its own user name or password in Guacamole's form: the wait for the first picture starts after it.
  var asks=!!(g&&g.managed.requiredParameters);if(asks)asked=Date.now();
  return {loaded:loaded,login:login&&!g,asks:asks,found:!!g,state:g&&g.managed.clientState?g.managed.clientState.connectionState:"",
          drawn:painted(d),remote:remote,ms:Date.now()-asked,limit:cfg.firstFrameS*1000};}
// A size alone is not a picture: Guacamole's layers start transparent, so only a painted pixel counts (a black desktop
// is opaque black, still a picture). The layer is sampled small, through a canvas of this page (same origin).
var probe=document.createElement("canvas");probe.width=probe.height=24;
function painted(d){try{if(!d||!(d.getWidth()>0&&d.getHeight()>0))return false;
  var c=d.getDefaultLayer().getCanvas();if(!c||!c.width||!c.height)return false;
  var x=probe.getContext("2d");x.clearRect(0,0,24,24);x.drawImage(c,0,0,24,24);
  var p=x.getImageData(0,0,24,24).data;for(var i=3;i<p.length;i+=4)if(p[i])return true;}catch(e){}
  return false;}
setInterval(function(){var sample=look(),st=stageOf(sample);document.body.setAttribute("data-stage",st.stage);
  if(st.stage!=="ok"&&f.dataset.framebuffer){
    delete f.dataset.framebuffer;
    document.body.dataset.displayAdaptive="unverified";
    document.body.dataset.displayResolution="pending";
    lastRemote="";
  }
  if(st.stage==="ok"){
    if(sample.remote!==lastRemote){lastRemote=sample.remote;later();nudgeFrame();onRemote();}
    if(!state.hidden)show("",false);
    if(!done){done=true;onReady();}onFrame();return;}
  if(st.fail)show(st.text,true);else if(st.stage==="prompt"&&!state.hidden)show("",false);},250);
f.addEventListener("load",function(){loaded=true;lastRemote="";later();nudgeFrame();});
// A pinch is the desktop's own (touchpad mode zooms the picture): the phone must not zoom the page around it, which would
// push the toolbar off the screen. Safari's gesture events do that; other browsers have none.
function holdPage(d){try{["gesturestart","gesturechange"].forEach(function(n){d.addEventListener(n,function(e){e.preventDefault();},{passive:false});});}catch(e){}}
// Safari also zooms the page to a focused field smaller than this size, and stays zoomed.
// Guacamole's tab with other open connections would cover the bottom corner.
function bigFields(d){try{var s=d.createElement("style");s.textContent="input,textarea,select{font-size:"+
  getComputedStyle(document.documentElement).getPropertyValue("--mh-fs-lg")+"!important}.client-panel{display:none!important}";d.head.appendChild(s);}catch(e){}}
if(!cfg.embed){holdPage(document);f.addEventListener("load",function(){holdPage(f.contentDocument);bigFields(f.contentDocument);});}
canLoad=true;if(last)f.src=cfg.src;
// Reconnect: a fresh page asks for a fresh sign-in; it happens by itself when the network returns or the app comes back
// and the connection has ended.
function again(){location.reload();}
$("retry").addEventListener("click",again);
function ended(){var s=look();return s.found&&/^(DISCONNECTED|CLIENT_ERROR|TUNNEL_ERROR)$/.test(s.state);}
window.addEventListener("online",function(){if(ended())again();});
document.addEventListener("visibilitychange",function(){if(document.visibilityState==="visible"){later();if(ended())again();}});
if(cfg.reconnectS>0)setInterval(function(){if(document.visibilityState==="visible"&&navigator.onLine!==false&&ended())again();},cfg.reconnectS*1000);
"""

# View-only embed: nothing reaches the desktop (the view is inert, the frame takes no pointer and never gets the focus);
# a click on the tile asks the Portal page that frames it (same origin only) to open the full desktop.
_EMBED_JS = """
view.inert=true;f.tabIndex=-1;
document.addEventListener("click",function(){try{if(window.parent!==window)window.parent.postMessage({type:"mios-desktop-open",href:cfg.open},location.origin);}catch(e){}});
"""

# The full page's controls: toolbar, the two keyboards, touch mode, files, Guacamole's menu, full screen, microphone light.
_CONTROLS_JS = """
var bar=$("bar"),full=$("full");
var phone=window.MiosOsk&&window.MiosOsk.mobile?window.MiosOsk.mobile(window):
  window.matchMedia("(pointer:coarse)").matches&&Math.min(window.innerWidth,window.innerHeight)<=cfg.phoneMax,
    // Shown on top of another machine's Portal (?own=1): that page is the whole screen, so a phone starts as an installed app does.
    covering=cfg.own&&window.parent!==window,installed=standaloneMode(window)||covering&&phone,
    immersive=immersiveDefault(installed,phone);
// Wide: a screen wider than a phone and taller than a short one shows every button; otherwise the rarer ones fold into More.
function wide(){var on=window.innerWidth>cfg.phoneMax&&window.innerHeight>cfg.shortAt;
  if(on)document.body.setAttribute("data-wide","");else document.body.removeAttribute("data-wide");}
window.addEventListener("resize",wide);wide();
// Keep expanded controls scrollable inside the measured visible canvas.
// If there is not one handle-height below the button in a cramped phone
// orientation, use an overlay from the safe top rather than an offscreen menu.
function fitMenus(){
  var bottom=lastY+lastH,minimum=$("handle").getBoundingClientRect().height;
  ["kmenu","more"].forEach(function(id){
    var m=$(id),open=id==="kmenu"?!m.hidden:m.classList.contains("open");
    if(!open)return;
    m.removeAttribute("data-menu-overlay");
    var available=bottom-m.getBoundingClientRect().top;
    if(available<minimum&&!document.body.hasAttribute("data-wide")){
      m.setAttribute("data-menu-overlay","");
      available=bottom-m.getBoundingClientRect().top;
    }
    m.style.setProperty("--mios-menu-space",Math.max(0,Math.floor(available))+"px");
  });
}
onFit=fitMenus;
function menus(except){[["kmenu","keys"],["more","morebtn"]].forEach(function(m){if(m[0]===except)return;
  var el=$(m[0]);if(m[0]==="more")el.classList.remove("open");else el.hidden=true;$(m[1]).setAttribute("aria-expanded","false");});}
// The toolbar folds to its handle after hideMs without a touch; the handle opens it again. An open menu keeps it up.
var timer=0;function wake(){bar.classList.remove("hide");$("handle").setAttribute("aria-expanded","true");clearTimeout(timer);
  timer=setTimeout(function(){if(!$("kmenu").hidden||$("more").classList.contains("open")){wake();return;}
    bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");},cfg.hideMs);}
bar.addEventListener("pointerdown",wake);$("handle").addEventListener("click",wake);wake();
document.addEventListener("pointerdown",function(e){if(!bar.contains(e.target))menus("");});
function apply(g){try{g.scope.$applyAsync();}catch(e){}}
// Guacamole sends the iframe's current viewport size itself. Observe the actual remote
// display aspect; the fixed software-capture profile may decline any resize. Do not claim
// adaptive resolution unless the reported frame really matches the viewport.
// On a phone the desktop has no bars even while the machine keeps another shape: it fills, and the pointer scrolls it.
var fillByDefault=phone,fillDisplay=fillByDefault,layoutChoice=fillByDefault;
function updateDisplayLayout(){
  var g=guac(),client=g&&g.managed&&g.managed.client;if(!client)return;
  try{
    var d=client.getDisplay(),props=g.managed.clientProperties,geometry=displayLayout(f.clientWidth,f.clientHeight,d.getWidth(),d.getHeight());
    if(!geometry||!props)return;
    document.body.setAttribute("data-display-aspect",geometry.matched?"matched":"letterboxed");
    var expected=(f.getAttribute("data-pixels")||"").split("x").map(Number),
      resolution=expected.length===2&&d.getWidth()===expected[0]&&d.getHeight()===expected[1];
    if(document.body.dataset.stage==="ok")f.dataset.framebuffer=d.getWidth()+"x"+d.getHeight();
    document.body.setAttribute("data-display-resolution",resolution?"matched":"different");
    document.body.setAttribute("data-display-adaptive",cfg.adaptiveDisplay&&resolution?"confirmed":cfg.adaptiveDisplay?"pending":"unverified");
    if(layoutChoice){
      if(setGuacLayout(props,geometry,fillDisplay)){apply(g);if(!fillDisplay)layoutChoice=false;}
      else {props.autoFit=true;apply(g);if(!fillByDefault){fillDisplay=false;layoutChoice=false;}}
    }
    $("layout").textContent=fillDisplay?"Fit entire desktop":"Fill screen (crop)";
    $("layout").setAttribute("aria-pressed",String(fillDisplay));
    $("layout").title="Remote "+d.getWidth()+" x "+d.getHeight()+
      (cfg.adaptiveDisplay&&resolution?"; adaptive resolution confirmed":geometry.matched?"; viewport aspect matches":"; fixed or not yet resized");
  }catch(e){}
}
$("touchsize").addEventListener("click",function(){
  if(this.hidden)return;
  // The previous plan is not an acknowledgement. An explicit change
  // starts a new negotiation without inheriting its scale constraints.
  clearTimeout(phoneState.timer);clearTimeout(phoneState.leave);phoneState={};
  largeControls=!largeControls;
  this.setAttribute("aria-pressed",String(largeControls));
  this.textContent=largeControls?"Restore automatic sizing":"Larger controls";
  menus("");later();
});
onRemote=updateDisplayLayout;
// Guacamole goes back to fitting by itself when it lays the desktop out again; a chosen fill stays.
onFrame=function(){if(!fillDisplay)return;var g=guac();if(g&&g.managed.clientProperties&&g.managed.clientProperties.autoFit)updateDisplayLayout();};
var priorFit=onFit;onFit=function(){priorFit();updateDisplayLayout();if(fillDisplay)setTimeout(updateDisplayLayout,300);};
$("layout").addEventListener("click",function(){fillDisplay=!fillDisplay;layoutChoice=true;menus("");updateDisplayLayout();});
// Touchpad: the finger moves the pointer, tap clicks, two fingers scroll, pinch zooms. Direct: the finger is the pointer,
// press and hold is the right click. Both are Guacamole's own touch handling; the choice is kept on this device.
var mode=store("mios.desktop.mode")||cfg.mode;
function showMode(){$("mode").textContent=mode==="direct"?"Direct touch":"Touchpad";
  var g=guac();if(g&&g.managed.clientProperties){g.managed.clientProperties.emulateAbsoluteMouse=(mode==="direct");apply(g);}}
// Only the interactive phone session starts with keys. A later rotation, redraw or
// reconnect must not undo an explicit choice made while the first frame loaded.
var choseKeys=false;
onReady=function(){
  showMode();updateDisplayLayout();
  if(!immersive&&!earlyGrid&&!document.documentElement.hasAttribute("data-mios-native-dock")&&!choseKeys&&osk&&window.MiosOsk.mobile&&window.MiosOsk.mobile(window))glassKeys(true);
};
$("mode").addEventListener("click",function(){mode=nextMode(mode);store("mios.desktop.mode",mode);showMode();});
// Keys reach the desktop as X11 keysyms through Guacamole's client: press(k) and release(k); send(k) is both.
function key(k,down){var g=guac();if(!g)return;g.managed.client.sendKeyEvent(down?1:0,k);}
function send(k){key(k,true);key(k,false);}
// The glass keyboard (/portal/osk.js): docked under the stream on a phone (the stream is fitted above it), floating on
// a tablet or computer; modifiers are held around the key it sends.
var osk=window.MiosOsk?window.MiosOsk.mount(document.body,{send:key,onAction:function(a){if(a==="device")deviceKeys(true);else glassKeys(false);},
  onLayout:function(o){document.documentElement.style.setProperty("--mios-osk-h",o.height+"px");
    if(o.visible&&o.docked)document.body.classList.add("osk-docked");else document.body.classList.remove("osk-docked");later();pressed();}}):null;
function pressed(){$("keys").setAttribute("aria-pressed",String(!!(osk&&osk.visible())||document.activeElement===kbd));}
function glassKeys(on){if(!osk)return;if(on){kbd.blur();osk.show();}else osk.hide();pressed();}
// The phone's own keyboard: a hidden field takes the typing and every character goes to the desktop as its keysym.
function deviceKeys(on){if(on){if(osk)osk.hide();kbd.value="";kbd.focus();}else kbd.blur();pressed();}
$("keys").addEventListener("click",function(){
  choseKeys=true;
  if((osk&&osk.visible())||document.activeElement===kbd){glassKeys(false);deviceKeys(false);menus("");return;}
  var m=$("kmenu"),open=m.hidden;menus("kmenu");m.hidden=!open;$("keys").setAttribute("aria-expanded",String(open));fitMenus();});
$("keys").addEventListener("pointerdown",function(e){if(document.activeElement===kbd)e.preventDefault();});
$("oskbtn").hidden=!osk;
$("oskbtn").addEventListener("click",function(){menus("");glassKeys(true);});
$("devbtn").addEventListener("click",function(){menus("");deviceKeys(true);});
kbd.addEventListener("beforeinput",function(e){
  if(e.inputType==="deleteContentBackward"){send(0xFF08);e.preventDefault();return;}
  if(e.inputType==="insertLineBreak"||e.inputType==="insertParagraph"){send(0xFF0D);e.preventDefault();return;}
  if(typeof e.data==="string"&&e.data){Array.from(e.data).forEach(function(c){send(keysymOf(c));});e.preventDefault();}});
kbd.addEventListener("blur",function(){pressed();later();});
kbd.addEventListener("focus",pressed);
$("morebtn").addEventListener("click",function(){var m=$("more"),open=!m.classList.contains("open");menus("more");
  m.classList.toggle("open",open);$("morebtn").setAttribute("aria-expanded",String(open));fitMenus();});
// Files go to the folder the connection shares; Menu opens Guacamole's menu (downloads, clipboard, input method).
$("filesbtn").addEventListener("click",function(){menus("");$("files").click();});
$("files").addEventListener("change",function(){var g=guac(),list=Array.from($("files").files||[]);
  if(!g||!list.length)return;
  try{var MC=g.ng.element(g.doc.body).injector().get("ManagedClient");list.forEach(function(file){MC.uploadFile(g.managed,file);});apply(g);}catch(e){}
  $("files").value="";});
$("menu").addEventListener("click",function(){menus("");var g=guac();if(!g)return;
  for(var s=g.scope,d=0;s&&d<12;d++,s=s.$parent){if(s.menu&&typeof s.menu==="object"){s.menu.shown=!s.menu.shown;apply(g);return;}}});
$("again").addEventListener("click",again);
// The microphone light: on while the remote app records (Guacamole opens the microphone only then), off when it stops.
var live=0;function light(){$("mic").hidden=live<=0;}
function watchMic(w){try{var md=w.navigator.mediaDevices;if(!md||md.__mios)return;var gum=md.getUserMedia.bind(md);md.__mios=1;
  md.getUserMedia=function(c){return gum(c).then(function(st){st.getAudioTracks().forEach(function(tr){live++;light();
    tr.addEventListener("ended",function(){live--;light();});var stop=tr.stop.bind(tr);tr.stop=function(){if(tr.readyState!=="ended"){live--;light();}stop();};});return st;});};}catch(e){}}
f.addEventListener("load",function(){watchMic(f.contentWindow);if(!immersive&&document.activeElement!==kbd)try{f.contentWindow.focus();}catch(e){}});
// A Home Screen app has no browser chrome; Full screen controls the actual
// immersive desktop (not the unsupported iOS element fullscreen API).
function setImmersive(on){
  immersive=!!on;full.textContent=immersive?"Exit full screen":"Full screen";
  full.setAttribute("aria-pressed",String(immersive));
  document.body.toggleAttribute("data-immersive",immersive);
  menus("");
  if(immersive){glassKeys(false);deviceKeys(false);clearTimeout(timer);
    bar.classList.add("hide");$("handle").setAttribute("aria-expanded","false");}
  else wake();
  later();
}
var canFull=!!(document.fullscreenEnabled&&document.documentElement.requestFullscreen);
if(installed||canFull){
  full.hidden=false;
  function nativeFullChanged(){
    var on=!!document.fullscreenElement;
    if(on!==immersive){choseKeys=true;setImmersive(on);}
  }
  full.addEventListener("click",function(){
    if(installed){choseKeys=true;setImmersive(!immersive);return;}
    // Request rejection must not hide keys, change the label, or claim
    // fullscreen. The actual browser state is authoritative (also on Escape).
    try{
      var action=document.fullscreenElement?document.exitFullscreen():document.documentElement.requestFullscreen({navigationUI:"hide"});
      Promise.resolve(action).then(nativeFullChanged,function(){});
    }catch(e){}
  });
  if(!installed&&canFull)document.addEventListener("fullscreenchange",nativeFullChanged);

}
setImmersive(immersive);
showMode();
// The Portal underneath closes its layer on Back, and tells the phone's safe area, which a frame cannot read itself.
function tellPortal(what){window.parent.postMessage({mios:what},"*");}
if(covering){
  $("back").addEventListener("click",function(e){e.preventDefault();tellPortal("desktop-close");});
  window.addEventListener("message",function(e){var d=e.data;
    if(e.source!==window.parent||cfg.parents.indexOf(e.origin)<0||!d||d.mios!=="insets")return;
    var css=document.documentElement.style,most=Math.max(window.innerWidth,window.innerHeight);
    function px(n){n=Number(n);return (n>=0&&n<=most?n:0)+"px";}
    css.setProperty("--mios-safe-top",px(d.top));css.setProperty("--mios-safe-right",px(d.right));
    css.setProperty("--mios-safe-bottom",px(d.bottom));css.setProperty("--mios-safe-left",px(d.left));
    fitMenus();});
  tellPortal("desktop-ready");
}
"""

_BROWSER_PIP_JS = r"""
// Only the interactive, same-origin client is a PiP source. Never create a
// second tunnel or sample a login screen, an iframe surface or the browser UI.
(function desktopPictureInPicture(){
  var button=$("pip"),active=null,root=document.documentElement;
  if(!button||cfg.embed||!cfg.signedIn)return;
  function nativeView(){return root.hasAttribute("data-mios-native-dock");}
  function live(){
    if(nativeView()||document.body.dataset.stage!=="ok"||!state.hidden||!navigator.onLine)return null;
    try{
      if(f.contentWindow.location.origin!==location.origin||Array.from(f.contentDocument.querySelectorAll("input[type=password]")).some(function(n){return n.getClientRects().length;}))return null;
      var g=guac(),m=g&&g.managed;
      if(!m||m.requiredParameters||!m.clientState||m.clientState.connectionState!=="CONNECTED")return null;
      var d=m.client.getDisplay();
      return d&&typeof d.flatten==="function"&&d.getWidth()>0&&d.getHeight()>0?d:null;
    }catch(e){return null;}
  }
  function method(v){
    if(!HTMLCanvasElement.prototype.captureStream)return "";
    if(document.pictureInPictureEnabled&&typeof v.requestPictureInPicture==="function")return "standard";
    try{
      if(typeof v.webkitSupportsPresentationMode==="function"&&typeof v.webkitSetPresentationMode==="function"&&
          v.webkitSupportsPresentationMode("picture-in-picture"))return "webkit";
    }catch(e){}
    return "";
  }
  function present(v){
    return document.pictureInPictureElement===v||v.webkitPresentationMode==="picture-in-picture";
  }
  function refresh(){
    button.hidden=nativeView()||document.body.dataset.stage!=="ok";
    if(active&&(!live()||live()!==active.display))stop(active,false);
  }
  function unavailable(){
    button.textContent="PiP unavailable here";button.setAttribute("aria-pressed","false");
    button.title="This browser or Home Screen app could not show live video in picture-in-picture.";
    button.setAttribute("aria-label",button.title);
    wake();
  }
  function stop(s,fail){
    if(!s||s!==active)return;
    active=null;
    clearInterval(s.tick);clearTimeout(s.deadline);
    if(s.auth)s.auth.abort();
    if(s.lock)s.lock.abort();
    var v=s.video;
    // Clear first, so a browser retaining its last frame cannot expose it.
    if(s.ctx){s.ctx.fillStyle="black";s.ctx.fillRect(0,0,s.canvas.width,s.canvas.height);}
    try{
      if(document.pictureInPictureElement===v)document.exitPictureInPicture().catch(function(){});
      else if(v.webkitPresentationMode==="picture-in-picture")v.webkitSetPresentationMode("inline");
    }catch(e){}
    v.pause();
    if(s.stream)s.stream.getTracks().forEach(function(track){track.stop();});
    v.srcObject=null;v.remove();s.canvas.width=s.canvas.height=0;
    button.textContent="Picture in picture";button.removeAttribute("title");
    button.removeAttribute("aria-label");button.setAttribute("aria-pressed","false");
    if(fail)unavailable();
  }
  function proof(s){
    if(s.auth||s!==active)return;
    // This resource is protected by the Portal session even on older servers.
    // Conditional GET checks authorization before the ETag, never a second login.
    var req=s.auth=new AbortController(),headers=s.tag?{"If-None-Match":s.tag}:{};
    var timeout=setTimeout(function(){req.abort();},4000);
    fetch("/portal/home.js",{credentials:"same-origin",mode:"same-origin",redirect:"error",
        cache:"no-store",signal:req.signal,headers:headers}).then(function(r){
      if(s!==active||s.auth!==req)return;
      if(r.body)r.body.cancel().catch(function(){});
      if(!(r.status===304&&s.tag)&&!(r.status===200&&/javascript/.test(r.headers.get("Content-Type")||""))){
        stop(s,true);return;
      }
      s.tag=r.headers.get("ETag")||s.tag;s.valid=s.expires=Date.now()+10000;
    }).catch(function(){if(s.auth===req)stop(s,true);}).finally(function(){
      clearTimeout(timeout);if(s.auth===req)s.auth=null;
    });
  }
  // flatten() allocates a full-resolution copy. For a large display, read
  // bounded scanlines straight from the client's already-flushed visible
  // layers into the same small output canvas. Never resize the remote display.
  var frameLimit=4194304,secondLimit=8000000;
  function dimensions(w,h){
    return Number.isInteger(w)&&Number.isInteger(h)&&w>0&&h>0&&Math.max(w,h)<=4096;
  }
  function scanPlan(d,w,h,c){
    var base=d.getDefaultLayer(),seen=new Set(),layers=[],work=0,lines=0;
    var scale=Math.min(c.width/w,c.height/h),ox=(c.width-w*scale)/2,oy=(c.height-h*scale)/2;
    if(!base||base.width!==w||base.height!==h)throw Error();
    function visit(layer,x,y,opacity,depth){
      if(!layer||depth>16||seen.has(layer)||seen.size>=64)throw Error();
      seen.add(layer);
      if(!Number.isSafeInteger(x)||!Number.isSafeInteger(y)||!Number.isFinite(layer.alpha)||
          layer.alpha<0||layer.alpha>255)throw Error();
      var alpha=opacity*layer.alpha/255;
      if(!alpha||layer.width===0||layer.height===0)return;
      // Do not silently omit a transformed or inaccessible window.
      var matrix=layer.matrix;
      if(!dimensions(layer.width,layer.height)||!layer.children||
          matrix&&(matrix.length!==6||[1,0,0,1,0,0].some(function(n,i){return matrix[i]!==n;})))throw Error();
      var l=Math.max(0,x),t=Math.max(0,y),r=Math.min(w,x+layer.width),b=Math.min(h,y+layer.height);
      if(r>l&&b>t){
        var source=layer.getCanvas();
        if(!source||source.ownerDocument!==f.contentDocument||source.localName!=="canvas"||
           source.width<layer.width||source.height<layer.height)throw Error();
        var top=Math.round(oy+t*scale),rows=Math.round(oy+b*scale)-top;
        var left=Math.round(ox+l*scale),cols=Math.round(ox+r*scale)-left;
        if(rows>0&&cols>0){
          work+=(r-l)*rows;
          lines+=rows;
          if(work>frameLimit||lines>2048)throw Error();
          layers.push({source:source,sx:l-x,sy:t-y,sw:r-l,sh:b-t,left:left,top:top,
            cols:cols,rows:rows,alpha:alpha});
        }
      }
      var children=[];
      for(var id in layer.children){
        if(!Object.prototype.hasOwnProperty.call(layer.children,id))continue;
        var child=layer.children[id];
        if(!child||!Number.isFinite(child.z)||children.length>=64)throw Error();
        children.push(child);
      }
      children.sort(function(a,b){
        if(a.z!==b.z)return a.z-b.z;
        var order=a.getElement().compareDocumentPosition(b.getElement());
        if(order&Node.DOCUMENT_POSITION_DISCONNECTED)throw Error();
        return order&Node.DOCUMENT_POSITION_FOLLOWING?-1:1;
      });
      children.forEach(function(child){visit(child,x+child.x,y+child.y,alpha,depth+1);});
    }
    visit(base,0,0,1,0);
    if(!work)throw Error();
    return {work:work,layers:layers};
  }
  function paintRows(ctx,plan){
    ctx.save();
    try{
      ctx.imageSmoothingEnabled=false;
      plan.layers.forEach(function(l){
        ctx.globalAlpha=l.alpha;
        for(var i=0;i<l.rows;i++){
          var sy=l.sy+Math.floor((i+0.5)*l.sh/l.rows);
          ctx.drawImage(l.source,l.sx,sy,l.sw,1,l.left,l.top+i,l.cols,1);
        }
      });
    }finally{ctx.restore();}
  }
  function budget(s,now,cost){
    if(cost<1||cost>frameLimit)return false;
    s.recent=s.recent.filter(function(r){return now-r.time<1000;});
    var used=s.recent.reduce(function(total,r){return total+r.work;},0);
    if(s.recent.length>=6||used+cost>secondLimit)return false;
    s.recent.push({time:now,work:cost});
    s.next=now+Math.max(1000/6,1000*cost/secondLimit);
    return true;
  }
  function draw(s){
    if(s!==active)return;
    if(live()!==s.display||s.stream&&!s.stream.active){stop(s,true);return;}
    if(!s.valid)return; // awaiting the initial proof or an online network handoff
    if(Date.now()>s.valid){stop(s,true);return;}
    if(s.valid-Date.now()<5000)proof(s);
    var d=s.display,w=d.getWidth(),h=d.getHeight();
    if(!dimensions(w,h)){stop(s,true);return;}
    var now=performance.now();
    if(now<s.next)return;
    try{
      var c=s.canvas,x=s.ctx,plan=w*h>frameLimit?scanPlan(d,w,h,c):null;
      if(!budget(s,now,plan?plan.work:w*h))return;
      x.fillStyle="black";x.fillRect(0,0,c.width,c.height);
      if(plan)paintRows(x,plan);
      else{
        var picture=d.flatten(),scale=Math.min(c.width/w,c.height/h),dw=w*scale,dh=h*scale;
        x.drawImage(picture,(c.width-dw)/2,(c.height-dh)/2,dw,dh);
      }
      // A foreign-origin layer taints the output. Stop instead of serving a stale frame.
      x.getImageData(0,0,1,1);
      if(!s.stream){
        s.stream=c.captureStream(6);
        var track=s.stream.getVideoTracks()[0];
        if(!track)throw Error();
        track.addEventListener("ended",function(){stop(s,true);});
        s.video.srcObject=s.stream;
        s.video.play().catch(function(){stop(s,true);});
      }
    }catch(e){stop(s,true);}
  }
  function entered(s){
    if(s!==active||!present(s.video))return;
    clearTimeout(s.deadline);s.entered=true;
    button.textContent="Exit picture in picture";button.setAttribute("aria-pressed","true");
    menus("");
  }
  function open(s){
    if(s!==active||live()!==s.display||!s.valid||Date.now()>s.valid||document.hidden){stop(s,true);return;}
    var v=s.video;
    if(v.readyState<1)return;
    var api=method(v);
    if(!api){stop(s,true);return;}
    clearTimeout(s.deadline);
    s.deadline=setTimeout(function(){if(!present(v))stop(s,true);else entered(s);},3500);
    try{
      if(api==="standard")v.requestPictureInPicture().then(function(){entered(s);},function(){stop(s,true);});
      else v.webkitSetPresentationMode("picture-in-picture");
    }catch(e){stop(s,true);}
  }
  button.addEventListener("click",function(e){
    if(!e.isTrusted||document.hidden||nativeView())return;
    if(active){
      if(active.entered||present(active.video))stop(active,false);
      else if(active.ready)open(active);
      return;
    }
    var d=live(),v=document.createElement("video");
    if(!d||!HTMLCanvasElement.prototype.captureStream||
       (!document.pictureInPictureEnabled&&!v.webkitSetPresentationMode)){unavailable();return;}
    var c=document.createElement("canvas"),w=d.getWidth(),h=d.getHeight();
    if(!dimensions(w,h)){unavailable();return;}
    var ratio=Math.min(1,960/Math.max(w,h),Math.sqrt(518400/(w*h)));
    c.width=Math.max(1,Math.floor(w*ratio));c.height=Math.max(1,Math.floor(h*ratio));
    var s=active={display:d,canvas:c,ctx:c.getContext("2d",{alpha:false}),video:v,
        next:0,recent:[],valid:0,expires:Date.now()+10000,stream:null,tag:"",entered:false,ready:false};
    if(!s.ctx){stop(s,true);return;}
    v.muted=true;v.defaultMuted=true;v.playsInline=true;v.autoplay=false;v.controls=false;
    v.setAttribute("aria-hidden","true");v.tabIndex=-1;
    v.style.cssText="position:fixed;inset:0;width:1px;height:1px;opacity:0;pointer-events:none";
    document.body.appendChild(v);
    button.textContent="Preparing PiP…";button.removeAttribute("aria-label");
    v.addEventListener("loadedmetadata",function(){
      if(active!==s)return;
      s.ready=true;button.textContent="Open picture in picture";wake();
      // Some WebKit versions consume activation while the first frame is prepared.
      // In that case require another deliberate tap, never an automatic retry.
      if(navigator.userActivation&&navigator.userActivation.isActive)open(s);
    },{once:true});
    v.addEventListener("enterpictureinpicture",function(){entered(s);});
    v.addEventListener("leavepictureinpicture",function(){stop(s,false);});
    v.addEventListener("webkitpresentationmodechanged",function(){
      if(present(v))entered(s);else if(s.entered)stop(s,false);
    });
    v.addEventListener("error",function(){stop(s,true);});
    s.deadline=setTimeout(function(){stop(s,true);},15000);
    proof(s);s.tick=setInterval(function(){
      if(Date.now()>s.expires)stop(s,true);
      else draw(s);
    },100);
    // Use only pre-existing idle-detection permission, never request a new grant.
    if(window.IdleDetector&&navigator.permissions)navigator.permissions.query({name:"idle-detection"}).then(function(p){
      if(s!==active||p.state!=="granted")return;
      var lock=new IdleDetector();s.lock=new AbortController();
      lock.addEventListener("change",function(){if(lock.screenState==="locked")stop(s,false);});
      lock.start({threshold:60000,signal:s.lock.signal}).catch(function(){stop(s,false);});
    }).catch(function(){});
  });
  new MutationObserver(refresh).observe(document.body,{attributes:true,attributeFilter:["data-stage"]});
  new MutationObserver(refresh).observe(root,{attributes:true,attributeFilter:["data-mios-native-dock"]});
  function end(){stop(active,false);}
  // A route change need not tear down a healthy Guacamole tunnel. Recheck
  // access before sampling more pixels. Actual offline or lost clients end PiP.
  function handoff(){
    var s=active;
    if(!s)return;
    if(live()!==s.display){stop(s,false);return;}
    // Do not reuse an in-flight pre-handoff authorization response.
    if(s.auth){s.auth.abort();s.auth=null;}
    s.valid=0;
    proof(s);
  }
  if(navigator.connection&&navigator.connection.addEventListener)
    navigator.connection.addEventListener("change",handoff);
  window.addEventListener("online",handoff);
  window.addEventListener("pagehide",end);window.addEventListener("offline",end);
  document.addEventListener("freeze",end);
  f.addEventListener("load",end);
  document.addEventListener("visibilitychange",function(){
    if(document.hidden&&active&&!present(active.video))end();
    else if(active)draw(active);
  });
  refresh();
})();
"""

# The glass on-screen keyboard's CSS, injected once by MiosOsk.mount. Only shared Portal variables (glass_head or
# /portal/glass.css must be on the page): the panel is the Portal glass, the keys its inner surfaces.
_OSK_CSS = (
    ".mios-osk{position:fixed;z-index:4;left:0;right:0;bottom:0;box-sizing:border-box;display:flex;flex-direction:column;gap:var(--mh-sp-2);"
    "min-height:min-content;max-height:100vh;max-height:100dvh;"
    "padding:var(--mh-sp-1) calc(var(--mios-safe-right,env(safe-area-inset-right)) + var(--mh-sp-3)) calc(var(--mios-safe-bottom,env(safe-area-inset-bottom)) + var(--mh-sp-3)) calc(var(--mios-safe-left,env(safe-area-inset-left)) + var(--mh-sp-3));"
    "border-radius:var(--mh-rad) var(--mh-rad) 0 0;background:var(--mh-raised);color:var(--c-text);box-shadow:var(--mh-g-edge),var(--mh-elevation);"
    "-webkit-backdrop-filter:var(--mh-g-filter);backdrop-filter:var(--mh-g-filter);font:var(--mh-fs-lg)/var(--mh-line-height-tight) var(--mh-font-sans);"
    "touch-action:none;user-select:none;-webkit-user-select:none;-webkit-touch-callout:none;-webkit-tap-highlight-color:transparent}"
    ".mios-osk[hidden]{display:none}"
    # A short embedded console can be smaller than the keyboard's normal row minimums.
    ".mios-osk[data-compact],.mios-osk[data-compact] :is(.mios-osk-rows,.mios-osk-row){min-height:0}"
    ".mios-osk[data-float=true]{left:50%;right:auto;transform:translateX(-50%);max-width:calc(100vw - 2 * var(--mh-sp-8));"
    "bottom:calc(var(--mios-safe-bottom,env(safe-area-inset-bottom)) + var(--mh-sp-8));border-radius:var(--mh-rad);padding:var(--mh-sp-1) var(--mh-sp-4) var(--mh-sp-4)}"
    ".mios-osk-head{display:flex;align-items:center;gap:var(--mh-sp-3);min-height:var(--mh-compact)}"
    ".mios-osk-grip{flex:1;align-self:stretch;display:flex;align-items:center;justify-content:center;cursor:ns-resize;touch-action:none}"
    ".mios-osk-grip::before{content:\"\";width:var(--mh-sp-12);height:var(--mh-sp-2);border-radius:var(--mh-pill);background:var(--mh-line)}"
    ".mios-osk-grip:focus-visible{outline:var(--mh-focus) solid var(--c-link);border-radius:var(--mh-pill)}"
    ".mios-osk-rows{flex:1;display:flex;flex-direction:column;gap:var(--mh-sp-2);min-height:min-content}"
    ".mios-osk-row{flex:1;display:flex;gap:var(--mh-sp-2);min-height:var(--mh-compact);container-type:inline-size}"
    ".mios-osk button{all:unset;box-sizing:border-box;flex:1 1 0;min-width:0;display:flex;align-items:center;justify-content:center;overflow:hidden;"
    "white-space:nowrap;text-overflow:ellipsis;cursor:pointer;border-radius:var(--mh-rad-in);background:var(--mh-hover);box-shadow:var(--mh-g-edge);"
    "color:inherit;font:inherit;touch-action:none}"
    # A named key's label (Super, Ctrl, ?123) grows with its row up to fs_sm, so a phone's narrow keys still show it whole.
    ".mios-osk-rows button[data-named]{font-size:min(var(--mh-fs-sm),calc(var(--mh-osk-label-fluid) * 1cqi));padding:0 var(--mh-sp-1)}"
    ".mios-osk-head button{flex:0 0 auto;min-height:var(--mh-compact);padding:0 var(--mh-sp-5);border-radius:var(--mh-pill);font-size:var(--mh-fs-sm)}"
    ".mios-osk button.down{background:var(--c-glow);box-shadow:var(--mh-g-edge),inset 0 0 0 var(--mh-focus) var(--mh-line)}"
    ".mios-osk button[data-on=\"1\"]{outline:var(--mh-focus) solid var(--c-link);outline-offset:calc(-1 * var(--mh-focus))}"
    ".mios-osk button[data-on=\"2\"]{background:color-mix(in srgb,var(--accent) var(--mh-active-mix),transparent);"
    "outline:var(--mh-focus) solid var(--c-link);outline-offset:calc(-1 * var(--mh-focus))}"
    ".mios-osk-side{display:none;position:absolute;top:0;bottom:0;right:0;width:var(--mh-sp-6);cursor:ew-resize;touch-action:none}"
    ".mios-osk[data-float=true] .mios-osk-side{display:block}"
    "@media (pointer: coarse){.mios-osk-side{width:var(--mh-sp-10)}}"
    "@media (prefers-reduced-motion: no-preference){.mios-osk button{transition:background var(--mh-motion)}}"
)

# MiosOsk: the glass on-screen keyboard, a framework-free module served at GET /portal/osk.js (osk_js).
# API (also in this file's AI-hint):
#   MiosOsk.mount(container, {send(keysym, pressed), onAction(name)?, onLayout({visible, docked, height})?, dvh?, px?,
#                 repeat?, floatAt?, storage?}) -> {el, engine, show(), hide(), toggle(), visible(), layout(), destroy()}
#   MiosOsk.engine(send, {repeat?, setTimeout?, clearTimeout?, onChange?, onAction?}) -> {down(id), up(), tap(id), mods,
#                 caps, layer, symOf(id)}: the keyboard without a DOM (node runs it in test_mios_portal_app.py).
#   MiosOsk.KEYSYMS, MiosOsk.LAYERS, MiosOsk.LABELS, MiosOsk.DEFAULTS ([portal.app]), MiosOsk.keysym(id).
# Modifiers (Ctrl, Alt, Super, Shift) are sticky: one tap holds them for the next key, a second tap locks them, a third
# releases them; a key sends press(mods...), press(key), [repeat: release+press(key) after repeat[0] ms, then every
# repeat[1] ms], release(key), release(mods, reversed). Caps is local (letters go as their capital keysym).
_OSK_JS = r"""(function(root){"use strict";
var DEFAULTS=__MIOS_OSK_DEFAULTS__,CSS=__MIOS_OSK_CSS__;
var K={Esc:0xFF1B,Tab:0xFF09,Enter:0xFF0D,Bksp:0xFF08,Del:0xFFFF,Ins:0xFF63,Home:0xFF50,End:0xFF57,PgUp:0xFF55,PgDn:0xFF56,
  Left:0xFF51,Up:0xFF52,Right:0xFF53,Down:0xFF54,PrtSc:0xFF61,Menu:0xFF67,Space:0x20,
  Shift:0xFFE1,Ctrl:0xFFE3,Alt:0xFFE9,Super:0xFFEB};
for(var n=1;n<=12;n++)K["F"+n]=0xFFBD+n;
var MODS=["Ctrl","Alt","Super","Shift"],ACTIONS={Device:"device",Hide:"hide"};
var REPEATS={Bksp:1,Del:1,Left:1,Up:1,Right:1,Down:1,Space:1,Enter:1,Tab:1,PgUp:1,PgDn:1};
var LABELS={Esc:"Esc",Tab:"Tab",Enter:"Enter",Bksp:"⌫",Del:"Del",Ins:"Ins",Home:"Home",End:"End",PgUp:"PgUp",PgDn:"PgDn",
  Left:"←",Up:"↑",Right:"→",Down:"↓",PrtSc:"PrtSc",Menu:"Menu",Space:"Space",Shift:"⇧ Shift",Ctrl:"Ctrl",Alt:"Alt",
  Super:"Super",Caps:"Caps",abc:"abc",sym:"?123",fn:"Fn",Combo:"Ctrl+Alt+Del",Device:"Device keyboard",Hide:"Hide"};
var LAYERS={
  abc:[["Esc","1","2","3","4","5","6","7","8","9","0","Bksp:1.5"],
       ["Tab:1.5","q","w","e","r","t","y","u","i","o","p","Del"],
       ["Caps:1.75","a","s","d","f","g","h","j","k","l","Enter:1.75"],
       ["Shift:2","z","x","c","v","b","n","m",",",".","Up","/"],
       ["sym:1.5","fn:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4","Left","Down","Right"]],
  sym:[["`","!","@","#","$","%","^","&","*","(",")","Bksp:1.5"],
       ["Tab:1.5","~","-","_","=","+","[","]","{","}","\\","|"],
       ["Esc:1.75",";",":","'","\"","<",">","?","/","€","Enter:1.75"],
       ["Shift:2","£","¥","§","°","±","µ","¿","¡","Up","Del"],
       ["abc:1.5","fn:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4","Left","Down","Right"]],
  fn:[["F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12"],
      ["Esc","Tab","Ins","Home","PgUp","PrtSc","Bksp:1.5"],
      ["Combo:2","Del","End","PgDn","Menu","Enter:1.5"],
      ["Shift:1.5","Caps","Left","Up","Down","Right"],
      ["abc:1.5","sym:1.25","Ctrl:1.25","Super:1.25","Alt:1.25","Space:4"]]};
function cell(s){var m=/^(.+):([0-9.]+)$/.exec(s);return m?{id:m[1],w:+m[2]}:{id:s,w:1};}
function single(id){return Array.from(id).length===1;}
function charSym(ch){var c=ch.codePointAt(0);if(c>=0x20&&c<=0x7E||c>=0xA0&&c<=0xFF)return c;return 0x01000000|c;}
function keysym(id){if(Object.prototype.hasOwnProperty.call(K,id))return K[id];return single(id)?charSym(id):null;}
function engine(send,o){o=o||{};
  var later=o.setTimeout||function(f,ms){return setTimeout(f,ms);},stop=o.clearTimeout||function(t){clearTimeout(t);},
      rep=Array.isArray(o.repeat)?o.repeat:DEFAULTS.repeat;
  var e={mods:{Ctrl:0,Alt:0,Super:0,Shift:0},caps:false,layer:"abc",held:null,timer:null};
  function changed(){if(o.onChange)o.onChange(e);}
  function release(){MODS.forEach(function(m){if(e.mods[m]===1)e.mods[m]=0;});changed();}
  e.symOf=function(id){var k=keysym(id);if(k===null)return null;
    if(/^[a-z]$/.test(id)&&(e.mods.Shift||(e.caps&&!(e.mods.Ctrl||e.mods.Alt||e.mods.Super))))k=id.toUpperCase().charCodeAt(0);
    return k;};
  function again(){if(!e.held)return;send(e.held.k,false);send(e.held.k,true);e.timer=later(again,rep[1]);}
  e.down=function(id){
    if(e.held)e.up();
    if(MODS.indexOf(id)>=0){e.mods[id]=(e.mods[id]+1)%3;changed();return;}
    if(id==="Caps"){e.caps=!e.caps;changed();return;}
    if(LAYERS[id]){e.layer=id;changed();return;}
    if(ACTIONS[id]){if(o.onAction)o.onAction(ACTIONS[id]);return;}
    if(id==="Combo"){[K.Ctrl,K.Alt,K.Del].forEach(function(k){send(k,true);});[K.Del,K.Alt,K.Ctrl].forEach(function(k){send(k,false);});release();return;}
    var k=e.symOf(id);if(k===null)return;
    var mods=MODS.filter(function(m){return e.mods[m];});
    e.held={id:id,k:k,mods:mods};
    mods.forEach(function(m){send(K[m],true);});send(k,true);
    if(REPEATS[id]||single(id))e.timer=later(again,rep[0]);};
  e.up=function(){if(!e.held)return;if(e.timer!==null)stop(e.timer);e.timer=null;var h=e.held;e.held=null;send(h.k,false);
    h.mods.slice().reverse().forEach(function(m){send(K[m],false);});release();};
  e.tap=function(id){e.down(id);e.up();};
  return e;}
function clamp(x,a,b){return Math.min(b,Math.max(a,x));}
// Use the same short-side breakpoint for a phone in either orientation. A narrow
// browser window with a mouse keeps the wide client's manual keyboard controls.
function mobile(win){
  return !!(win.matchMedia&&win.matchMedia("(pointer:coarse)").matches&&
    Math.min(win.innerWidth,win.innerHeight)<=DEFAULTS.floatAt);
}
function mount(container,o){o=o||{};
  if(typeof o.send!=="function")throw new TypeError("MiosOsk.mount needs send(keysym, pressed)");
  var doc=container.ownerDocument||document,win=doc.defaultView||window,dvh=o.dvh||DEFAULTS.dvh,px=o.px||DEFAULTS.px,
      floatAt=o.floatAt||DEFAULTS.floatAt,key=o.storage||"mios.osk";
  function store(k,v){try{if(v===undefined)return win.localStorage.getItem(key+"."+k);win.localStorage.setItem(key+"."+k,v);}catch(e){return null;}}
  if(!doc.getElementById("mios-osk-css")){var st=doc.createElement("style");st.id="mios-osk-css";st.textContent=CSS;doc.head.appendChild(st);}
  var el=doc.createElement("div");el.className="mios-osk";el.hidden=true;el.setAttribute("role","group");el.setAttribute("aria-label","On-screen keyboard");
  var head=doc.createElement("div"),grip=doc.createElement("div"),rows=doc.createElement("div"),side=doc.createElement("div");
  head.className="mios-osk-head";grip.className="mios-osk-grip";rows.className="mios-osk-rows";side.className="mios-osk-side";side.setAttribute("aria-hidden","true");
  grip.setAttribute("role","separator");grip.setAttribute("aria-orientation","horizontal");grip.setAttribute("aria-label","Drag to resize the keyboard");grip.tabIndex=0;
  function button(c){var b=doc.createElement("button");b.type="button";b.tabIndex=-1;b.setAttribute("data-k",c.id);
    if(!single(c.id))b.setAttribute("data-named","");if(c.w!==1)b.style.flexGrow=String(c.w);b.textContent=LABELS[c.id]||c.id;
    b.setAttribute("aria-label",LABELS[c.id]||c.id);return b;}
  head.appendChild(button({id:"Device",w:1}));head.appendChild(grip);head.appendChild(button({id:"Hide",w:1}));
  el.appendChild(head);el.appendChild(rows);el.appendChild(side);container.appendChild(el);
  var shown="";
  function render(){
    if(shown!==eng.layer){shown=eng.layer;rows.textContent="";
      LAYERS[eng.layer].forEach(function(r){var row=doc.createElement("div");row.className="mios-osk-row";
        r.forEach(function(s){row.appendChild(button(cell(s)));});rows.appendChild(row);});}
    var up=eng.mods.Shift||eng.caps;
    Array.prototype.forEach.call(el.querySelectorAll("button[data-k]"),function(b){var id=b.getAttribute("data-k");
      if(/^[a-z]$/.test(id))b.textContent=up?id.toUpperCase():id;
      var on=MODS.indexOf(id)>=0?eng.mods[id]:(id===eng.layer?1:(id==="Caps"&&eng.caps?2:0));
      if(on)b.setAttribute("data-on",String(on));else b.removeAttribute("data-on");
      if(MODS.indexOf(id)>=0||id==="Caps")b.setAttribute("aria-pressed",String(!!on));});}
  var eng=engine(o.send,{repeat:o.repeat,onChange:render,onAction:function(a){if(a==="hide")api.hide();if(o.onAction)o.onAction(a);}});
  var hPct=parseFloat(store("h"))||dvh[0],wPx=parseFloat(store("w"))||px[0],active=null;
  function floating(){return Math.min(win.innerWidth,win.innerHeight)>floatAt;}
  function layout(){var fl=floating();el.setAttribute("data-float",String(fl));
    hPct=clamp(hPct,dvh[1],dvh[2]);wPx=clamp(wPx,px[1],px[2]);
    el.removeAttribute("data-compact");
    el.style.height=Math.round(hPct*win.innerHeight/100)+"px";el.style.width=fl?Math.round(wPx)+"px":"";
    var maxDock=Math.floor(dvh[2]*win.innerHeight/100);
    if(!fl&&el.offsetHeight>maxDock){el.setAttribute("data-compact","");el.style.height=maxDock+"px";}
    if(o.onLayout)o.onLayout({visible:!el.hidden,docked:!fl,height:el.hidden?0:el.offsetHeight});}
  function save(){store("h",String(Math.round(hPct*10)/10));store("w",String(Math.round(wPx)));}
  function resize(ev,axis){var t=ev.currentTarget,y0=ev.clientY,x0=ev.clientX,h0=hPct,w0=el.offsetWidth;
    try{t.setPointerCapture(ev.pointerId);}catch(e){}
    function move(m){if(axis==="h")hPct=clamp(h0+(y0-m.clientY)/win.innerHeight*100,dvh[1],dvh[2]);else wPx=clamp(w0+2*(m.clientX-x0),px[1],px[2]);layout();}
    function end(){t.removeEventListener("pointermove",move);t.removeEventListener("pointerup",end);t.removeEventListener("pointercancel",end);save();}
    t.addEventListener("pointermove",move);t.addEventListener("pointerup",end);t.addEventListener("pointercancel",end);}
  grip.addEventListener("pointerdown",function(ev){ev.preventDefault();ev.stopPropagation();resize(ev,"h");});
  side.addEventListener("pointerdown",function(ev){ev.preventDefault();ev.stopPropagation();resize(ev,"w");});
  grip.addEventListener("keydown",function(ev){var d=ev.key==="ArrowUp"?1:ev.key==="ArrowDown"?-1:0;if(!d)return;ev.preventDefault();
    hPct=clamp(hPct+d*(dvh[2]-dvh[1])/10,dvh[1],dvh[2]);layout();save();});
  // A key never takes the focus (the stream or the phone's field keeps it), never selects, never zooms on a double tap.
  el.addEventListener("pointerdown",function(ev){ev.preventDefault();
    var b=ev.target&&ev.target.closest?ev.target.closest("button[data-k]"):null;if(!b)return;
    if(active)finish({pointerId:active.p});
    try{b.setPointerCapture(ev.pointerId);}catch(e){}
    active={b:b,p:ev.pointerId};b.classList.add("down");eng.down(b.getAttribute("data-k"));});
  function finish(ev){if(!active||ev.pointerId!==active.p)return;active.b.classList.remove("down");active=null;eng.up();}
  el.addEventListener("pointerup",finish);el.addEventListener("pointercancel",finish);el.addEventListener("lostpointercapture",finish,true);
  // The rest of a tap must not reach what lies under a keyboard that has just closed: the stream would take the focus.
  el.addEventListener("touchend",function(ev){if(ev.cancelable)ev.preventDefault();},{passive:false});
  el.addEventListener("contextmenu",function(ev){ev.preventDefault();});
  el.addEventListener("dblclick",function(ev){ev.preventDefault();});
  function onResize(){if(!el.hidden)layout();}
  win.addEventListener("resize",onResize);
  var api={el:el,engine:eng,layout:layout,
    show:function(){el.hidden=false;render();layout();},
    hide:function(){if(active)finish({pointerId:active.p});eng.up();el.hidden=true;layout();},
    toggle:function(){if(el.hidden)api.show();else api.hide();},
    visible:function(){return !el.hidden;},
    destroy:function(){api.hide();win.removeEventListener("resize",onResize);el.remove();}};
  render();
  return api;}
root.MiosOsk={version:1,KEYSYMS:K,LAYERS:LAYERS,LABELS:LABELS,MODIFIERS:MODS,DEFAULTS:DEFAULTS,keysym:keysym,cell:cell,engine:engine,mount:mount,mobile:mobile};
if(typeof module==="object"&&module&&module.exports)module.exports=root.MiosOsk;
})(typeof window!=="undefined"?window:globalThis);
"""


def osk_js(cfg: Json) -> str:
    """The glass on-screen keyboard module (window.MiosOsk) with this machine's [portal.app] defaults: osk_dvh, osk_px,
    repeat_ms and the float breakpoint ([portal.home].phone_max_px)."""
    osk = cfg.get("osk") or {}
    defaults = json.dumps({"dvh": osk.get("dvh"), "px": osk.get("px"), "repeat": osk.get("repeat"),
                           "floatAt": cfg.get("phone_max")})
    return _OSK_JS.replace("__MIOS_OSK_DEFAULTS__", defaults).replace("__MIOS_OSK_CSS__", json.dumps(_OSK_CSS))


def desktop_html(src: str, cfg: Json, palette: Json, title: str, signed_in: bool = False, glass: str = "",
                 embed: bool = False, open_href: str = "", theme: str = "dark",
                 parents: Optional[list[str]] = None) -> str:
    """The full-screen page: edge to edge (viewport-fit=cover, black-translucent status bar), the stream in a frame
    fitted to the screen, a status line until the first picture, a toolbar inside the safe area and the glass keyboard
    (/portal/osk.js). glass: the shared Portal head (portal_glass.glass_head: [colors] roles, [theme.portal_style]
    tokens, the desktop's glass), which every surface is drawn with. embed: the view-only tile (no toolbar, no keyboard,
    no input; a click asks the framing page to open open_href). theme: the page's data-theme (portal_glass.theme_attr:
    [theme].mode), so its glass is the light or dark Portal glass. parents: for ?own=1, the Portals that may show the page on
    top of theirs (None: no other page may)."""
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
            "nativeGrid": 1,  # existing clients keep the server in charge
            "validatedGrid": 2,
            "logicalShort": cfg.get("logical_short", 360),
            "phoneMax": cfg.get("phone_max", 0),
            "shortAt": cfg.get("short_at", 0),
            "signedIn": bool(signed_in),
            "embed": bool(embed),
            "own": parents is not None,
            "parents": parents or [],
            # No generator publishes current provider/private-output runtime proof yet.
            # Never infer adaptive capability from catalog hints or requested dimensions.
            "adaptiveDisplay": False,
            "open": open_href if embed and open_href.startswith("/portal/desktop?c=") else "",
        }
    ).replace("<", "\\u003c")
    place = cfg.get("toolbar") if cfg.get("toolbar") in _PLACES else _PLACES[0]
    if embed:
        allow, controls, script = "autoplay", "", _EMBED_JS
    else:
        allow, script = "clipboard-read; clipboard-write; fullscreen; keyboard-map; microphone; autoplay", _CONTROLS_JS + _BROWSER_PIP_JS
        controls = (
            f'<nav id="bar" data-place="{place}" aria-label="Desktop toolbar">'
            '<button type="button" id="handle" aria-label="Show the toolbar" aria-expanded="true">&#8943;</button>'
            '<a id="back" href="/#/desktops" aria-label="Back to Remote desktops">&#8249; Back</a>'
            '<div class="grp"><button type="button" id="keys" aria-label="Keyboard" aria-haspopup="menu" aria-expanded="false" aria-pressed="false">Keyboard</button>'
            '<div id="kmenu" class="menu" role="menu" hidden>'
            '<button type="button" role="menuitem" id="oskbtn">Glass keyboard</button>'
            '<button type="button" role="menuitem" id="devbtn">Device keyboard</button></div></div>'
            '<button type="button" id="mode" aria-label="Touch mode"></button>'
            '<button type="button" id="morebtn" aria-expanded="false" aria-controls="more">More</button>'
            '<div id="more" class="menu" role="group" aria-label="More">'
            '<button type="button" id="filesbtn" aria-label="Upload files">Files</button>'
            '<button type="button" id="menu" aria-label="Guacamole menu: clipboard, files to download, input">Menu</button>'
            '<button type="button" id="again" aria-label="Reconnect">Reconnect</button>'
            '<button type="button" id="layout" aria-pressed="false">Fill screen (crop)</button>'
            '<button type="button" id="touchsize" aria-pressed="false" hidden>Larger controls</button>'
            '<button type="button" id="pip" aria-pressed="false" hidden>Picture in picture</button>'
            '<button type="button" id="full" hidden>Full screen</button></div>'
            '<span id="mic" hidden role="status">' + MIC_ACTIVE_GLYPH + ' Microphone</span></nav>'
            '<textarea id="kbd" autocapitalize="off" autocomplete="off" autocorrect="off" spellcheck="false" aria-label="Type into the desktop"></textarea>'
            '<input type="file" id="files" multiple>'
            '<script src="/portal/osk.js"></script>'
        )
    return (
        '<!DOCTYPE html>\n<html lang="en" data-theme="' + ("light" if theme == "light" else "dark") + '"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-visual">'
        f"<title>{t}</title>"
        + portal_assets.pwa_head()
        + glass
        + f"<style>:root{{{vars_}}}" + _PAGE_CSS + "</style></head>"
        + ("<body data-embed>" if embed else "<body>")
        + '<div id="view">'
        f'<iframe id="stream" title="{t}" allow="{allow}"{"" if embed else " allowfullscreen"}></iframe>'
        "</div>"
        '<div id="state" role="status" aria-live="polite" hidden><p id="statetext"></p>'
        '<button type="button" id="retry" hidden>Retry</button></div>'
        + controls
        + f'<script type="application/json" id="cfg">{data}</script>'
        '<script>(function(){"use strict";\n'
        + _FIT_JS
        + "\n"
        + _KEYS_JS
        + "\n"
        + _STAGE_JS
        + "\n"
        + _GUAC_JS
        + _PAGE_JS
        + script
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


def picker_html(rows: list[tuple[str, str]], fallback: str, palette: Json, title: str, glass: str = "",
                theme: str = "dark") -> str:
    """The desktop gateway's own page: one big button per connection (a .mios-glass panel), each opening the Portal's
    full-screen desktop, and Guacamole's own page through the Portal as the fallback for other browsers. glass: the
    shared Portal head (portal_glass.glass_head); theme: its data-theme (portal_glass.theme_attr)."""
    bg = palette.get("bg") if _COLOR.fullmatch(str(palette.get("bg") or "")) else ""
    fg = palette.get("fg") if _COLOR.fullmatch(str(palette.get("fg") or "")) else ""
    vars_ = "".join(f"--{k}:{v};" for k, v in (("bg", bg), ("fg", fg)) if v)
    items = "".join(f'<li><a class="go mios-glass" href="{html.escape(href, quote=True)}">{html.escape(label)}</a></li>' for label, href in rows)
    body = (f'<ul>{items}</ul>' if items else
            '<p class="none mios-glass">No desktop on this machine opens in the browser right now.</p>')
    alt = (f'<a href="{html.escape(fallback, quote=True)}">Guacamole in the browser</a>' if fallback else "")
    return (
        '<!DOCTYPE html>\n<html lang="en" data-theme="' + ("light" if theme == "light" else "dark") + '"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
        f"<title>{html.escape(title)}</title>"
        + portal_assets.pwa_head()
        + glass
        + f"<style>:root{{{vars_}}}"
        "body{margin:0;min-height:100vh;min-height:100dvh;color:var(--c-text);font:var(--mh-fs-base)/var(--mh-line-height) var(--mh-font-sans);"
        "background:radial-gradient(var(--mh-backdrop-glows-1),var(--c-glow),transparent var(--mh-backdrop-fade)),var(--c-page);"
        "padding:max(var(--mh-sp-10),env(safe-area-inset-top)) max(var(--mh-sp-9),env(safe-area-inset-right)) max(var(--mh-sp-10),env(safe-area-inset-bottom)) max(var(--mh-sp-9),env(safe-area-inset-left));box-sizing:border-box}"
        "main{max-width:var(--mh-content-max);margin:0 auto}"
        "h1{font-size:clamp(var(--mh-fs-2xl),calc(var(--mh-fs-xl) + var(--mh-fluid)),var(--mh-fs-h1));font-weight:600;line-height:var(--mh-line-height-tight);margin:0 0 var(--mh-sp-3)}"
        ".sub{margin:0 0 var(--mh-sp-9);color:var(--mh-dim);font-size:var(--mh-fs-md);max-width:var(--mh-prose)}"
        "ul{list-style:none;margin:0;padding:0;display:grid;gap:var(--mh-gap);grid-template-columns:repeat(auto-fill,minmax(min(100%,var(--mh-card-min)),1fr))}"
        ".go{display:flex;align-items:center;justify-content:space-between;gap:var(--mh-sp-6);min-height:var(--mh-hero);padding:var(--mh-sp-8) var(--mh-sp-9);"
        "text-decoration:none;color:var(--c-text);font-size:var(--mh-fs-lg);font-weight:600;overflow-wrap:anywhere}"
        ".go::after{content:\"\";flex:none;width:var(--mh-sp-4);height:var(--mh-sp-4);border-top:var(--mh-focus) solid currentColor;"
        "border-right:var(--mh-focus) solid currentColor;transform:rotate(45deg);opacity:var(--mh-off-opacity)}"
        ".go:hover{border-color:var(--c-link)}"
        ".none{margin:0;padding:var(--mh-sp-9);color:var(--mh-dim)}"
        ".alt{display:flex;flex-wrap:wrap;gap:var(--mh-sp-4);margin-top:var(--mh-sp-10)}"
        ".alt a{display:inline-flex;align-items:center;min-height:var(--mh-control);padding:0 var(--mh-sp-8);border-radius:var(--mh-pill);"
        "border:1px solid var(--mh-line);background:var(--mh-hover);color:var(--c-text);font-size:var(--mh-fs-md);text-decoration:none}"
        ".alt a:hover{border-color:var(--c-link)}"
        ":focus-visible{outline:var(--mh-focus) solid var(--c-link);outline-offset:var(--mh-focus)}"
        "@media (pointer:coarse){.alt a{min-height:var(--mh-touch)}}"
        "@media (prefers-reduced-motion:no-preference){.go,.alt a{transition:border-color var(--mh-motion)}}</style></head><body><main>"
        f"<h1>{html.escape(title)}</h1>"
        '<p class="sub">Each opens full screen in this browser, with the toolbar and the glass keyboard.</p>'
        f"{body}"
        f'<nav class="alt" aria-label="Other ways">{alt}<a href="/#/desktops">Remote desktops</a></nav></main>'
        # The glass' frost is in device pixels, as on the Portal home and the desktop page.
        '<script>document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");</script>'
        "</body></html>"
    )


def message_html(text: str, title: str = "MiOS", glass: str = "", theme: str = "dark", state: str = "",
                 tone: str = "") -> str:
    """A refusal or a page with nothing to show (owner only, no answer, no stream here): one glass card in the sign-in
    card's look (portal_assets.PAGE_CSS), a state pill (tone "bad" or "off"), the reason and the way back to Remote
    desktops. glass: the shared Portal head (portal_glass.glass_head); theme: its data-theme."""
    pill = (f'<span class="mh-pill {tone if tone in ("bad", "off") else ""}">{html.escape(state)}</span>' if state else "")
    return (
        '<!DOCTYPE html>\n<html lang="en" data-theme="' + ("light" if theme == "light" else "dark") + '"><head><meta charset="utf-8">'
        '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">'
        f"<title>{html.escape(title)}</title>" + portal_assets.pwa_head() + glass
        + "<style>" + portal_assets.PAGE_CSS + '</style></head><body class="mh-msg"><main class="mios-glass">'
        '<div class="brand">Mi<b>OS</b></div>' + pill + f"<h1>{html.escape(title)}</h1><p>{html.escape(text)}</p>"
        '<div class="row"><a class="btn primary" href="/#/desktops">Remote desktops</a></div></main>'
        '<script>document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");</script>'
        "</body></html>"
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


NO_STREAM = "This remote desktop has no browser stream here. Remote desktops lists the ways it opens."


def _message(merged: Json, text: str, title: str, state: str, tone: str, status: int) -> HTMLResponse:
    """message_html on this machine's glass and theme, never cached."""
    from mios_pipe.routing import portal_glass
    return HTMLResponse(message_html(text, title, portal_glass.glass_head(merged), _theme(merged), state, tone),
                        status_code=status, headers={"Cache-Control": "no-store"})


def _refusal(merged: Json, owner: Optional[bool]) -> HTMLResponse:
    """503 when the login database gave no answer (try again), 403 for anyone but the owner."""
    if owner is None:
        return _message(merged, NO_ANSWER, "Try again in a moment", "No answer", "off", 503)
    return _message(merged, NOT_FOR_YOU, "Owner only", "Not for this account", "bad", 403)


app_router = APIRouter()


def _theme(merged: Json) -> str:
    """portal_glass.theme_attr ([theme].mode), or dark when it cannot be read: the page still opens."""
    from mios_pipe.routing import portal_glass
    try:
        return portal_glass.theme_attr(merged)
    except Exception:  # noqa: BLE001 -- the look is not worth a failed page
        return "dark"


def embedded(request: Request, embed: str) -> bool:
    """?embed=1 is honoured only for a frame of this same origin (Sec-Fetch-Dest iframe, Sec-Fetch-Site same-origin);
    anything else (another site, a top-level visit, a browser that sends no fetch metadata) gets the full page. The
    page's own Content-Security-Policy frame-ancestors 'self' keeps every other site from framing it at all."""
    h = request.headers
    return embed == "1" and h.get("sec-fetch-dest") == "iframe" and h.get("sec-fetch-site") == "same-origin"


@app_router.get("/portal/osk.js")
async def portal_osk_js(request: Request) -> Response:
    """The glass on-screen keyboard module (window.MiosOsk, osk_js) with this machine's [portal.app] defaults; no secret
    in it, ETag-revalidated, so every Portal page and the NanoKVM AI Mode overlay can load it."""
    import hashlib
    from mios_pipe.routing import portal_home

    body = osk_js(app_config(portal_home._merged())).encode()
    tag = '"' + hashlib.sha256(body).hexdigest()[:32] + '"'
    if request.headers.get("if-none-match") == tag:
        return Response(status_code=304, headers={"ETag": tag})
    return Response(body, media_type="text/javascript", headers={"ETag": tag, "Cache-Control": "no-cache"})


@app_router.get("/portal/desktop")
async def portal_desktop(request: Request, c: str = "", embed: str = "", own: str = "") -> Response:
    """One browser stream over the whole screen, for the owner's own Portal sign-in only: the Portal then signs in to
    Guacamole with the owner's login, so no other account (administrator, other person, tailnet identity or caller key)
    may inherit it; they get a refusal, never the token. ?embed=1 from a frame of this origin: the view-only tile. ?own=1: this machine's own MiOS desktop, which the mesh's other
    Portals open on top of their page; the caller names no connection, and the same owner rule holds."""
    import mios_toml
    from mios_pipe.routing import portal as _portal, portal_glass, portal_home

    if not _portal._portal_authed(request):
        return RedirectResponse("/login", status_code=303)
    # Another site may link here, but not open a connection by itself: one may disconnect the person at the machine,
    # which the Remote desktops page asks about first. Typed, bookmarked or from the Home Screen is "none".
    # This machine's own private desktop disconnects nobody, so another machine of the tailnet may open that one.
    mine = own == "1" and not c
    allowed = ("none", "same-origin", "same-site") if mine else ("none", "same-origin")
    if request.headers.get("sec-fetch-site", "none") not in allowed:
        return RedirectResponse("/#/desktops", status_code=303)
    merged = portal_home._merged()
    parents: Optional[list[str]] = None
    if mine:
        from mios_pipe.routing.portal_guacamole import guacamole_bindings, guacamole_own_binding
        names, parents = await portal_home.desktop_place(merged)
        binding = guacamole_own_binding(guacamole_bindings(merged), names)
        if binding is None:
            return _message(merged, NO_STREAM, "No browser stream", "Not here", "off", 404)
        c = base64.b64encode(f"{binding[0]}\0c\0{binding[1]}".encode()).decode()
    if not c:
        # No connection named: the gateway's own page, a full-screen button per desktop of this machine (owner only,
        # like the stream), and Guacamole's own page through the Portal for other browsers.
        owner = await owner_signed_in(request)
        if owner is not True:
            return _refusal(merged, owner)
        from mios_pipe.routing.portal_guacamole import guacamole_bindings
        home = stream_src(merged, base64.b64encode(b"x\0c\0x").decode())
        fallback = home.split("#", 1)[0] if home else ""
        return HTMLResponse(
            picker_html(picker_rows(merged, guacamole_bindings(merged)), fallback, mios_toml.colors(merged),
                        app_config(merged)["short_name"] + " desktops", portal_glass.glass_head(merged),
                        _theme(merged)),
            headers={"Cache-Control": "no-store", "Referrer-Policy": "no-referrer"},
        )
    src = stream_src(merged, c)
    if src is None:
        return _message(merged, NO_STREAM, "No browser stream", "Not here", "off", 404)
    owner = await owner_signed_in(request)
    if owner is not True:
        return _refusal(merged, owner)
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
            embed=embedded(request, embed),
            open_href="/portal/desktop?c=" + quote(c, safe=""),
            theme=_theme(merged),
            parents=parents,
        ),
        headers={
            "Cache-Control": "no-store",
            # Only the mesh's own Portals, by name, and only around the machine's own desktop.
            "Content-Security-Policy": " ".join(["frame-ancestors 'self'", *(parents or [])]),
            "Referrer-Policy": "no-referrer",
        },
    )
