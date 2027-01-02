// AI-hint: The Portal's same-origin terminal and chat pages, on the shared Portal glass.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal_proxy.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py
use crate::py;
use serde_json::{Map, Value};

const TERMINAL_HEAD: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>__TITLE__</title>
<link rel="manifest" href="/portal/manifest.webmanifest">
<meta name="apple-mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">
<meta name="theme-color" content="__SOLID__">
<link rel="stylesheet" href="/portal/xterm.css">
__GLASS__<style>
  html, body, #term { margin: 0; padding: 0; width: 100%; height: 100%; background: transparent; overflow: hidden; }
  html:not(.mh-framed), html:not(.mh-framed) body { background: __STANDALONE__; }
  html:not(.mh-framed) #term { box-sizing: border-box; padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left); }
  .xterm, .xterm .xterm-viewport, .xterm .xterm-screen { background-color: transparent !important; }
  #closed { position: fixed; left: 50%; bottom: calc(var(--mh-sp-9) + env(safe-area-inset-bottom)); transform: translateX(-50%);
    display: flex; align-items: center; gap: var(--mh-sp-6); padding: var(--mh-sp-3) var(--mh-sp-3) var(--mh-sp-3) var(--mh-sp-8);
    border-radius: var(--mh-pill); font: var(--mh-fs-md)/var(--mh-line-height) var(--mh-font-sans); }
  #closed[hidden] { display: none; }
  #closed button { min-height: var(--mh-compact); padding: 0 var(--mh-sp-8); border: 0; border-radius: var(--mh-pill); font: inherit; font-weight: 600; cursor: pointer;
    background: color-mix(in srgb, var(--accent) var(--mh-primary-mix), var(--fg)); color: var(--bg); }
</style>
</head><body>
<div id="term"></div>
<div id="closed" class="mios-glass" role="status" hidden><span id="closed-text">Disconnected</span><button type="button" id="reconnect">Reconnect</button></div>
<script src="/portal/xterm.js"></script>
<script src="/portal/addon-fit.js"></script>
<script src="/portal/osk.js"></script>
<script>
"#;

const TERMINAL_SCRIPT: &str = r#"(function() {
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
})();"#;

const TERMINAL_TAIL: &str = r#"
</script></body></html>"#;

