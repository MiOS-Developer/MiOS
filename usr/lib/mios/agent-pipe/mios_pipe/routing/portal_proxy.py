# AI-hint: Portal URL resolution, embed metadata, same-origin xterm terminal and local AI chat pages (both on the shared Portal glass, portal_glass.glass_head), and SSRF-safe HTTP/WebSocket proxy helpers for mios_pipe.routing.portal.
# AI-doc: usr/share/doc/mios/manual/routing.md
"""Same-origin Portal proxy, public URL resolver, and terminal page helpers."""

from __future__ import annotations

import asyncio
import time
import html
import inspect
import json
import logging
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import re
from typing import Any
from urllib.parse import quote, unquote, urlsplit

import httpx
from fastapi import Request, WebSocket
from fastapi.responses import JSONResponse, Response

from mios_pipe.kernel.config import PROBE_VERIFY_TLS as _PROBE_VERIFY_TLS

log = logging.getLogger("mios-agent-pipe")

_HOP_BY_HOP = frozenset({
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailers", "transfer-encoding", "upgrade",
})
_NON_UI_CONTAINERS = frozenset({
    "mios-webtools-crawl4ai",
    "mios-webtools-firecrawl-api",
    "mios-llm-heavy",
    "mios-headscale",
    "mios-radosgw",
})
_NON_UI_PATHS = frozenset({"/healthz", "/v1/models", "/metrics"})
_DIRECT_HTTP_MARKERS = ("open-webui", "open webui", "owui", "code-server", "code server", "guacamole")


def _request_scheme(request: Any) -> str:
    headers = getattr(request, "headers", None) or {}
    xfp = str(headers.get("x-forwarded-proto", "")).split(",")[0].strip().lower()
    if xfp in {"http", "https"}:
        return xfp
    url = getattr(request, "url", None)
    scheme = str(getattr(url, "scheme", "") or "").strip().lower()
    return scheme if scheme in {"http", "https"} else "http"


def _strip_host_port(host: str) -> str:
    host = str(host or "").strip()
    if not host or any(c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F or c in "@/\\?#;" for c in host):
        return ""
    if host.startswith("["):
        end = host.find("]")
        if end == -1:
            return ""
        rest = host[end + 1:]
        if rest and not re.fullmatch(r":\d+", rest):
            return ""
        inner = host[1:end]
        if not inner or "[" in inner:
            return ""
        return host[: end + 1]
    if ":" in host:
        name, port = host.split(":", 1)
        if not name or not port.isdigit():
            return ""
        return name
    return host


def _has_path_traversal(path: str) -> bool:
    cur = str(path or "")
    for _ in range(10):
        if "\\" in cur or "\x00" in cur or ".." in re.split(r"[/\\]", cur):
            return True
        nxt = unquote(cur)
        if nxt == cur:
            break
        cur = nxt
    return "\\" in cur or "\x00" in cur or ".." in re.split(r"[/\\]", cur)


def _strip_portal_cookie(cookie_hdr: str) -> str:
    kept = []
    for part in str(cookie_hdr or "").split(";"):
        item = part.strip()
        if not item:
            continue
        if item.split("=", 1)[0].strip().removeprefix("__Host-") in ("mios_portal", "mios_device"):
            continue
        kept.append(item)
    return "; ".join(kept)


def resolve_public_url(request: Any, svc: dict, default_host: str, public_host_cfg: str = "") -> str:
    """Resolve external URL for a Portal card using explicit host override or request Host/proto."""
    path = str(svc.get("path") or "/")
    explicit = env_str("MIOS_PUBLIC_HOST", "").strip() or str(public_host_cfg or "").strip()
    if explicit:
        return f"https://{explicit}:{svc['port']}{path}"
    headers = getattr(request, "headers", None) or {}
    xfh = str(headers.get("x-forwarded-host", "")).split(",")[0].strip()
    raw_host = xfh or str(headers.get("host", "")).strip()
    rh = _strip_host_port(raw_host)
    if rh:
        rs = _request_scheme(request)
        return f"{rs}://{rh}:{svc['port']}{path}"
    host = _strip_host_port(str(default_host or "")) or "localhost"
    local_scheme = urlsplit(str(svc.get("local") or "")).scheme or "http"
    return f"{local_scheme}://{host}:{svc['port']}{path}"


def embed_metadata(request: Any, svc: dict, public_url: str) -> tuple[bool, str]:
    """Return (embeddable, embed_url) for a Portal service card."""
    port = int(svc["port"])
    path = str(svc.get("path") or "/")
    if svc.get("kind") == "terminal":
        return True, f"/portal/terminal/{port}"
    cname = str(svc.get("container_name") or "").lower()
    name = str(svc.get("name") or "").lower()
    if path in _NON_UI_PATHS or cname in _NON_UI_CONTAINERS:
        return False, ""
    if any(m in cname or m in name for m in _DIRECT_HTTP_MARKERS):
        if _request_scheme(request) == "http":
            return True, public_url
        return True, f"/portal/proxy/{port}{path}"
    return True, f"/portal/proxy/{port}{path}"


