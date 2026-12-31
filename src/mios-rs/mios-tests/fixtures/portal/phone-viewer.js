// AI-hint: Runs the desktop viewer code that two installed-Portal patches add, against a stand-in page. Usage: node phone-viewer.js REPO CASE
// AI-related: tools/patches/portal/b550-installed-ios-frame-20261208.patch, tools/patches/portal/b550-installed-mobile-fill-20261208.patch
"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const [repo, name] = process.argv.slice(2);

/** The lines of a patch that carry one of these marks: " +" is the file after it, " -" the file before it. */
const lines = (patch, marks) => readFileSync(`${repo}/tools/patches/portal/b550-installed-${patch}.patch`, "utf8").split("\n")
  .filter((l) => marks.includes(l[0]) && !/^(\+\+\+|---) /.test(l)).map((l) => l.slice(1));
const after = lines("ios-frame-20261208", " +").join("\n");
const filled = lines("mobile-fill-20261208", " +").join("\n");
const cut = (text, from, to) => {
  const at = text.indexOf(from), end = text.indexOf(to, at);
  assert.ok(at >= 0 && end > at, `the patch no longer has ${from}`);
  return text.slice(at + (from.endsWith('"""') ? from.length : 0), end);
};
const FIT = cut(after, '_FIT_JS = """', '"""\n');
// The patch does not carry the first lines of size(); these are the installed ones.
const VIEWER = `${FIT}
function size(){raf=0;var w=viewport.clientWidth||window.innerWidth,h=viewport.clientHeight||window.innerHeight;
if(document.activeElement===$("kbd")&&w===lastW&&h<lastH)return;
lastW=w;lastH=h;
${after.slice(after.indexOf("  var r=fit(w,h,window.devicePixelRatio"))}
return size;`;
const near = (got, want, by, why) => assert.ok(Math.abs(got - want) < by, `${why}: ${got}, not ${want}`);

function openViewer(maxW, maxH) {
  const observers = [];
  const element = () => ({
    style: {}, attrs: {}, on: {}, setAttribute(k, v) { this.attrs[k] = v; },
    addEventListener(n, f) { (this.on[n] ||= []).push(f); }, fire(n) { (this.on[n] || []).forEach((f) => f({ type: n })); },
  });
  const v = {
    frame: element(), view: element(), window: Object.assign(element(), { devicePixelRatio: 3 }), visual: element(), nudges: 0, display: null, observers, timers: [],
    changed(target, kind) { observers.filter((o) => o.target === target && o.options[kind]).forEach((o) => o.tell()); },
    turn(w, h) { Object.assign(v.view, { clientWidth: w, clientHeight: h }); Object.assign(v.window, { innerWidth: w, innerHeight: h }); },
    /** Runs what the viewer put off, and what that puts off in turn; one that repeats gets a hundred turns. */
    runTimers() { for (let i = 0; i < 100 && v.timers.length; i++) v.timers.splice(0).sort((a, b) => a.ms - b.ms).forEach((t) => t.run?.()); },
    document() { v.root = {}; v.frame.contentDocument = { documentElement: v.root, querySelector: (s) => (s === ".display > div:first-child > div:first-child" ? v.display : null) }; },
    newDisplay(w, h) { v.display = { style: { width: w + "px", height: h + "px" } }; v.changed(v.root, "childList"); },
    resize(node, w, h) { node.style = { width: w + "px", height: h + "px" }; v.changed(node, "attributes"); },
    now() { const f = v.window.__miosFit; return { ...f, map: undefined, style: { ...v.frame.style }, pixels: v.frame.attrs["data-pixels"] }; },
    remote() { const f = v.window.__miosFit; return [f.remoteW, f.remoteH]; },
    at(x, y) { const m = v.window.__miosFit.map(x, y); return m && [m.x, m.y]; },
  };
  v.document();
  v.frame.contentWindow = { dispatchEvent() { v.nudges++; } };
  const page = {
    f: v.frame, viewport: v.view, window: v.window, visualViewport: v.visual, screen: {}, document: { activeElement: null }, $: () => element(),
    cfg: { maxW, maxH }, raf: 0, last: "", lastW: 0, lastH: 0, requestAnimationFrame: (run) => { run(); return 0; },
    setTimeout: (run, ms = 0) => { const t = { run, ms }; v.timers.push(t); return t; }, clearTimeout: (t) => { if (t) t.run = null; },
    setInterval: () => assert.fail("the viewer polls: give this stand-in page a repeating timer"),
    MutationObserver: class {
      constructor(tell) { this.tell = tell; observers.push(this); }
      observe(target, options) { Object.assign(this, { target, options }); }
      disconnect() { this.target = null; }
    },
  };
  v.window.visualViewport = v.visual;
  v.turn(390, 844);
  v.size = new Function(...Object.keys(page), VIEWER)(...Object.values(page));
  v.size();
  v.frame.fire("load");
  return v;
}

