# AI-hint: Regression for the B550 installed-iPhone viewer patch
# tools/patches/portal/b550-installed-ios-frame-20261208.patch. Proves, against
# synthetic frames in a node stub DOM, that the patched viewer front end (1)
# only modifies lines known to exist in the installed blob, (2) refits when the
# real desktop framebuffer replaces the first placeholder frame, (3) keeps the
# uniform capped fit centered, (4) refits across rotation and the iOS
# standalone visual viewport, and (5) maps viewport touch points to
# remote-desktop pixels including letterbox offsets and edge clamping. The
# pass predicate requires the state after the real frame: a first frame alone
# is not a pass. The harness reconstructs the viewer IIFE's known base glue
# (the size() opener, keyboard guard and element lookups) from the capped-fit
# patch's post-image and runs every line this patch adds verbatim. No
# authentication, credentials, live nodes, or proxy code are touched;
# portal_proxy.py is not read or modified.
# AI-related: /tools/patches/portal/b550-installed-ios-frame-20261208.patch,
# /tools/patches/portal/b550-installed-pwa-viewer.patch, /tools/patches/portal/README.md
# AI-functions: TestInstalledIosFramePatch

import json
import math
import os
import re
import shutil
import subprocess
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_TREE = os.path.normpath(os.path.join(_HERE, "..", "..", "..", ".."))
_PATCH = os.path.join(_TREE, "tools", "patches", "portal", "b550-installed-ios-frame-20261208.patch")
_BASE_PATCH = os.path.join(_TREE, "tools", "patches", "portal", "b550-installed-pwa-viewer.patch")


def _diff_lines(path):
    """The hunk bodies of a unified diff: (kind, text) with kind in + - space."""
    out = []
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh.read().splitlines():
            if line.startswith(("+++ ", "--- ", "diff ", "index ", "@@ ")):
                continue
            if line and line[0] in "+- ":
                out.append((line[0], line[1:]))
    return out


def _post_lines(path):
    """Context and added lines: the file content the patch produces."""
    return [t for k, t in _diff_lines(path) if k in "+ "]


def _pre_lines(path):
    """Context and removed lines: the file content the patch expects."""
    return [t for k, t in _diff_lines(path) if k in "- "]


def _js_fragments(patch):
    """Extract the patched viewer JS: the fit/map functions, the patched
    size() body, and the later()/listener tail, as the browser runs them."""
    post = _post_lines(patch)
    fit, in_fit = [], False
    size_body, tail, mode = [], [], None
    for line in post:
        if line.startswith('_FIT_JS = """function fit'):
            in_fit = True
            fit.append(line[len('_FIT_JS = """'):])
            continue
        if in_fit:
            fit.append(line[:-3] if line.endswith('}"""') else line)
            if line.endswith('}"""'):
                in_fit = False
            continue
        if "var r=fit(w,h,window.devicePixelRatio" in line and mode is None:
            mode = "size"
        if line.startswith("function later(){"):
            mode = "tail"
        if mode == "size":
            size_body.append(line)
        elif mode == "tail":
            tail.append(line)
    return "\n".join(fit), "\n".join(size_body), "\n".join(tail)


def _viewer_script(cfg_json):
    fit_js, size_body, tail = _js_fragments(_PATCH)
    glue = ("function size(){raf=0;var w=viewport.clientWidth||window.innerWidth,"
            "h=viewport.clientHeight||window.innerHeight;\n"
            "if(document.activeElement===$(\"kbd\")&&w===lastW&&h<lastH)return;\n"
            "lastW=w;lastH=h;\n")
    return _STUB + "\n" + fit_js + "\n" + glue + size_body + "\n" + tail + "\n" + _DRIVE


def _run_node(script, cfg_json):
    env = {k: v for k, v in os.environ.items() if k not in ("LD_LIBRARY_PATH", "LD_PRELOAD")}
    node = shutil.which("node")
    if not node:
        return None
    done = subprocess.run([node, "-", cfg_json], input=script, capture_output=True,
                          text=True, timeout=60, env=env, cwd=_TREE)
    if done.returncode != 0:
        raise AssertionError("viewer harness failed: " + done.stderr[-800:])
    return json.loads(done.stdout)


def _jsround(x):
    """JavaScript Math.round for our positive domain: floor(x + 0.5)."""
    return math.floor(x + 0.5)


def _fit(w, h, dpr, max_w, max_h):
    """Reference implementation of the patched fit() JS."""
    s = 1.0
    if max_w > 0 and w * dpr > max_w:
        s = min(s, max_w / (w * dpr))
    if max_h > 0 and h * dpr > max_h:
        s = min(s, max_h / (h * dpr))
    width = max(1, math.floor(w * s))
    height = max(1, math.floor(h * s))
    scale = min(w / width, h / height)
    return {"width": width, "height": height, "scale": scale,
            "left": (w - width * scale) / 2, "top": (h - height * scale) / 2,
            "pixels": [_jsround(width * dpr), _jsround(height * dpr)]}