_TERMINAL_SCRIPT = r"""(function() {
  try { if (window.top !== window.self) document.documentElement.className += " mh-framed"; }
  catch (e) { document.documentElement.className += " mh-framed"; }
  // The glass' frost is in device pixels, as on the Portal home and the desktop page (DPR 3 on an iPhone).
  document.documentElement.style.setProperty("--mh-device-px",1/(window.devicePixelRatio||1)+"px");
  var term = new Terminal({ cursorBlink: true, __SIZE__allowTransparency: true, theme: __THEME__ });
  var fitAddon = new FitAddon.FitAddon();
  term.loadAddon(fitAddon);
  var pane = document.getElementById("term"), viewport = window.visualViewport;
  var osk = null, glassHeight = 0, ready = false;
  term.open(pane);
  function fitTerminal() {
    if (viewport && viewport.scale !== 1) return; // pinch zoom leaves the remote grid alone
    var height = window.innerHeight;
    if (viewport && viewport.height > 0) height = Math.min(height, Math.floor(viewport.height));
    if (height > 0) pane.style.height = Math.max(1, height - glassHeight) + "px";
    fitAddon.fit();
  }
  fitTerminal();
  var enc = new TextEncoder();
  var dec = new TextDecoder();
  var proto = location.protocol === "https:" ? "wss:" : "ws:";
  var base = proto + "//" + location.host + "/portal/term/__PORT__";
  // [portal.terminal] in milliseconds, or null: no reconnect, the bar's button reloads the page (as before).
  var cfg = __CFG__;
  var key = "mios-term-__PORT__", ws = null, opened = false, ended = false, had = false, resumed = false;
  var delay = cfg ? cfg.retry_min_ms : 0, timer = null, lastSeen = 0;
  function stored() { try { return sessionStorage.getItem(key) || ""; } catch (e) { return ""; } }
  function store(v) { try { if (v) sessionStorage.setItem(key, v); else sessionStorage.removeItem(key); } catch (e) {} }
  function bar(text, label, action) {
    var box = document.getElementById("closed"), again = document.getElementById("reconnect"), msg = document.getElementById("closed-text");
    if (msg) msg.textContent = text;
    if (again) { again.textContent = label; again.onclick = action; }
    if (box) box.hidden = false;
  }
  function hideBar() { var box = document.getElementById("closed"); if (box) box.hidden = true; }
  function send(bytes) { if (ws && ws.readyState === 1) ws.send(enc.encode(bytes)); }
  function size(cols, rows) { send("1" + JSON.stringify({ columns: cols, rows: rows })); }
  function now() { delay = cfg.retry_min_ms; clearTimeout(timer); timer = null; connect(); }
  function retry() {
    bar("Reconnecting...", "Reconnect now", now);
    clearTimeout(timer);
    timer = setTimeout(connect, delay);
    delay = Math.min(delay * 2, cfg.retry_max_ms);
  }
  function signedIn() {
    // A refused connection is either a dropped network or an ended Portal sign-in: the page itself tells which.
    return fetch(location.pathname, { credentials: "same-origin", redirect: "manual", cache: "no-store" })
      .then(function(r) { return r.type !== "opaqueredirect" && r.status === 200; }, function() { return true; });
  }
  function lost(sock) {
    if (ws !== sock) return;
    ws = null;
    if (ended) { bar("Session ended", "New session", function() { ended = false; now(); }); return; }
    if (!opened) {
      signedIn().then(function(ok) {
        if (ok) retry();
        else bar("Portal sign-in expired", "Sign in", function() { location.href = "/login"; });
      });
      return;
    }
    retry();
  }
  function drop(sock) {        // a silent connection: give up on it at once, the reattach takes the session over
    sock.onclose = sock.onmessage = sock.onopen = null;
    try { sock.close(); } catch (e) {}
    lost(sock);
  }
  function hello(msg) {
    if (msg.ended) { ended = true; store(""); return; }
    if (!("session" in msg)) return;
    store(msg.session || "");
    delay = cfg.retry_min_ms;
    resumed = !!msg.resumed;
    hideBar();
    if (resumed) {
      // The same process, still signed in: only the screen may be stale (a reloaded page, output past the replay).
      if (!had || msg.overflow) {
        size(term.cols, Math.max(1, term.rows - 1));
        setTimeout(function() { size(term.cols, term.rows); }, cfg.redraw_ms);
      } else size(term.cols, term.rows);
    } else {
      if (had) term.reset();
      // ttyd starts the process on unprefixed JSON. A "1" frame only resizes
      // an already-running process; the connection itself starts nothing.
      send(JSON.stringify({ AuthToken: "", columns: term.cols, rows: term.rows }));
    }
    had = true;
    ready = true;
    term.focus();
  }
  function connect() {
    clearTimeout(timer); timer = null;
    if (ws && ws.readyState <= 1) return;
    opened = false;
    var sock = new WebSocket(cfg ? base + "?resume=" + encodeURIComponent(stored()) : base, ["tty"]);
    ws = sock;
    ready = false;
    sock.binaryType = "arraybuffer";
    sock.onopen = function() {
      if (ws !== sock) return;
      opened = true;
      lastSeen = Date.now();
      if (!cfg) {
        send(JSON.stringify({ AuthToken: "", columns: term.cols, rows: term.rows }));
        ready = true;
        term.focus();
      }
    };
    sock.onmessage = function(ev) {
      if (ws !== sock) return;
      lastSeen = Date.now();
      var data = ev.data instanceof ArrayBuffer ? new Uint8Array(ev.data) : enc.encode(String(ev.data || ""));
      if (!data.length) return;
      var cmd = String.fromCharCode(data[0]);
      var payload = data.subarray(1);
      if (cmd === "0") term.write(payload);
      else if (cmd === "1") document.title = dec.decode(payload);
      else if (cmd === "9" && cfg && payload.length) {
        try { hello(JSON.parse(dec.decode(payload))); } catch (e) {}
      }
    };
    sock.onclose = function() {
      if (ws !== sock) return;
      if (!cfg) {
        ws = null;
        term.write("\r\n[connection closed]\r\n");
        bar("Disconnected", "Reconnect", function() { location.reload(); });
        return;
      }
      lost(sock);
    };
  }
  function check(force) {      // back from sleep, a hidden tab or a network change
    if (!cfg || ended) return;
    if (!ws) { if (timer || force) now(); return; }
    if (force || (opened && Date.now() - lastSeen > cfg.dead_ms)) { drop(ws); now(); return; }
    send("9");
  }
  if (cfg) {
    setInterval(function() {
      if (!ws || ws.readyState !== 1) return;
      if (Date.now() - lastSeen > cfg.dead_ms) { drop(ws); return; }
      send("9");
    }, cfg.heartbeat_ms);
    document.addEventListener("visibilitychange", function() { if (document.visibilityState === "visible") check(false); });
    window.addEventListener("online", function() { check(true); });
  }
  // A phone keyboard must not start ttyd before its hello. Give named and modified
  // keys to xterm so cursor/application modes and function keys use its normal encoding.
  function input(d) { if (ready) send("0" + d); }
  term.onData(input);
  term.onResize(function() { if (ready) size(term.cols, term.rows); });
  window.addEventListener("resize", fitTerminal);
  if (viewport) viewport.addEventListener("resize", fitTerminal);
  var keys = window.MiosOsk;
  if (keys && keys.mobile && keys.mobile(window) && term.textarea) {
    var K = keys.KEYSYMS, held = {}, names = {};
    Object.keys(K).forEach(function(id) { names[K[id]] = id; });
    var codes = { Esc:27, Tab:9, Enter:13, Bksp:8, Del:46, Ins:45, Home:36, End:35, PgUp:33,
                  PgDn:34, Left:37, Up:38, Right:39, Down:40, Space:32, PrtSc:44, Menu:93 };
    for (var n=1; n<=12; n++) codes["F"+n] = 111+n;
    function terminalKey(k, down) {
      var id = names[k];
      if (keys.MODIFIERS.indexOf(id) >= 0) { held[id] = down; return; }
      if (!down || !ready) return;
      var ch = id === "Space" ? " " : id || String.fromCodePoint(k & 0xffffff);
      if ((!id || id === "Space") && !held.Ctrl && !held.Alt && !held.Super) { input(ch); return; }
      var code = codes[id] || ch.toUpperCase().charCodeAt(0);
      var opts = { key:ch, keyCode:code, which:code, ctrlKey:!!held.Ctrl, altKey:!!held.Alt,
                   shiftKey:!!held.Shift, metaKey:!!held.Super, bubbles:true, cancelable:true };
      term.textarea.dispatchEvent(new KeyboardEvent("keydown", opts));
      term.textarea.dispatchEvent(new KeyboardEvent("keyup", opts));
    }
    var device = false;
    function showGlass() {
      device = false;
      term.textarea.inputMode = "none";
      osk.show();
    }
    osk = keys.mount(document.body, {
      send:terminalKey,
      onLayout:function(o) { glassHeight = o.docked ? o.height : 0; fitTerminal(); },
      onAction:function(action) {
        if (action === "device") {
          device = true;
          osk.hide();
          term.blur();
          term.textarea.inputMode = "text";
          term.focus();
        }
      }
    });
    showGlass();
    pane.addEventListener("pointerdown", function() {
      if (!device && !osk.visible()) showGlass();
    });
  }
  connect();
})();"""


