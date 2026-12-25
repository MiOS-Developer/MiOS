// AI-hint: Runs the Portal terminal page's own script against a small stand-in browser. Usage: node terminal-page.js REPO CASE
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, src/mios-rs/mios-tests/src/portal/served_pages.rs
"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const [repo, name] = process.argv.slice(2);
const source = readFileSync(repo + "/usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py", "utf8");
const shipped = /^_TERMINAL_SCRIPT = r"""([^]*?)"""$/m.exec(source)[1];
const RESUMES = { heartbeat_ms: 11000, dead_ms: 35000, retry_min_ms: 400, retry_max_ms: 16000, redraw_ms: 350 };
const URL = "wss://mios.test/portal/term/8310";
const START = { AuthToken: "", columns: 80, rows: 20 };

function open({ cfg = RESUMES, dpr = 1, edit = (s) => s } = {}) {
  const filled = { __SIZE__: "", __THEME__: "{}", __CFG__: JSON.stringify(cfg), __PORT__: "8310" };
  const script = edit(shipped).replace(/__[A-Z]+__/g, (key) => filled[key]);
  const p = {
    socks: [], timers: [], intervals: [], on: {}, props: {}, store: {}, resets: 0, clock: 1000, signedIn: true,
    text: { textContent: "" }, button: {}, box: { hidden: true }, location: { protocol: "https:", host: "mios.test", pathname: "/portal/terminal/8310" },
    drop(i) { p.socks[i].readyState = 3; p.socks[i].onclose({ code: 1006 }); },
    says(i, text) { p.socks[i].onmessage({ data: new TextEncoder().encode(text).buffer }); },
    attach(i, hello) {
      p.socks[i].readyState = 1;
      p.socks[i].onopen();
      assert.deepEqual(p.socks[i].frames, [], "nothing before the hello: a resumed process must not get a start frame");
      p.says(i, "9" + JSON.stringify({ session: "T1", resumed: false, overflow: false, ...hello }));
    },
    runTimers() { for (const t of p.timers.splice(0)) t.run?.(); },
    waiting: () => p.timers.filter((t) => t.run).length,
    settled: () => new Promise((done) => setImmediate(done)),
  };
  const known = { "closed-text": p.text, reconnect: p.button, closed: p.box };
  const page = {
    document: {
      getElementById: (id) => known[id] || { style: {} }, visibilityState: "visible", addEventListener: (n, f) => { p.on[n] = f; },
      documentElement: { className: "", style: { setProperty: (k, v) => { p.props[k] = v; } } },
    },
    window: { addEventListener: (n, f) => { p.on["window " + n] = f; }, devicePixelRatio: dpr },
    location: p.location,
    sessionStorage: { getItem: (k) => p.store[k] ?? null, setItem: (k, v) => { p.store[k] = v; }, removeItem: (k) => { delete p.store[k]; } },
    setTimeout: (run, ms) => p.timers.push({ run, ms }),
    clearTimeout: (id) => { if (p.timers[id - 1]) p.timers[id - 1].run = null; },
    setInterval: (run, ms) => p.intervals.push({ run, ms }),
    fetch: async () => (p.signedIn ? { type: "basic", status: 200 } : { type: "opaqueredirect", status: 0 }),
    Date: { now: () => p.clock },
    FitAddon: { FitAddon: class { fit() {} } },
    Terminal: class {
      constructor() { this.cols = 80; this.rows = 20; }
      loadAddon() {} open() {} focus() {} write() {}
      reset() { p.resets++; }
      onData(f) { p.type = f; }
      onResize(f) { p.resized = f; }
    },
    WebSocket: class {
      constructor(url, protocols) {
        assert.deepEqual(protocols, ["tty"]);
        Object.assign(this, { url, readyState: 0, frames: [] });
        p.socks.push(this);
      }
      send(data) { this.frames.push(new TextDecoder().decode(data)); }
      close() { this.readyState = 3; }
    },
  };
  new Function(...Object.keys(page), script)(...Object.values(page));
  return p;
}

