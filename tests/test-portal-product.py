#!/usr/bin/env python3
# AI-hint: Hermetic positive and negative controls for the MiOS-Portal SSOT spec (mp-01..03): the [desktop.portal.gecko] table renders every src/mios-portal product file through [dotfiles.registry.portal-*]; the portal-product gate rejects a pinned version, a literal colour or port, an unregistered file, a missing Gecko linkage exception and a phase header that disagrees with [build.phases]; the stager fills @BUILD sentinels only in the build copy.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-portal-tree, tools/drift-checks.py, automation/67-bake-portal.sh
# AI-functions: Root, TestRender, TestSidePanels, TestChatAnswers, TestGate, TestStage
"""Every case runs in a throwaway copy of the files it needs; the repository is only read."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
TREE = "src/mios-portal"
NEEDED = [
    "usr/share/mios/mios.toml",
    "usr/lib/mios/mios_toml.py",
    "usr/libexec/mios/mios-dotfiles-render",
    "usr/libexec/mios/mios-portal-tree",
    "usr/share/mios/portal/icon-512.png",
    "usr/lib/mios/portal/mios-autoconfig.cfg",
    "tools/drift-checks.py",
    "automation/67-bake-portal.sh",
    "usr/bin/mios-portal",
]
SURFACES = ["portal-surfer", "portal-mozconfig-common", "portal-mozconfig-linux", "portal-lane-artifact",
            "portal-lane-full", "portal-branding-prefs", "portal-chrome", "portal-policies", "portal-prefs",
            "portal-autoconfig", "portal-autoconfig-installed"]


CHAT_PROVIDER_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const source=fs.readFileSync(input.path,'utf8');
const match=source.match(/^function ensureMiOSChatProvider\([^\n]*\n[\s\S]*?^}/m);
if (!match) throw new Error('missing provider registration');
const providers=new Map(input.providers || []),errors=[];
const GenAI={chatProviders:input.unsupported?null:providers};
// The current active Gecko getter spreads only the registered metadata. This
// map intentionally belongs to another realm, like a ChromeUtils module export.
const info=()=>({iconUrl:'default',...providers.get(input.url)});
const before=info();
const ctx={URL,miosChatUrl:input.url,miosChatName:input.name,
  ChromeUtils:{importESModule(uri){
    if(uri!=='moz-src:///browser/components/genai/GenAI.sys.mjs')throw new Error('wrong module');
    if(input.throwImport)throw new Error('fixture private import error');
    return {GenAI};}},Cu:{reportError(value){errors.push(value);}},
  Services:{prefs:{setStringPref(){throw new Error('selection must not change');}}}};
vm.createContext(ctx);vm.runInContext(match[0],ctx);
const first=vm.runInContext('ensureMiOSChatProvider()',ctx);
const once=JSON.stringify([...providers]);
const second=vm.runInContext('ensureMiOSChatProvider()',ctx);
process.stdout.write(JSON.stringify({first,second,before,after:info(),providers:[...providers],
  stable:once===JSON.stringify([...providers]),errors}));
'''


class TestChatProvider(unittest.TestCase):
    def run_registration(self, **changes):
        payload={'path':os.path.join(REPO,'usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl'),
                 'url':'http://localhost:8200','name':'MiOS AI',
                 'providers':[['https://operator.example/',{'id':'operator','name':'Private provider','custom':{'keep':True}}]],**changes}
        proc=subprocess.run(['node','-e',CHAT_PROVIDER_NODE],input=json.dumps(payload),
                            capture_output=True,text=True,check=True,timeout=15)
        return json.loads(proc.stdout)

    def test_named_iframe_provider_fixes_sidebar_label_without_changing_peers_or_selection(self):
        result=self.run_registration()
        self.assertNotIn('name',result['before'])
        self.assertTrue(result['first'])
        self.assertEqual(result['after']['name'],'MiOS AI')
        self.assertEqual(result['providers'][0],['https://operator.example/',{'id':'operator','name':'Private provider','custom':{'keep':True}}])
        self.assertTrue(result['second'])
        self.assertTrue(result['stable'])

    def test_existing_operator_provider_metadata_survives(self):
        existing={'id':'custom','name':'Operator name','iconUrl':'','custom':{'keep':True}}
        result=self.run_registration(providers=[['http://localhost:8200',existing]])
        self.assertEqual(result['providers'],[['http://localhost:8200',existing]])
        self.assertTrue(result['stable'])

    def test_iframe_web_addresses_have_separate_configuration_controls(self):
        with open(os.path.join(REPO,'usr/share/mios/configurator/mios.html')) as source:
            html=source.read()
        for key in ('browser_ai.provider_url','desktop.portal.gecko.chat_url','ai.endpoint'):
            self.assertEqual(html.count('data-key="'+key+'"'),1)

    def test_unsupported_api_or_invalid_url_cannot_mutate_provider_metadata(self):
        for changes in ({'url':'javascript:alert(1)'},{'url':'http://u:p@localhost:8200'},
                        {'url':'not a URL'},{'unsupported':True},{'throwImport':True}):
            with self.subTest(changes=changes):
                result=self.run_registration(**changes)
                self.assertFalse(result['first'])
                self.assertEqual(len(result['providers']),1)
                self.assertNotIn('fixture private',str(result['errors']))


class Root:
    """A minimal copy of the repo: SSOT, renderer, stager, gate, portal templates and product tree."""

    def __init__(self):
        self.path = tempfile.mkdtemp(prefix="mios-portal-test-")
        for rel in NEEDED:
            dst = os.path.join(self.path, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copy2(os.path.join(REPO, rel), dst)
        tdir = "usr/share/mios/theme/templates"
        os.makedirs(os.path.join(self.path, tdir))
        for fn in os.listdir(os.path.join(REPO, tdir)):
            shutil.copy2(os.path.join(REPO, tdir, fn), os.path.join(self.path, tdir, fn))
        shutil.copytree(os.path.join(REPO, TREE), os.path.join(self.path, TREE))

    def close(self):
        shutil.rmtree(self.path, ignore_errors=True)

    def p(self, rel):
        return os.path.join(self.path, rel)

    def read(self, rel):
        with open(self.p(rel), encoding="utf-8") as fh:
            return fh.read()

    def write(self, rel, text):
        os.makedirs(os.path.dirname(self.p(rel)), exist_ok=True)
        with open(self.p(rel), "w", encoding="utf-8") as fh:
            fh.write(text)

    def edit(self, rel, old, new):
        text = self.read(rel)
        assert text.count(old) == 1, (rel, old, text.count(old))
        self.write(rel, text.replace(old, new))

    def env(self):
        env = {k: v for k, v in os.environ.items() if k not in ("MIOS_TOML", "MIOS_VENDOR_TOML", "MIOS_VENDOR_TOML_D")}
        env.update(MIOS_THEME_ROOT=self.path, MIOS_TOML_ROOT=self.path, MIOS_DRIFT_ROOT=self.path,
                   MIOS_VENDOR_TOML=self.p("usr/share/mios/mios.toml"),
                   MIOS_HOST_TOML="/nonexistent.toml", MIOS_USER_TOML="/nonexistent.toml")
        return env

    def run(self, *argv):
        return subprocess.run([sys.executable, "-I", *argv], capture_output=True, text=True, env=self.env(),
                              cwd=self.path, timeout=120)

    def render(self, *names):
        return self.run(self.p("usr/libexec/mios/mios-dotfiles-render"), "render", *(names or SURFACES))

    def check(self):
        return self.run(self.p("usr/libexec/mios/mios-dotfiles-render"), "check", *SURFACES)

    def gate(self):
        return self.run(self.p("tools/drift-checks.py"), "portal-product")

    def ssot(self):
        with open(self.p("usr/share/mios/mios.toml"), "rb") as fh:
            return tomllib.load(fh)


class Case(unittest.TestCase):
    def setUp(self):
        self.root = Root()
        self.addCleanup(self.root.close)

    def assertOk(self, proc):
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def assertFails(self, proc, needle):
        self.assertNotEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIn(needle, proc.stdout + proc.stderr)


class TestRender(Case):
    def test_positive_committed_tree_is_the_ssot_projection(self):
        self.assertOk(self.root.check())

    def test_positive_render_fills_identity_urls_and_layout_from_the_ssot(self):
        self.assertOk(self.root.render())
        d = self.root.ssot()
        g, port = d["desktop"]["portal"]["gecko"], d["ports"]["agent_pipe"]
        surfer = json.loads(self.root.read(f"{TREE}/surfer.json"))
        self.assertEqual((surfer["name"], surfer["appId"], surfer["binaryName"]), (g["name"], g["app_id"], g["binary"]))
        self.assertEqual(surfer["version"]["version"], "@BUILD:firefox_version@")
        self.assertEqual(list(surfer["brands"]), [g["brand"]])
        self.assertEqual(surfer["brands"][g["brand"]]["backgroundColor"].upper(), d["colors"]["bg"].upper())
        pol = json.loads(self.root.read(f"{TREE}/install/distribution/policies.json"))["policies"]
        self.assertIs(pol["DisableAppUpdate"], True)
        self.assertEqual(pol["Homepage"]["URL"], f"http://localhost:{port}/")
        self.assertEqual(pol["Preferences"]["browser.ml.chat.provider"]["Value"],
                         f"http://localhost:{d['ports']['open_webui']}")
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        self.assertIn(f'const miosInferenceEndpoint = "http://localhost:{port}/v1";', auto)
        self.assertIn(f'const miosChatUrl = "http://localhost:{d["ports"]["open_webui"]}";', auto)
        for off in ("browser.smartwindow.enabled", "browser.ml.enable", "browser.ml.linkPreview.enabled"):
            self.assertIs(pol["Preferences"][off]["Value"], False, off)
        self.assertNotRegex(json.dumps(pol), r"mozilla\.(org|com|net)|firefox\.com")
        # App-level defaults (read after omni.ja's firefox.js), never the GRE defaults/pref/ where
        # firefox.js overrides every sidebar.* / uidensity key (the horizontal-tabs regression).
        self.assertFalse(os.path.exists(os.path.join(self.root.path, TREE, "install/defaults/pref/mios-portal.js")))
        prefs = self.root.read(f"{TREE}/install/browser/defaults/preferences/mios-portal.js")
        self.assertIn('pref("sidebar.verticalTabs", true);', prefs)
        self.assertIn('pref("sidebar.position_start", true);', prefs)
        self.assertIn('pref("mios.portal.chat.end", true);', prefs)
        moz = self.root.read(f"{TREE}/configs/common/mozconfig")
        self.assertNotIn("MOZ_APP_PROFILE", moz)
        self.assertIn("ac_add_options --with-distribution-id=${appId}", moz)
        self.assertIn("--profile", self.root.read("usr/bin/mios-portal"))
        self.assertNotIn("--enable-lto", self.root.read(f"{TREE}/configs/lanes/full.mozconfig"))
        self.assertIn("--enable-artifact-builds", self.root.read(f"{TREE}/configs/lanes/artifact.mozconfig"))

    def test_negative_flipping_the_chat_side_changes_the_render_and_fails_the_drift_gate(self):
        self.root.edit("usr/share/mios/mios.toml", "chat_at_end          = true", "chat_at_end          = false")
        self.assertFails(self.root.check(), "portal-prefs")
        self.assertOk(self.root.render("portal-prefs"))
        self.assertIn('pref("mios.portal.chat.end", false);', self.root.read(f"{TREE}/install/browser/defaults/preferences/mios-portal.js"))

    def test_no_side_panel_is_shown_or_pinned_at_startup(self):
        # A panel that is shown lies over the page and takes its clicks; only the person may show one.
        self.assertOk(self.root.render())
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        startup = auto[auto.rindex("\ntry {"):]
        self.assertIn('"browser-window-before-show"', startup)
        for opens in (".show(", ".pin(", "expanded", "-pinned", "-open"):
            self.assertNotIn(opens, startup)
        panel = auto[auto.index("\n    [mios-side] {"):]
        self.assertIn("visibility: hidden !important;", panel[:panel.index("}")])

    def test_the_side_panels_are_styled_in_one_place(self):
        baked = self.root.read(f"{TREE}/src/browser/themes/custom/shared/shared.inc.css")
        for rule in ("position: fixed", "backdrop-filter", "::before", ".tabbrowser-tab"):
            self.assertNotIn(rule, baked)

    def test_a_panel_shows_the_page_and_not_the_windows_behind_the_browser(self):
        # The page is never left out; what a page does not paint is covered; a name of its own would blind the glass.
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        sheet = auto[auto.index("\nfunction miosPanelSheet("):auto.index("\nfunction ensureMiOSChatProvider(")]
        self.assertNotIn("clip-path", sheet)
        self.assertIn('#browser::before, #browser::after { content: "" !important; background: var(--mios-bg) !important; }', sheet)
        panel = next(rule for rule in sheet.split("}\n") if rule.lstrip().startswith("[mios-side] {") and "z-index" in rule)
        self.assertRegex(panel, r"backdrop-filter: [^;]*blur\(")
        self.assertIn("view-transition-name: none !important;", panel)

    def test_the_side_panels_take_their_sizes_and_glass_from_the_ssot(self):
        for key, new, rendered in (("panel_reveal_px      = 24", "31", "revealPx: 31,"),
                                   ("panel_reveal_delay_ms = 120", "133", "revealDelay: 133,"),
                                   ("panel_transition_ms  = 220", "234", "transition: 234,"),
                                   ("panel_page_min_px    = 400", "407", "pageMinPx: 407,"),
                                   ("panel_min_height_px  = 224", "231", "minHeightPx: 231,"),
                                   ("panel_page_light_pct = 45", "47", "light = 47;"),
                                   ("dock_hide_delay_ms       = 600", "613", "hideDelay: 613,"),
                                   ("tabs_min_width_px    = 200", "211", "tabsMinPx: 211,"),
                                   ("chat_min_width_px    = 300", "311", "chatMinPx: 311,"),
                                   ("compact_height_ratio = 0.618", "0.6", "heightShare: 0.6,"),
                                   ("column_share = 0.3819660112501051", "0.37", "chatShare: 0.37,"),
                                   ("monitor_share = 0.2360679774997897", "0.22", "tabsShare: 0.22,"),
                                   ("\naspect = 1.414", "1.5", "paperAspect: 1.5,"),
                                   ("\nbevel_strength = 0.12", "0.13", 'layer("light", 0.13,'),
                                   ("\nbevel_shadow = 0.12", "0.14", 'layer("shade", 0.14,'),
                                   ("\nfill_opacity_pct = 22", "29", "--mios-fill: color-mix(in srgb, {bg} 29%")):
            with self.subTest(key=key):
                self.root.edit("usr/share/mios/mios.toml", key, key[:key.rindex(" ") + 1] + new)
                self.assertOk(self.root.render("portal-autoconfig"))
                self.assertIn(rendered.format(bg=self.root.ssot()["colors"]["bg"]),
                              self.root.read(f"{TREE}/install/mios-autoconfig.cfg"))

    def test_negative_a_palette_change_reaches_the_chrome_css(self):
        bg = self.root.ssot()["colors"]["bg"]
        text = self.root.read("usr/share/mios/mios.toml")
        new = "#123456" if bg.upper() != "#123456" else "#654321"
        self.root.write("usr/share/mios/mios.toml", re.sub(r'(?m)^(bg\s*=\s*")%s(")' % re.escape(bg), r"\g<1>%s\2" % new, text, count=1))
        self.assertFails(self.root.check(), "portal-chrome")
        self.assertOk(self.root.render("portal-chrome"))
        self.assertIn(new, self.root.read(f"{TREE}/src/browser/themes/custom/shared/shared.inc.css"))

    def test_negative_a_missing_template_variable_fails_the_render(self):
        self.root.edit("usr/share/mios/theme/templates/portal-prefs.js.tmpl",
                       'pref("browser.startup.page", 1);', 'pref("x", "@MIOS:desktop.portal.gecko.no_such_key@");')
        self.assertFails(self.root.render("portal-prefs"), "no_such_key")

    def test_negative_an_unresolvable_reference_fails_the_render(self):
        self.root.edit("usr/share/mios/mios.toml", 'home_url     = "http://localhost:${MIOS_PORTS_AGENT_PIPE}/"',
                       'home_url     = "http://localhost:${MIOS_PORTS_NO_SUCH_PORT}/"')
        self.assertFails(self.root.render("portal-prefs"), "unresolved reference")


PANEL_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const match=fs.readFileSync(input.path,'utf8').match(/^function miosPanelState\([^\n]*\n[\s\S]*?^}/m);
if(!match)throw new Error('missing miosPanelState');
let now=0,next=1;const due=new Map(),drawn=[];
const timers={setTimeout(fn,ms){due.set(next,[now+ms,fn]);return next++;},clearTimeout(id){due.delete(id);}};
const ctx={timers,options:{revealDelay:100,hideDelay:600},draw:panel=>drawn.push(panel.shown)};
vm.createContext(ctx);vm.runInContext(match[0]+';this.panel=miosPanelState(options,timers,draw)',ctx);
const seen=[ctx.panel.shown];
for(const [call,...args] of input.steps){
  if(call==='wait'){
    now+=args[0];
    for(const [id,[at,fn]] of [...due])if(at<=now&&due.delete(id))fn();
    seen.push(ctx.panel.shown);
  }else ctx.panel[call](...args);
}
process.stdout.write(JSON.stringify({seen,pinned:ctx.panel.pinned,drawn}));
'''


class TestSidePanels(unittest.TestCase):
    """A panel shows 100 ms after the pointer came to its edge and hides 600 ms after it left."""

    def panel(self, *steps):
        payload = {"path": os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"), "steps": steps}
        proc = subprocess.run(["node", "-e", PANEL_NODE], input=json.dumps(payload), capture_output=True, text=True,
                              check=True, timeout=15)
        return json.loads(proc.stdout)

    def seen(self, *steps):
        return self.panel(*steps)["seen"]

    def test_hidden_until_the_pointer_rests_at_the_edge(self):
        self.assertEqual(self.seen(["wait", 5000]), [False, False])
        self.assertEqual(self.seen(["pointer", "edge"], ["wait", 99], ["wait", 1]), [False, False, True])
        self.assertEqual(self.seen(["pointer", "edge"], ["wait", 50], ["pointer", "away"], ["wait", 5000]),
                         [False, False, False])

    def test_hides_after_the_pointer_left_and_not_while_it_is_inside(self):
        shown = [["pointer", "edge"], ["wait", 100]]
        self.assertEqual(self.seen(*shown, ["pointer", "panel"], ["wait", 5000]), [False, True, True])
        self.assertEqual(self.seen(*shown, ["pointer", "away"], ["wait", 599], ["pointer", "away"], ["wait", 1]),
                         [False, True, True, False])
        self.assertEqual(self.seen(*shown, ["pointer", "away"], ["wait", 500], ["pointer", "panel"], ["wait", 5000]),
                         [False, True, True, True])

    def test_a_menu_a_dragged_tab_and_typing_hold_it(self):
        for reason in ("menu", "drag", "typing"):
            with self.subTest(reason=reason):
                self.assertEqual(self.seen(["pointer", "edge"], ["wait", 100], ["hold", reason, True], ["pointer", "away"],
                                           ["wait", 5000], ["hold", reason, False], ["wait", 600]),
                                 [False, True, True, False])

    def test_a_field_that_holds_a_hidden_panel_does_not_show_it(self):
        self.assertEqual(self.seen(["hold", "typing", True], ["wait", 5000]), [False, False])

    def test_a_click_on_the_page_hides_it_at_once(self):
        result = self.panel(["pointer", "edge"], ["wait", 100], ["hold", "typing", True], ["pointer", "away"],
                            ["leave"], ["wait", 0])
        self.assertEqual(result["seen"], [False, True, False])

    def test_a_click_at_the_edge_is_for_the_page(self):
        self.assertEqual(self.seen(["pointer", "edge"], ["leave"], ["pointer", "edge"], ["wait", 5000],
                                   ["pointer", "away"], ["pointer", "edge"], ["wait", 100]), [False, False, True])

    def test_the_pin_keeps_it_open_until_it_is_released(self):
        shown = [["pointer", "edge"], ["wait", 100], ["pin", True], ["pointer", "away"], ["leave"], ["wait", 5000]]
        self.assertEqual(self.seen(*shown), [False, True, True])
        self.assertEqual(self.seen(*shown, ["pin", False], ["wait", 600]), [False, True, True, False])
        self.assertFalse(self.panel(*shown, ["hide"])["pinned"])


PLACES_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const ctx={Cu:{importGlobalProperties(){}}};
vm.createContext(ctx);
for(const start of ['const miosPanelOptions = ','function miosPanelPlaces(','function miosEdgeDistance('])
  vm.runInContext(text.slice(text.indexOf('\n'+start)).match(/^[\s\S]*?\n\};?\n/)[0].replace('const ','var '),ctx);
const none={shown:false,pinned:false};
process.stdout.write(JSON.stringify(input.cases.map(([w,h,tabs,chat])=>
  typeof w==='object'?ctx.miosEdgeDistance(w,...h,1000,600):
  ctx.miosPanelPlaces(ctx.miosPanelOptions,w,h,tabs||none,chat||none))));
'''

OPEN = {"shown": True, "pinned": False}
PINNED = {"shown": True, "pinned": True}


class TestPanelPlaces(Case):
    """The golden split of a window ([browser.zen], [mcp.tmux.workspace.layout], [desktop.hyprland.placement])."""

    def places(self, *cases):
        self.assertOk(self.root.render("portal-autoconfig"))
        payload = {"path": self.root.p(f"{TREE}/install/mios-autoconfig.cfg"), "cases": cases}
        proc = subprocess.run(["node", "-e", PLACES_NODE], input=json.dumps(payload), capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_a_panel_has_its_part_of_the_window_and_never_the_full_height(self):
        # Window -> height of both panels, width of the tabs, width of the chat.
        wanted = {(1920, 964): (596, 260, 421), (960, 964): (596, 227, 367), (950, 685): (423, 200, 300)}
        for how in (OPEN, PINNED):
            got = self.places(*[[*size, how, how if size[0] > 1000 else None] for size in wanted])
            for (size, (height, tabs, chat)), place in zip(wanted.items(), got):
                with self.subTest(size=size, how=how):
                    self.assertFalse(place["below"])
                    for name, width in (("tabs", tabs), ("chat", chat)):
                        box = place[name]
                        self.assertEqual((round(box["width"]), round(box["height"])), (width, height))
                        self.assertAlmostEqual(box["top"], (size[1] - box["height"]) / 2)

    def test_a_portrait_or_narrow_window_has_the_chat_as_its_lower_pane(self):
        for (width, height), place in zip(((768, 1024), (412, 900)), self.places([768, 1024, OPEN, OPEN], [412, 900, OPEN, OPEN])):
            with self.subTest(width=width):
                chat, tabs = place["chat"], place["tabs"]
                self.assertTrue(place["below"])
                self.assertEqual((round(chat["height"]), chat["width"]), (round(0.382 * height), width - 16))
                self.assertAlmostEqual(chat["top"] + chat["height"], height - 8)
                self.assertLess(tabs["top"] + tabs["height"], chat["top"])
                self.assertGreater(tabs["height"], 0.58 * height)

    def test_a_low_window_keeps_the_chat_at_its_side(self):
        place, = self.places([563, 296, None, OPEN])
        self.assertFalse(place["below"])
        self.assertLess(place["chat"]["height"], 296 - 2 * 8)

    def test_a_pinned_panel_stands_beside_the_page_while_that_has_room(self):
        both, narrow, phone = self.places([950, 685, PINNED, PINNED], [960, 964, PINNED, PINNED], [412, 900, PINNED, None])
        self.assertEqual([both["tabs"]["beside"], both["chat"]["beside"], both["below"]], [True, True, False])
        # Beside both there would be no page left to use: the chat goes below it.
        self.assertEqual([narrow["tabs"]["beside"], narrow["chat"]["beside"], narrow["below"]], [True, True, True])
        self.assertFalse(phone["tabs"]["beside"])

    def test_the_lower_pane_answers_to_the_bottom_edge_and_to_its_side(self):
        chat = {"side": "right", "edge": "bottom"}
        self.assertEqual(self.places([chat, [500, 590]], [chat, [980, 300]], [{**chat, "edge": "right"}, [500, 590]]), [10, 20, 500])


PICTURE_NODE = r'''
const fs=require('fs'),vm=require('vm');
const match=fs.readFileSync(process.argv[1],'utf8').match(/^function miosPagePicture\([\s\S]*?\n}\n/m);
if(!match)throw new Error('missing miosPagePicture');
const drawn=[],due=[],heard={};
const pen={setTransform(){},drawImage:image=>drawn.push(image)};
const canvas={style:{},toggleAttribute(){},getContext:()=>pen,set width(value){drawn.length=0;},get width(){return 0;}};
const element={prepend(){},addEventListener(){}};
let tab='first';
const browser=()=>({browsingContext:{currentWindowGlobal:{drawSnapshot:async()=>tab}}});
const tabs={first:browser(),second:browser()};
const win={innerWidth:1000,innerHeight:600,gBrowser:{get selectedBrowser(){return tabs[tab];}},
  document:{createElementNS:()=>canvas,getElementById:()=>element},
  addEventListener(type,fn){heard[type]=fn;},clearTimeout(){due.length=0;},setTimeout(fn,ms){due.push([fn,ms]);return 1;}};
const ctx={win,miosPanelOptions:{pageBlur:20,pageRenew:1000,transition:220}};
vm.createContext(ctx);vm.runInContext(match[0]+';this.picture=miosPagePicture(win)',ctx);
const run=async()=>{const [[fn]]=due.splice(0);await fn();};
const seen=()=>[...new Set(drawn)];
(async()=>{
  const out={};
  ctx.picture({left:200,width:800,height:600});await run();
  out.pinned=seen();out.next=due.map(([,ms])=>ms);
  tab='second';heard.TabSelect();
  out.other=seen();await run();out.then=seen();
  // A picture that was still on its way when the tab was left.
  const [[late]]=due.splice(0);tab='first';const pending=late();tab='second';heard.TabSelect();await pending;out.late=seen();
  ctx.picture(false);out.hidden=[seen(),due.length,canvas.hidden];
  process.stdout.write(JSON.stringify(out));
})().catch(error=>{console.error(error);process.exitCode=1;});
'''


class TestPagePicture(unittest.TestCase):
    def test_the_picture_under_a_pinned_panel_is_only_ever_of_the_tab_that_is_shown(self):
        proc = subprocess.run(["node", "-e", PICTURE_NODE, os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl")],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        out = json.loads(proc.stdout)
        self.assertEqual((out["pinned"], out["next"]), (["first"], [1000]))
        self.assertEqual((out["other"], out["then"], out["late"]), ([], ["second"], []))
        self.assertEqual(out["hidden"], [[], 0, True])


STARTUP_NODE = r'''
const fs=require('fs'),vm=require('vm');
const requests=[],errors=[];
// The shipped chat records of a browser that wants version 12 of them.
const shipped=[{feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'12.4',modules:'kept'},
  {feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'11.4',modules:'old'},
  {feature:'chat',kind:'params',model:'cloud',model_choice_id:'1',version:'12.4'}];
const utils={GENERIC_MODEL_NAME:'generic',FEATURE_MAJOR_VERSIONS:{chat:12},FALLBACK_MODELS:{},
  checkMajorVersion:(version,major)=>version.split('.')[0]===String(major),
  _setRemoteClientForTesting(client){utils.client=client;},async refreshModelsDataCache(){}};
const modules={Utils:utils,openAIEngine:{openAIEngine:{}},IntentClassifier:{IntentClassifier:{async getPromptIntent(){return 'search';}}},
  AuthProvider:{AuthProvider:{}},AIWindow:{AIWindow:{}}};
const answer=body=>({json:async()=>body});
const extras={URL,fetch:async(url,options)=>{
  if(!options)return answer({data:shipped});
  requests.push([url,JSON.parse(options.body).model]);
  return answer({choices:[{message:{content:'local answer'}}]});}};
const ctx={lockPref(){},Ci:{},Cc:new Proxy({},{get:()=>({getService:()=>({loadAndRegisterSheet(){}})})}),
  Cu:{importGlobalProperties(names){for(const name of names)ctx[name]=extras[name];},reportError(e){errors.push(String(e));}},
  ChromeUtils:{importESModule(uri){
    const name=uri.split('/').pop().split('.')[0];
    if(modules[name])return modules[name];
    throw new Error('not in this browser: '+uri);}},
  Services:{prefs:{unlockPref(){},setBoolPref(){},setStringPref(){},setIntPref(){},getStringPref:(key,other)=>other},
    obs:{addObserver(){}},io:{newURI:x=>x}}};
vm.createContext(ctx);vm.runInContext(fs.readFileSync(process.argv[1],'utf8'),ctx);
(async()=>{
  const engine=await modules.openAIEngine.openAIEngine._createEngine({baseURL:'https://cloud.example/v1',modelId:'cloud'});
  const said=await engine.run({args:[{role:'user',content:'what is this?'}]});
  process.stdout.write(JSON.stringify({requests,errors,said:said.text,records:await utils.client.get(),
    intent:await modules.IntentClassifier.IntentClassifier.getPromptIntent('what is this?')}));
})().catch(error=>{console.error(error,errors);process.exitCode=1;});
'''


class TestChatAnswers(Case):
    """Runs the whole startup file with stand-ins for the browser's modules."""

    def setUp(self):
        super().setUp()
        self.assertOk(self.root.render("portal-autoconfig"))
        proc = subprocess.run(["node", "-e", STARTUP_NODE, self.root.p(f"{TREE}/install/mios-autoconfig.cfg")],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.result = json.loads(proc.stdout)
        self.model = self.root.ssot()["ai"]["model"]

    def test_a_question_is_for_the_chat_and_not_a_web_search(self):
        self.assertEqual(self.result["intent"], "chat")

    def test_a_question_stays_with_mios_ai(self):
        port = self.root.ssot()["ports"]["agent_pipe"]
        self.assertEqual(self.result["requests"], [[f"http://localhost:{port}/v1/chat/completions", self.model]])
        self.assertEqual(self.result["said"], "local answer")

    def test_the_local_models_fit_the_browsers_version_of_the_records(self):
        own = [r for r in self.result["records"] if r["model"] == self.model]
        self.assertTrue(own)
        for record in own:
            self.assertEqual((record["version"], record["modules"]), ("12.4", "kept"))
        self.assertNotIn("cloud", [r["model"] for r in self.result["records"]])


class TestGate(Case):
    def test_positive_gate_passes_on_the_shipped_tree(self):
        self.assertOk(self.root.gate())

    def test_negative_a_pinned_version_in_the_spec_fails(self):
        self.root.edit("usr/share/mios/mios.toml", 'short_name   = "Portal"', 'short_name   = "Portal"\nfirefox      = "158.0"')
        self.assertFails(self.root.gate(), "pins a version")

    def test_negative_a_pinned_version_in_a_template_fails(self):
        self.root.edit("usr/share/mios/theme/templates/portal-surfer.json.tmpl",
                       '"version": "@BUILD:firefox_version@"', '"version": "158.0"')
        self.assertFails(self.root.gate(), "literal version")

    def test_negative_a_literal_colour_fails(self):
        self.root.edit("usr/share/mios/theme/templates/portal-shared.inc.css.tmpl",
                       "#navigator-toolbox, #sidebar-container, sidebar-main, #sidebar-box, #sidebar-header {",
                       "#navigator-toolbox, #sidebar-container, sidebar-main, #sidebar-box, #sidebar-header {\n  outline-color: #ff8800;")
        self.assertFails(self.root.gate(), "literal colour")

    def test_negative_a_literal_port_fails(self):
        self.root.edit("usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl",
                       '"@MIOS:desktop.portal.gecko.newtab_url@"', '"http://localhost:8700/"')
        self.assertFails(self.root.gate(), "literal port")
        self.root.edit("usr/share/mios/mios.toml", 'chat_url     = "${MIOS_BROWSER_AI_PROVIDER_URL}"',
                       'chat_url     = "http://localhost:8200"')
        self.assertFails(self.root.gate(), "port literal")

    def test_negative_a_missing_gecko_exception_fails(self):
        text = self.root.read("usr/share/mios/mios.toml")
        start = text.index("[[build.native.linux.exceptions]]")
        end = text.index("\n]\n", start) + 3
        self.root.write("usr/share/mios/mios.toml", text[:start] + text[end:])
        self.assertFails(self.root.gate(), "no [[build.native.linux.exceptions]] is scoped")

    def test_negative_an_exception_that_drops_libxul_fails(self):
        self.root.edit("usr/share/mios/mios.toml", '"libxul.so", ', "")
        self.assertFails(self.root.gate(), "does not name 'libxul.so'")

    def test_negative_an_unregistered_product_file_fails(self):
        self.root.write(f"{TREE}/src/browser/base/sneaky.cpp", "int main() {}\n")
        self.assertFails(self.root.gate(), "not a product-tree file type")
        os.unlink(self.root.p(f"{TREE}/src/browser/base/sneaky.cpp"))
        self.root.write(f"{TREE}/src/browser/base/content/handwritten.js", "/* no header */\n")
        self.assertFails(self.root.gate(), "neither rendered")

    def test_negative_a_mozilla_cloud_host_in_product_tree_fails(self):
        for bad_host, needle in (("https://ml.mozilla.org/v1", "Mozilla cloud/telemetry host"),
                                 ("wss://smartwindow.fastly-mlpa.net/ws", "Mozilla AI host"),
                                 ("fastly-mlpa.net", "Mozilla AI host"),
                                 ("https://mozilla.ai/chat", "Mozilla cloud/telemetry host"),
                                 ("model-hub.mozilla.ai", "Mozilla AI host")):
            with self.subTest(bad_host=bad_host):
                self.root.edit(f"{TREE}/install/distribution/policies.json",
                               '"browser.smartwindow.endpoint": { "Value": "", "Status": "locked" }',
                               f'"browser.smartwindow.endpoint": {{ "Value": "{bad_host}", "Status": "locked" }}')
                self.assertFails(self.root.gate(), needle)
                self.root.edit(f"{TREE}/install/distribution/policies.json",
                               f'"browser.smartwindow.endpoint": {{ "Value": "{bad_host}", "Status": "locked" }}',
                               '"browser.smartwindow.endpoint": { "Value": "", "Status": "locked" }')

    def test_negative_a_phase_header_that_disagrees_with_the_ssot_fails(self):
        self.root.edit("automation/67-bake-portal.sh", "# MIOS_APPLY_CLASS=universal", "# MIOS_APPLY_CLASS=bake-only")
        self.assertFails(self.root.gate(), "MIOS_APPLY_CLASS=bake-only")

    def test_negative_the_old_literal_fallbacks_fail(self):
        for planted, needle in ((': "${MIOS_COLORS_BG:=#282262}"', "colour fallback"),
                                ('export MIOS_SURFER_NAME="${MIOS_SURFER_NAME:-MiOS Webshell}"', "MIOS_SURFER_"),
                                ('FF_VER="${FF_VER:-153.0}"', "version fallback"),
                                ("npx surfer download", "in-image Gecko fetch")):
            with self.subTest(planted=planted):
                body = self.root.read("automation/67-bake-portal.sh")
                self.root.write("automation/67-bake-portal.sh", body + planted + "\n")
                self.assertFails(self.root.gate(), needle)
                self.root.write("automation/67-bake-portal.sh", body)
        self.assertOk(self.root.gate())


class TestStage(Case):
    def setUp(self):
        super().setUp()
        try:
            import PIL  # noqa: F401
        except ImportError:
            self.skipTest("python3-pillow is not installed")
        self.versions = self.root.p("versions.txt")
        with open(self.versions, "w") as fh:
            fh.write("firefox_version=158.0\nfirefox_revision=" + "a" * 40 + "\nsurfer_version=1.14.9\n")

    def test_positive_stage_fills_versions_only_in_the_build_copy(self):
        out = self.root.p("stage")
        self.assertOk(self.root.run(self.root.p("usr/libexec/mios/mios-portal-tree"), "stage", "--out", out,
                                    "--versions", self.versions))
        surfer = json.load(open(os.path.join(out, "surfer.json")))
        self.assertEqual(surfer["version"]["version"], "158.0")
        self.assertIn("@BUILD:firefox_version@", self.root.read(f"{TREE}/surfer.json"))
        lane = self.root.ssot()["desktop"]["portal"]["builder"]["lane"]
        self.assertEqual(open(os.path.join(out, "mozconfig")).read(),
                         self.root.read(f"{TREE}/configs/lanes/{lane}.mozconfig"))
        brand = os.path.join(out, "configs/branding", self.root.ssot()["desktop"]["portal"]["gecko"]["brand"])
        for f in ("logo.png", "logo-mac.png", "firefox.ico", "firefox64.ico", "logo16.png", "logo512.png"):
            self.assertTrue(os.path.isfile(os.path.join(brand, f)), f)
        self.assertTrue(os.path.isdir(os.path.join(brand, "content")))
        manifest = json.load(open(os.path.join(out, "mios-portal-stage.json")))
        self.assertEqual(manifest["resolved"], {"firefox_version": "158.0"})

    def test_negative_a_missing_resolved_version_fails(self):
        with open(self.versions, "w") as fh:
            fh.write("surfer_version=1.14.9\n")
        self.assertFails(self.root.run(self.root.p("usr/libexec/mios/mios-portal-tree"), "stage", "--out",
                                       self.root.p("stage"), "--versions", self.versions), "@BUILD:firefox_version@")

    def test_negative_a_stale_committed_tree_fails(self):
        self.root.edit("usr/share/mios/mios.toml", 'short_name   = "Portal"', 'short_name   = "Portal X"')
        self.assertFails(self.root.run(self.root.p("usr/libexec/mios/mios-portal-tree"), "stage", "--out",
                                       self.root.p("stage"), "--versions", self.versions), "drifted")

    def test_check_import_needs_every_copy_patch_in_engine(self):
        proj = self.root.p("proj")
        shutil.copytree(self.root.p(TREE), proj)
        engine = os.path.join(proj, "engine")
        tool = self.root.p("usr/libexec/mios/mios-portal-tree")
        os.makedirs(engine)
        self.assertFails(self.root.run(tool, "check-import", "--project", proj), "did not place")
        for d, _ds, fs in os.walk(os.path.join(proj, "src")):
            for f in fs:
                if not f.endswith(".patch"):
                    rel = os.path.relpath(os.path.join(d, f), os.path.join(proj, "src"))
                    os.makedirs(os.path.dirname(os.path.join(engine, rel)), exist_ok=True)
                    os.symlink(os.path.join(d, f), os.path.join(engine, rel))
        self.assertOk(self.root.run(tool, "check-import", "--project", proj))


if __name__ == "__main__":
    unittest.main(verbosity=2)