def render_terminal_html(port: int, title: str, palette: dict | None = None, glass: str = "", font_px: float = 0,
                         keepalive: dict | None = None) -> str:
    """Render standalone same-origin xterm.js terminal page wired to /portal/term/{port}.

    The page is glass: html, body, the xterm viewport and the terminal's own background are transparent, so the
    Portal's glass frame (.mh-frame, var(--mh-glass)) and the command palette's acrylic show through, edge to edge,
    with no black strip where the fitted grid leaves a remainder at the right and bottom. Opened on its own (a new tab,
    not framed) it paints the SSOT [colors].bg instead. palette = mios_toml.colors(): fg/bg/cursor and the 16 ansi_*
    keys become the xterm theme; any key that is not #rrggbb is left out (xterm's default stays). glass: the shared Portal
    head (portal._portal_glass_head), so a page opened on its own paints the SSOT page colour (--c-page); font_px:
    [theme.portal_style].terminal_font_px (anything but a number from 6 to 64 leaves xterm's own size).

    keepalive: portal_term.page_config([portal.terminal]): the page then asks for a resumable terminal (?resume=, the
    session token kept in sessionStorage), sends and expects MiOS heartbeats, and on a drop shows "Reconnecting..." and
    reattaches with backoff, also on visibilitychange and online; an ended Portal sign-in shows "Sign in" and stops.
    None: as before, a closed connection shows Disconnected and its button reloads the page."""
    import json as _json
    import re as _re
    safe_title = html.escape(title or f"Terminal :{port}")
    pal = palette if isinstance(palette, dict) else {}
    hexrgb = _re.compile(r"^#[0-9a-fA-F]{6}$")
    def _colour(key: str) -> str:
        v = pal.get(key)
        return v if isinstance(v, str) and hexrgb.match(v) else ""
    ansi = {"black": "ansi_0_black", "red": "ansi_1_red", "green": "ansi_2_green", "yellow": "ansi_3_yellow",
            "blue": "ansi_4_blue", "magenta": "ansi_5_magenta", "cyan": "ansi_6_cyan", "white": "ansi_7_white",
            "brightBlack": "ansi_8_bright_black", "brightRed": "ansi_9_bright_red",
            "brightGreen": "ansi_10_bright_green", "brightYellow": "ansi_11_bright_yellow",
            "brightBlue": "ansi_12_bright_blue", "brightMagenta": "ansi_13_bright_magenta",
            "brightCyan": "ansi_14_bright_cyan", "brightWhite": "ansi_15_bright_white"}
    theme = {"background": "rgba(0,0,0,0)"}
    for name, key in (("foreground", "fg"), ("cursor", "cursor"), ("cursorAccent", "bg")) + tuple(ansi.items()):
        if _colour(key):
            theme[name] = _colour(key)
    solid = _colour("bg") or "#0f111a"
    theme_js = _json.dumps(theme, sort_keys=True).replace("<", "\\u003c")
    size = (f"fontSize: {font_px:g}, " if isinstance(font_px, (int, float)) and not isinstance(font_px, bool)
            and 6 <= font_px <= 64 else "")
    standalone = f"var(--c-page,{solid})" if glass else solid
    cfg_keys = ("heartbeat_ms", "dead_ms", "retry_min_ms", "retry_max_ms", "redraw_ms")
    cfg = ({k: int(keepalive[k]) for k in cfg_keys} if isinstance(keepalive, dict)
           and all(type(keepalive.get(k)) is int and keepalive[k] > 0 for k in cfg_keys) else None)
    script = (_TERMINAL_SCRIPT.replace("__SIZE__", size).replace("__THEME__", theme_js)
              .replace("__CFG__", _json.dumps(cfg, sort_keys=True)).replace("__PORT__", str(int(port))))
    page = f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>{safe_title}</title>
