#!/usr/bin/env python3
# AI-hint: Hermetic positive and negative controls for the MiOS-Portal SSOT spec (mp-01..03): the [desktop.portal.gecko] table renders every src/mios-portal product file through [dotfiles.registry.portal-*]; the portal-product gate rejects a pinned version, a literal colour or port, an unregistered file, a missing Gecko linkage exception and a phase header that disagrees with [build.phases]; the stager fills @BUILD sentinels only in the build copy.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-portal-tree, tools/drift-checks.py, automation/67-bake-portal.sh
# AI-functions: Root, TestRender, TestSidePanels, TestChatAnswers, TestBrowserFeatures, TestBuiltInModels, TestWebAssistants, TestGate, TestStage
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
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402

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
    "usr/lib/mios/portal/distribution/policies.json",
    "usr/lib/mios/portal/browser/defaults/preferences/mios-portal.js",
    "tools/drift-checks.py",
    "automation/67-bake-portal.sh",
    "usr/bin/mios-portal",
]
SURFACES = ["portal-surfer", "portal-mozconfig-common", "portal-mozconfig-linux", "portal-lane-artifact",
            "portal-lane-full", "portal-branding-prefs", "portal-chrome", "portal-policies", "portal-prefs",
            "portal-autoconfig", "portal-policies-installed", "portal-prefs-installed", "portal-autoconfig-installed"]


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
process.stdout.write(JSON.stringify({first,second,before,after:info(),
  beforeTitle:String(before.name),afterTitle:String(info().name),providers:[...providers],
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
        self.assertEqual(result['beforeTitle'],'undefined')
        self.assertTrue(result['first'])
        self.assertEqual(result['after']['name'],'MiOS AI')
        self.assertEqual(result['afterTitle'],'MiOS AI')
        self.assertEqual(result['providers'][0],['https://operator.example/',{'id':'operator','name':'Private provider','custom':{'keep':True}}])
        self.assertTrue(result['second'])
        self.assertTrue(result['stable'])

    def test_existing_operator_provider_metadata_survives(self):
        existing={'id':'custom','name':'Operator name','iconUrl':'','custom':{'keep':True}}
        result=self.run_registration(providers=[['http://localhost:8200',existing]])
        self.assertEqual(result['providers'],[['http://localhost:8200',existing]])
        self.assertTrue(result['stable'])

    def test_null_provider_fields_receive_configured_metadata(self):
        result=self.run_registration(providers=[['http://localhost:8200',
            {'id':None,'name':None,'iconUrl':None,'custom':{'keep':True}}]])
        self.assertEqual(result['after']['name'],'MiOS AI')
        self.assertEqual(result['after']['id'],'mios')
        self.assertEqual(result['after']['custom'],{'keep':True})
        self.assertTrue(result['stable'])

    def test_iframe_web_addresses_have_separate_configuration_controls(self):
        keys={'browser_ai.provider_url','desktop.portal.gecko.chat_url','ai.endpoint'}
        self.assertEqual(set(fields(*keys)),keys)

    def test_unsupported_api_or_invalid_url_cannot_mutate_provider_metadata(self):
        for changes in ({'url':'javascript:alert(1)'},{'url':'http://u:p@localhost:8200'},
                        {'url':'not a URL'},{'unsupported':True},{'throwImport':True}):
            with self.subTest(changes=changes):
                result=self.run_registration(**changes)
                self.assertFalse(result['first'])
                self.assertEqual(len(result['providers']),1)
                self.assertNotIn('fixture private',str(result['errors']))


SIDEBAR_FOOTER_NODE = r'''
const fs=require('fs'),vm=require('vm');
const source=fs.readFileSync(0,'utf8');
const apps=source.match(/^const miosApps = \[[\s\S]*?^\];/m)[0];
const toggles=[],errors=[];
// sidebar-main.mjs draws a button for each of getLauncherActions() and for nothing else.
const sm={requestUpdate(){},updated(){},getLauncherActions(){return [{view:'viewHistorySidebar'}];},async showView(){}};
const win={document:{querySelector(){return sm;}},openTrustedLinkIn(){},
  SidebarController:{sidebars:new Map([['viewGenaiChatSidebar',{}]]),async toggle(view){toggles.push(view);}}};
const ctx={miosHomeUrl:'home',miosConfigUrl:'configure',win,miosChatOff(){return false;},syncSidebarShadow(){},syncTabstripHeight(){},
  Services:{prefs:{getStringPref(){return 'aichat,history,bookmarks';}}},Cu:{reportError(error){errors.push(String(error));}}};
vm.createContext(ctx);vm.runInContext(apps,ctx);
for(const part of source.match(/^function [A-Za-z]*(Launcher|SidebarFooter)[A-Za-z]*\([^\n]*\n[\s\S]*?^}/mg))vm.runInContext(part,ctx);
vm.runInContext('hydrateSidebarFooter(win)',ctx);
const buttons=sm.getLauncherActions().map(a=>a.miosSidebar||a.view);
sm.showView('mios-app-ai-chat').then(()=>process.stdout.write(JSON.stringify({buttons,toggles,errors})));
'''


class TestSidebarButtons(unittest.TestCase):
    def test_the_left_panel_shows_portal_ai_chat_and_settings(self):
        with open(os.path.join(REPO,'usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl')) as template:
            proc=subprocess.run(['node','-e',SIDEBAR_FOOTER_NODE],stdin=template,
                                capture_output=True,text=True,check=True,timeout=15)
        result=json.loads(proc.stdout)
        self.assertEqual(sorted(result['buttons']),['mios-app-portal','mios-app-settings','viewGenaiChatSidebar'])
        self.assertEqual(result['toggles'],['viewGenaiChatSidebar'])
        self.assertEqual(result['errors'],[])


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


class TestBuilder(Case):
    def test_the_build_lock_is_in_the_build_folder(self):
        """heavy-lock.sh refuses a missing folder, and a person's home folder is not on every machine."""
        builder = self.root.ssot()["desktop"]["portal"]["builder"]
        self.assertEqual(os.path.dirname(builder["heavy_lock"]), builder["work_root"])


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

    def test_every_ai_feature_is_on_and_the_person_may_turn_it_off(self):
        """A policy that blocks a feature or locks its switch greys it out in the settings, whatever MiOS AI could do."""
        self.assertOk(self.root.render())
        d = self.root.ssot()
        policies = json.loads(self.root.read(f"{TREE}/install/distribution/policies.json"))["policies"]
        self.assertFalse({"GenerativeAI", "AIControls"} & set(policies))
        prefs = policies["Preferences"]
        for pref in ("browser.smartwindow.enabled", "browser.ml.chat.enabled", "browser.ml.linkPreview.enabled",
                     "browser.ml.linkPreview.optin", "browser.tabs.groups.smart.enabled",
                     "browser.tabs.groups.smart.userEnabled", "browser.tabs.groups.smart.optin", "pdfjs.enableAltText",
                     "pdfjs.enableGuessAltText", "pdfjs.enableAltTextModelDownload", "browser.translations.enable"):
            self.assertEqual(prefs[pref], {"Value": True, "Status": "default"}, pref)
        self.assertIs(prefs["browser.ml.enable"]["Value"], True)
        for pref in ("browser.smartwindow.endpoint", "browser.smartwindow.customEndpoint"):
            self.assertEqual(prefs[pref], {"Value": f"http://localhost:{d['ports']['agent_pipe']}/v1", "Status": "locked"})
        # The chat's field asks the search engine for suggestions while the person types to MiOS AI.
        self.assertIs(prefs["browser.search.suggest.enabled"]["Value"], False)
        self.assertEqual(prefs["browser.ml.chat.provider"]["Status"], "default")
        self.assertEqual(prefs["browser.ml.chat.providers"], {"Value": "mios", "Status": "locked"})

    def test_a_machine_installs_what_is_rendered(self):
        for rel in ("mios-autoconfig.cfg", "distribution/policies.json", "browser/defaults/preferences/mios-portal.js"):
            self.assertEqual(self.root.read(f"usr/lib/mios/portal/{rel}"), self.root.read(f"{TREE}/install/{rel}"), rel)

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

    def test_every_smart_window_offers_the_assistants(self):
        # The browser's own models are hidden in the menu: a Smart Window in a tab would only have "Model settings".
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        startup = auto[auto.rindex("\ntry {"):]
        self.assertIn("offerMiOSAgents(win);", startup)
        self.assertIn('"#ai-window-browser, .browserStack > browser"', auto)

    def test_the_side_panels_are_styled_in_one_place(self):
        baked = self.root.read(f"{TREE}/src/browser/themes/custom/shared/shared.inc.css")
        for rule in ("position: fixed", "backdrop-filter", "::before", ".tabbrowser-tab"):
            self.assertNotIn(rule, baked)

    def test_a_panel_shows_the_page_and_not_the_windows_behind_the_browser(self):
        # The page is never left out; what a page does not paint is covered; a name of its own would blind the glass.
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        sheet = auto[auto.index("\nfunction miosPanelSheet("):auto.index("\nfunction ensureMiOSChatProvider(")]
        # Only the dimmed picture under a round panel has its shape.
        self.assertEqual([rule.strip()[:60] for rule in sheet.split("}\n") if "clip-path" in rule and ".mios-ground" not in rule], [])
        self.assertRegex(sheet, r"\.mios-ground \{[^}]*background: var\(--mios-bg\);")
        # A square of it would stand out around the round panel.
        self.assertIn(".mios-ground.around { background: none; }", sheet)
        self.assertRegex(sheet, r"\.mios-ground\.right:not\(\.around\) \{\s*clip-path: inset\(.* round")
        panel = next(rule for rule in sheet.split("}\n") if rule.lstrip().startswith("[mios-side] {") and "z-index" in rule)
        self.assertRegex(panel, r"backdrop-filter: [^;]*blur\(")
        self.assertIn("view-transition-name: none !important;", panel)

    def test_a_long_conversation_fades_out_under_the_chats_top_row(self):
        # The browser paints the theme's colour over both ends of the messages.
        self.assertOk(self.root.render("portal-autoconfig"))
        sheet = self.root.read(f"{TREE}/install/mios-autoconfig.cfg").partition('url("about:aichatcontent")')[2][:600]
        self.assertIn(".chat-content-wrapper::before, .chat-content-wrapper::after { display: none !important; }", sheet)
        self.assertRegex(sheet, r"\[overflowing\] \{\s*mask-image: linear-gradient\(transparent, black \d+px")

    def test_the_side_panels_take_their_sizes_and_glass_from_the_ssot(self):
        for key, new, rendered in (("panel_reveal_px      = 24", "31", "revealPx: 31,"),
                                   ("panel_reveal_delay_ms = 120", "133", "revealDelay: 133,"),
                                   ("panel_transition_ms  = 220", "234", "transition: 234,"),
                                   ("panel_page_min_px    = 400", "407", "pageMinPx: 407,"),
                                   ("panel_min_height_px  = 224", "231", "minHeightPx: 231,"),
                                   ("panel_pinned_gap_px  = 2", "3", "pinnedGap: 3,"),
                                   ("panel_page_light_pct = 45", "47", "pageLight: 47 / 100,"),
                                   ("panel_page_renew_ms  = 1000", "1100", "pageRenew: 1100,"),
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
                       'pref("browser.startup.page", 3);', 'pref("x", "@MIOS:desktop.portal.gecko.no_such_key@");')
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
ctx.panel.turnOff=()=>{ctx.panel.off=()=>true;};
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

    def test_a_panel_that_is_turned_off_stays_away(self):
        self.assertEqual(self.seen(["turnOff"], ["pointer", "edge"], ["wait", 5000], ["show"], ["wait", 0]),
                         [False, False, False])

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

    # Window -> height of a floating panel, width of the tabs, width of the chat.
    SIZES = {(1920, 964): (596, 260, 421), (960, 964): (596, 227, 367), (950, 685): (423, 200, 300)}

    def test_a_panel_floats_over_its_part_of_the_window(self):
        for (size, (height, tabs, chat)), place in zip(self.SIZES.items(), self.places(*[[*size, OPEN, OPEN if size[0] > 1000 else None]
                                                                                        for size in self.SIZES])):
            with self.subTest(size=size):
                self.assertFalse(place["below"])
                for name, width in (("tabs", tabs), ("chat", chat)):
                    box = place[name]
                    self.assertEqual((round(box["width"]), round(box["height"]), box["out"], box["beside"]), (width, height, 8, False))
                    self.assertAlmostEqual(box["top"], (size[1] - box["height"]) / 2)

    def test_a_pinned_panel_fills_its_whole_side(self):
        for (size, (_height, tabs, chat)), (left, right) in zip(self.SIZES.items(), zip(
                self.places(*[[*size, PINNED, None] for size in self.SIZES]), self.places(*[[*size, None, PINNED] for size in self.SIZES]))):
            with self.subTest(size=size):
                for box, width in ((left["tabs"], tabs), (right["chat"], chat)):
                    self.assertEqual((round(box["width"]), box["height"], box["top"], box["out"], box["beside"]), (width, size[1], 0, 0, True))

    def test_a_portrait_or_narrow_window_has_the_chat_as_its_lower_pane(self):
        for (width, height) in ((768, 1024), (412, 900), (960, 964)):
            with self.subTest(width=width):
                pinned, = self.places([width, height, PINNED, PINNED])
                chat, tabs = pinned["chat"], pinned["tabs"]
                self.assertTrue(pinned["below"])
                # Edge to edge, the tabs above the chat.
                self.assertEqual((round(chat["height"]), chat["width"], chat["out"]), (round(0.382 * height), width, 0))
                self.assertAlmostEqual(chat["top"] + chat["height"], height)
                self.assertEqual((tabs["top"], tabs["height"], tabs["out"]), (0, chat["top"], 0))
                if width < 900:
                    floating, = self.places([width, height, OPEN, OPEN])
                    chat, tabs = floating["chat"], floating["tabs"]
                    self.assertEqual((round(chat["height"]), chat["width"]), (round(0.382 * height), width - 16))
                    self.assertAlmostEqual(chat["top"] + chat["height"], height - 8)
                    self.assertLess(tabs["top"] + tabs["height"], chat["top"])
                    self.assertGreater(tabs["height"], 0.58 * height)
                # A chat that only floats by lies beside pinned tabs and leaves them as they are.
                mixed, = self.places([width, 2 * width, PINNED, OPEN])
                self.assertEqual((mixed["tabs"]["height"], mixed["chat"]["width"]), (2 * width, width - mixed["tabs"]["width"] - 16))

    def test_a_low_window_keeps_the_chat_at_its_side(self):
        place, = self.places([563, 296, None, OPEN])
        self.assertFalse(place["below"])
        self.assertLess(place["chat"]["height"], 296 - 2 * 8)

    def test_a_pinned_panel_floats_where_it_would_leave_no_page(self):
        both, phone, tiny = self.places([950, 685, PINNED, PINNED], [412, 900, PINNED, None], [390, 900, PINNED, None])
        self.assertEqual([both["tabs"]["beside"], both["chat"]["beside"], both["below"]], [True, True, False])
        self.assertEqual([phone["tabs"]["beside"], tiny["tabs"]["beside"], tiny["tabs"]["out"]], [True, False, 8])

    def test_the_lower_pane_answers_to_the_bottom_edge_and_to_its_side(self):
        chat = {"side": "right", "edge": "bottom"}
        self.assertEqual(self.places([chat, [500, 590]], [chat, [980, 300]], [{**chat, "edge": "right"}, [500, 590]]), [10, 20, 500])


BEYOND_NODE = r'''
const fs=require('fs'),vm=require('vm');
const match=fs.readFileSync(process.argv[1],'utf8').match(/^function miosPageBeyond\([\s\S]*?\n}\n/m);
if(!match)throw new Error('missing miosPageBeyond');
const due=[],heard={},asked=[],taken=[],grounds=[];
const element=()=>{
  const self={style:{},width:0,height:0,appendChild:child=>self.child=child,scrollTo:at=>self.at=[at.left,at.top],
    getContext:()=>({save(){},restore(){},beginPath(){},rect(){},clip(){},clearRect(){self.shows=null;},fillRect(){},drawImage:from=>{self.shows=from.shows||from.tab;}})};
  return self;
};
let tab='first';
const browser=name=>({messageManager:{sendAsyncMessage:(m,data)=>asked.push([name,data.ahead])},browsingContext:{isActive:true,
  currentWindowGlobal:{drawSnapshot:async(rect,scale)=>{taken.push([name,...rect.at]);return {tab:name,width:rect.at[2]*scale,height:rect.at[3]*scale,close(){}};}}}});
const tabs={first:browser('first'),second:browser('second')};
const win={innerWidth:1000,innerHeight:600,devicePixelRatio:1,performance:{now:()=>0},DOMRect:class{constructor(...at){this.at=at;}},
  windowUtils:{setDisplayPortMarginsForElement(){}},gBrowser:{get selectedBrowser(){return tabs[tab];}},
  getGroupMessageManager:()=>({addMessageListener(name,fn){heard[name]=fn;},loadFrameScript(){}}),
  document:{documentElement:{hasAttribute:()=>false},createElementNS:element,getElementById:()=>({prepend:box=>grounds.push(box)})},
  addEventListener(type,fn){heard[type]=fn;},clearTimeout(){},clearInterval(){},setInterval(){},
  setTimeout(fn,ms){if(ms!==1000||fn.name!=='done')due.push([fn,ms]);return 1;}};
const ctx={win,miosPageView(){},miosPanelOptions:{pageBlur:20,pageRenew:1000,pageLight:0.45,transition:220}};
vm.createContext(ctx);vm.runInContext(match[0]+';this.beyond=miosPageBeyond(win)',ctx);
const view=(y,more)=>({x:0,y,inner:0,size:[800,400],zoom:1,page:1,laid:false,moves:false,left:0,right:0,top:y,bottom:5000-y,...more});
const say=(name,data)=>heard['mios:view']({target:tabs[name],data});
const settle=()=>new Promise(done=>setImmediate(done));
// The last timer is the one that counts.
const run=async(data)=>{const [fn]=due.at(-1);due.length=0;fn();say(tab,{...data,laid:true});await settle();};
const shown=()=>grounds.map(box=>box.child.width?box.child.shows:null);
(async()=>{
  const out={};
  say('first',view(1000));
  // The tabs fill the left side of the upper pane, the chat the whole lower one.
  ctx.beyond(200,{left:{left:0,top:0,width:200,height:400},right:{left:0,top:400,width:1000,height:200}});
  await run(view(1000));
  out.taken=taken.splice(0);out.shown=shown();out.at=grounds.map(box=>box.at);
  say('first',view(1150));await settle();
  out.moved=grounds.map(box=>box.at);out.still=taken.length;
  // Further than the picture goes: the old one stays until the new one is there.
  const far=view(3000);say('first',far);out.jump=[shown(),asked.at(-1)[0]];say('first',{...far,laid:true});await settle();
  out.after=taken.splice(0).map(rect=>rect[2]);out.next=due.at(-1)[1];
  // A picture that is still on its way when the tab is left is not shown, and the old tab stops.
  say('first',view(3000));due.at(-1)[0]();asked.length=0;tab='second';heard.TabSelect({detail:{previousTab:{linkedBrowser:tabs.first}}});
  out.other=shown();out.stopped=asked[0];
  say('first',{...far,laid:true});await settle();out.late=shown();
  ctx.beyond(0,{});out.hidden=[shown(),asked.at(-1)];
  process.stdout.write(JSON.stringify(out));
})().catch(error=>{console.error(error);process.exitCode=1;});
'''


class TestPageBeyond(unittest.TestCase):
    def beyond(self):
        proc = subprocess.run(["node", "-e", BEYOND_NODE, os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl")],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_what_comes_next_in_the_page_lies_under_a_pinned_panel(self):
        # Each panel has two pictures: dimmed under its glass, and as bright as the page around it.
        out = self.beyond()
        # The page is at 1000 and 400 high. The lower pane shows it from 1400 on, with a window's height to spare each way;
        # beside the tabs the page has ended, and its last strip gives them its light.
        self.assertEqual(out["taken"], [["first", 0, 400, 20, 1600], ["first", 0, 800, 800, 1400]])
        self.assertEqual((out["shown"], out["at"]), (4 * ["first"], 4 * [[0, 600]]))
        # It moves with the page, and a new picture is only taken where the old one ends.
        self.assertEqual((out["moved"], out["still"]), (4 * [[0, 750]], 0))
        self.assertEqual((out["jump"], out["after"]), ([4 * ["first"], "first"], [2400, 2800]))
        # At rest pictures get rarer.
        self.assertEqual(out["next"], 2000)

    def test_it_never_outlives_its_tab(self):
        out = self.beyond()
        self.assertEqual((out["other"], out["late"], out["stopped"]), (4 * [None], 4 * [None], ["first", 0]))
        self.assertEqual(out["hidden"], [4 * [None], ["second", 0]])


STARTUP_NODE = r'''
const keptHere={};
const fs=require('fs'),vm=require('vm');
const requests=[],errors=[];
// The shipped chat records of a browser that wants version 12 of them.
const shipped=[{feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'12.4',modules:'kept'},
  {feature:'chat',kind:'params',model:'generic',model_choice_id:'0',version:'11.4',modules:'old'},
  {feature:'chat',kind:'params',model:'cloud',model_choice_id:'1',version:'12.4'}];
const utils={GENERIC_MODEL_NAME:'generic',FEATURE_MAJOR_VERSIONS:{chat:12},FALLBACK_MODELS:{},
  checkMajorVersion:(version,major)=>version.split('.')[0]===String(major),
  _setRemoteClientForTesting(client){utils.client=client;},async refreshModelsDataCache(){}};
class Tabs {getTabsToSuggest(tabs,grouped){return tabs.map((t,i)=>i).filter(i=>!grouped.includes(i));}}
const AIWindow={isAvailable:true,chatStore:{async findConversationById(id){return id==='kept'?{id,messageCount:2}:null;}}},AIWindowUI={BROWSER_ID:'chat',async getAiWindowElement(win){return win.element;}};
// The browser's own service for its models, which nothing may reach unasked.
const service='https://service.example/v1',native=[];
class openAIEngine {static endpoint=service;constructor(feature,url){Object.assign(this,{feature,url});}get isCustomEndpoint(){return this.url!==service;}
  static async _createEngine(cfg){const parent=await modules.EngineProcess.EngineProcess.getMLEngineParent();return parent.getEngine({pipelineOptions:cfg});}}
const AuthProvider=new class {asked=0;hasToUConsent=false;async hasAccess(){return this.hasToUConsent;}async getToken(){this.asked++;return 'person';}};
const tool=async()=>[{url:'http://localhost:8700/'},{url:'https://page.example/'}];
const modules={Utils:utils,openAIEngine:{openAIEngine},
  Chat:{Chat:{async fetchWithHistory({tokenPromise}){const token=await tokenPromise;return token?[token,await AuthProvider.getToken()]:[token];}}},
  MemoriesManager:{MemoriesManager:{shouldEnableMemoriesFromSchedulers:()=>AuthProvider.hasToUConsent}},
  Tools:{toolFns:{getOpenTabs:tool,searchBrowsingHistory:async()=>({results:await tool()})},
    GetPageContent:{getPageContent:async({url_list})=>url_list.map(url=>({url,ok:true,content:'text'}))}},TelemetryUtils:{TelemetryEngine:class {}},IntentClassifier:{IntentClassifier:{async getPromptIntent(){return 'search';}}},
  AuthProvider:{AuthProvider},AIWindow:{AIWindow},AIWindowUI:{AIWindowUI},MemoriesSchedulers:{MemoriesSchedulers:{}},
  EngineProcess:{EngineProcess:{async getMLEngineParent(){return {async getEngine({pipelineOptions}){native.push([pipelineOptions.baseURL,pipelineOptions.featureId]);return {};}};}}},
  TextGenerationEngine:{TextGenerationEngine:{shouldRoute:()=>true}},LinkPreview:{LinkPreview:{canRunOnDevice:false}},
  SmartTabGrouping:{SmartTabGroupingManager:Tabs},TranslationsParent:{TranslationsParent:{}},
  ChatConversation:{ChatConversation:class {engine={isCustomEndpoint:true};tokenToUrl={A_1:'https://x.example/a'};runWithGenerator(r){return r.args;}
    async generatePrompt(...a){return a;}}},
  UrlTokenizer:{expandUrlTokens:(text,urls)=>text.replace(/§(\w+)§/g,(m,name)=>urls[name])},
  SpeechRecognitionFeature:{SpeechRecognitionFeature:{isBlocked:false}},AppConstants:{AppConstants:{}},AboutNewTab:{AboutNewTab:{}},GenAI:{GenAI:{chatProviders:new Map()}}};
const texts=[],heard={},scripts=[],chosen={},later={};
const answer=body=>({json:async()=>body});
let say='local answer';const asked=[];
const extras={URL,Blob,FormData,fetch:async(url,options)=>{
  if(url.includes('translations-models'))return answer({data:[{fromLang:'de',toLang:'en'},{fromLang:'de',toLang:'en'},{fromLang:'en',toLang:'fr'}]});
  if(!options)return answer({data:shipped});
  if(url.endsWith('/audio/transcriptions'))return answer({text:'spoken '+options.body.get('language')});
  const body=JSON.parse(options.body);asked.push({url,...body});
  if(url.endsWith('/embeddings'))return answer({data:body.input.map(t=>({embedding:[t.length]}))});
  requests.push([url,body.model]);
  return answer({choices:[{message:{content:say}}]});}};
const ctx={locked:{},lockPref(k,v){ctx.locked[k]=v;},Ci:{},Cc:new Proxy({},{get:()=>({getService:()=>({loadAndRegisterSheet(){}})})}),
  Cu:{getGlobalForObject:()=>({L10nFileSource:{createMock:(...a)=>a[4][0].source},L10nRegistry:{getInstance:()=>({registerSources:x=>texts.push(...x)})}}),importGlobalProperties(names){for(const name of names)ctx[name]=extras[name];},reportError(e){errors.push(String(e));}},
  ChromeUtils:{importESModule(uri){
    const name=uri.split('/').pop().split('.')[0];
    if(modules[name])return modules[name];
    if(uri.endsWith('/SessionStore.sys.mjs'))return {SessionStore:{setCustomWindowValue:(_,key,value)=>{keptHere[key]=value;},getCustomWindowValue:(_,key)=>keptHere[key]||''}};
    throw new Error('not in this browser: '+uri);}},
  Services:{env:{get:name=>name==='MIOS_DESKTOP_PORTAL_GECKO_AI_BUILTIN_MODELS'?process.argv[2]:''},
    prefs:{unlockPref(key){delete ctx.locked[key];},getBoolPref:(key,other)=>key.endsWith('generateFromHistory')||other,setBoolPref(){},setStringPref(key,value){chosen[key]=value;},setIntPref(key,value){chosen[key]=value;},getStringPref:(key,other)=>other,
      getIntPref:()=>1792260000,clearUserPref(key){chosen[key]=null;},getDefaultBranch:()=>({deleteBranch(key){chosen[key]='own value';},setBoolPref(key,value){chosen[key]=value;}})},
    ppmm:{addMessageListener:(name,fn)=>{heard[name]=fn;},loadProcessScript:(url,later)=>scripts.push([url,later])},
    wm:{getMostRecentWindow:()=>({gBrowser:{selectedBrowser:{contentTitle:'Harbour',currentURI:{spec:'https://x.example/a'}}}}),getEnumerator:()=>[{gBrowser:{tabs:['https://x.example/','https://x.example/a'].map(spec=>({linkedBrowser:{currentURI:{spec},
      browsingContext:{currentWindowGlobal:{getActor:()=>({getText:async()=>({text:spec+'x'.repeat(99999)})})}}}}))}}]},
    obs:{addObserver(fn,topic){later[topic]=fn;}},io:{newURI:x=>x}}};
vm.createContext(ctx);vm.runInContext(fs.readFileSync(process.argv[1],'utf8'),ctx);
if(process.argv[2]==='true')(async()=>{
  if(later['profile-after-change'])later['profile-after-change']();
  vm.runInContext("miosPublicAddress=async url=>/localhost/.test(url)?null:url",ctx);
  const {_createEngine}=openAIEngine,local=[];
  for(const [baseURL,featureId] of [[service,'chat'],['http://localhost:8700/v1','chat'],[service,'llm-telemetry'],[service,'title-generation']])
    local.push(Boolean((await _createEngine({baseURL,featureId,taskName:'text-generation'})).pipelineOptions));
  const ask=(url,feature='chat')=>modules.Chat.Chat.fetchWithHistory({conversation:{engine:new openAIEngine(feature,url)}});
  const result={errors,native,local,chosen,locked:ctx.locked,mios:await ask('http://localhost:8700/v1'),stranger:await ask(service),unasked:AuthProvider.asked,
    maker:(AuthProvider.hasToUConsent=true,await ask(service)),after:await AuthProvider.getToken(),
    memories:['history','conversation'].map(source=>modules.MemoriesManager.MemoriesManager.shouldEnableMemoriesFromSchedulers(source)),
    records:(await utils.client.get()).map(r=>[r.model_choice_id,r.model]),graded:await new modules.TelemetryUtils.TelemetryEngine().getTriggers()};
  const pages=['http://localhost:8700/','https://page.example/'];
  for(const url of [service,'http://localhost:8700/v1']){
    const talk=Object.assign(new modules.ChatConversation.ChatConversation(),{engine:new openAIEngine('chat',url)});
    const {toolFns,GetPageContent}=modules.Tools;
    result[url]=[await talk.generatePrompt('x',pages[0],{memoriesEnabled:true,contextMentions:pages.map(url=>({url}))}),await toolFns.getOpenTabs({},talk),
      (await toolFns.searchBrowsingHistory({},talk)).results,(await GetPageContent.getPageContent({url_list:pages},talk)).map(p=>p.ok)];
  }
  process.stdout.write(JSON.stringify(result));
})().catch(error=>{console.error(error,errors);process.exitCode=1;});
else (async()=>{
  const engine=await modules.openAIEngine.openAIEngine._createEngine({baseURL:'https://cloud.example/v1',modelId:'cloud'});
  const said=await engine.run({args:[{role:'user',content:'what is this?'}]});
  const result={native,chosen,requests:[...requests],errors:[...errors],said:said.text,records:await utils.client.get(),
    intent:await modules.IntentClassifier.IntentClassifier.getPromptIntent('what is this?')};
  const use=async(taskName,request,words)=>{
    say=words;asked.length=0;
    const parent=await modules.EngineProcess.EngineProcess.getMLEngineParent();
    const engine=await parent.getEngine({pipelineOptions:{taskName}});
    const pieces=[];
    if(request.prompt)for await(const piece of engine.runWithGenerator(request))pieces.push(piece.text);
    return {out:request.prompt?pieces:await engine.run(request),asked:[...asked]};
  };
  const tools=['get_page_content','search_the_web','run_search'].map(name=>({type:'function',function:{name}}));
  result.tools=await use('text-generation',{args:[{role:'system',content:'your tools'},{role:'user',content:'x'}],tools,inferenceParams:{tool_choice:'auto'}},'answer');
  result.chatName=await use('text-generation',{args:[{role:'user',content:'x'}]},'A name');
  result.addresses=new modules.ChatConversation.ChatConversation().runWithGenerator({args:[{role:'user',content:'Summarize page: §A_1§'}]});
  result.keyPoints=await use('llama-text-generation',{prompt:[{role:'user',content:'x'}]},'One. Two.');
  result.groupName=await use('text2text-generation',{args:['titles: a']},'"Linux News".');
  result.vectors=await use('feature-extraction',{args:[['a','bb']]},'');
  result.llama=modules.TextGenerationEngine.TextGenerationEngine.shouldRoute({backend:'llama.cpp'});
  result.canRun=modules.LinkPreview.LinkPreview.canRunOnDevice;
  result.page=await use('text-generation',{args:[{role:'user',content:'Summarize page: https://x.example/a'}],tools},'about harbours');
  say='{"tabs":[1]}';
  result.tabs=await new Tabs().findSimilarTabsLogisticRegression({groupedIndices:[0],alreadyGroupedIndices:[],
    allTabs:[{label:'one'},{label:'two'},{label:'three'}]});
  result.languages=await modules.TranslationsParent.TranslationsParent.getNonPivotLanguagePairs();
  const sent=[],port={postMessage:m=>sent.push(m),close(){}},page={innerWindowId:7,languageState:{}};
  const translator=await modules.EngineProcess.EngineProcess.getTranslationsEngineParent();
  translator.startTranslation({sourceLanguage:'de',targetLanguage:'en'},port,page);
  port.onmessage({data:{type:'TranslationsPort:GetEngineStatusRequest'}});
  asked.length=0;say='{"texts":["<b>harbour</b>"]}';
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:1,sourceText:'<b>Hafen</b>'}});
  // These two wait for the first answer and then go into one question, which comes back too short.
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:2,sourceText:'Stadt'}});
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:3,sourceText:'Land'}});
  await new Promise(r=>setTimeout(r,20));
  say='{"other":1}';
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:6,sourceText:'anders'}});
  await new Promise(r=>setTimeout(r,20));
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:4,sourceText:'weg'}});
  port.onmessage({data:{type:'TranslationsPort:TranslationRequest',translationId:5,sourceText:'nie gefragt'}});
  translator.discardTranslations(7);
  await new Promise(r=>setTimeout(r,20));
  result.translation={sent,asked:asked.map(a=>a.messages[1].content),ready:page.languageState.isEngineReady};
  const spoken=[];
  for(const isBlocked of [false,true]){
    modules.SpeechRecognitionFeature.SpeechRecognitionFeature.isBlocked=isBlocked;
    await heard['mios:speech']({target:{sendAsyncMessage:(n,m)=>spoken.push(m)},data:{id:1,audio:new ArrayBuffer(4),type:'audio/ogg',language:'de-DE'}});
  }
  result.speech={spoken,everyProcess:scripts.map(x=>x[1]),url:scripts[0][0].slice(0,5)};
  result.texts=texts.join('');result.locked=ctx.locked;
  // The browser's own ways into its chat sidebar.
  const opened=[],chat={shown:false,pinned:false,hold(){},show(){chat.shown=true;},hide(){chat.shown=chat.pinned=false;},pin(on){chat.pinned=on;},box:{getBoundingClientRect(){}},focus(){}};
  const on={},fire=async name=>{for(const run of on[name]||[])await run();};
  const win={addEventListener:(name,run)=>{(on[name]||=[]).push(run);},_miosPanels:{tabs:{inUse:()=>false,hold(){},show(){},hide(){}},chat},document:{getElementById:()=>null},
    element:{conversation:null,get conversationId(){return this.conversation&&this.conversation.id;},openConversation:c=>opened.push(c)},SidebarController:{async show(){return true;},hide(){},isOpen:false,_state:{}}};
  ctx.win=win;vm.runInContext('routeSidebarToPanels(win)',ctx);
  const before=AIWindowUI.isSidebarOpen(win);
  await AIWindowUI.openSidebar(win,'talk');
  AIWindowUI.closeSidebar(win);
  result.sidebar={before,after:AIWindowUI.isSidebarOpen(win),opened:[...opened],ownTabs:AIWindow._aiWindowTabStateManagers.has(win)};
  // The panel is pinned, the browser closes its own sidebar, the window comes back, and the person closes the panel.
  chat.pin(true);win.SidebarController.hide({dismissPanel:false});
  result.pin=[chat.pinned,keptHere['mios-pinned']];
  Object.assign(chat,{shown:false,pinned:false});await fire('SSWindowStateReady');
  result.pin.push(chat.shown&&chat.pinned);
  win.SidebarController.hide();result.pin.push(chat.pinned,keptHere['mios-pinned']);
  // A conversation is shown, the window comes back with a new empty chat, and later the person starts a new chat.
  win.element.conversation={id:'kept',messageCount:2};await fire('ai-window:opened-conversation');
  result.conversation=[keptHere['mios-conversation']];
  win.element.conversation={id:'fresh',messageCount:0};opened.length=0;await fire('SSWindowStateReady');
  result.conversation.push(opened.map(c=>c.id));
  win.element.conversation={id:'kept',messageCount:2};opened.length=0;await fire('SSWindowStateReady');
  result.conversation.push(opened.length);
  win.element.conversation={id:'empty',messageCount:0};await fire('ai-window:conversation-changed');
  result.conversation.push(keptHere['mios-conversation']);
  AIWindow.isAvailable=false;
  result.off=[AIWindow.isAIWindowActive(win),vm.runInContext('miosChatOff()',ctx)];
  process.stdout.write(JSON.stringify(result));
})().catch(error=>{console.error(error,errors);process.exitCode=1;});
'''


class Startup(Case):
    """Runs the whole startup file with stand-ins for the browser's modules."""

    def setUp(self):
        super().setUp()
        self.start()

    def start(self, builtin_models="false"):
        self.assertOk(self.root.render("portal-autoconfig"))
        proc = subprocess.run(["node", "-e", STARTUP_NODE, self.root.p(f"{TREE}/install/mios-autoconfig.cfg"), builtin_models],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.result = json.loads(proc.stdout)
        self.model = self.root.ssot()["ai"]["agent_model"]


class TestChatAnswers(Startup):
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

    def test_mios_ai_is_one_ai(self):
        # Whatever the browser keeps as its choice of a model, it is MiOS AI by its name.
        chats = [r for r in self.result["records"] if "model_choice_id" in r and r["version"] == "12.4"]
        self.assertEqual({r["model_choice_id"] for r in chats}, {"0", "1", "2", "3"})
        self.assertEqual({name for r in chats for name in (r["model"], *r["model_details"].values())}, {self.model})


class TestBrowserFeatures(Startup):
    """What the browser's AI features ask their model for is asked of MiOS AI."""

    def asked(self, name):
        port = self.root.ssot()["ports"]["agent_pipe"]
        for request in self.result[name]["asked"]:
            self.assertTrue(request["url"].startswith(f"http://localhost:{port}/v1/"), request["url"])
        return self.result[name]["asked"]

    def test_the_startup_file_runs_without_an_error(self):
        self.assertEqual(self.result["errors"], [])

    def test_the_chat_reads_pages_only_where_the_model_is_fast_enough(self):
        self.assertFalse({"tools", "tool_choice"} & set(self.asked("tools")[0]))
        self.assertEqual(self.asked("tools")[0]["messages"],
                         [{"role": "system", "content": "The person has this page open: Harbour https://x.example/a"},
                          {"role": "user", "content": "x"}])
        self.root.edit("usr/share/mios/mios.toml", "page_tools         = false", "page_tools         = true")
        self.start()
        self.assertEqual(len(self.asked("tools")[0]["messages"]), 2)
        # Web searches are left to MiOS AI.
        self.assertEqual([t["function"]["name"] for t in self.asked("tools")[0]["tools"]], ["get_page_content"])

    def test_a_small_job_of_the_chat_does_not_start_the_tools(self):
        self.assertEqual(self.asked("chatName")[0]["tool_choice"], "none")

    def test_key_points_come_piece_by_piece_and_end(self):
        self.assertEqual(self.asked("keyPoints")[0]["tool_choice"], "none")
        self.assertEqual(self.result["keyPoints"]["out"], ["One. ", "Two.", ""])
        self.assertIs(self.result["llama"], False)
        self.assertIs(self.result["canRun"], True)

    def test_a_tab_group_gets_a_name_and_its_tabs(self):
        self.asked("groupName")
        self.assertEqual(self.result["groupName"]["out"], [{"generated_text": "Linux News"}])
        self.assertEqual(self.result["tabs"], [{"label": "three"}])

    def test_summarize_page_carries_the_text_of_the_page(self):
        limit = self.root.ssot()["desktop"]["portal"]["gecko"]["ai"]["page_chars"]
        request = self.asked("page")[0]
        self.assertEqual(self.result["addresses"][0]["content"], "Summarize page: https://x.example/a")
        self.assertEqual(self.result["page"]["out"]["text"], "about harbours")
        self.assertEqual(request["tool_choice"], "none")
        text = request["messages"][0]["content"].split("\n\n")[1]
        self.assertEqual((text[:20], len(text)), ("https://x.example/ax", limit))

    def test_likeness_is_measured_with_the_embedding_model(self):
        self.assertEqual(self.asked("vectors")[0]["model"], self.root.ssot()["ai"]["embed_model"])
        self.assertEqual(self.result["vectors"]["out"], [[[1], [2]]])

    def test_pages_are_translated(self):
        self.assertEqual(self.result["languages"], [{"sourceLanguage": "de", "targetLanguage": "en"},
                                                    {"sourceLanguage": "en", "targetLanguage": "fr"}])
        sent = {m.get("translationId"): m.get("targetText") for m in self.result["translation"]["sent"]}
        self.assertIs(self.result["translation"]["ready"], True)
        self.assertEqual((sent[1], sent[2], sent[3], sent[6]), ("<b>harbour</b>", None, None, None))
        self.assertEqual(self.result["translation"]["asked"],
                         ['["<b>Hafen</b>"]', '["Stadt","Land"]', '["anders"]', '["weg"]'])

    def test_speech_is_written_down_unless_it_is_turned_off(self):
        self.assertEqual(self.result["speech"]["spoken"], [{"id": 1, "text": "spoken de"}, {"id": 1, "text": None}])
        self.assertEqual((self.result["speech"]["everyProcess"], self.result["speech"]["url"]), ([True], "data:"))

    def test_the_settings_name_mios(self):
        texts = self.result["texts"]
        self.assertIn("managed-notice-nav =\n    .label = MiOS ", texts)
        self.assertNotRegex(texts, "= .*(organization|[Cc]hatbot|download to your device)")

    def test_nothing_is_looked_up_outside(self):
        for pref in ("browser.smartwindow.location.enabled", "places.semanticHistory.smartwindow.featureGate",
                     "extensions.getAddons.cache.enabled"):
            self.assertIs(self.result["locked"][pref], False, pref)

    def test_a_question_from_the_page_shows_the_chat_panel(self):
        """The browser opens a sidebar of its own, which the panels hide, and takes the chat into it."""
        self.assertEqual(self.result["sidebar"], {"before": False, "after": True, "opened": ["talk"], "ownTabs": True})

    def test_a_pinned_panel_is_pinned_again_after_a_restart_until_the_person_closes_it(self):
        self.assertEqual(self.result["pin"], [True, "chat", True, False, ""])

    def test_the_conversation_of_the_chat_comes_back_after_a_restart_and_a_new_empty_chat_stays_empty(self):
        """Kept when shown; opened again in the window that comes back unless it is shown already; a new chat forgets it."""
        self.assertEqual(self.result["conversation"], ["kept", ["kept"], 0, ""])

    def test_smart_window_turned_off_in_the_settings_turns_the_chat_off(self):
        self.assertEqual(self.result["off"], [False, True])


class TestBuiltInModels(Startup):
    """Gemini, Qwen and Mistral of the browser's maker, in the chat itself."""
    SERVICE = "https://service.example/v1"

    def test_they_are_off_until_a_person_switches_them_on(self):
        self.assertIs(self.root.ssot()["desktop"]["portal"]["gecko"]["ai"]["builtin_models"], False)
        self.assertEqual(self.result["native"], [])
        self.assertNotIn("browser.smartwindow.endpoint", self.result["chosen"])
        self.assertIn("builtin_models", self.root.read("usr/bin/mios-portal"))

    def test_nothing_pretends_that_the_person_accepted_terms(self):
        for value in ("false", "true"):
            self.start(value)
            self.assertIsNone(self.result["chosen"]["browser.smartwindow.tos.consentTime"])

    def test_only_a_chat_with_such_a_model_reaches_the_service(self):
        self.start("true")
        self.assertEqual(self.result["errors"], [])
        self.assertEqual(self.result["native"], [[self.SERVICE, "chat"]])
        self.assertEqual(self.result["local"], [False, True, True, True])
        self.assertEqual(self.result["graded"], [])

    def test_the_service_address_is_the_browsers_own(self):
        self.start("true")
        for pref in ("browser.smartwindow.endpoint", "browser.smartwindow.searchQuery.endpointURL"):
            self.assertEqual(self.result["chosen"][pref], "own value")
        self.assertIs(self.result["chosen"]["identity.fxaccounts.enabled"], True)

    def test_mios_ai_stays_the_default_and_needs_no_account(self):
        self.start("true")
        self.assertEqual(self.result["locked"]["browser.smartwindow.firstrun.modelChoice"], "0")
        self.assertIn(["0", self.model], self.result["records"])
        self.assertIn(["1", "cloud"], self.result["records"])
        self.assertEqual((self.result["mios"], self.result["unasked"]), (["mios-local"] * 2, 0))
        self.assertEqual((self.result["maker"], self.result["after"]), (["person"] * 2, "mios-local"))
        # Without a sign-in the service is not even asked for a token.
        self.assertEqual(self.result["stranger"], [None])
        # Learning follows the person's setting and needs no terms.
        self.assertEqual(self.result["memories"], [True, False])

    def test_pages_of_this_computer_and_what_mios_ai_learned_stay_here(self):
        self.start("true")
        public = [{"url": "https://page.example/"}]
        prompt, tabs, history, read = self.result[self.SERVICE]
        self.assertEqual(prompt, ["x", None, {"memoriesEnabled": False, "contextMentions": public}])
        self.assertEqual((tabs, history, read), (public, public, [False, True]))
        self.assertEqual([len(x) for x in self.result["http://localhost:8700/v1"][1:]], [2, 2, 2])


WEB_NODE = r'''
const fs=require('fs'),vm=require('vm');
const text=fs.readFileSync(process.argv[1],'utf8');
// As much of a document as the menu and the panel need.
class Node {
  constructor(name){Object.assign(this,{localName:name,children:[],heard:{},set:{},className:'',hidden:false,own:'',style:{}});
    this.classList={add:c=>{this.className+=' '+c;},toggle:(c,on)=>{this.className=this.className.split(' ').filter(x=>x!==c).concat(on?c:[]).join(' ');},contains:c=>this.className.split(' ').includes(c)};}
  get ownerDocument(){return doc;}
  get textContent(){return this.own+this.children.map(c=>c.textContent).join('');}
  set textContent(value){this.own=value;this.children=[];}
  appendChild(node){node.parentNode=this;this.children.push(node);return node;}
  append(...nodes){for(const node of nodes)if(node instanceof Node)this.appendChild(node);else this.own+=node;}
  insertBefore(){}
  remove(){this.parentNode.children=this.parentNode.children.filter(c=>c!==this);}
  setAttribute(key,value){this.set[key]=value;}
  toggleAttribute(key,on){this.set[key]=on;}
  hasAttribute(key){return Boolean(this.set[key]);}
  addEventListener(type,fn){this.heard[type]=fn;}
  getBoundingClientRect(){return {left:0,right:0,top:0,bottom:0,width:0,height:1};}
  getRootNode(){return this.root||this.parentNode.getRootNode();}
  contains(node){for(let at=node;at;at=at.parentNode)if(at===this)return true;return false;}
  closest(selector){for(let at=this;at;at=at.parentNode)if(at.fits(selector))return at;return null;}
  focus(){doc.activeElement=this;}
  fits(part){return part.split(',').some(one=>{const [,name,id,cls,not]=one.trim().match(/^([\w-]*)(?:#([\w-]+))?(?:\.([\w-]+))?(:not\(\[hidden\]\))?$/);
    return (!name||this.localName===name)&&(!id||this.id===id)&&(!cls||this.className.split(' ').includes(cls))&&(!not||!this.hidden);});}
  all(){return this.children.flatMap(c=>[c,...c.all()]);}
  querySelectorAll(selector){return selector.startsWith(':scope > ')?this.children.filter(c=>c.fits(selector.slice(9))):this.all().filter(c=>c.fits(selector));}
  querySelector(selector){return this.querySelectorAll(selector)[0]||null;}
  getElementById(id){return this.querySelector('#'+id);}
}
const uri=spec=>{const u=new URL(spec);return {spec,host:u.hostname,asciiHost:u.hostname,asciiHostPort:u.host,filePath:u.pathname};};
// What the names stand for: this computer, its networks, and the rest of the world.
const names={localhost:['127.0.0.1','::1'],'127.0.0.1':'127.0.0.1','192.168.1.2':'192.168.1.2','nas.example':'192.168.1.2','pc.tailnet.example':['8.8.4.4','100.101.2.3'],'page.example':['8.8.8.8','2001:db8::1']};
// The assistants' pages: what they load, and what their text box gets.
const loaded=[],told=[],opened=[],mios=[],still=[],prefs={};
const sites={'zeta.example':{box:true},'mail.zeta.example':{box:true},'alpha.example':{box:true,own:'/talk/abcd1234'},'sign-in.example':{box:false}};
class Page extends Node {
  constructor(){super('browser');this.currentURI=uri('https://none.example/');this.currentURI.spec='about:blank';const heard={};
    this.messageManager={addMessageListener:(key,fn)=>{heard[key]=fn;},removeMessageListener:key=>{delete heard[key];},loadFrameScript(){},
      sendAsyncMessage:(_,{key,way,question})=>{const site=sites[this.currentURI.host];if(way==='rest'){still.push(()=>heard[key]({data:'still'}));return;}
        if(way!=='look')told.push([this.currentURI.host,way,question]);
        setImmediate(()=>heard[key]({data:way==='look'?Boolean(site&&site.box):site.typed?'typed':'sent'}));}};}
  addProgressListener(watch){this.watch=watch;}
  fixupAndLoadURIString(url,{headers}){loaded.push([url,(headers&&headers.text)||null]);this.arrive(url);}
  arrive(url,from=url){this.currentURI=uri(url);setImmediate(()=>{
    this.watch.onStateChange({isTopLevel:true},{originalURI:uri(from),URI:uri(url)},3);
    const site=sites[this.currentURI.host];if(from===url&&site&&site.own)this.currentURI=uri(new URL(site.own,url).href);});}
}
const doc={createElementNS:(_,name)=>new Node(name),createXULElement:()=>new Page()};
const entry=(name,more)=>({name,id:name.toLowerCase().split(' ').pop(),iconUrl:'chrome://icons/'+name,maxLength:500,...more});
const GenAI={isBlocked:false,getPageUrl:({currentURI})=>/^http/.test(currentURI.spec)?currentURI.spec:undefined,
  async prepareChatPromptPrefix(){},buildChatPrompt:(question,context)=>question.value+context.selection,
  async handleAskChat(question){mios.push(question.value);},buildAskChatMenu(){},
  chatProviders:new Map([['https://zeta.example/new',entry('Zeta',{supportAutoSubmit:true})],['https://alpha.example',entry('Big Alpha',{header:'X-Ask'})],
    ['http://localhost:8080',entry('localhost')],['https://search.beta.example/ff?fr=some_widget',entry('Beta Search')]])};
const kept={};
// Whether the person has an account with the browser's maker, or gets one when asked to.
const account={has:false,gets:false,asked:0};
const names1={'0':{brandName:'MiOS AI'},'1':{shortName:'Gemini 3',brandName:'Gemini'},'2':{shortName:'Qwen 3',brandName:'Qwen'}};
const modules={GenAI,getCachedModelsData:()=>names1,AuthProvider:{get hasToUConsent(){return account.has;},isSignedIn:async()=>account.has},
  AIWindow:{async launchSignInFlow(){account.asked++;account.has=account.gets;return account.gets;}},SessionStore:{setCustomWindowValue:(_,key,value)=>{kept[key]=value;},getCustomWindowValue:(_,key)=>kept[key]||''},
  AIWindowUI:{BROWSER_ID:'ai-window-browser',openSidebar:async()=>{chat.shown=true;}}};
const ctx={URL,URLSearchParams,Ci:{nsIWebProgressListener:{STATE_STOP:1,STATE_IS_DOCUMENT:2,LOCATION_CHANGE_SAME_DOCUMENT:1},nsIWebProgress:{},nsIChannel:{[Symbol.hasInstance]:()=>true},nsIDNSService:{}},
  Cc:new Proxy({},{get:()=>({createInstance:()=>({setByteStringData(value){this.text=value;}})})}),ChromeUtils:{importESModule:()=>modules,generateQI(){}},miosPanelHeaderCss:'',
  Services:{env:{get:()=>process.argv[2]},scriptSecurityManager:{createNullPrincipal(){}},uuid:{generateUUID:()=>Math.random()},tm:{},
    io:{newURI:uri,hostnameIsLocalIPAddress:({host})=>host.startsWith('192.168.'),hostnameIsSharedIPAddress:({host})=>host.startsWith('100.')},
    dns:{asyncResolve(host,_,__,___,{onLookupComplete}){const ips=[names[host]].flat().filter(Boolean);
      setImmediate(()=>onLookupComplete(null,ips.length?{QueryInterface(){},hasMore:()=>ips.length,getNextAddrAsString:()=>ips.shift()}:null));}},prefs:{getStringPref:(key,other)=>prefs[key]||other,setStringPref:(key,value)=>{prefs[key]=value;},clearUserPref:key=>{delete prefs[key];}}}};
vm.createContext(ctx);
vm.runInContext(text.match(/^const mios(HomeUrl|ConfigUrl|ChatUrl|ChatName|LocalName|WebAllowed|BuiltIn) = .*;$/gm).join('\n')+
  text.match(/^function miosPinButton[\s\S]*?^}/m)[0]+
  text.slice(text.indexOf('\nconst miosAdd = '),text.indexOf('\nfunction allowSidebarInSmartWindow(')),ctx);
GenAI.chatProviders.set(vm.runInContext('miosChatUrl',ctx),entry('MiOS AI'));

const box=new Node('box'),stack=box.appendChild(new Node('stack'));
const place=Object.assign(stack.appendChild(new Node('browser')),{id:'ai-window-browser',isConnected:true});
const element=Object.assign(new Node('ai-window'),{mode:'sidebar',availableModels:{1:{model:'m',brandName:'MiOS AI'}},shadowRoot:new Node('root'),isConnected:true,
  conversation:{messages:[]},restoreModelChoiceOverride(choice){this.choice=choice;},
  submitChatMessage:({text})=>mios.push(text),onCreateNewChatClick(){this.conversation.messages=[];mios.push('new chat');},focusSmartbar(){this.asked=true;},loadStarterPrompts(){},requestUpdate(){}});
const root=element.shadowRoot;root.adoptedStyleSheets=[];
for(const id of ['aichat-browser','ai-window-smartbar'])root.appendChild(Object.assign(new Node('part'),{id}));
const inside=place.contentDocument=Object.assign(new Node('document'),{documentURI:'chrome://browser/content/aiwindow/aiWindow.html',querySelector:()=>element,
  defaultView:{innerWidth:300,innerHeight:500,browsingContext:{embedderElement:place},CSSStyleSheet:class{replaceSync(){}},ResizeObserver:class{observe(){}},MutationObserver:class{observe(){}}}});
Object.defineProperty(element,'ownerDocument',{value:inside});
const chat={box,shown:true,hold(){},pins:[]};
const win={document:Object.assign(doc,{querySelectorAll:()=>[place],getElementById:()=>place,l10n:{}}),_miosPanels:{chat},PopupNotifications:{_isActiveBrowser:()=>false},setTimeout:(fn)=>setImmediate(fn),
  ResizeObserver:class{observe(){}},openTrustedLinkIn:(...a)=>opened.push(a),addEventListener(){},gBrowser:{addTabsProgressListener(){},selectedBrowser:new Node('browser')}};
win.browsingContext={topChromeWindow:win};doc.defaultView=win;
Object.assign(ctx,{win});vm.runInContext('offerMiOSAgents(win)',ctx);

const list=new Node('panel-list');list.appendChild(new Node('hr'));list.root={host:new Node('input-model-select')};
const rows=()=>{inside.heard.showing({composedTarget:list});return list.querySelectorAll('.model-item');};
const choose=name=>rows().find(row=>row.textContent===name).heard.click();
const settled=async()=>{for(let i=0;i<60;i++)await new Promise(setImmediate);};
const ask=async(text,more)=>{element.submitChatMessage({text,...more});await settled();};
const pane=()=>stack.querySelector(':scope > .mios-web:not([hidden])'),page=()=>pane()&&pane().children[2];
const note=()=>{const n=pane().children[1];return n.hidden?'':n.textContent;};
const take=list=>list.splice(0);
const result={rows:rows().map(row=>[row.textContent,row.querySelector('img').src,row.querySelectorAll('img').length>1]),titles:list.querySelectorAll('h2').map(h=>h.textContent)};
if(process.argv[2]==='true')(async()=>{
  const pick=async name=>{choose(name);await settled();return [element.choice??null,kept['mios-agent']??'',account.asked];};
  result.refused=await pick('Gemini 3');await ask('one');
  account.gets=true;element.conversation.messages=[{modelId:vm.runInContext('miosChatName',ctx)}];
  result.signedIn=await pick('Gemini 3');await ask('two');result.heard=take(mios);
  result.tick=rows().filter(row=>row.querySelectorAll('img').length>1).map(row=>row.textContent);
  result.back=await pick('MiOS AI');await pick('Gemini 3');
  // To go on with something that the browser remembers.
  await ask('own',{skipPromptGeneration:true});result.own=[element.choice,kept['mios-agent'],take(mios)];await pick('Gemini 3');
  // The window comes back, and the account is gone.
  Object.assign(account,{has:false,gets:false});await ask('three');result.gone=[element.choice,kept['mios-agent'],take(mios),take(loaded)];
  process.stdout.write(JSON.stringify(result));
})().catch(e=>{console.error(e);process.exit(1);});
else if(rows().length>1)(async()=>{
  choose('Zeta');await settled();result.chosen=[take(loaded),Boolean(pane()),element.availableModels.mios.brandName,kept['mios-agent']];
  await ask('one');result.first=[take(loaded),take(told),note()];
  take(still).forEach(now=>now());await settled();result.answered=note();
  await ask('two',{contextPageUrl:'https://page.example/a',contextMentions:[{url:'http://localhost:8700/'},{url:'http://127.0.0.1/'},{url:'http://192.168.1.2/'},{url:'http://nas.example/'},{url:'https://pc.tailnet.example/'},{url:'https://gone.example/'},{url:'about:config'},{url:'https://page.example/b'}]});
  result.second=[take(loaded),take(told),note()];
  const zeta=page();result.asks=[win.PopupNotifications._isActiveBrowser(zeta)];
  choose('Big Alpha');await settled();page().arrive('https://elsewhere.example/');take(loaded);await settled();await ask('three');result.header=[take(loaded),take(told),element.availableModels.mios.brandName,zeta.parentNode.hidden];
  result.asks.push(win.PopupNotifications._isActiveBrowser(zeta));
  choose('MiOS AI');result.back=[pane(),rows().map(row=>row.querySelectorAll('img').length>1)];await ask('four');element.onCreateNewChatClick();result.mios=[take(mios),take(loaded)];
  choose('Zeta');result.again=[page()===zeta,take(loaded)];
  result.elsewhere=[];for(const other of ['https://elsewhere.example/','https://mail.zeta.example/']){zeta.arrive(other);await settled();await ask('five');result.elsewhere.push([take(loaded),take(told)]);}
  sites['zeta.example'].typed=true;await ask('six');result.typed=[take(told),note()];
  prefs['mios.portal.assistants.page.zeta']='https://zeta.example/chat/kept1234';pane().remove();choose('Zeta');await settled();result.kept=take(loaded);
  element.onCreateNewChatClick();await settled();result.renewed=[Boolean(pane()),take(loaded),take(mios)];sites['zeta.example']={box:false};await ask('seven');result.signIn=[take(loaded),take(told),note()];
  sites['zeta.example']={box:true};page().arrive('https://zeta.example/new');await settled();result.signedIn=[take(loaded),take(told)];
  chat.shown=false;await GenAI.handleAskChat({value:'What is '},{selection:'this',window:win});await settled();result.selected=[chat.shown,take(told),take(mios)];
  for(const pageUrl of ['https://page.example/a','http://localhost:8700/?key=1']){await GenAI.handleAskChat({value:'Summarize '},{contentType:'page',pageUrl,selection:pageUrl,window:win});await settled();}
  result.page=[take(told),take(mios),kept['mios-agent']];choose('Zeta');
  result.header_row=pane().children[0].children.map(part=>part.title||part.textContent||part.src);pane().children[0].children[0].heard.click();result.backButton=[pane(),kept['mios-agent'],element.asked];choose('Zeta');
  inside.heard['smartwindow-history-menu:open-chat']();result.old=[pane(),kept['mios-agent']];
  inside.heard['aiwindow-input-model-select:open-settings']({stopPropagation(){}});result.settings=opened;
  choose('Open WebUI');await settled();result.local=[take(loaded)];sites['localhost']={box:true};
  await ask('eight',{contextPageUrl:'http://localhost:8700/'});result.local.push(take(told),note());
  process.stdout.write(JSON.stringify(result));
})().catch(e=>{console.error(e);process.exit(1);});else process.stdout.write(JSON.stringify(result));
'''

# The part that runs in an assistant's page. Its text box takes what the browser's auto-submit or the keyboard would write.
QUESTION_NODE = r'''
const fs=require('fs'),vm=require('vm');
const source=fs.readFileSync(process.argv[1],'utf8').match(/^function miosPutQuestion\(\) \{[\s\S]*?^}/m)[0];
const put=async(box,way,auto,enter=()=>{})=>{
  let heard;const out=[],calls=[];
  Object.assign(box,{checkVisibility:()=>true,clientWidth:9,childNodes:[],focus(){calls.push('focus');},dispatchEvent({key}){calls.push(key);enter(box);}});
  const page={setTimeout:fn=>setImmediate(fn),KeyboardEvent:class{constructor(_,more){Object.assign(this,more);}},windowGlobalChild:{getActor:()=>({async autoSubmitClick({promptText}){calls.push('auto');auto(page,promptText);}})},
    document:{querySelectorAll:()=>box.none?[]:[box],getSelection:()=>({collapse(){}}),execCommand:(_,__,text)=>{if('value' in box)box.value+=text;else box.textContent+=text;}}};
  const ctx={content:page,addMessageListener:(_,fn)=>{heard=fn;},removeMessageListener(){},sendAsyncMessage:(_,data)=>out.push(data)};
  vm.createContext(ctx);vm.runInContext(`(${source})()`,ctx);await heard({data:{key:'k',way,question:'what is it?'}});
  return [out[0],box.value??box.textContent,calls];
};
const sends=page=>{page._autosent=true;},finds=()=>{},throws=()=>{throw new Error('gone');},takes=box=>{box.value=box.textContent='';};
(async()=>process.stdout.write(JSON.stringify({
  look:await put({textContent:''},'look',sends),none:await put({none:true,textContent:''},'look',sends),
  sent:await put({textContent:''},'send',sends),notFound:await put({textContent:''},'send',finds),broken:await put({textContent:''},'send',throws),
  entered:await put({textContent:''},'send',finds,takes),plain:await put({value:''},'send',sends,takes),
  left:await put({textContent:''},'type',sends),draft:await put({value:'my own words'},'send',sends)
})))();
'''


class TestWebAssistants(Case):
    """The Smart Window's agent: MiOS AI, or an assistant on the web that the browser knows, with the person's login there."""

    def run_node(self, source, builtin_models="false"):
        self.assertOk(self.root.render("portal-autoconfig"))
        proc = subprocess.run(["node", "-e", source, self.root.p(f"{TREE}/install/mios-autoconfig.cfg"), builtin_models],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def menu(self):
        return self.run_node(WEB_NODE)

    def test_mios_ai_comes_first_and_the_browsers_assistants_have_their_names_and_icons(self):
        out = self.menu()
        self.assertEqual(out["rows"], [["MiOS AI", "chrome://global/skin/icons/highlights.svg", True],
                                       ["Open WebUI", "http://localhost:8200/static/favicon.png", False],
                                       ["Big Alpha", "chrome://icons/Big Alpha", False], ["Zeta", "chrome://icons/Zeta", False]])
        self.assertEqual(out["titles"], ["On this computer", "On the web"])

    def test_the_whole_menu_is_in_view_in_a_low_panel(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        sheet = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        height = re.search(r"\.mios-assistants \.model-item \{ height: clamp\((\d+)px, \(100vh - (\d+)px\) / 7,", sheet)
        self.assertTrue(height)
        least, rest = map(int, height.groups())
        # Measured: the chat bar under the menu takes 87 px, and what is in the menu besides its seven rows 88 px.
        for room in (354, 395):
            self.assertLessEqual(7 * max(least, (room - rest) / 7) + 87 + 88, room)

    def test_choosing_one_shows_its_page_at_once_and_its_name_in_the_bar(self):
        self.assertEqual(self.menu()["chosen"], [[["https://zeta.example/new", None]], True, "Zeta", "https://zeta.example/new"])

    def test_the_page_has_the_panel_under_a_row_with_the_way_back_its_name_and_the_open_page(self):
        out = self.menu()
        self.assertEqual(out["header_row"], ["Back to MiOS AI", "chrome://icons/Zeta", "Zeta",
                                             "Summarize the open page with Zeta", "Keep this panel open"])
        self.assertEqual(out["backButton"], [None, "", True])

    def test_a_question_goes_into_the_text_box_and_the_window_says_once_that_it_leaves(self):
        out = self.menu()
        loaded, told, note = out["first"]
        self.assertEqual((loaded, told), ([], [["zeta.example", "send", "one"]]))
        self.assertIn("This leaves your computer for Zeta: questions, chosen text and page addresses.", note)
        self.assertEqual(out["second"][2], "")

    def test_the_note_goes_away_with_the_first_answer(self):
        self.assertEqual(self.menu()["answered"], "")

    def test_the_browsers_own_models_answer_in_the_chat_after_the_sign_in(self):
        out = self.run_node(WEB_NODE, "true")
        self.assertEqual([row[0] for row in out["rows"]], ["MiOS AI", "Gemini 3", "Qwen 3", "Open WebUI", "Big Alpha", "Zeta"])
        self.assertEqual(out["titles"], ["In this chat, through Mozilla", "On this computer", "On the web"])
        # Who does not sign in stays with MiOS AI, which keeps its chat to itself.
        self.assertEqual(out["refused"], [None, "", 1])
        self.assertEqual(out["signedIn"], ["1", "1", 2])
        self.assertEqual(out["heard"], ["one", "new chat", "two"])
        self.assertEqual(out["tick"], ["Gemini 3"])
        self.assertEqual(out["back"], [None, "", 2])
        # What MiOS AI has learned is for MiOS AI.
        self.assertEqual(out["own"], [None, "", ["own"]])
        self.assertEqual(out["gone"], [None, "", ["three"], []])

    def test_a_second_question_goes_on_in_the_same_page_with_the_chosen_public_pages(self):
        loaded, told, _ = self.menu()["second"]
        self.assertEqual((loaded, told), ([], [["zeta.example", "send",
            "two\n\n<pageUrl>https://page.example/a</pageUrl>\n\n<pageUrl>https://page.example/b</pageUrl>"]]))

    def test_an_assistant_without_auto_submit_gets_it_in_its_address_once(self):
        self.assertEqual(self.menu()["header"], [[["https://alpha.example/", "X-Ask: three\r\n"]], [], "Alpha", True])

    def test_mios_ai_has_its_own_conversation_and_both_are_kept(self):
        out = self.menu()
        self.assertEqual(out["back"], [None, [True, False, False, False]])
        self.assertEqual(out["mios"], [["four", "new chat"], []])
        self.assertEqual(out["again"], [True, []])

    def test_a_question_is_never_put_into_another_site(self):
        self.assertEqual(self.menu()["elsewhere"], [[[["https://zeta.example/new", None]], [["zeta.example", "send", "five"]]]] * 2)

    def test_the_person_learns_when_a_question_waits_in_the_text_box(self):
        told, note = self.menu()["typed"]
        self.assertEqual(told, [["zeta.example", "send", "six"]])
        self.assertIn("Press Enter", note)

    def test_open_webui_of_this_computer_is_an_assistant_that_may_see_its_pages(self):
        loaded, told, note = self.menu()["local"]
        self.assertEqual(loaded, [["http://localhost:8200", None]])
        self.assertEqual(told, [["localhost", "send", "eight\n\n<pageUrl>http://localhost:8700/</pageUrl>"]])
        self.assertEqual(note, "")

    def test_the_side_panel_goes_on_with_the_page_it_had(self):
        out = self.menu()
        self.assertEqual(out["kept"], [["https://zeta.example/chat/kept1234", None]])
        self.assertEqual(out["renewed"][1], [["https://zeta.example/new", None]])

    def test_a_question_waits_for_the_sign_in(self):
        out = self.menu()
        self.assertEqual(out["renewed"], [True, [["https://zeta.example/new", None]], []])
        loaded, told, note = out["signIn"]
        self.assertEqual((loaded, told), ([], []))
        self.assertIn("Sign in here", note)
        self.assertEqual(out["signedIn"], [[], [["zeta.example", "send", "seven"]]])

    def test_ask_for_selected_text_follows_the_chosen_assistant(self):
        self.assertEqual(self.menu()["selected"], [True, [["zeta.example", "send", "What is this"]], []])

    def test_mios_ai_summarizes_the_pages_of_this_computer(self):
        self.assertEqual(self.menu()["page"], [[["zeta.example", "send", "Summarize https://page.example/a"]], ["Summarize "], ""])

    def test_an_old_chat_with_mios_ai_is_shown_by_mios_ai(self):
        self.assertEqual(self.menu()["old"], [None, ""])

    def test_only_the_assistant_in_view_may_ask_for_the_microphone(self):
        self.assertEqual(self.menu()["asks"], [True, False])

    def test_model_settings_are_the_mios_settings(self):
        self.assertEqual(self.menu()["settings"], [[f"http://localhost:{self.root.ssot()['ports']['agent_pipe']}/configure", "tab"]])

    def test_the_settings_can_turn_them_off(self):
        self.root.edit("usr/share/mios/mios.toml", "web_assistants     = true", "web_assistants     = false")
        out = self.menu()
        self.assertEqual(([row[0] for row in out["rows"]], out["titles"]), (["MiOS AI"], []))

    def test_in_the_page_the_question_is_sent_or_left_in_the_text_box(self):
        out = self.run_node(QUESTION_NODE)
        self.assertEqual((out["look"][0], out["none"][0]), (True, False))
        self.assertEqual(out["sent"], ["sent", "", ["auto"]])
        for case in ("notFound", "broken"):
            self.assertEqual(out[case], ["typed", "what is it?", ["auto", "focus", "Enter"]])
        self.assertEqual(out["entered"], ["sent", "", ["auto", "focus", "Enter"]])
        self.assertEqual(out["plain"], ["sent", "", ["focus", "Enter"]])
        self.assertEqual(out["left"], ["typed", "what is it?", ["focus"]])

    def test_in_the_page_the_persons_own_words_are_never_sent_or_lost(self):
        self.assertEqual(self.run_node(QUESTION_NODE)["draft"], ["typed", "my own words\nwhat is it?", ["focus"]])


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
                               '"browser.smartwindow.searchQuery.endpointURL": { "Value": "", "Status": "locked" }',
                               f'"browser.smartwindow.searchQuery.endpointURL": {{ "Value": "{bad_host}", "Status": "locked" }}')
                self.assertFails(self.root.gate(), needle)
                self.root.edit(f"{TREE}/install/distribution/policies.json",
                               f'"browser.smartwindow.searchQuery.endpointURL": {{ "Value": "{bad_host}", "Status": "locked" }}',
                               '"browser.smartwindow.searchQuery.endpointURL": { "Value": "", "Status": "locked" }')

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
