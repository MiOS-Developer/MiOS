# AI-hint: Sibling unit test for the Portal as an installed web app (portal_assets): the manifest from the SSOT (name, short_name, id, start_url, scope, display + display_override, [colors].bg theme/background, any/maskable/monochrome icons, [portal.app].shortcuts), the icons in the [colors] palette, the service worker run in node (the app shell only; never /portal/home.json, /portal/home/stats, /portal/desktop, /portal/proxy, terminals or the API; the offline page for a lost network), the offline and refusal pages, the sign-in paths, and in a real browser the reduced-transparency fallback and the tables that stack into cards in a narrow container. Every check has its negative control.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py, usr/lib/mios/ts/portal/styles.ts, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml
# AI-doc: usr/share/doc/mios/manual/routing.md

import copy
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_LIB = os.path.normpath(os.path.join(_HERE, ".."))
_TREE = os.path.normpath(os.path.join(_HERE, "..", "..", "..", ".."))
for _p in (_HERE, _LIB):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import mios_toml  # noqa: E402
from mios_pipe.routing import portal_assets  # noqa: E402

_STYLES = os.path.join(_TREE, "usr/lib/mios/ts/portal/styles.ts")


def _vendor():
    return mios_toml.load_vendor()


class TestManifest(unittest.TestCase):
    def test_positive_every_install_field_comes_from_the_ssot(self):
        v = _vendor()
        m = portal_assets.manifest(v)
        bg = mios_toml.colors(v)["bg"]
        for key, want in (("id", "/"), ("start_url", "/"), ("scope", "/"), ("display", "standalone")):
            self.assertEqual(m[key], want, key)
        self.assertEqual(m["display_override"], ["window-controls-overlay", "standalone"])
        self.assertEqual(m["name"], v["desktop"]["portal"]["gecko"]["name"])
        self.assertEqual(m["short_name"], v["portal"]["home"]["title"])
        self.assertEqual(m["description"], v["portal"]["app"]["description"])
        self.assertEqual((m["theme_color"], m["background_color"]), (bg, bg))
        purposes = {(i["src"], i["purpose"]) for i in m["icons"]}
        self.assertTrue({("/portal/icon-192.png", "any"), ("/portal/icon-512.png", "any"),
                         ("/portal/icon-maskable.svg", "maskable"), ("/portal/icon-monochrome.svg", "monochrome")} <= purposes)
        labels = {n["id"]: n["label"] for n in v["portal"]["home"]["nav"]}
        self.assertEqual([(s["name"], s["url"]) for s in m["shortcuts"]],
                         [(labels[i], "/#/" + i) for i in v["portal"]["app"]["shortcuts"]])
        self.assertEqual(json.loads(portal_assets._PORTAL_MANIFEST), m, "the vendor manifest is the SSOT's")

    def test_negative_a_changed_or_bad_ssot_value_changes_the_manifest(self):
        v = copy.deepcopy(_vendor())
        v["colors"]["bg"] = "#123456"
        v["portal"]["app"]["shortcuts"] = ["chat", "nonexistent-page", 7]
        m = portal_assets.manifest(v)
        self.assertEqual(m["theme_color"], "#123456")
        self.assertEqual([s["url"] for s in m["shortcuts"]], ["/#/chat"], "an id no nav item has is dropped")
        v["colors"]["bg"] = "red;}"
        self.assertNotIn("theme_color", portal_assets.manifest(v), "only a #hex colour is a theme colour")
        del v["portal"]["app"]["shortcuts"], v["portal"]["app"]["description"]
        m = portal_assets.manifest(v)
        self.assertEqual(m["shortcuts"], [])
        self.assertNotIn("description", m)

    def test_icons_take_the_palette_and_maskable_keeps_the_safe_zone(self):
        v = _vendor()
        c = mios_toml.colors(v)
        tile, mask, mono = (portal_assets.icon_svg(v, p) for p in portal_assets.ICON_PURPOSES)
        for svg in (tile, mask):
            self.assertIn(f'fill="{c["bg"]}"', svg)
            self.assertIn(f'stroke="{c["cursor"]}"', svg)
        self.assertIn('rx="104"', tile)
        self.assertNotIn("rx=", mask, "maskable is full bleed")
        self.assertIn("scale(.8)", mask, "the mark sits in the central 80%")
        self.assertNotIn("<rect", mono, "monochrome is the mark alone")
        self.assertNotIn(c["cursor"], mono)
        changed = copy.deepcopy(v)
        changed["colors"]["bg"] = "#010203"
        self.assertIn('fill="#010203"', portal_assets.icon_svg(changed))
        self.assertNotIn('fill="#010203"', tile)

    def test_png_icon_is_the_svg_mark_in_the_palette_and_the_baked_ones_are_current(self):
        try:
            import PIL  # noqa: F401
        except ImportError:
            self.skipTest("Pillow is not installed")
        import importlib.machinery
        import importlib.util
        tool = os.path.join(_TREE, "usr/libexec/mios/mios-portal-icons")
        spec = importlib.util.spec_from_loader("mios_portal_icons", importlib.machinery.SourceFileLoader("mios_portal_icons", tool))
        icons = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(icons)
        v = _vendor()
        c = mios_toml.colors(v)
        for size in icons.SIZES:
            self.assertEqual(icons.palette_mismatches(portal_assets.icon_png(v, size), c, size), [], size)
            with open(os.path.join(_TREE, f"usr/share/mios/portal/icon-{size}.png"), "rb") as f:
                self.assertEqual(icons.palette_mismatches(f.read(), c, size), [],
                                 f"icon-{size}.png is stale: run usr/libexec/mios/mios-portal-icons")
        changed = copy.deepcopy(v)
        changed["colors"].update(bg="#010203", cursor="#F0F0F0", fg="#40E040")
        drawn = portal_assets.icon_png(changed, 192)
        self.assertEqual(icons.palette_mismatches(drawn, mios_toml.colors(changed), 192), [])
        self.assertEqual(len(icons.palette_mismatches(drawn, c, 192)), 3, "a palette change redraws every role")

    def test_pwa_head_has_theme_color_per_scheme(self):
        v = _vendor()
        c = mios_toml.colors(v)
        head = portal_assets.pwa_head(v)
        self.assertIn(f'<meta name="theme-color" media="(prefers-color-scheme: dark)" content="{c["bg"]}">', head)
        self.assertIn(f'<meta name="theme-color" media="(prefers-color-scheme: light)" content="{c["fg"]}">', head)
        for tag in ('rel="manifest"', 'rel="apple-touch-icon"', "apple-mobile-web-app-capable", "black-translucent"):
            self.assertIn(tag, head)
        bad = copy.deepcopy(v)
        bad["colors"]["bg"] = "nope"
        self.assertNotIn("prefers-color-scheme: dark", portal_assets.pwa_head(bad))