<link rel="manifest" href="/portal/manifest.webmanifest">
<meta name="apple-mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">
<meta name="theme-color" content="{solid}">
<link rel="stylesheet" href="/portal/xterm.css">
{glass}<style>
  html, body, #term {{ margin: 0; padding: 0; width: 100%; height: 100%; background: transparent; overflow: hidden; }}
  html:not(.mh-framed), html:not(.mh-framed) body {{ background: {standalone}; }}
  html:not(.mh-framed) #term {{ box-sizing: border-box; padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left); }}
  .xterm, .xterm .xterm-viewport, .xterm .xterm-screen {{ background-color: transparent !important; }}
  #closed {{ position: fixed; left: 50%; bottom: calc(var(--mh-sp-9) + env(safe-area-inset-bottom)); transform: translateX(-50%);
    display: flex; align-items: center; gap: var(--mh-sp-6); padding: var(--mh-sp-3) var(--mh-sp-3) var(--mh-sp-3) var(--mh-sp-8);
    border-radius: var(--mh-pill); font: var(--mh-fs-md)/var(--mh-line-height) var(--mh-font-sans); }}
  #closed[hidden] {{ display: none; }}
  #closed button {{ min-height: var(--mh-compact); padding: 0 var(--mh-sp-8); border: 0; border-radius: var(--mh-pill); font: inherit; font-weight: 600; cursor: pointer;
    background: color-mix(in srgb, var(--accent) var(--mh-primary-mix), var(--fg)); color: var(--bg); }}