def _map_point(f, x, y, rw, rh):
    """Reference implementation of the patched mapPoint() JS."""
    lx = (x - f["left"]) / f["scale"]
    ly = (y - f["top"]) / f["scale"]
    clamp = lambda v, hi: max(0, min(hi - 1, v))
    return [clamp(_jsround(lx * rw / f["width"]), rw), clamp(_jsround(ly * rh / f["height"]), rh)]


_STUB = r"""
const winHandlers = {}, vvHandlers = {};
const observers = [];
globalThis.MutationObserver = class {
  constructor(cb) { this.cb = cb; observers.push(this); }
  observe(target, options) { this.target = target; this.options = options; }
  disconnect() { this.target = null; }
};
function notify(target, kind) {
  observers.slice().forEach((o) => { if (o.target === target && o.options[kind]) o.cb(); });
}
globalThis.screen = { orientation: null };
globalThis.visualViewport = { addEventListener(n, f) { vvHandlers[n] = f; } };
globalThis.requestAnimationFrame = (fn) => { fn(); return 0; };
globalThis.Event = class { constructor(t) { this.type = t; } };
function makeEl() {
  return { style: {}, attrs: {}, handlers: {}, clientWidth: 0, clientHeight: 0,
    setAttribute(k, v) { this.attrs[k] = String(v); },
    addEventListener(n, f) { (this.handlers[n] = this.handlers[n] || []).push(f); },
    fire(n) { (this.handlers[n] || []).forEach((f) => f()); } };
}
const f = makeEl();
const documentElement = { clientWidth: 390, clientHeight: 844 };
let logicalDisplay = null;
f.contentDocument = { documentElement,
  querySelector(selector) { return selector === ".display > div:first-child > div:first-child" ? logicalDisplay : null; } };
f.contentWindow = { dispatchEvent() { state.nudges++; } };
const viewport = makeEl();
const kbd = makeEl();
const state = { nudges: 0 };
const win = { innerWidth: 0, innerHeight: 0, devicePixelRatio: 3,
  addEventListener(n, fn) { (winHandlers[n] = winHandlers[n] || []).push(fn); },
  dispatchEvent(e) { (winHandlers[e.type] || []).forEach((fn) => fn(e)); } };
win.Event = globalThis.Event;
globalThis.window = win;
globalThis.document = { activeElement: null };
const $ = () => kbd;
const cfg = JSON.parse(process.argv[2]);
let raf = 0, last = "", lastW = 0, lastH = 0;
"""

_DRIVE = r"""
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function setViewport(w, h) { viewport.clientWidth = w; viewport.clientHeight = h; window.innerWidth = w; window.innerHeight = h; }
function frame(rw, rh) {
  if (!logicalDisplay) {
    logicalDisplay = { style: { width: rw + "px", height: rh + "px" } };
    notify(documentElement, "childList");
  } else {
    logicalDisplay.style.width = rw + "px";
    logicalDisplay.style.height = rh + "px";
    notify(logicalDisplay, "attributes");
  }
}
function fireVv() { Object.values(vvHandlers).forEach((fn) => fn()); }
function snap() {
  const fit = window.__miosFit;
  return { style: { width: f.style.width, height: f.style.height, left: f.style.left, top: f.style.top, transform: f.style.transform },
           pixels: f.attrs["data-pixels"] || "", remoteW: fit ? fit.remoteW : 0, remoteH: fit ? fit.remoteH : 0,
           width: fit ? fit.width : 0, height: fit ? fit.height : 0, scale: fit ? fit.scale : 0,
           left: fit ? fit.left : 0, top: fit ? fit.top : 0 };
}
function mapAt(x, y) { const m = window.__miosFit ? window.__miosFit.map(x, y) : null; return m ? [m.x, m.y] : null; }
(async () => {
  const out = {};
  setViewport(390, 844);
  size();
  f.fire("load");
  out.s0 = snap();
  frame(1818, 840);
  out.s1 = snap();
  out.m1c = mapAt(195, 422);
  frame(840, 1818);
  out.s2 = snap();
  out.m2c = mapAt(195, 422);
  await sleep(1100);
  out.s2late = snap();
  out.nudges = state.nudges;
  setViewport(844, 390);
  window.dispatchEvent({ type: "resize" });
  window.dispatchEvent({ type: "orientationchange" });
  fireVv();
  await sleep(400);
  out.s3 = snap();
  out.m3c = mapAt(422, 195);
  out.m3neg = mapAt(-50, -50);
  out.m3big = mapAt(5000, 5000);
  // A new iframe document starts blank; the prior desktop must not leak.
  const oldNode = logicalDisplay;
  const oldRoot = f.contentDocument.documentElement;
  logicalDisplay = null;
  const secondRoot = { clientWidth: 390, clientHeight: 844 };
  f.contentDocument = { documentElement: secondRoot,
    querySelector: () => logicalDisplay };
  f.fire("load");
  out.reconnectBlank = snap();
  oldNode.style.width = "1920px";
  notify(oldNode, "attributes");
  notify(oldRoot, "childList");
  out.oldNotificationsIgnored = snap();
  // The display can also be replaced inside the same iframe document.
  logicalDisplay = { style: { width: "800px", height: "1200px" } };
  notify(secondRoot, "childList");
  out.reconnected = snap();
  const replaced = logicalDisplay;
  logicalDisplay = { style: { width: "900px", height: "1600px" } };
  notify(secondRoot, "childList");
  out.replaced = snap();
  replaced.style.height = "1000px";
  notify(replaced, "attributes");
  out.replacedStillCurrent = snap();
  out.staleObservers = observers.filter((o) =>
    o.target === oldRoot || o.target === oldNode || o.target === replaced).length;
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e && e.stack || String(e)); process.exit(1); });
"""