# The service worker in a node vm: fetch answers 200 (or a status per path), the cache records what is put and matched.
_SW_NODE = r"""
const vm = require('vm'), fs = require('fs');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const handlers = {}, ev = {respond: [], put: [], match: [], installed: []};
const status = input.status || {};
const ctx = {URL, location: {origin: 'https://portal.invalid'},
  self: {addEventListener: (t, fn) => { handlers[t] = fn; }, skipWaiting() {}, clients: {claim() {}}},
  caches: {open: async () => ({put: (req, r) => { (input.phase === 'install' ? ev.installed : ev.put).push(typeof req === 'string' ? req : new URL(req.url).pathname); }}),
           match: async (req) => { ev.match.push(typeof req === 'string' ? req : new URL(req.url).pathname); return {offline: true}; }, keys: async () => []},
  fetch: async (req) => { const p = typeof req === 'string' ? req : new URL(req.url).pathname;
    if (input.offline) throw new TypeError('offline');
    return {status: status[p] || 200, redirected: false, type: 'basic', clone() { return this; }}; }};
vm.createContext(ctx);
vm.runInContext(input.js, ctx);
(async () => {
  if (input.phase === 'install') {
    let wait; handlers.install({waitUntil: (p) => { wait = p; }}); await wait;
  } else for (const [path, mode] of input.paths) {
    const request = {method: 'GET', mode: mode || 'cors', url: 'https://portal.invalid' + path};
    handlers.fetch({request, respondWith: (p) => { ev.respond.push(path); p.then(() => {}, () => {}); }});
  }
  await new Promise((r) => setTimeout(r, 20));
  process.stdout.write(JSON.stringify(ev));
})();
"""