</style>
</head><body>
<div id="term"></div>
<div id="closed" class="mios-glass" role="status" hidden><span id="closed-text">Disconnected</span><button type="button" id="reconnect">Reconnect</button></div>
<script src="/portal/xterm.js"></script>
<script src="/portal/addon-fit.js"></script>
<script src="/portal/osk.js"></script>
<script>
__SCRIPT__
</script></body></html>"""
    before, _, after = page.rpartition("__SCRIPT__")    # the last one is the script's place, whatever a title holds
    return before + script + after


def _rewrite_csp(csp: str, port: int) -> str:
    parts = [p.strip() for p in csp.split(";") if p.strip()]
    kept = []
    for part in parts:
        if part.lower().startswith("frame-ancestors"):
            continue
        cleaned = re.sub(
            rf"(?:https?|wss?)://(?:127\.0\.0\.1|localhost):{port}\b",
            "'self'",
            part,
            flags=re.IGNORECASE,
        )
        kept.append(cleaned)
    kept.append("frame-ancestors 'self'")
    return "; ".join(kept)


def _rewrite_location(loc: str, port: int) -> str:
    prefix = f"/portal/proxy/{port}"
    m = re.match(rf"^https?://(?:127\.0\.0\.1|localhost):{port}(/.*)?$", loc, re.IGNORECASE)
    if m:
        return prefix + (m.group(1) or "/")
    if loc.startswith("/") and not loc.startswith("//") and not loc.startswith(prefix + "/"):
        return prefix + loc
    return loc


def _rewrite_set_cookie(raw_cookie: str, port: int, req_scheme: str) -> str:
    segs = [s.strip() for s in raw_cookie.split(";") if s.strip()]
    if not segs:
        return raw_cookie
    out = [segs[0]]
    has_path = False
    for seg in segs[1:]:
        low = seg.lower()
        if low.startswith("domain="):
            continue
        if req_scheme == "http" and low == "secure":
            continue
        if low.startswith("path="):
            has_path = True
            p = seg.split("=", 1)[1].strip()
            if not p.startswith(f"/portal/proxy/{port}"):
                out.append(f"Path=/portal/proxy/{port}" + (p if p.startswith("/") else "/" + p))
            else:
                out.append(seg)
            continue
        out.append(seg)
    if not has_path:
        out.append(f"Path=/portal/proxy/{port}/")
    return "; ".join(out)


# Guacamole 1.6.0 decodes pictures with the browser's ImageDecoder where there is one (Safari since 27.3), never closes
# the decoded frames and has no handler for a failed decode. Its display draws in order, so one picture that never
# arrives freezes the desktop while taps still reach it. Without ImageDecoder it decodes with plain images, as it does in
# every older Safari, and a failed one is skipped. Upstream closes the frames after 1.6.0 (Display.js drawStream).
_GUAC_PLAIN_IMAGES = "<script>try{window.ImageDecoder=undefined;}catch(e){}</script>"


def _rewrite_html(text: str, port: int, path: str = "/") -> str:
    """Root-relative links into the proxy, and the page's <base> kept on its own folder: an app under a path (Guacamole
    at /guacamole/) loads its CSS and scripts by relative name, so a base at the proxy root asks for /1.guacamole.css,
    which 404s and leaves a white page. A page's own base keeps its path under the proxy; one without gets the folder it
    was asked for."""
    prefix = f"/portal/proxy/{port}"
    folder = "/" + "/".join(p for p in str(path or "/").split("/")[:-1] if p)
    folder = quote(folder.rstrip("/") + "/", safe="/")     # the path arrives decoded: a quote in it must not end the attribute

    def own_base(m: "re.Match[str]") -> str:
        href = m.group(2)
        if href.startswith("/") and not href.startswith("//"):
            kept = href if href.startswith(prefix + "/") else prefix + quote(href, safe="/%")
        else:
            kept = prefix + folder      # an empty or relative base is relative to the page itself
        return m.group(1) + kept + m.group(3)
    if re.search(r"<base\b", text, re.IGNORECASE):
        text = re.sub(r'(<base\b[^>]*\bhref\s*=\s*["\'])([^"\']*)(["\'])', own_base, text, count=1, flags=re.IGNORECASE)
    else:
        text = re.sub(r"(<head\b[^>]*>)", lambda m: m.group(1) + f'<base href="{prefix}{folder}">', text, count=1, flags=re.IGNORECASE)
    text = re.sub(
        rf'(\b(?:href|src|action)\s*=\s*["\'])/(?!/)((?!portal/proxy/{port}/)[^"\']*)',
        rf"\1{prefix}/\2",
        text,
        flags=re.IGNORECASE,
    )
    if folder.startswith("/guacamole/"):
        text = re.sub(r"(<head\b[^>]*>)", lambda m: m.group(1) + _GUAC_PLAIN_IMAGES, text, count=1, flags=re.IGNORECASE)
    return text


async def proxy_http(
    request: Request,
    port: int,
    path: str,
    svc_map: dict[int, dict],
    *,
    verify: Any = _PROBE_VERIFY_TLS,
    client_factory: Any = None,
) -> Response:
    """Proxy HTTP requests for registered loopback MiOS service ports safely."""
    svc = svc_map.get(int(port))
    if not svc:
        return JSONResponse({"error": "unknown service port"}, status_code=404)
    if _has_path_traversal(path):
        return JSONResponse({"error": "invalid path"}, status_code=400)
    scheme = urlsplit(str(svc.get("local") or "")).scheme or "http"
    norm_path = "/" + path.lstrip("/") if path else "/"
    qs = str(getattr(getattr(request, "url", None), "query", "") or "")
    target = f"{scheme}://127.0.0.1:{int(port)}{norm_path}" + (f"?{qs}" if qs else "")
    fwd_headers = {}
    cookie_parts = []
    # A page is rewritten here (_rewrite_html), so the app's own validators do not describe what the browser holds: a
    # browser revalidating a page it got before a rewrite fix would get 304 and keep the broken copy (Guacamole's white
    # page with its files asked at the proxy root). Pages are always fetched whole; files keep their caching.
    page = request.headers.get("sec-fetch-dest", "") in ("document", "iframe", "frame") or \
        "text/html" in request.headers.get("accept", "")
    for k, v in request.headers.items():
        kl = k.lower()
        if kl in _HOP_BY_HOP or kl in {"host", "origin", "content-length", "accept-encoding"}:
            continue
        if page and kl in {"if-none-match", "if-modified-since"}:
            continue
        if kl == "cookie":
            stripped = _strip_portal_cookie(v)
            if stripped:
                cookie_parts.append(stripped)
            continue
        fwd_headers[k] = v
    if cookie_parts:
        fwd_headers["cookie"] = "; ".join(cookie_parts)
    fwd_headers["host"] = f"127.0.0.1:{int(port)}"
    fwd_headers["origin"] = f"{scheme}://127.0.0.1:{int(port)}"
    body = await request.body()
    factory = client_factory or httpx.AsyncClient
    try:
        async with factory(verify=verify, timeout=20.0, follow_redirects=False) as client:
            up = await client.request(request.method, target, headers=fwd_headers, content=body)
    except Exception as exc:  # noqa: BLE001 -- generic 502, never leak internals
        log.warning("portal proxy HTTP :%s failed (%s)", port, type(exc).__name__)
        return JSONResponse({"error": "upstream unavailable"}, status_code=502)

    req_scheme = _request_scheme(request)
    out_headers: list[tuple[str, str]] = []
    raw_items = up.headers.multi_items() if hasattr(up.headers, "multi_items") else list(up.headers.items())
    for k, v in raw_items:
        kl = k.lower()
        # The last two would take over the whole Portal, or sign the person out of it.
        if kl in _HOP_BY_HOP or kl in {"x-frame-options", "content-length", "content-encoding", "service-worker-allowed", "clear-site-data"}:
            continue
        if kl == "content-security-policy":
            out_headers.append((k, _rewrite_csp(v, int(port))))
        elif kl == "location":
            out_headers.append((k, _rewrite_location(v, int(port))))
        elif kl == "set-cookie":
            out_headers.append((k, _rewrite_set_cookie(v, int(port), req_scheme)))
        else:
            out_headers.append((k, v))

    ctype = up.headers.get("content-type", "")
    content = up.content
    html_page = "text/html" in ctype.lower()
    if html_page:
        rewritten = _rewrite_html(content.decode("utf-8", "replace"), int(port), norm_path)
        content = rewritten.encode("utf-8")
        # The rewritten page is not the app's bytes: never let the browser revalidate it against the app's validators.
        out_headers = [(k, v) for k, v in out_headers if k.lower() not in {"etag", "last-modified", "cache-control", "expires"}]
        out_headers.append(("Cache-Control", "no-cache"))
    resp = Response(content=content, status_code=up.status_code, media_type=ctype.split(";")[0].strip() or None)
    for k, v in out_headers:
        if k.lower() == "content-type":
            continue
        resp.headers.append(k, v)
    return resp


async def proxy_search(request: Request, *, verify: Any = _PROBE_VERIFY_TLS) -> Response:
    """Proxy /portal/search to the SSOT SearXNG service port."""
    import mios_toml
    sp = int(mios_toml.resolved_export("MIOS_PORTS_SEARXNG"))
    return await proxy_http(request, sp, "search", {sp: {"port": sp, "local": f"http://127.0.0.1:{sp}/"}}, verify=verify)


_GUAC_SIZE = re.compile(r"(?:^|(?<=;))4\.size,[^;]*;")
_GUAC_FIRST_PICTURE = re.compile(r"(?:^|;)3\.img,\d+\.\d+,\d+\.\d+,1\.0,")


class GuacSizeHold:
    """Keep the browser's size requests from guacd until the desktop has drawn its first picture.

    guacd 1.6.0 uses its VNC connection in the size handler without checking that it exists yet, so a size sent while
    it still waits for the sign-in ends the connection's process (SIGSEGV). The last held size is sent afterwards."""

    def __init__(self) -> None:
        self.ready = False
        self.held = ""

    def from_browser(self, message: Any) -> Any:
        if self.ready or not isinstance(message, str):
            return message
        sizes = _GUAC_SIZE.findall(message)
        if not sizes:
            return message
        self.held = sizes[-1]
        return _GUAC_SIZE.sub("", message)

    def from_desktop(self, message: Any) -> str:
        """The size to send now: set once, with the message that carries the first picture."""
        if self.ready or not isinstance(message, str) or not _GUAC_FIRST_PICTURE.search(message):
            return ""
        self.ready = True
        return self.held