def _real_frame_pass(state):
    """The pass predicate: the real 840x1818 portrait desktop replaced the
    placeholder while the iframe viewport stayed fixed. A run that
    only ever delivered the first frame cannot satisfy this."""
    return state["remoteW"] == 840 and state["remoteH"] == 1818


class TestInstalledIosFramePatch(unittest.TestCase):
    def test_patch_only_touches_known_installed_blob_lines(self):
        """NEGATIVE guard: every line this patch removes is
        a line the installed blob is known to contain (the capped-fit patch's
        own pre-image), so the patch cannot drift off its base."""
        base = set(_pre_lines(_BASE_PATCH))
        mine = _diff_lines(_PATCH)
        self.assertTrue(mine)
        unknown = [t for k, t in mine if k == "-" and t not in base]
        self.assertEqual(unknown, [], "removed line not present in the installed blob base: %r" % unknown[:3])

    def test_patch_replaces_stretch_with_uniform_fit_and_touch_map(self):
        """The patched fit is uniformly scaled and centered (no sx/sy stretch),
        and the viewer publishes a touch mapper and a remote-size watcher."""
        post = "\n".join(_post_lines(_PATCH))
        self.assertIn("scale:scale,left:(w-width*scale)/2", post)
        self.assertIn("function mapPoint(", post)
        self.assertIn("window.__miosFit=", post)
        self.assertIn("function remoteSize(", post)
        self.assertIn("visualViewport", post)
        self.assertNotIn("r.sx", post)
        self.assertNotIn("r.sy", post)
        pre = "\n".join(_pre_lines(_PATCH))
        self.assertIn("r.sx", pre, "the patch must be written against the sx/sy installed base")

    def _assert_states(self, out, cap_w, cap_h):
        fit0 = _fit(390, 844, 3, cap_w, cap_h)
        fit3 = _fit(844, 390, 3, cap_w, cap_h)
        self.assertEqual((out["reconnectBlank"]["remoteW"], out["reconnectBlank"]["remoteH"]), (0, 0))
        self.assertEqual(out["oldNotificationsIgnored"], out["reconnectBlank"])
        self.assertEqual((out["reconnected"]["remoteW"], out["reconnected"]["remoteH"]), (800, 1200))
        self.assertEqual((out["replaced"]["remoteW"], out["replaced"]["remoteH"]), (900, 1600))
        self.assertEqual(out["replacedStillCurrent"], out["replaced"])
        self.assertEqual(out["staleObservers"], 0)
        # s0: no frame negotiated yet.
        self.assertEqual((out["s0"]["remoteW"], out["s0"]["remoteH"]), (0, 0))
        # s1: the first (placeholder) frame, landscape 1818x840.
        s1 = out["s1"]
        self.assertEqual((s1["remoteW"], s1["remoteH"]), (1818, 840))
        self.assertEqual(s1["width"], fit0["width"])
        self.assertEqual(s1["height"], fit0["height"])
        # s2: the real portrait desktop replaced the placeholder; the frame
        # state changed without resizing the iframe or nudging the inner client.
        s2 = out["s2"]
        self.assertEqual((s2["remoteW"], s2["remoteH"]), (840, 1818))
        self.assertNotEqual((s1["remoteW"], s1["remoteH"]), (s2["remoteW"], s2["remoteH"]),
                            "the real frame must be handled differently from the placeholder")
        self.assertEqual(out["s2late"], s2, "the settle timers must not disturb the settled real frame")
        # s3: rotation refits with the landscape viewport.
        s3 = out["s3"]
        self.assertEqual((s3["width"], s3["height"]), (fit3["width"], fit3["height"]))
        self.assertAlmostEqual(s3["scale"], fit3["scale"], places=9)
        self.assertAlmostEqual(s3["left"], fit3["left"], places=9)
        self.assertAlmostEqual(s3["top"], fit3["top"], places=9)
        # Style contract: iframe box, centering offset, pixel size, transform.
        self.assertEqual(s2["style"]["width"], "%dpx" % fit0["width"])
        self.assertEqual(s2["style"]["height"], "%dpx" % fit0["height"])
        self.assertEqual(s2["pixels"], "x".join(str(p) for p in fit0["pixels"]))
        self.assertAlmostEqual(float(s2["style"]["left"].rstrip("px")), fit0["left"], places=6)
        self.assertAlmostEqual(float(s2["style"]["top"].rstrip("px")), fit0["top"], places=6)
        if fit0["scale"] == 1:
            self.assertEqual(s2["style"]["transform"], "")
        else:
            m = re.fullmatch(r"scale\(([-0-9.eE]+)\)", s2["style"]["transform"])
            self.assertIsNotNone(m, s2["style"]["transform"])
            self.assertAlmostEqual(float(m.group(1)), fit0["scale"], places=12)
        # Touch mapping: viewport centre -> remote centre; clamped at the edges.
        for name, pt, f_, rw, rh in (("m1c", (195, 422), fit0, 1818, 840),
                                     ("m2c", (195, 422), fit0, 840, 1818),
                                     ("m3c", (422, 195), fit3, 840, 1818)):
            got, want = out[name], _map_point(f_, pt[0], pt[1], rw, rh)
            self.assertLess(abs(got[0] - want[0]), 3, "%s x: %r vs %r" % (name, got, want))
            self.assertLess(abs(got[1] - want[1]), 3, "%s y: %r vs %r" % (name, got, want))
        self.assertEqual(out["m3neg"], [0, 0], "off-canvas touches clamp to the remote top-left")
        self.assertEqual(out["m3big"], [839, 1817], "off-canvas touches clamp to the remote bottom-right")
        # The pass predicate: first frame alone is not a pass.
        self.assertFalse(_real_frame_pass(s1), "a first placeholder frame alone must not pass")
        self.assertTrue(_real_frame_pass(out["s2late"]), "the real frame must pass")
        self.assertEqual(out["nudges"], 0, "never trigger guest resize from a framebuffer update")
        if cap_w:
            self.assertGreater(fit0["scale"], 1.0)
            self.assertLess(abs(fit0["left"]) + abs(fit0["top"]), 2.0, "the capped profile still fills the phone")

    def test_synthetic_frames_placeholder_then_real_then_rotation(self):
        """POSITIVE: the full synthetic frame sequence (placeholder, real
        desktop, rotation) ends in the passing state."""
        out = _run_node(_viewer_script('{"maxW": 0, "maxH": 0, "src": "about:blank"}'),
                        '{"maxW": 0, "maxH": 0, "src": "about:blank"}')
        if out is None:
            self.skipTest("node is not installed")
        self._assert_states(out, 0, 0)

    def test_synthetic_frames_under_the_capped_profile(self):
        """POSITIVE: the same sequence under the measured 840x1818 mitigation
        caps: the capped frame is uniformly fitted and centered, and mapping
        goes through the letterbox offsets."""
        out = _run_node(_viewer_script('{"maxW": 840, "maxH": 1818, "src": "about:blank"}'),
                        '{"maxW": 840, "maxH": 1818, "src": "about:blank"}')
        if out is None:
            self.skipTest("node is not installed")
        self._assert_states(out, 840, 1818)

    def test_first_frame_alone_is_not_a_pass(self):
        """NEGATIVE: a harness that only ever delivers the first placeholder
        frame must fail the pass predicate."""
        script = _viewer_script('{"maxW": 0, "maxH": 0, "src": "about:blank"}').replace(
            "frame(840, 1818);", "if (false) frame(840, 1818);")
        out = _run_node(script, '{"maxW": 0, "maxH": 0, "src": "about:blank"}')
        if out is None:
            self.skipTest("node is not installed")
        self.assertEqual((out["s2"]["remoteW"], out["s2"]["remoteH"]), (1818, 840),
                         "without the real frame the state stays on the placeholder")
        self.assertFalse(_real_frame_pass(out["s2"]), "first frame alone is not a pass")


if __name__ == "__main__":
    unittest.main()