_PRIVATE = ["/portal/home.json", "/portal/home/stats", "/portal/home/desktops?host=x", "/portal/desktop",
            "/portal/desktop?c=YWJj", "/portal/desktop?c=YWJj&embed=1", "/portal/proxy/8080/", "/portal/proxy/8080/app.js",
            "/portal/term/7681", "/portal/config", "/portal/status", "/v1/models"]


@unittest.skipUnless(shutil.which("node"), "node runs the service worker")
class TestServiceWorker(unittest.TestCase):
    def _run(self, js, **data):
        out = subprocess.run(["node", "-e", _SW_NODE], input=json.dumps({"js": js, **data}), capture_output=True,
                             text=True, timeout=30)
        self.assertEqual(out.returncode, 0, out.stderr[-400:])
        return json.loads(out.stdout)

    def test_positive_signed_in_data_and_streams_are_never_answered_or_kept(self):
        ev = self._run(portal_assets._PORTAL_SW, paths=[[p, "cors"] for p in _PRIVATE])
        self.assertEqual((ev["respond"], ev["put"], ev["match"]), ([], [], []), ev)

    def test_positive_the_shell_is_kept_and_answers_offline(self):
        shell = list(portal_assets.SW_SHELL)
        ev = self._run(portal_assets._PORTAL_SW, paths=[[p, "cors"] for p in shell])
        self.assertEqual(ev["respond"], shell)
        self.assertEqual(sorted(ev["put"]), sorted(shell))
        off = self._run(portal_assets._PORTAL_SW, offline=True, paths=[["/portal/glass.css", "cors"], ["/", "navigate"],
                                                                       ["/portal/desktop?c=YWJj", "navigate"]])
        self.assertEqual(sorted(off["match"]), ["/portal/glass.css", "/portal/offline", "/portal/offline"],
                         "a page without a network is the offline page, never a kept copy of it")
        self.assertEqual(off["put"], [])

    def test_install_keeps_only_what_answers_200(self):
        ev = self._run(portal_assets._PORTAL_SW, phase="install", status={"/portal/home.js": 401})
        self.assertNotIn("/portal/home.js", ev["installed"], "signed out, the bundle is not kept")
        self.assertEqual(sorted(ev["installed"]), sorted(p for p in portal_assets.SW_SHELL if p != "/portal/home.js"))
        signed = self._run(portal_assets._PORTAL_SW, phase="install")
        self.assertIn("/portal/home.js", signed["installed"])

    def test_negative_a_worker_that_caches_private_paths_is_caught(self):
        leaky = portal_assets._PORTAL_SW.replace("var NEVER=" + json.dumps(list(portal_assets.SW_NEVER)), "var NEVER=[]")
        leaky = leaky.replace("var SHELL=" + json.dumps(list(portal_assets.SW_SHELL)),
                              "var SHELL=" + json.dumps(list(portal_assets.SW_SHELL) + ["/portal/home.json", "/portal/desktop"]))
        self.assertNotEqual(leaky, portal_assets._PORTAL_SW)
        ev = self._run(leaky, paths=[[p, "cors"] for p in _PRIVATE])
        self.assertEqual(sorted(set(ev["put"])), ["/portal/desktop", "/portal/home.json"])
        # The NEVER list alone stops it: the same leaky shell with the list back in keeps nothing private.
        guarded = leaky.replace("var NEVER=[]", "var NEVER=" + json.dumps(list(portal_assets.SW_NEVER)))
        self.assertEqual(self._run(guarded, paths=[[p, "cors"] for p in _PRIVATE])["put"], [])