async def bridge_ws(ws: WebSocket, upstream: Any, *, encode_text: bool = False,
                    trace_desktop: bool = False, size_hold: GuacSizeHold | None = None) -> None:
    """Bridge frames and optionally log the close direction, without payloads."""

    started = time.monotonic()
    frames = [0, 0]
    last = [started, started]
    payload_units = [0, 0]
    slowest_write_seconds = [0.0, 0.0]
    pending_since: list[float | None] = [None, None]
    # A frame ends with a sync instruction; the browser answers it once the frame is drawn. Desktop syncs without
    # browser syncs mean a frozen picture, whatever the other counters say.
    syncs = [0, 0]
    last_sync = [started, started]

    # Backpressure counters: only touched when trace_desktop is on, so the
    # untraced hot path does no extra clock reads or bookkeeping per frame.
    def start_write(direction: int) -> None:
        if trace_desktop:
            pending_since[direction] = time.monotonic()

    def finish_write(direction: int, message: Any) -> None:
        if not trace_desktop:
            return
        size = len(message)
        now = time.monotonic()
        if isinstance(message, str) and (found := message.count("4.sync,")):
            syncs[direction] += found
            last_sync[direction] = now
        began = pending_since[direction]
        pending_since[direction] = None
        frames[direction] += 1
        payload_units[direction] += size
        last[direction] = now
        if began is not None:
            slowest_write_seconds[direction] = max(slowest_write_seconds[direction], now - began)

    def write_age_ms(direction: int, now: float) -> float:
        began = pending_since[direction]
        return 0.0 if began is None else 1000 * (now - began)

    first_close: tuple[str, int | str | None, float] | None = None

    def note_close(side: str, reason: int | str | None) -> None:
        nonlocal first_close
        if not trace_desktop or first_close is not None:
            return
        now = time.monotonic()
        first_close = (side, reason, now)
        log.info(
            "Guacamole tunnel ended: first=%s status=%s elapsed=%.1fs "
            "browser_frames=%d desktop_frames=%d browser_idle=%.1fs desktop_idle=%.1fs "
            "browser_payload_units=%d desktop_payload_units=%d "
            "to_desktop_max_write_ms=%.1f to_browser_max_write_ms=%.1f "
            "to_desktop_pending_ms=%.1f to_browser_pending_ms=%.1f "
            "browser_syncs=%d desktop_syncs=%d browser_sync_idle=%.1fs desktop_sync_idle=%.1fs",
            side, reason, now - started, *frames, now - last[0], now - last[1],
            *payload_units, *(1000 * seconds for seconds in slowest_write_seconds),
            write_age_ms(0, now), write_age_ms(1, now),
            *syncs, now - last_sync[0], now - last_sync[1],
        )

    async def client_to_up():
        try:
            while True:
                m = await ws.receive()
                if m.get("type") == "websocket.disconnect":
                    code = m.get("code")
                    note_close("browser", code if isinstance(code, int) else None)
                    break
                d = m.get("bytes")
                if d is None and m.get("text") is not None:
                    d = m["text"].encode("utf-8") if encode_text else m["text"]
                if d is not None and size_hold is not None:
                    d = size_hold.from_browser(d) or None
                if d is not None:
                    start_write(0)
                    try:
                        await upstream.send(d)
                    except Exception as exc:
                        note_close("desktop-write", type(exc).__name__)
                        break
                    finish_write(0, d)
        except Exception as exc:
            note_close("browser-read", type(exc).__name__)
        finally:
            try:
                await upstream.close()
            except Exception:
                pass

    async def up_to_client():
        try:
            async for msg in upstream:
                start_write(1)
                try:
                    if isinstance(msg, (bytes, bytearray)):
                        await ws.send_bytes(bytes(msg))
                    else:
                        await ws.send_text(msg)
                except Exception as exc:
                    note_close("browser-write", type(exc).__name__)
                    break
                finish_write(1, msg)
                if size_hold is not None and (size := size_hold.from_desktop(msg)):
                    await upstream.send(size)
            code = getattr(upstream, "close_code", None)
            note_close("desktop", code if isinstance(code, int) else None)
        except Exception as exc:
            code = getattr(upstream, "close_code", None)
            note_close("desktop-read", code if isinstance(code, int) else type(exc).__name__)
        finally:
            try:
                await ws.close()
            except Exception:
                pass

    if not encode_text:
        await asyncio.gather(client_to_up(), up_to_client())
        return

    # ASGI can leave receive() waiting after we send the close frame. An
    # already-finished half of the bridge must not keep a ttyd session alive.
    pumps = (asyncio.create_task(client_to_up()), asyncio.create_task(up_to_client()))
    try:
        await asyncio.wait(pumps, return_when=asyncio.FIRST_COMPLETED)
    finally:
        for pump in pumps:
            if not pump.done():
                pump.cancel()
        await asyncio.gather(*pumps, return_exceptions=True)