/** What the viewer must show: the capped size, drawn as large as it fits, in the middle. */
function expected(w, h, maxW, maxH) {
  const s = Math.min(1, maxW ? maxW / (w * 3) : 1, maxH ? maxH / (h * 3) : 1);
  const width = Math.floor(w * s), height = Math.floor(h * s), scale = Math.min(w / width, h / height);
  return { width, height, scale, left: (w - width * scale) / 2, top: (h - height * scale) / 2 };
}
function fits(v, w, h, maxW, maxH) {
  const want = expected(w, h, maxW, maxH), got = v.now();
  for (const key of Object.keys(want)) near(got[key], want[key], 1e-9, key);
  assert.deepEqual([got.style.width, got.style.height], [want.width + "px", want.height + "px"]);
  near(parseFloat(got.style.left), want.left, 1e-6, "left");
  near(parseFloat(got.style.top), want.top, 1e-6, "top");
  assert.equal(got.pixels, `${Math.round(want.width * 3)}x${Math.round(want.height * 3)}`);
  if (want.scale === 1) assert.equal(got.style.transform, "");
  else near(Number(/^scale\((.*)\)$/.exec(got.style.transform)[1]), want.scale, 1e-12, "transform");
  const [rw, rh] = v.remote(), [x, y] = v.at(w / 2, h / 2);
  near(x, rw / 2, 3, "the middle of the screen is the middle of the desktop");
  near(y, rh / 2, 3, "the middle of the screen is the middle of the desktop");
  return want;
}

const cases = {
  base() {
    const removed = lines("ios-frame-20261208", "-"), installed = lines("pwa-viewer", " -");
    assert.ok(removed.length);
    assert.deepEqual(removed.filter((l) => !installed.includes(l)), [], "the patch changes lines the installed viewer does not have");
    assert.ok(removed.join("\n").includes("r.sx") && !/r\.s[xy]/.test(after), "the desktop is no longer stretched");
  },
  frames() {
    for (const [maxW, maxH] of [[0, 0], [840, 1818]]) {
      const v = openViewer(maxW, maxH);
      assert.deepEqual([v.remote(), v.at(1, 1)], [[0, 0], null], "no frame yet");
      v.newDisplay(1818, 840);
      assert.deepEqual(v.remote(), [1818, 840], "the placeholder");
      fits(v, 390, 844, maxW, maxH);
      v.resize(v.display, 840, 1818);
      assert.deepEqual(v.remote(), [840, 1818], "the real desktop replaces it");
      const upright = fits(v, 390, 844, maxW, maxH), settled = v.now();
      if (maxW) assert.ok(upright.scale > 1 && Math.abs(upright.left) + Math.abs(upright.top) < 2, "a capped desktop still fills the phone");
      v.runTimers();
      assert.deepEqual(v.now(), settled, "no late timer disturbs it");
      assert.equal(v.nudges, 0, "a late timer never resizes the guest");
      v.turn(390, 1000);
      v.window.fire(maxW ? "pageshow" : "resize");
      const tall = fits(v, 390, 1000, maxW, maxH);
      if (maxW) assert.ok(tall.left > 0, "a tall phone has its rest at the sides");
      v.turn(844, 390);
      if (maxW) v.visual.fire("resize"); else v.window.fire("orientationchange");
      v.runTimers();
      fits(v, 844, 390, maxW, maxH);
      assert.deepEqual([v.at(-50, -50), v.at(5000, 5000)], [[0, 0], [839, 1817]], "touches beside the desktop stay on its edge");

      const old = { display: v.display, root: v.root };
      v.display = null;
      v.document();
      v.frame.fire("load");
      const blank = v.now();
      assert.deepEqual(v.remote(), [0, 0], "a new document starts blank");
      v.resize(old.display, 1920, 1080);
      v.changed(old.root, "childList");
      assert.deepEqual(v.now(), blank, "the old document no longer counts");
      v.newDisplay(800, 1200);
      assert.deepEqual(v.remote(), [800, 1200]);
      const replaced = v.display;
      v.newDisplay(900, 1600);
      v.resize(replaced, 800, 1000);
      assert.deepEqual(v.remote(), [900, 1600], "a replaced display no longer counts");
      assert.ok(!v.observers.some((o) => [old.root, old.display, replaced].includes(o.target)), "nothing old is still watched");
      v.runTimers();
      assert.equal(v.nudges, 0, "a new frame never resizes the guest");
    }
  },
  fill() {
    const [coverFit, mapPoint] = new Function(`${FIT}\n${cut(filled, "function coverFit(", "function mapPoint(")}\nreturn [coverFit, mapPoint];`)();
    for (const [w, h] of [[390, 844], [844, 390]]) {
      const f = coverFit(w, h, 3, 840, 1818, 1024, 1800), wide = f.width * f.scale, high = f.height * f.scale;
      assert.ok(wide + 1e-9 >= w && high + 1e-9 >= h && (f.left < 0 || f.top < 0), "the screen is covered");
      near(f.left * 2 + wide, w, 1e-7, "in the middle");
      near(f.top * 2 + high, h, 1e-7, "in the middle");
      assert.ok(f.pixels[0] <= 840 && f.pixels[1] <= 1818, "within the output limit");
      assert.deepEqual(mapPoint(f, w / 2, h / 2, 1024, 1800), { x: 512, y: 900 });
    }
    for (const part of ['var fitMode="fit";', "canFill=remoteW>0&&remoteH>0", "fitButton.disabled=!canFill", "Show whole desktop"]) assert.ok(filled.includes(part), part);
  },
};
(async () => cases[name]())().catch((e) => { console.error(e); process.exit(1); });