class TestPages(unittest.TestCase):
    @staticmethod
    def _literals(css):
        allowed = {"0px", "1px", "50%", "100%", "-50%", "100vw", "100vh", "100dvh", "100lvh"}
        found = re.findall(r"-?(?<![\w.#-])\d*\.?\d+(?:px|%|rem|em|vh|vw|dvh|lvh|svh|ch|pt|s|ms)(?![\w-])", css)
        return [m for m in found if m not in allowed] + re.findall(r"#[0-9a-fA-F]{3,8}\b|\brgba?\(", css)

    def test_standalone_root_precedes_home_login_and_stream_content(self):
        from mios_pipe.routing import portal_home, portal_app
        css = portal_assets.INSTALLED_WINDOW_HEAD
        self.assertIn("@media(display-mode:standalone),(display-mode:fullscreen)", css)
        self.assertIn("html:root:not([data-embed])>body{margin:0;box-sizing:border-box;height:100vh", css)
        self.assertNotIn("screen.height", css)
        self.assertNotIn("100dvh", css)
        self.assertIn("#mh-living-wallpaper{height:100vh}", css)
        self.assertIn("var(--mh-backdrop", css)
        self.assertEqual(self._literals(css), [])
        pages = [portal_home.shell_html("", "", {"title":"MiOS"}),
                 portal_assets._PORTAL_LOGIN_HTML.replace("</head>",portal_assets.pwa_head(_vendor())+"</head>"),
                 portal_assets.offline_html(_vendor()),
                 portal_app.desktop_html("/guac",portal_app.app_config({}),{},"Desktop",True)]
        for page in pages:
            self.assertEqual(page.count(css),1)
            self.assertLess(page.index(css),page.index("</head>"))
            self.assertIn("viewport-fit=cover",page)
            self.assertIn("black-translucent",page)
        self.assertLess(pages[0].index(css),pages[0].index("/portal/home.js"))

    def test_positive_offline_and_refusal_pages_are_glass_cards_from_tokens(self):
        from mios_pipe.routing import portal_app, portal_glass
        v = _vendor()
        self.assertEqual(self._literals(portal_assets.PAGE_CSS), [])
        off = portal_assets.offline_html(v)
        self.assertIn('class="mios-glass" role="status"', off)
        self.assertIn(portal_glass.glass_css(v), off)
        self.assertIn('addEventListener("online"', off)
        self.assertNotRegex(off, r"kabu|mios-1|password|token", "static: no person, host or secret")
        page = portal_app.message_html(portal_app.NOT_FOR_YOU, "Owner only", portal_glass.glass_head(v), "light", "Refused", "bad")
        self.assertIn('<html lang="en" data-theme="light">', page)
        self.assertIn('<span class="mh-pill bad">Refused</span>', page)
        self.assertIn('href="/#/desktops"', page)

    def test_negative_a_literal_in_the_page_css_is_found(self):
        self.assertNotEqual(self._literals(portal_assets.PAGE_CSS.replace("var(--mh-sp-11)", "24px", 1)), [])
        from mios_pipe.routing import portal_app
        self.assertIn('<span class="mh-pill ">', portal_app.message_html("x", state="s", tone="<b>"), "an unknown tone is dropped")

    def test_sign_in_paths_open_the_static_shell_and_nothing_else(self):
        from mios_pipe import auth
        for p in ("/portal/offline", "/portal/icon-maskable.svg", "/portal/icon-monochrome.svg", "/portal/manifest.webmanifest", "/sw.js"):
            self.assertIn(p, auth.SIGN_IN_PATHS, p)
        for p in ("/portal/home.js", "/portal/home.json", "/portal/home/stats", "/portal/desktop", "/portal/config", "/"):
            self.assertNotIn(p, auth.SIGN_IN_PATHS, p)


_BROWSER = r"""
const { chromium } = require('playwright');
const fs = require('fs');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
(async () => {
  const b = await chromium.launch();
  const out = {};
  for (const reduce of [false, true]) {
    const page = await b.newPage({ viewport: { width: 1200, height: 800 } });
    if (reduce) {
      const cdp = await page.context().newCDPSession(page);
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-transparency', value: 'reduce' }] });
    }
    await page.setContent('<!DOCTYPE html><html><head><style>:root{' + input.roles + '}' + input.css + '</style></head><body>' +
      '<div class="mios-glass" id="g">glass</div>' +
      '<div style="width:300px"><div class="mh-wrap"><table class="mh-table" id="narrow"><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>x</td><td data-label="B">y</td></tr></tbody></table></div></div>' +
      '<div style="width:1000px"><div class="mh-wrap"><table class="mh-table" id="wide"><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>x</td><td data-label="B">y</td></tr></tbody></table></div></div>' +
      '</body></html>');
    out[reduce ? 'reduce' : 'normal'] = await page.evaluate(() => {
      const g = getComputedStyle(document.getElementById('g'));
      const t = (id) => ({ tr: getComputedStyle(document.querySelector('#' + id + ' tbody tr')).display,
        head: document.querySelector('#' + id + ' thead').getBoundingClientRect().height });
      return { filter: g.backdropFilter, image: g.backgroundImage, narrow: t('narrow'), wide: t('wide') };
    });
    await page.close();
  }
  await b.close();
  process.stdout.write(JSON.stringify(out));
})().catch((e) => { process.stderr.write(String(e)); process.exit(3); });
"""