async def proxy_ws(
    ws: WebSocket,
    port: int,
    path: str,
    svc_map: dict[int, dict],
    *,
    ws_connect: Any = None,
) -> None:
    """Bridge WebSocket frames to a registered loopback MiOS service port."""
    svc = svc_map.get(int(port))
    if not svc or _has_path_traversal(path):
        await ws.close(code=1008)
        return
    if ws_connect is None:
        await ws.close(code=1011)
        return
    http_scheme = urlsplit(str(svc.get("local") or "")).scheme or "http"
    ws_scheme = "wss" if http_scheme == "https" else "ws"
    norm_path = "/" + path.lstrip("/") if path else "/"
    qs = str(getattr(getattr(ws, "url", None), "query", "") or "")
    target = f"{ws_scheme}://127.0.0.1:{int(port)}{norm_path}" + (f"?{qs}" if qs else "")
    sub_hdr = ws.headers.get("sec-websocket-protocol", "")
    subprotocols = [s.strip() for s in sub_hdr.split(",") if s.strip()] or None
    await ws.accept(subprotocol=subprotocols[0] if subprotocols else None)
    kw: dict[str, Any] = {"max_size": None, "open_timeout": 10}
    if subprotocols:
        kw["subprotocols"] = subprotocols
    hdrs = {"Origin": f"{http_scheme}://127.0.0.1:{int(port)}"}
    sig = inspect.signature(ws_connect).parameters
    if "additional_headers" in sig:
        kw["additional_headers"] = hdrs
    elif "extra_headers" in sig:
        kw["extra_headers"] = hdrs
    try:
        upstream = await ws_connect(target, **kw)
    except Exception as exc:  # noqa: BLE001
        log.warning("portal proxy WS :%s failed (%s)", port, type(exc).__name__)
        try:
            await ws.close(code=1011)
        except Exception:
            pass
        return
    guac = norm_path == "/guacamole/websocket-tunnel"
    await bridge_ws(ws, upstream, trace_desktop=guac, size_hold=GuacSizeHold() if guac else None)


def render_v1_chat_html(fg: str, bg: str, cursor: str, model: str, glass: str = "") -> str:
    """Render the local chat page (Portal sidebar): streamed answers from the advertised model id.

    glass: the shared Portal head (portal._portal_glass_head): every size, step, font and mix below is a
    [theme.portal_style] token read through its --mh-* variables, and the bubbles and the field are the Portal glass."""
    tpl = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>MiOS AI Chat</title>