const cases = {
  handshake() {
    const p = open({ cfg: null });
    assert.equal(p.socks[0].url, URL, "without settings the page never asks to resume");
    p.resized(); p.type("early");
    p.socks[0].readyState = 1;
    p.socks[0].onopen();
    p.resized(); p.type("x");
    const [first, ...rest] = p.socks[0].frames;
    assert.deepEqual(JSON.parse(first), START);
    assert.deepEqual(rest, ['1{"columns":80,"rows":20}', "0x"]);
    p.drop(0);
    assert.equal(p.text.textContent, "Disconnected");
    assert.deepEqual([p.timers.length, p.intervals.length], [0, 0]);
  },
  frost() {
    for (const [dpr, px] of [[3, 1 / 3 + "px"], [2, "0.5px"], [null, "1px"]]) assert.deepEqual(open({ dpr }).props, { "--mh-device-px": px });
    const line = /^.*setProperty\("--mh-device-px".*$/m;
    assert.deepEqual(open({ dpr: 3, edit: (s) => s.replace(line, "") }).props, {}, "only that line sets it");
  },
  async reattach() {
    const p = open();
    assert.equal(p.socks[0].url, URL + "?resume=");
    p.attach(0);
    assert.deepEqual(JSON.parse(p.socks[0].frames[0]), START);
    assert.equal(p.store["mios-term-8310"], "T1");
    p.drop(0);
    assert.deepEqual([p.text.textContent, p.box.hidden, p.timers[0].ms], ["Reconnecting...", false, 400]);
    p.runTimers();
    assert.equal(p.socks[1].url, URL + "?resume=T1", "the same session");
    p.attach(1, { resumed: true });
    assert.deepEqual(p.socks[1].frames, ['1{"columns":80,"rows":20}'], "no new process start on a reattach");
    assert.deepEqual([p.box.hidden, p.resets], [true, 0]);
    p.drop(1); p.runTimers(); p.drop(2);
    await p.settled();
    assert.equal(p.timers.at(-1).ms, 800, "the wait doubles while the server is unreachable");
  },
  asleep() {
    const p = open();
    p.attach(0);
    assert.equal(p.intervals[0].ms, 11000);
    p.intervals[0].run();
    assert.equal(p.socks[0].frames.at(-1), "9", "a heartbeat each interval");
    p.clock += 36000;
    p.intervals[0].run();
    assert.deepEqual([p.socks.length, p.text.textContent], [1, "Reconnecting..."], "a silent link is dropped");
    p.on.visibilitychange();
    assert.equal(p.socks[1]?.url, URL + "?resume=T1", "back from sleep: reconnect at once");
    p.attach(1, { resumed: true, overflow: true });
    assert.deepEqual(p.socks[1].frames, ['1{"columns":80,"rows":19}'], "an overflowed replay forces a repaint");
    p.timers.at(-1).run();
    assert.equal(p.socks[1].frames.at(-1), '1{"columns":80,"rows":20}');
    p.on["window online"]();
    assert.equal(p.socks[2]?.url, URL + "?resume=T1", "a network change replaces the old link at once");
  },
  async expired() {
    const p = open();
    p.attach(0);
    p.drop(0); p.runTimers();
    p.signedIn = false;
    p.drop(1);
    await p.settled();
    assert.deepEqual([p.text.textContent, p.waiting()], ["Portal sign-in expired", 0]);
    p.button.onclick();
    assert.equal(p.location.href, "/login");
  },
  ended() {
    const p = open();
    p.attach(0);
    p.says(0, '9{"ended": true}');
    p.drop(0);
    assert.deepEqual([p.text.textContent, p.waiting(), p.store], ["Session ended", 0, {}]);
    p.button.onclick();
    assert.equal(p.socks[1].url, URL + "?resume=");
  },
};
(async () => cases[name]())().catch((e) => { console.error(e); process.exit(1); });