def _browser_or_skip():
    if not shutil.which("node"):
        raise unittest.SkipTest("node is not installed")
    probe = subprocess.run(["node", "-e", "require('playwright')"], capture_output=True)
    if probe.returncode:
        raise unittest.SkipTest("playwright is not installed")


class TestInBrowser(unittest.TestCase):
    """The page's own stylesheet (styles.ts homeCss) in Chromium."""

    def _css(self, styles=_STYLES, style=None):
        from mios_pipe.routing import portal_glass, portal_home
        v = _vendor()
        flags = ["--experimental-strip-types"] if subprocess.run(["node", "--experimental-strip-types", "-e", "0"],
                                                                 capture_output=True).returncode == 0 else []
        with tempfile.TemporaryDirectory() as tmp:
            script = os.path.join(tmp, "css.ts")
            with open(script, "w", encoding="utf-8") as fh:
                fh.write(f"import {{ homeCss }} from {json.dumps(styles)};\n"
                         "let raw = ''; process.stdin.on('data', (c) => raw += c);\n"
                         "process.stdin.on('end', () => { const d = JSON.parse(raw); process.stdout.write(homeCss(760, d.glass, d.style)); });\n")
            run = subprocess.run(["node", *flags, "--no-warnings", script], capture_output=True, text=True, timeout=60,
                                 input=json.dumps({"glass": portal_home.glass_tokens(v),
                                                   "style": style or portal_glass.style_tokens(v, v)}))
        self.assertEqual(run.returncode, 0, run.stderr)
        return run.stdout

    def _measure(self, css):
        from mios_pipe.routing import portal_glass
        roles = portal_glass.roles_css(_vendor()).split("{", 1)[1].rsplit("}", 1)[0]
        run = subprocess.run(["node", "-e", _BROWSER], input=json.dumps({"css": css, "roles": roles}),
                             capture_output=True, text=True, timeout=120)
        if run.returncode == 3 and "Executable doesn't exist" in run.stderr:
            raise unittest.SkipTest("no browser for playwright")
        self.assertEqual(run.returncode, 0, run.stderr[-400:])
        return json.loads(run.stdout)

    def test_two_sided_reduced_transparency_and_stacked_tables(self):
        _browser_or_skip()
        got = self._measure(self._css())
        self.assertIn("blur", got["normal"]["filter"], "the glass frosts by default")
        self.assertIn("gradient", got["normal"]["image"], "with its specular streak")
        self.assertEqual(got["reduce"]["filter"], "none", "reduced transparency: no frost")
        self.assertEqual(got["reduce"]["image"], "none", "and a solid fill")
        self.assertEqual(got["normal"]["narrow"]["tr"], "block", "a table in a narrow container stacks into cards")
        self.assertEqual(got["normal"]["narrow"]["head"], 1, "its header row is only for screen readers")
        self.assertEqual(got["normal"]["wide"]["tr"], "table-row", "the same table in a wide container stays a table")
        self.assertGreater(got["normal"]["wide"]["head"], 1)

    def test_negative_without_the_fallback_or_the_breakpoint_nothing_changes(self):
        _browser_or_skip()
        from mios_pipe.routing import portal_glass
        css = self._css()
        bare = css.replace(portal_glass.ACCESS_CSS, "")
        self.assertNotEqual(bare, css)
        self.assertIn("blur", self._measure(bare)["reduce"]["filter"], "without the fallback the frost stays")
        v = _vendor()
        style = dict(portal_glass.style_tokens(v, v))
        style.pop("split_at_px")
        flat = self._measure(self._css(style=style))
        self.assertEqual(flat["normal"]["narrow"]["tr"], "table-row", "without split_at_px no table stacks")


if __name__ == "__main__":
    unittest.main()