__GLASS__<style>
  :root { color-scheme: dark; --fg: __FG__; --bg: __BG__; --accent: __CURSOR__; }
  body { margin: 0; font: var(--mh-fs-md)/var(--mh-line-height) var(--mh-font-sans); background: transparent; color: var(--fg); display: flex; flex-direction: column; height: 100vh; height: 100dvh; }
  #mios-chat-panel { flex: 1; display: flex; flex-direction: column; padding: var(--mh-sp-5); gap: var(--mh-sp-5); min-height: 0; }
  #mios-chat-messages { flex: 1; overflow-y: auto; display: flex; flex-direction: column; gap: var(--mh-sp-4); }
  .msg { padding: var(--mh-sp-4) var(--mh-sp-5); border-radius: var(--mh-rad-in); background: var(--mh-glass); box-shadow: var(--mh-g-edge); white-space: pre-wrap; overflow-wrap: anywhere; }
  .msg, #mios-chat-input, #mios-chat-send { -webkit-backdrop-filter: var(--mh-g-filter); backdrop-filter: var(--mh-g-filter); }
  .msg.user { background: color-mix(in srgb, var(--accent) var(--mh-active-mix), transparent); }
  .progress { padding: 0 var(--mh-sp-5); color: var(--mh-dim); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  #mios-chat-form { display: flex; gap: var(--mh-sp-3); }
  #mios-chat-input, #mios-chat-send { min-height: var(--mh-field); padding: 0 var(--mh-sp-5); border-radius: var(--mh-rad-in); border: 1px solid var(--mh-line); color: inherit; font: inherit; box-sizing: border-box; }
  #mios-chat-input { flex: 1; min-width: 0; background: var(--mh-fill-tint); }
  #mios-chat-send { padding: 0 var(--mh-sp-6); background: color-mix(in srgb, var(--accent) var(--mh-active-mix), transparent); font-weight: 600; cursor: pointer; }
</style></head><body>
<div id="mios-chat-panel">
  <div id="mios-chat-messages"><div class="msg">MiOS AI ready.</div></div>
  <form id="mios-chat-form"><input id="mios-chat-input" type="text" placeholder="Ask MiOS AI..." autocomplete="off"><button id="mios-chat-send" type="submit">Send</button></form>
</div>
<script>
const form = document.getElementById("mios-chat-form");
const input = document.getElementById("mios-chat-input");
const send = document.getElementById("mios-chat-send");
const msgs = document.getElementById("mios-chat-messages");
const turns = [];
function add(cls, text) {
  const el = document.createElement("div");
  el.className = cls;
  el.textContent = text;
  msgs.appendChild(el);
  return el;
}
async function ask(onAnswer, onProgress) {
  const r = await fetch("/v1/chat/completions", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ model: __MODEL__, stream: true, messages: turns }) });
  if (!r.ok) throw new Error("HTTP " + r.status);
  const reader = r.body.getReader(), decoder = new TextDecoder();
  let buffer = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return;
    const lines = (buffer + decoder.decode(value, { stream: true })).split("\\n");
    buffer = lines.pop();
    for (const line of lines) {
      if (!line.startsWith("data: {")) continue;
      const event = JSON.parse(line.slice(6));
      if (event.error) throw new Error(event.error.message || "the model failed");
      const delta = (event.choices && event.choices[0] && event.choices[0].delta) || {};
      if (delta.reasoning_content) onProgress(delta.reasoning_content);
      if (delta.content) onAnswer(delta.content);
    }
  }
}
form.addEventListener("submit", async (e) => {
  e.preventDefault();
  const q = input.value.trim();
  if (!q || send.disabled) return;
  input.value = "";
  send.disabled = true;
  add("msg user", q);
  turns.push({ role: "user", content: q });
  const progress = add("progress", "Thinking...");
  let box = null, answer = "", failure = "";
  try {
    await ask((text) => {
      answer += text;
      box = box || add("msg", "");
      box.textContent = answer;
    }, (text) => { progress.textContent = text.trim().split("\\n").pop() || progress.textContent; });
    if (!answer) failure = "MiOS AI returned no answer.";
  } catch (err) {
    failure = "MiOS AI could not answer: " + (err.message || err);
  }
  progress.remove();
  if (answer) turns.push({ role: "assistant", content: answer }); else turns.pop();
  if (failure) add("msg", failure);
  send.disabled = false;
  input.focus();
  if (answer && host) host.postMessage({ mios: "turns", turns }, location.origin);
});
// In the Portal's search and chat page this pane takes the question, or an earlier conversation, from that page only.
const host = globalThis.parent && globalThis.parent !== globalThis ? globalThis.parent : null;
if (host) globalThis.addEventListener("message", (e) => {
  if (e.origin !== location.origin || e.source !== host || !e.data || e.data.mios !== "chat" || turns.length) return;
  msgs.textContent = "";
  for (const t of e.data.turns || []) {
    if (t.role !== "user" && t.role !== "assistant") continue;
    turns.push({ role: t.role, content: String(t.content) });
    add(t.role === "user" ? "msg user" : "msg", String(t.content));
  }
  if (e.data.ask) { input.value = String(e.data.ask); form.requestSubmit(); }
});
</script></body></html>"""
    return (tpl.replace("__GLASS__", glass).replace("__FG__", fg).replace("__BG__", bg).replace("__CURSOR__", cursor)
            .replace("__MODEL__", json.dumps(model).replace("<", "\\u003c")))