const CHAT_PAGE: &str = r#"<!doctype html>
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
    const lines = (buffer + decoder.decode(value, { stream: true })).split("\n");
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
    }, (text) => { progress.textContent = text.trim().split("\n").pop() || progress.textContent; });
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
</script></body></html>"#;

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// `f"{x:g}"` for a number from 6 to 64.
fn short_number(x: f64) -> String {
    let text = format!("{x:.*}", if x < 10.0 { 5 } else { 4 });
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The xterm page for /portal/term/{port}. `palette` is the [colors] table, `glass` the shared Portal head,
/// `font_px` 0 for xterm's own size, `keepalive` portal_term's page_config (None: no resumable terminal).
/// The page and the terminal are transparent, so the Portal's frame shows through; only a page opened on its own
/// paints a background.
pub fn render_terminal_html(
    port: i64,
    title: &str,
    palette: &Value,
    glass: &str,
    font_px: f64,
    keepalive: Option<&Value>,
) -> String {
    const THEME: &[(&str, &str)] = &[
        ("foreground", "fg"),
        ("cursor", "cursor"),
        ("cursorAccent", "bg"),
        ("black", "ansi_0_black"),
        ("red", "ansi_1_red"),
        ("green", "ansi_2_green"),
        ("yellow", "ansi_3_yellow"),
        ("blue", "ansi_4_blue"),
        ("magenta", "ansi_5_magenta"),
        ("cyan", "ansi_6_cyan"),
        ("white", "ansi_7_white"),
        ("brightBlack", "ansi_8_bright_black"),
        ("brightRed", "ansi_9_bright_red"),
        ("brightGreen", "ansi_10_bright_green"),
        ("brightYellow", "ansi_11_bright_yellow"),
        ("brightBlue", "ansi_12_bright_blue"),
        ("brightMagenta", "ansi_13_bright_magenta"),
        ("brightCyan", "ansi_14_bright_cyan"),
        ("brightWhite", "ansi_15_bright_white"),
    ];
    const TIMERS: &[&str] = &[
        "heartbeat_ms",
        "dead_ms",
        "retry_min_ms",
        "retry_max_ms",
        "redraw_ms",
    ];
    let colour = |key: &str| {
        palette[key].as_str().filter(|v| {
            v.strip_prefix('#')
                .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    };
    let mut theme = Map::new();
    theme.insert("background".into(), "rgba(0,0,0,0)".into());
    for (name, key) in THEME {
        if let Some(value) = colour(key) {
            theme.insert((*name).into(), value.into());
        }
    }
    let size = if (6.0..=64.0).contains(&font_px) {
        format!("fontSize: {}, ", short_number(font_px))
    } else {
        String::new()
    };
    let timers: Option<Map<String, Value>> = keepalive.and_then(|given| {
        let timer = |key: &&str| {
            let ms = given[*key].as_i64().filter(|ms| *ms > 0)?;
            Some(((*key).to_owned(), ms.into()))
        };
        TIMERS.iter().map(timer).collect()
    });
    let timers = timers.map_or(Value::Null, Value::Object);
    let script = TERMINAL_SCRIPT
        .replace("__SIZE__", &size)
        .replace("__THEME__", &py::json(&theme.into()).dumps(true, true))
        .replace("__CFG__", &py::json(&timers).dumps(true, true))
        .replace("__PORT__", &port.to_string());
    let solid = colour("bg").unwrap_or("#0f111a");
    let standalone = if glass.is_empty() {
        solid.to_owned()
    } else {
        format!("var(--c-page,{solid})")
    };
    let title = if title.is_empty() {
        format!("Terminal :{port}")
    } else {
        escape_html(title)
    };
    // The caller's own texts go in last, so nothing in them is taken for a placeholder.
    let head = TERMINAL_HEAD
        .replace("__STANDALONE__", &standalone)
        .replace("__SOLID__", solid);
    let (start, rest) = head.split_once("__TITLE__").unwrap_or((&head, ""));
    let (middle, style) = rest.split_once("__GLASS__").unwrap_or((rest, ""));
    [start, &title, middle, glass, style, &script, TERMINAL_TAIL].concat()
}

/// The Portal's chat page: streamed answers from `model`.
pub fn render_v1_chat_html(fg: &str, bg: &str, cursor: &str, model: &str, glass: &str) -> String {
    CHAT_PAGE
        .replace("__GLASS__", glass)
        .replace("__FG__", fg)
        .replace("__BG__", bg)
        .replace("__CURSOR__", cursor)
        .replace(
            "__MODEL__",
            &py::dumps(&model.into()).replace('<', "\\u003c"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::App,
        auth,
        routing::{portal, portal_glass::tests::node},
    };
    use axum::{body::Body, http::Request, Extension};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    /// A page without a browser: it gets a stream with an event split across two reads, and is asked two questions.
    const BEFORE: &str = r#"
const sent = [], els = {}, children = [];
const el = () => ({ textContent: "", value: "", on: {}, addEventListener(n, f) { this.on[n] = f; }, focus() {},
  appendChild(c) { children.push(c); }, remove() { children.splice(children.indexOf(this), 1); },
  requestSubmit() { this.done = this.on.submit({ preventDefault() {} }); } });
globalThis.document = { getElementById: (id) => (els[id] = els[id] || el()), createElement: el };
globalThis.fetch = async (url, o) => {
  sent.push(JSON.parse(o.body));
  const line = (delta) => "data: " + JSON.stringify({ choices: [{ delta }] }) + "\n\n";
  const raw = line({ reasoning_content: "refining" }) + line({ content: "Os" }) + line({ content: "lo." }) + "data: [DONE]\n\n";
  const cut = raw.indexOf("content\":\"lo") + 4;
  return new Response(new ReadableStream({ start(c) { const e = new TextEncoder();
    c.enqueue(e.encode(raw.slice(0, cut))); c.enqueue(e.encode(raw.slice(cut))); c.close(); } }));
};
"#;
    const AFTER: &str = r#"
(async () => {
  for (const q of ["capital of Norway?", "and its river?"]) {
    els["mios-chat-input"].value = q;
    await els["mios-chat-form"].on.submit({ preventDefault() {} });
  }
  console.log(JSON.stringify({ sent, shown: children.map((c) => c.textContent) }));
})();
"#;
    /// The same page in a frame: another origin and another window ask it, then the page around it.
    const FRAME: &str = r#"
const told = [];
let hear;
globalThis.location = { origin: "https://here" };
globalThis.parent = { postMessage: (data, to) => told.push([data, to]) };
globalThis.addEventListener = (name, f) => { if (name === "message") hear = f; };
"#;
    const ASKED: &str = r#"
(async () => {
  const data = { mios: "chat", ask: "capital of Norway?", turns: [{ role: "user", content: "hi" }, { role: "system", content: "no" }] };
  hear({ origin: "https://other", source: parent, data });
  hear({ origin: "https://here", source: {}, data });
  const refused = sent.length;
  hear({ origin: "https://here", source: parent, data });
  await els["mios-chat-form"].done;
  console.log(JSON.stringify({ refused, sent, told }));
})();
"#;

    #[tokio::test]
    async fn pages_are_the_ones_the_python_rendered_and_the_chat_answers() {
        let colours = json!({"fg": crate::routing::portal_glass::default_color("fg"), "bg": "#282262", "cursor": "red",
                             "ansi_1_red": "#DC271B", "ansi_15_bright_white": "#ffffff"});
        let timers = |dead: i64| {
            json!({"heartbeat_ms": 15000, "dead_ms": dead, "retry_min_ms": 500,
                                "retry_max_ms": 10000, "redraw_ms": 60})
        };
        let (glass, title) = ("<style>g</style>", "__SCRIPT__ <b>'\"&");
        let (good, bad) = (timers(40000), timers(0));
        for (row, page, hash) in [
            (
                "terminal",
                render_terminal_html(8310, title, &colours, glass, 13.5, Some(&good)),
                "b6745a99522fd6c749b0c0621bfa263a5c24aaeef7391d69093efc2e59623d2e",
            ),
            (
                "terminal without settings",
                render_terminal_html(8310, "", &Value::Null, "", 0.0, Some(&bad)),
                "4fb106c7cad4c8d0d31efca13e425dcd167a1efa8db826d0a29f9b2b27742d1a",
            ),
            (
                "chat",
                render_v1_chat_html("#fff", "#000", "#f00", "m</script>é", glass),
                "b30b7f69ed605add880f8bcbdf3190f8ed94dff412f4df1d6673fca07b35eeab",
            ),
        ] {
            assert_eq!(format!("{:x}", Sha256::digest(page)), hash, "{row}");
        }
        for (size, text) in [(13.0, "13"), (13.333333, "13.3333"), (7.25, "7.25")] {
            assert_eq!(short_number(size), text, "font size {size}");
        }

        // The routes put the settings in them.
        let app = App::for_test(
            "[colors]\nfg = '#010203'\nbg = '#040506'\ncursor = '#070809'\n[owui]\nmodel_id = 'mios-asked'\n",
            &[("MIOS_PORTAL_REQUIRE_LOGIN", "0")],
        );
        app.preset(portal::PortalServices(vec![
            json!({"name": "Bash", "port": 9305, "kind": "terminal"}),
        ]));
        let routes = portal::router()
            .layer(Extension(auth::Scope::default()))
            .with_state(app);
        let get = |path: &'static str| {
            let answer = routes
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap());
            async move {
                let answer = answer.await.unwrap();
                assert_eq!(answer.status(), 200, "{path}");
                let body = axum::body::to_bytes(answer.into_body(), usize::MAX);
                String::from_utf8(body.await.unwrap().to_vec()).unwrap()
            }
        };
        let (terminal, chat) = (get("/portal/terminal/9305").await, get("/v1").await);
        for (row, page, part) in [
            ("terminal", &terminal, "src=\"/portal/xterm.js\""),
            ("terminal", &terminal, "\"/portal/term/9305\""),
            ("chat", &chat, "--fg: #010203;"),
            ("chat", &chat, "--bg: #040506;"),
            ("chat", &chat, "--accent: #070809;"),
        ] {
            assert!(page.contains(part), "{row}: {part}");
        }

        let (_, script) = chat.rsplit_once("<script>").unwrap();
        let (script, _) = script.split_once("</script>").unwrap();
        let run =
            |before: &str, after| node(&[before, BEFORE, script, after].concat(), &json!(null));
        let (Some(got), Some(framed)) = (run("", AFTER), run(FRAME, ASKED)) else {
            return;
        };
        let first = json!({"role": "user", "content": "capital of Norway?"});
        let answer = json!({"role": "assistant", "content": "Oslo."});
        let second = json!({"role": "user", "content": "and its river?"});
        let asked =
            |turns: Value| json!({"model": "mios-asked", "stream": true, "messages": turns});
        assert_eq!(
            got["sent"],
            json!([asked(json!([first])), asked(json!([first, answer, second]))]),
            "chat page: the advertised model is asked, with the conversation"
        );
        assert_eq!(
            got["shown"],
            json!(["capital of Norway?", "Oslo.", "and its river?", "Oslo."]),
            "chat page: answers are shown, progress is not"
        );
        let hello = json!({"role": "user", "content": "hi"});
        let whole = json!([hello, first, answer]);
        assert_eq!(
            framed,
            json!({"refused": 0, "sent": [asked(json!([hello, first]))],
                   "told": [[{"mios": "turns", "turns": whole}, "https://here"]]}),
            "chat page in the Portal: only that page asks, and it gets the conversation back"
        );
    }
}
