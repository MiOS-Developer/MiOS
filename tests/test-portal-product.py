#!/usr/bin/env python3
# AI-hint: Hermetic positive and negative controls for the MiOS-Portal SSOT spec (mp-01..03): the [desktop.portal.gecko] table renders every src/mios-portal product file through [dotfiles.registry.portal-*]; the portal-product gate rejects a pinned version, a literal colour or port, an unregistered file, a missing Gecko linkage exception and a phase header that disagrees with [build.phases]; the stager fills @BUILD sentinels only in the build copy.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-portal-tree, tools/drift-checks.py, automation/67-bake-portal.sh
# AI-functions: Root, merged_mozconfig_options, TestRender, TestMozconfigLanes, TestWindowsBackdrop, TestSidePanels, TestPanelPlaces, TestTerminalStrip, TestFillMode, TestPanelResize, TestPortalGlass, TestPortalPage, TestChatAnswers, TestBrowserFeatures, TestBuiltInModels, TestWebAssistants, TestZenPortal, TestGate, TestStage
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
    "usr/share/mios/reference/alias-derivation.tsv",
    "usr/lib/mios/portal/mios-autoconfig.cfg",
    "usr/lib/mios/portal/distribution/policies.json",
    "usr/lib/mios/portal/browser/defaults/preferences/mios-portal.js",
    "tools/drift-checks.py",
    "automation/67-bake-portal.sh",
    "usr/bin/mios-portal",
]
SURFACES = ["portal-surfer", "portal-mozconfig-common", "portal-mozconfig-linux", "portal-mozconfig-windows",
            "portal-lane-artifact",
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
const win={document:{querySelector(){return sm;}},openTrustedLinkIn(){},_miosPanels:JSON.parse(process.argv[1]),
  _miosLayout:{toggle(name){toggles.push('panel:'+name);},fill(){toggles.push('fill');}},
  SidebarController:{sidebars:new Map([['viewGenaiChatSidebar',{}]]),async toggle(view){toggles.push(view);}}};
const ctx={miosHomeUrl:'home',miosConfigUrl:'configure',miosFillKey:'Ctrl+Alt+F',win,miosChatOff(){return false;},syncSidebarShadow(){},syncTabstripHeight(){},
  Services:{prefs:{getStringPref(){return 'aichat,history,bookmarks';}}},Cu:{reportError(error){errors.push(String(error));}}};
vm.createContext(ctx);vm.runInContext(apps,ctx);
for(const part of source.match(/^function [A-Za-z]*(Launcher|SidebarFooter)[A-Za-z]*\([^\n]*\n[\s\S]*?^}/mg))vm.runInContext(part,ctx);
vm.runInContext('hydrateSidebarFooter(win)',ctx);
const buttons=sm.getLauncherActions().map(a=>a.miosSidebar||a.view);
(async()=>{for(const view of ['mios-app-ai-chat','mios-app-terminal','mios-app-fill'])await sm.showView(view);
  process.stdout.write(JSON.stringify({buttons,toggles,errors}));})();
'''


class TestSidebarButtons(unittest.TestCase):
    def footer(self, panels):
        with open(os.path.join(REPO,'usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl')) as template:
            proc=subprocess.run(['node','-e',SIDEBAR_FOOTER_NODE,json.dumps(panels)],stdin=template,
                                capture_output=True,text=True,check=True,timeout=15)
        return json.loads(proc.stdout)

    def test_the_left_panel_shows_portal_ai_chat_settings_terminal_and_fill(self):
        result=self.footer({'term':{}})
        self.assertEqual(sorted(result['buttons']),['mios-app-fill','mios-app-portal','mios-app-settings','mios-app-terminal',
                                                    'viewGenaiChatSidebar'])
        self.assertEqual(result['toggles'],['viewGenaiChatSidebar','panel:term','fill'])
        self.assertEqual(result['errors'],[])

    def test_negative_no_terminal_button_where_the_window_has_no_terminal_panel(self):
        result=self.footer({})
        self.assertNotIn('mios-app-terminal',result['buttons'])
        self.assertIn('mios-app-fill',result['buttons'])


class Root:
    """A minimal copy of the repo: SSOT, renderer, stager, gate, portal templates and product tree."""

    def __init__(self):
        self.path = tempfile.mkdtemp(prefix="mios-portal-test-")
        for rel in NEEDED:
            dst = os.path.join(self.path, rel)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            if os.path.islink(os.path.join(REPO, rel)):   # a tool compiled into miosd
                with open(dst, "w", encoding="utf-8") as fh:
                    fh.write(f'#!/bin/sh\nexec "{REPO}/tools/lib/miosd.sh" "${{0##*/}}" "$@"\n')
                os.chmod(dst, 0o755)
            else:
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
        python = [sys.executable, "-I"] if argv[0].endswith(".py") else []
        proc = subprocess.run([*python, *argv], capture_output=True, text=True, env=self.env(),
                              cwd=self.path, timeout=120)
        if proc.returncode == 127:
            raise unittest.SkipTest(proc.stderr.strip())
        return proc

    def render(self, *names):
        return self.run(self.p("usr/libexec/mios/mios-dotfiles-render"), "render", *(names or SURFACES))

    def check(self):
        return self.run(self.p("usr/libexec/mios/mios-dotfiles-render"), "check", *SURFACES)

    def gate(self):
        return self.run(self.p("tools/drift-checks.py"), "portal-product")

    def ssot(self):
        with open(self.p("usr/share/mios/mios.toml"), "rb") as fh:
            return tomllib.load(fh)


def merged_mozconfig_options(tree, os_name, lane):
    """The ac_add_options Surfer's merged mozconfig (common + configs/<os>/mozconfig + the lane file, Surfer's
    ${binName}-style keys left as they are) hands configure, by sourcing it in sh with a recording ac_add_options:
    (returncode, [options], stderr)."""
    parts = [os.path.join(tree, "configs", "common", "mozconfig"), os.path.join(tree, "configs", os_name, "mozconfig"),
             os.path.join(tree, "configs", "lanes", f"{lane}.mozconfig")]
    merged = "\n\n".join(open(p, encoding="utf-8").read() for p in parts)
    script = ('ac_add_options() { for o; do printf "%s\\n" "$o"; done; }\nmk_add_options() { :; }\n' + merged)
    proc = subprocess.run(["sh", "-c", script], capture_output=True, text=True, timeout=30)
    return proc.returncode, proc.stdout.split(), proc.stderr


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
        for side in ("left", "right", "bottom"):
            self.assertRegex(sheet, r"\.mios-ground\.%s:not\(\.around\)[^{]*\{\s*clip-path: inset\(.* round" % side)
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
                                   ("\nmonitor_share = 0.2360679774997897", "0.22", "tabsShare: 0.22,"),
                                   ("\naspect = 1.414", "1.5", "paperAspect: 1.5,"),
                                   ("\nbevel_strength = 0.12", "0.13", 'layer("light", 0.13 *'),
                                   ("\nbevel_shadow = 0.12", "0.14", 'layer("shade", 0.14,'),
                                   ("\nfocused_pct        = 22", "29", "--mios-fill: color-mix(in srgb, {bg} 29%"),
                                   ("\nmaximized_pct      = 22", "31", "--mios-fill: color-mix(in srgb, {bg} 31%"),
                                   ("\nfullscreen_pct     = 22", "33", "--mios-fill: color-mix(in srgb, {bg} 33%"),
                                   ("\nbevel_angle = 0.0", "45.0", 'gradientTransform="rotate(45.0 0.5 0.5)"'),
                                   ("\nblur_strength = 0.25", "0.5", "const blur = `calc(${{4 * 0.5 *"),
                                   ("\nblur_iterations = 2", "3", "Math.sqrt(3)}} * var(--mios-device-px, 1px))`"),
                                   ("panel_resizable      = true", "false", "resizable: false,")):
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
for(const start of ['const miosPanelOptions = ','function miosPanelPlaces(','function miosEdgeDistance(','function miosKeyMatches('])
  vm.runInContext(text.slice(text.indexOf('\n'+start)).match(/^[\s\S]*?\n\};?\n/)[0].replace('const ','var '),ctx);
const none={shown:false,pinned:false};
process.stdout.write(JSON.stringify(input.cases.map(([w,h,tabs,chat,term,fill])=>
  w==='key'?ctx.miosKeyMatches(h,tabs):
  typeof w==='object'?ctx.miosEdgeDistance(w,...h,1000,600):
  ctx.miosPanelPlaces(ctx.miosPanelOptions,w,h,tabs||none,chat||none,term||undefined,Boolean(fill)))));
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

    def test_the_terminal_has_the_bottom_edge_and_a_lower_pane_of_chat_then_only_its_side(self):
        term = {"side": "bottom", "edge": "bottom", "reach": "bottom"}
        chat = {"side": "right", "edge": "bottom", "reach": "right"}
        self.assertEqual(self.places([term, [500, 590]], [term, [5, 300]], [chat, [500, 590]], [chat, [980, 590]]),
                         [10, 300, 500, 20])

    def test_the_terminal_answers_only_along_its_own_span_of_the_bottom_edge(self):
        # Pinned tabs and chat stand at the corners: the bottom of their columns is theirs, not the terminal's.
        term = {"side": "bottom", "edge": "bottom", "reach": "bottom", "span": [300, 700]}
        self.assertEqual(self.places([term, [500, 590]], [term, [200, 590]], [term, [800, 595]], [term, [300, 595]]),
                         [10, None, None, 5])


class TestTerminalStrip(Case):
    """The terminal along the bottom edge ([desktop.portal.gecko.layout].term_*): the Portal layout of the reference shot."""

    places = TestPanelPlaces.places

    def edges(self, box):
        return box["left"], box["left"] + box["width"], box["top"], box["top"] + box["height"]

    def test_pinned_it_lies_under_the_page_between_the_pinned_tab_and_chat_panels(self):
        place, = self.places([1920, 964, PINNED, PINNED, PINNED])
        tabs, chat, term = place["tabs"], place["chat"], place["term"]
        self.assertFalse(place["below"])
        self.assertTrue(term["beside"])
        # Tabs and chat keep the whole height; the terminal fills the page's column from the bottom edge up.
        self.assertEqual((tabs["height"], chat["height"]), (964, 964))
        self.assertEqual((term["left"], term["left"] + term["width"]), (tabs["width"], 1920 - chat["width"]))
        self.assertAlmostEqual(term["top"] + term["height"], 964)
        self.assertEqual(round(term["height"]), round(0.382 * 964))

    def test_negative_unpinned_it_floats_over_the_page_and_leaves_the_pinned_panels_as_they_are(self):
        pinned, floating, hidden = self.places([1920, 964, PINNED, PINNED, PINNED], [1920, 964, PINNED, PINNED, OPEN],
                                               [1920, 964, PINNED, PINNED, None])
        term = floating["term"]
        self.assertFalse(term["beside"])
        self.assertEqual(term["out"], 8)
        left, right, _top, bottom = self.edges(term)
        self.assertEqual((left, right), (floating["tabs"]["width"] + 8, 1920 - floating["chat"]["width"] - 8))
        self.assertAlmostEqual(bottom, 964 - 8)
        self.assertEqual([p["tabs"] for p in (pinned, floating, hidden)], 3 * [pinned["tabs"]])
        self.assertEqual([p["chat"] for p in (pinned, floating, hidden)], 3 * [pinned["chat"]])

    def test_floating_side_panels_keep_above_a_shown_terminal(self):
        shown, gone = self.places([1920, 964, OPEN, OPEN, PINNED], [1920, 964, OPEN, OPEN, None])
        for name in ("tabs", "chat"):
            with self.subTest(name=name):
                self.assertLessEqual(shown[name]["top"] + shown[name]["height"], shown["term"]["top"] - 8)
                # Without the terminal they are as high as before it existed.
                self.assertEqual(round(gone[name]["height"]), 596)

    def test_a_narrow_window_stacks_the_chat_above_the_terminal(self):
        for width, height in ((768, 1024), (960, 964)):
            with self.subTest(width=width):
                pinned, floating = self.places([width, height, PINNED, PINNED, PINNED], [width, height, None, OPEN, OPEN])
                tabs, chat, term = pinned["tabs"], pinned["chat"], pinned["term"]
                self.assertTrue(pinned["below"])
                self.assertEqual((term["beside"], chat["beside"]), (True, True))
                # Edge to edge, from the bottom: the terminal, the chat above it, the tabs above both.
                self.assertEqual((term["left"], term["width"], chat["width"]), (0, width, width))
                self.assertAlmostEqual(term["top"] + term["height"], height)
                self.assertAlmostEqual(chat["top"] + chat["height"], term["top"])
                self.assertAlmostEqual(tabs["height"], chat["top"])
                self.assertGreaterEqual(chat["top"], 224)
                # Floating, they keep the same order, a gap apart.
                self.assertAlmostEqual(floating["chat"]["top"] + floating["chat"]["height"], floating["term"]["top"] - 8)
                self.assertAlmostEqual(floating["term"]["top"] + floating["term"]["height"], height - 8)

    def test_negative_in_a_low_window_floating_side_panels_lie_over_the_terminal_instead_of_shrinking(self):
        low, gone = self.places([800, 300, OPEN, OPEN, PINNED], [800, 300, OPEN, OPEN, None])
        self.assertFalse(low["term"]["beside"])
        for name in ("tabs", "chat"):
            with self.subTest(name=name):
                self.assertEqual(low[name], gone[name])
                self.assertGreaterEqual(low[name]["height"], 224)

    def test_negative_a_pinned_terminal_floats_where_it_would_leave_no_page(self):
        phone, = self.places([412, 900, PINNED, PINNED, PINNED])
        tabs, chat, term = phone["tabs"], phone["chat"], phone["term"]
        # The pinned chat keeps the bottom edge; the terminal floats above it, beside the pinned tabs.
        self.assertEqual((chat["beside"], term["beside"]), (True, False))
        self.assertAlmostEqual(chat["top"] + chat["height"], 900)
        self.assertAlmostEqual(term["top"] + term["height"], chat["top"] - 8)
        self.assertEqual(term["left"], tabs["width"] + 8)
        roomy, = self.places([412, 1400, PINNED, PINNED, PINNED])
        self.assertTrue(roomy["term"]["beside"])

    def test_a_pinned_chat_never_moves_for_a_terminal_that_comes_and_goes(self):
        size = [768, 1024, PINNED, PINNED]
        alone, by = self.places([*size, None], [*size, OPEN])
        self.assertEqual(alone["chat"], by["chat"])
        self.assertAlmostEqual(by["term"]["top"] + by["term"]["height"], by["chat"]["top"] - 8)

    def test_the_terminal_takes_its_size_from_the_ssot(self):
        for key, new, rendered in (("term_share           = 0.382", "0.4", "termShare: 0.4,"),
                                   ("term_min_height_px   = 160", "171", "termMinPx: 171,")):
            with self.subTest(key=key):
                self.root.edit("usr/share/mios/mios.toml", key, key[:key.rindex(" ") + 1] + new)
                self.assertOk(self.root.render("portal-autoconfig"))
                self.assertIn(rendered, self.root.read(f"{TREE}/install/mios-autoconfig.cfg"))
        place, = self.places([1000, 600, None, None, PINNED])
        self.assertEqual(place["term"]["height"], 240)
        low, = self.places([1000, 400, None, None, PINNED])
        self.assertEqual(low["term"]["height"], 171)

    def test_the_terminal_shows_the_portals_page_of_the_web_terminal_the_ssot_names(self):
        d = self.root.ssot()
        key = d["desktop"]["portal"]["gecko"]["layout"]["term_port_key"]
        self.assertIn(key, d["ports"])
        node = ("const vm=require('vm'),fs=require('fs');const t=fs.readFileSync(process.argv[1],'utf8');"
                "const c={};vm.createContext(c);for(const s of ['const miosHomeUrl','const miosTry','const miosTermKey','const miosTermPort','const miosTermEnabled','const miosTermUrl'])"
                "vm.runInContext(t.slice(t.indexOf('\\n'+s)+1).split('\\n')[0].replace('const ','var '),c);"
                "process.stdout.write(JSON.stringify([c.miosTermEnabled,c.miosTermUrl]));")
        def rendered():
            self.assertOk(self.root.render("portal-autoconfig"))
            proc = subprocess.run(["node", "-e", node, self.root.p(f"{TREE}/install/mios-autoconfig.cfg")],
                                  capture_output=True, text=True, timeout=15)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            return json.loads(proc.stdout)
        self.assertEqual(rendered(), [True, f"http://localhost:{d['ports']['agent_pipe']}/portal/terminal/{d['ports'][key]}"])
        self.root.edit("usr/share/mios/mios.toml", 'term_port_key        = "ttyd_bash"', 'term_port_key        = "ttyd_powershell"')
        self.assertEqual(rendered()[1], f"http://localhost:{d['ports']['agent_pipe']}/portal/terminal/{d['ports']['ttyd_powershell']}")
        # A key that names no port, or the switch, turns the panel off instead of loading a wrong page.
        self.root.edit("usr/share/mios/mios.toml", 'term_port_key        = "ttyd_powershell"', 'term_port_key        = "no_such_port"')
        self.assertFalse(rendered()[0])
        self.root.edit("usr/share/mios/mios.toml", 'term_port_key        = "no_such_port"', 'term_port_key        = "ttyd_bash"')
        self.root.edit("usr/share/mios/mios.toml", "term_enabled         = true", "term_enabled         = false")
        self.assertFalse(rendered()[0])

    def test_the_terminal_is_styled_and_placed_like_the_other_panels(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        sheet = auto[auto.index("\nfunction miosPanelSheet("):auto.index("\nfunction ensureMiOSChatProvider(")]
        for rule in ('[mios-side="bottom"] { inset: var(--mios-bottom-inset) !important; translate: var(--mios-bottom-away)',
                     ".mios-ground.bottom { inset: var(--mios-bottom-ground)", ':root[mios-bottom] [mios-side="bottom"]',
                     '#mios-term-box > browser {',
                     # A page in DOM fullscreen (the KVM stream's own button) has the whole screen: no panel, no ground.
                     ':root[inDOMFullscreen] :is([mios-side], .mios-ground)'):
            self.assertIn(rule, sheet)
        term = auto[auto.index("\nfunction miosTermPanel("):]
        term = term[:term.index("\n}\n")]
        # Its own row with the pin, a remote page that is loaded only when the panel is first shown, Escape for the shell.
        self.assertIn('add("term", "mios-term-box", "bottom");', term)
        self.assertIn("miosPinButton(doc, panel)", term)
        self.assertIn('remote: "true"', term)
        self.assertIn("panel.opening = () => {", term)
        self.assertIn("panel.listed = () => true;", term)
        self.assertNotIn('"browsers"', term)


FILL_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const ctx={timers:{setTimeout(){return 1;},clearTimeout(){}},options:{revealDelay:100,hideDelay:600}};
vm.createContext(ctx);
for(const name of ['miosPanelState','miosFillPins'])vm.runInContext(text.match(new RegExp('^function '+name+'\\([^\\n]*\\n[\\s\\S]*?^}','m'))[0],ctx);
vm.runInContext('this.panels={tabs:miosPanelState(options,timers,()=>{}),chat:miosPanelState(options,timers,()=>{}),term:miosPanelState(options,timers,()=>{})}',ctx);
const state=()=>Object.fromEntries(Object.entries(ctx.panels).map(([n,p])=>[n,[p.shown,p.pinned]]));
const out=[];
for(const [what,...args] of input.steps){
  if(what==='fill')ctx.miosFillPins(Object.values(ctx.panels),args[0]);
  else ctx.panels[args[0]][what](...args.slice(1));
  out.push(state());
}
process.stdout.write(JSON.stringify(out));
'''


class TestFillMode(Case):
    """Fill mode: the page fills the window and every panel floats over it; pins are put aside and given back."""

    places = TestPanelPlaces.places

    def fill(self, *steps):
        payload = {"path": os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"), "steps": steps}
        proc = subprocess.run(["node", "-e", FILL_NODE], input=json.dumps(payload), capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_every_panel_floats_over_the_page_and_the_page_keeps_the_whole_window(self):
        for size in ((1920, 964), (768, 1024), (412, 900)):
            with self.subTest(size=size):
                filled, normal = self.places([*size, PINNED, PINNED, PINNED, True], [*size, PINNED, PINNED, PINNED, False])
                self.assertTrue(filled["fill"])
                # Nothing beside the page: draw() then leaves it no inset at all.
                self.assertEqual([filled[n]["beside"] for n in ("tabs", "chat", "term")], [False, False, False])
                self.assertEqual([filled[n]["out"] for n in ("tabs", "chat", "term")], [8, 8, 8])
                # The same window without fill mode has pinned panels beside the page.
                self.assertTrue(any(normal[n]["beside"] for n in ("tabs", "chat", "term")))

    def test_the_page_inset_is_made_only_of_panels_beside_it(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        draw = auto[auto.index("    const draw = () => {"):auto.index("    const add = (name, id, side) => {")]
        self.assertIn("const page = { top: 0, right: 0, bottom: 0, left: 0 };", draw)
        self.assertEqual(draw.count("page[panel.edge] ="), 1)
        self.assertLess(draw.index("if (beside) {"), draw.index("page[panel.edge] ="))
        self.assertIn('root.hasAttribute("mios-fill")', auto[auto.index("    const places = (more = {}) => {"):auto.index("    const draw = () => {")])

    def test_pins_are_put_aside_and_given_back(self):
        out = self.fill(["show", "tabs"], ["pin", "tabs", True], ["show", "term"], ["pin", "term", True], ["show", "chat"],
                        ["fill", True], ["fill", False])
        self.assertEqual(out[4], {"tabs": [True, True], "chat": [True, False], "term": [True, True]})
        # In fill mode the pinned panels go, so the page is seen whole; one that was only shown stays until it hides itself.
        self.assertEqual(out[5], {"tabs": [False, False], "chat": [True, False], "term": [False, False]})
        self.assertEqual(out[6], {"tabs": [True, True], "chat": [True, False], "term": [True, True]})

    def test_negative_a_panel_that_was_not_pinned_is_not_brought_back_and_a_pin_made_in_fill_mode_stays(self):
        out = self.fill(["fill", True], ["show", "chat"], ["pin", "chat", True], ["fill", False])
        self.assertEqual(out[-1], {"tabs": [False, False], "chat": [True, True], "term": [False, False]})
        again = self.fill(["show", "tabs"], ["pin", "tabs", True], ["fill", True], ["hide", "tabs"], ["fill", False], ["fill", True],
                          ["fill", False])
        # Given back once, then put aside and given back again.
        self.assertEqual([again[4]["tabs"], again[5]["tabs"], again[6]["tabs"]], [[True, True], [False, False], [True, True]])

    def test_the_fill_key_is_the_ssot_key_and_nothing_near_it(self):
        ev = lambda key, code, ctrl=True, alt=True, shift=False, meta=False: {
            "key": key, "code": code, "ctrlKey": ctrl, "altKey": alt, "shiftKey": shift, "metaKey": meta}
        hits = self.places(["key", "Ctrl+Alt+F", ev("f", "KeyF")], ["key", "Ctrl+Alt+F", ev("F", "KeyF")],
                           ["key", "Ctrl+Alt+F", ev("\u0192", "KeyF")], ["key", "Accel+Alt+F", ev("f", "KeyF")],
                           ["key", "Ctrl+Alt+F", ev("f", "KeyF", alt=False)], ["key", "Ctrl+Alt+F", ev("f", "KeyF", shift=True)],
                           ["key", "Ctrl+Alt+F", ev("g", "KeyG")], ["key", "Ctrl+Alt+F", ev("f", "KeyF", meta=True)])
        self.assertEqual(hits, [True, True, True, True, False, False, False, False])

    def test_fill_mode_starts_as_the_ssot_says_and_is_remembered(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        self.assertIn("const miosFillDefault = false;", auto)
        self.assertIn('const miosFillKey = "Ctrl+Alt+F";', auto)
        self.assertIn('Services.prefs.getBoolPref("mios.portal.fill", miosFillDefault)', auto)
        self.assertIn('Services.prefs.setBoolPref("mios.portal.fill", on);', auto)
        self.root.edit("usr/share/mios/mios.toml", "fill_mode_default    = false", "fill_mode_default    = true")
        self.root.edit("usr/share/mios/mios.toml", 'fill_key             = "Ctrl+Alt+F"', 'fill_key             = "Ctrl+Alt+M"')
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        self.assertIn("const miosFillDefault = true;", auto)
        self.assertIn('const miosFillKey = "Ctrl+Alt+M";', auto)


RESIZE_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const ctx={};
vm.createContext(ctx);
vm.runInContext(text.slice(text.indexOf('\nconst miosPanelOptions = ')).match(/^[\s\S]*?\n\};\n/)[0].replace('const ','var '),ctx);
for(const name of ['miosPanelPlaces','miosPanelSize'])
  vm.runInContext(text.match(new RegExp('^function '+name+'\\([^\\n]*\\n[\\s\\S]*?^}','m'))[0],ctx);
const none={shown:false,pinned:false};
process.stdout.write(JSON.stringify(input.cases.map(([what,...args])=>{
  if(what==='size')return ctx.miosPanelSize(ctx.miosPanelOptions,...args);
  const [more,w,h,tabs,chat,term,fill]=args;
  return ctx.miosPanelPlaces({...ctx.miosPanelOptions,...more},w,h,tabs||none,chat||none,term||undefined,Boolean(fill));
})));
'''

# One window of the browser, made of the few parts hydrateMainWindowChrome() touches: its panels, their edges and the prefs.
WINDOW_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const made=[];
let clock=0;
class El {
  constructor(doc,tag,id){Object.assign(this,{ownerDocument:doc,localName:tag,id:id||'',attrs:new Map(),children:[],heard:{},
    style:{setProperty(k,v){this[k]=v;}}});made.push(this);}
  setAttribute(k,v){this.attrs.set(k,String(v));} getAttribute(k){return this.attrs.has(k)?this.attrs.get(k):null;}
  hasAttribute(k){return this.attrs.has(k);} removeAttribute(k){this.attrs.delete(k);}
  toggleAttribute(k,on=!this.attrs.has(k)){if(on)this.attrs.set(k,'');else this.attrs.delete(k);return on;}
  appendChild(c){c.parentNode=this;this.children.push(c);return c;} append(...c){c.forEach(x=>this.appendChild(x));}
  addEventListener(t,f){(this.heard[t]=this.heard[t]||[]).push(f);}
  removeEventListener(t,f){this.heard[t]=(this.heard[t]||[]).filter(g=>g!==f);}
  fire(t,ev={}){for(const f of [...(this.heard[t]||[])])f({type:t,button:0,pointerId:1,preventDefault(){},stopPropagation(){},...ev});}
  contains(x){return x===this||this.children.some(c=>c.contains(x));}
  getBoundingClientRect(){return {};} setPointerCapture(){} focus(){} fixupAndLoadURIString(){}
}
const doc={activeElement:null,createElementNS:(ns,tag)=>new El(doc,tag),createXULElement:tag=>new El(doc,tag),
  getElementById:id=>made.find(e=>e.id===id)||new El(doc,'div',id)};
doc.documentElement=new El(doc,'html');
const pinned=new Map(Object.entries(input.prefs||{})),watchers=[],pins=[];
const prefs={getIntPref:(k,d)=>pinned.has(k)?pinned.get(k):d,getBoolPref:(k,d)=>pinned.has(k)?pinned.get(k):d,
  setIntPref(k,v){if(!Number.isInteger(v))throw new Error('not an int: '+k+'='+v);pinned.set(k,v);watchers.forEach(([p,f])=>k.startsWith(p)&&f());},
  setBoolPref(k,v){pinned.set(k,v);},clearUserPref(k){pinned.delete(k);watchers.forEach(([p,f])=>k.startsWith(p)&&f());},
  addObserver(p,f){watchers.push([p,f]);},removeObserver(){}};
const win=new El(doc,'window');
Object.assign(win,{document:doc,SidebarController:{inSingleTabWindow:false},innerWidth:input.size[0],innerHeight:input.size[1],
  desktopToDeviceScale:1,devicePixelRatio:1,performance:{now:()=>clock+=1000},setTimeout:()=>1,clearTimeout(){},
  windowUtils:{loadSheetUsingURIString(){},USER_SHEET:2},gBrowser:{selectedBrowser:{focus(){}}}});
const errors=[];
const ctx={win,Services:{prefs,scriptSecurityManager:{createNullPrincipal:()=>({})}},Cu:{reportError:e=>errors.push(String(e))},encodeURIComponent,miosTermEnabled:true,
  miosTermUrl:'http://localhost/term',miosFillDefault:false,miosFillKey:'Ctrl+Alt+F',miosPanelSheet:()=>'',
  miosPageBeyond:()=>()=>{},watchMiOSPanels(){},hydrateChatSidebar(){},miosZenWindow:()=>false};
vm.createContext(ctx);
const part=re=>text.match(re)[0].replace(/^const /,'var ');
vm.runInContext(part(/^const miosPanelOptions = [\s\S]*?\n\};\n/m),ctx);
vm.runInContext(part(/^const miosPixel = .*\n/m),ctx);
vm.runInContext(part(/^const miosAdd = [\s\S]*?;\n/m),ctx);
// The Windows frame (TestWindowsFrame) is not what this window is about.
ctx.miosWindowsWindowChrome=()=>{};
for(const name of ['miosPanelState','miosPanelPlaces','miosPanelSize','miosFillPins','miosKeyMatches','miosPinButton',
  'hydrateMainWindowChrome','miosTermPanel'])
  vm.runInContext(text.match(new RegExp('^function '+name+'\\([^\\n]*\\n[\\s\\S]*?^}','m'))[0],ctx);
ctx.hydrateMainWindowChrome(win);
const root=doc.documentElement,panels=win._miosPanels;
const box=name=>{const side=panels[name].side;const inset=root.style['--mios-'+side+'-inset'];
  return inset?inset.split(' ').map(v=>Math.round(parseFloat(v))):null;};
const out=[];
for(const [what,...args] of input.steps){
  if(what==='show'){panels[args[0]].show();}
  else if(what==='pin'){panels[args[0]].show();panels[args[0]].pin(true);}
  else if(what==='down')panels[args[0]].grip.fire('pointerdown',{clientX:args[1],clientY:args[2]});
  else if(what==='move')win.fire('pointermove',{clientX:args[0],clientY:args[1]});
  else if(what==='up')win.fire('pointerup');
  else if(what==='dblclick')panels[args[0]].grip.fire('dblclick');
  else if(what==='other')prefs.setIntPref('mios.portal.size.'+args[0],args[1]);
  out.push({what,page:root.style['--mios-page-inset'].split(' ').map(v=>Math.round(parseFloat(v))),dragging:root.getAttribute('mios-dragging'),
    resizing:root.hasAttribute('mios-resizing'),
    edges:Object.fromEntries(Object.entries(panels).map(([n,p])=>[n,p.grip?p.grip.getAttribute('edge'):null])),
    boxes:Object.fromEntries(Object.keys(panels).map(n=>[n,box(n)])),
    prefs:Object.fromEntries([...pinned].filter(([k])=>k.startsWith('mios.portal.size.')))});
}
process.stdout.write(JSON.stringify({out,errors}));
'''


class TestPanelResize(Case):
    """Every panel is resized by dragging its inner edge ([desktop.portal.gecko.layout].panel_resizable)."""

    def run_node(self, script, payload):
        self.assertOk(self.root.render("portal-autoconfig"))
        payload = {"path": self.root.p(f"{TREE}/install/mios-autoconfig.cfg"), **payload}
        proc = subprocess.run(["node", "-e", script], input=json.dumps(payload), capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def cases(self, *cases):
        return self.run_node(RESIZE_NODE, {"cases": cases})

    def window(self, size, *steps, prefs=None):
        result = self.run_node(WINDOW_NODE, {"size": size, "steps": steps, "prefs": prefs or {}})
        self.assertEqual(result["errors"], [])
        return result["out"]

    LAYOUTS = [[w, h, tabs, chat, term, fill] for (w, h) in ((1920, 964), (960, 964), (768, 1024), (412, 900), (950, 685), (563, 296))
               for tabs, chat, term in ((OPEN, OPEN, OPEN), (PINNED, PINNED, PINNED), (PINNED, OPEN, None), (None, PINNED, PINNED))
               for fill in (False, True)]

    def test_without_a_size_of_its_own_every_layout_is_the_golden_split(self):
        nulls = {"sizes": {"tabs": None, "chat": None, "below": None, "term": None}}
        golden, unsized, off = (self.cases(*[["places", more, *case] for case in self.LAYOUTS])
                                for more in ({}, nulls, {"resizable": False, "sizes": {"tabs": 333, "chat": 444, "below": 300, "term": 250}}))
        self.assertEqual(unsized, golden)
        # Turned off in the SSOT, a size kept in the prefs changes nothing.
        self.assertEqual(off, golden)

    def test_negative_a_size_of_its_own_changes_only_that_panel(self):
        golden, sized = self.cases(["places", {}, 1920, 964, PINNED, PINNED, PINNED],
                                   ["places", {"sizes": {"tabs": 333}}, 1920, 964, PINNED, PINNED, PINNED])
        self.assertEqual((round(golden["tabs"]["width"]), sized["tabs"]["width"]), (260, 333))
        self.assertEqual(sized["chat"], golden["chat"])
        # The terminal lies between the pinned panels: its column starts where the tabs now end.
        self.assertEqual(sized["term"]["left"], 333)

    def test_each_panel_takes_its_size_pinned_and_floating(self):
        for state in (OPEN, PINNED):
            with self.subTest(pinned=state["pinned"]):
                wide, portrait = self.cases(["places", {"sizes": {"tabs": 333, "chat": 555, "term": 300}}, 1920, 964, state, state, state],
                                            ["places", {"sizes": {"below": 500}}, 768, 1024, None, state, None])
                self.assertEqual((wide["tabs"]["width"], wide["chat"]["width"], wide["term"]["height"]), (333, 555, 300))
                self.assertTrue(portrait["below"])
                self.assertEqual(portrait["chat"]["height"], 500)

    def test_a_size_is_kept_within_what_the_panel_and_the_page_need(self):
        small, large = self.cases(["places", {"sizes": {"tabs": 50, "chat": 50, "term": 20}}, 1920, 964, PINNED, PINNED, PINNED],
                                  ["places", {"sizes": {"tabs": 5000, "term": 5000}}, 1920, 964, PINNED, None, PINNED])
        self.assertEqual((small["tabs"]["width"], small["chat"]["width"], small["term"]["height"]), (200, 300, 160))
        # The page keeps panel_page_min_px of the width and the height of a low panel (panel_min_height_px).
        self.assertEqual((large["tabs"]["width"], large["term"]["height"]), (1920 - 400, 964 - 224))
        portrait, = self.cases(["places", {"sizes": {"below": 10}}, 768, 1024, None, PINNED, None])
        self.assertEqual(portrait["chat"]["height"], 224)

    def test_negative_a_kept_size_never_moves_a_panel_to_another_place(self):
        # Sizes kept from a larger window (the prefs are one set for every window) are drawn in a smaller one: they shrink
        # to fit, and never turn the chat into the lower pane or push the terminal out of the window.
        sized = {"sizes": {"tabs": 900, "chat": 900, "below": 400, "term": 600}}
        cases = [[1200, 800, PINNED, PINNED, None], [500, 400, None, PINNED, None], [600, 800, None, PINNED, PINNED]]
        golden = self.cases(*[["places", {}, *case] for case in cases])
        kept = self.cases(*[["places", sized, *case] for case in cases])
        for case, before, after in zip(cases, golden, kept):
            with self.subTest(window=case[:2]):
                self.assertEqual(after["below"], before["below"])
                self.assertEqual((after["tabs"]["beside"], after["chat"]["beside"]), (before["tabs"]["beside"], before["chat"]["beside"]))
                self.assertGreaterEqual(after["term"]["top"], 0)
        wide, _low, upright = kept
        # Pinned tabs leave a pinned chat its least width, and the page keeps panel_page_min_px between them.
        self.assertEqual((wide["tabs"]["width"], wide["chat"]["width"]), (1200 - 300 - 400, 300))
        # A pinned terminal under a pinned lower pane keeps to what that pane leaves, the page above them a low panel.
        self.assertEqual((round(upright["chat"]["top"]), round(upright["chat"]["top"] + upright["chat"]["height"])),
                         (224, round(upright["term"]["top"])))

    def test_a_dragged_edge_snaps_to_the_golden_split_and_to_half_the_window(self):
        size = lambda *args: self.cases(["size", *args])[0]
        # Within 2 x edge_margin_px of the golden split: none of its own, it follows the window again.
        self.assertEqual([size("tabs", s, 260, 1920) for s in (244, 276, 243, 277)], [None, None, 243, 277])
        self.assertEqual([size("term", s, 368, 964) for s in (466, 498, 465)], [482, 482, 465])
        # Never smaller than the panel may be, never so large that the page is smaller than it may be.
        self.assertEqual([size("chat", 10, 421, 1920), size("chat", 1800, 421, 1920), size("below", 0, 391, 1024)], [300, 1520, 224])
        # Beside pinned tabs the chat has only what they leave.
        self.assertEqual(size("chat", 1800, 421, 1920, 1920 - 260), 1920 - 260 - 400)
        self.assertEqual(size("chat", 777.4, 421, 1920), 777)

    def test_dragging_the_inner_edge_resizes_a_pinned_panel_and_moves_the_page_edge_live(self):
        out = self.window([1920, 964], ["pin", "tabs"], ["pin", "chat"], ["down", "tabs", 259, 400], ["move", 400, 400],
                          ["move", 333, 500], ["up"])
        _tabs, pinned, down, first, second, up = out
        self.assertEqual(pinned["edges"], {"tabs": "right", "chat": "left", "term": "top"})
        self.assertEqual(pinned["page"][3], 258)
        self.assertEqual((down["dragging"], down["resizing"]), ("col", True))
        # The page's left edge follows the pointer, less the pinned gap.
        self.assertEqual([step["page"][3] for step in (first, second)], [398, 331])
        self.assertEqual(second["prefs"], {})
        self.assertEqual((up["dragging"], up["prefs"]), (None, {"mios.portal.size.tabs": 333}))
        # The chat on the right: its far edge stays at the window's edge.
        chat = self.window([1920, 964], ["pin", "chat"], ["down", "chat", 1500, 400], ["move", 1400, 400], ["up"])
        self.assertEqual(chat[-1]["prefs"], {"mios.portal.size.chat": 520})

    def test_a_floating_panel_and_the_terminal_are_resized_from_their_inner_edge_too(self):
        out = self.window([1920, 964], ["show", "term"], ["down", "term", 900, 600], ["move", 900, 500], ["up"])
        self.assertEqual(out[-1]["prefs"], {"mios.portal.size.term": 456})
        floating = self.window([1920, 964], ["show", "tabs"], ["down", "tabs", 267, 400], ["move", 400, 400], ["up"])
        self.assertEqual(floating[-1]["prefs"], {"mios.portal.size.tabs": 392})

    def test_the_lower_pane_of_chat_is_resized_by_its_top_edge_and_kept_apart(self):
        out = self.window([768, 1024], ["pin", "chat"], ["down", "chat", 300, 633], ["move", 300, 600], ["up"])
        self.assertEqual(out[0]["edges"]["chat"], "top")
        self.assertEqual(out[-1]["prefs"], {"mios.portal.size.below": 424})
        # Near half of the window it snaps to that half.
        half = self.window([768, 1024], ["pin", "chat"], ["down", "chat", 300, 633], ["move", 300, 524], ["up"])
        self.assertEqual(half[-1]["prefs"], {"mios.portal.size.below": 512})
        self.assertEqual(out[-1]["dragging"], None)

    def test_negative_a_double_click_gives_the_golden_split_back_and_a_snap_keeps_no_size(self):
        prefs = {"mios.portal.size.tabs": 333}
        kept = self.window([1920, 964], ["pin", "tabs"], prefs=prefs)
        self.assertEqual(kept[-1]["page"][3], 331)
        reset = self.window([1920, 964], ["pin", "tabs"], ["dblclick", "tabs"], prefs=prefs)
        self.assertEqual((reset[-1]["prefs"], reset[-1]["page"][3]), ({}, 258))
        snapped = self.window([1920, 964], ["pin", "tabs"], ["down", "tabs", 332, 400], ["move", 265, 400], ["up"], prefs=prefs)
        self.assertEqual((snapped[-1]["prefs"], snapped[-1]["page"][3]), ({}, 258))

    def test_a_size_given_in_another_window_is_taken_at_once(self):
        out = self.window([1920, 964], ["pin", "tabs"], ["other", "tabs", 345])
        self.assertEqual(out[-1]["page"][3], 343)

    def test_negative_turned_off_in_the_ssot_no_panel_has_an_edge_to_drag(self):
        self.root.edit("usr/share/mios/mios.toml", "panel_resizable      = true", "panel_resizable      = false")
        out = self.window([1920, 964], ["pin", "tabs"], prefs={"mios.portal.size.tabs": 333})
        self.assertEqual(out[-1]["edges"], {"tabs": None, "chat": None, "term": None})
        self.assertEqual(out[-1]["page"][3], 258)

    def test_the_edge_is_a_strip_as_wide_as_the_inset_with_a_resize_pointer(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        auto = self.root.read(f"{TREE}/install/mios-autoconfig.cfg")
        sheet = auto[auto.index("\nfunction miosPanelSheet("):auto.index("\nfunction ensureMiOSChatProvider(")]
        self.assertRegex(sheet, r'\.mios-grip:is\(\[edge="left"\], \[edge="right"\]\) \{[^}]*width: var\(--mios-inset\); cursor: col-resize;')
        self.assertRegex(sheet, r'\.mios-grip\[edge="top"\] \{[^}]*height: var\(--mios-inset\); cursor: row-resize;')
        self.assertIn("--mios-inset: calc(%s * var(--mios-px));" % self.root.ssot()["theme"]["shell"]["inset_px"], auto)
        # Above the edge light, and the page never takes the pointer while an edge is dragged.
        self.assertIn(':root[mios-dragging] :is(#tabbrowser-tabbox, [mios-side] browser) { pointer-events: none !important; }', sheet)


class TestPortalGlass(Case):
    """The panels are the desktop's glass ([theme.shell.glass_states], the hyprglass "mios" preset, decoration)."""

    def sheet(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        return self.root.read(f"{TREE}/install/mios-autoconfig.cfg")

    def test_the_frost_is_hyprglass_kernel_in_screen_pixels(self):
        auto = self.sheet()
        preset = self.root.ssot()["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]
        self.assertIn("const blur = `calc(${4 * %s *\n    Math.sqrt(%s)} * var(--mios-device-px, 1px))`;" %
                      (preset["blur_strength"], preset["blur_iterations"]), auto)
        self.assertIn('root.style.setProperty("--mios-device-px", 1 / win.devicePixelRatio + "px");', auto)
        # The value mios-gen gives the window controls tab: pill_blur_sigma 1.41 for the shipped preset.
        self.assertAlmostEqual(4 * preset["blur_strength"] * preset["blur_iterations"] ** 0.5, 1.41, places=2)

    def test_negative_the_old_decoration_blur_size_no_longer_reaches_the_frost(self):
        before = self.sheet()
        self.root.edit("usr/share/mios/mios.toml", "\n[desktop.hyprland.config.decoration.blur]\nenabled = true\nsize = 10",
                       "\n[desktop.hyprland.config.decoration.blur]\nenabled = true\nsize = 17")
        after = self.sheet()
        frost = lambda text: text[text.index("const blur = `"):text.index("const spread = ")]
        self.assertEqual(frost(before), frost(after))

    def test_the_colour_layer_lies_over_the_presets_tint(self):
        auto = self.sheet()
        panel = auto[auto.index("    [mios-side] {\n      z-index: 20"):]
        self.assertIn("background: linear-gradient(var(--mios-fill), var(--mios-fill)), var(--mios-tint) !important;", panel[:2000])
        self.assertIn('--mios-tint: color-mix(in srgb, ${miosGlassColour(miosGlassTheme.palette_tint, "', auto)
        proc = subprocess.run(["node", "-e", r'''
const fs=require('fs'),vm=require('vm');const text=fs.readFileSync(process.argv[1],'utf8');const ctx={};vm.createContext(ctx);
for(const re of [/^const miosGlassTheme = .*\n/m,/^const miosGlassColour = .*\n/m,/^const miosPanelTokens = `[\s\S]*?`;\n/m])vm.runInContext(text.match(re)[0].replace('const ','var '),ctx);
process.stdout.write(JSON.stringify(ctx.miosPanelTokens.match(/--mios-tint: ([^;]*);/)[1].replace(/\s+/g,' ')));''',
                               self.root.p(f"{TREE}/install/mios-autoconfig.cfg")], capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        ssot = self.root.ssot()
        dark = ssot["desktop"]["hyprland"]["hyprglass"]["presets"]["mios"]["dark"]
        self.assertEqual(json.loads(proc.stdout), "color-mix(in srgb, %s %g%%, transparent)" %
                         (ssot["colors"][dark["palette_tint"]], 100 * dark["tint_alpha"]))

    def test_the_glass_levels_follow_the_windows_state(self):
        auto = self.sheet()
        states = self.root.ssot()["theme"]["shell"]["glass_states"]
        bg = self.root.ssot()["colors"]["bg"]
        self.assertIn("--mios-fill: color-mix(in srgb, %s %s%%, transparent);" % (bg, states["focused_pct"]), auto)
        for mode in ("maximized", "fullscreen"):
            self.assertRegex(auto, r':root\[sizemode="%s"\] \{\s*--mios-fill: color-mix\(in srgb, %s %s%%' % (mode, bg, states[mode + "_pct"]))


PORTAL_PAGE_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const heard={},fired=[];
const root={attrs:{},hasAttribute(k){return k in this.attrs;},setAttribute(k,v){this.attrs[k]=v;}};
const doc={documentElement:root,querySelector:q=>input.meta&&q==='meta[name="mios-portal"]'?{}:null,
  dispatchEvent:ev=>fired.push(ev.type)};
const ctx={content:{document:doc,Event:class{constructor(type){this.type=type;}}},
  addEventListener:(t,f)=>(heard[t]=heard[t]||[]).push(f),addMessageListener(){},sendAsyncMessage(){}};
vm.createContext(ctx);
vm.runInContext(text.match(/^function miosPageView\([^\n]*\n[\s\S]*?^}/m)[0],ctx);
ctx.miosPageView(220,input.panels);
for(const type of input.events)for(const f of heard[type]||[])f({type,target:doc});
process.stdout.write(JSON.stringify({attrs:root.attrs,fired}));
'''


class TestWindowsFrame(Case):
    """The MiOS Portal build on Windows: a frameless window with a grip, over Mica, its page tinted like every Windows window."""

    def auto(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        return self.root.read(f"{TREE}/install/mios-autoconfig.cfg")

    def test_positive_the_grip_and_the_glass_are_windows_only_and_not_for_zen(self):
        auto = self.auto()
        chrome = auto[auto.index("function miosWindowsWindowChrome(win) {"):]
        self.assertIn('if (miosTry(() => Services.appinfo.OS, "") !== "WINNT" || miosZenWindow(win)) return;', chrome[:200])
        self.assertIn('grip.id = "mios-window-grip";', chrome)
        self.assertIn("-moz-window-dragging: drag;", chrome)
        self.assertIn(":root#main-window { background-color: transparent !important; }", chrome)
        startup = auto[auto.index("function hydrateMainWindowChrome(win) {"):]
        self.assertLess(startup.index("if (sc.inSingleTabWindow) return;"), startup.index("miosWindowsWindowChrome(win);"))

    def test_positive_the_tunables_come_from_the_ssot(self):
        auto = self.auto()
        ssot = self.root.ssot()
        layout = ssot["desktop"]["portal"]["gecko"]["layout"]
        self.assertIn("width: %spx;" % layout["window_grip_width_px"], auto)
        self.assertIn("opacity: calc(%s / 100);" % layout["window_grip_bar_opacity_pct"], auto)
        self.assertIn("miosWindowsPortalGlassCss(miosHomeUrl, %s);" % ssot["theme"]["windows"]["opacity_pct"], auto)
        self.assertIn("color-mix(in srgb, %s ${alpha}%%, transparent)" % ssot["colors"]["bg"], auto)
        self.assertNotIn("@MIOS:", auto)

    def test_negative_a_changed_opacity_reaches_the_page_glass(self):
        self.root.edit("usr/share/mios/mios.toml", "\n[theme.windows]\nopacity_pct = 85", "\n[theme.windows]\nopacity_pct = 61")
        self.assertIn("miosWindowsPortalGlassCss(miosHomeUrl, 61);", self.auto())

    def test_positive_windows_pages_and_terminal_go_to_the_tailnet_portal(self):
        auto = self.auto()
        d = self.root.ssot()
        gecko = d["desktop"]["portal"]["gecko"]
        local = "http://localhost:%s/" % d["ports"]["agent_pipe"]
        self.assertEqual(gecko["home_url_windows"], "")
        line = auto[auto.index("const miosHomeUrl = "):]
        line = line[:line.index("\n")]
        node = ("const vm=require('vm');const [line,os,built]=JSON.parse(process.argv[1]);"
                "const c={Services:{appinfo:os===null?undefined:{OS:os},prefs:{getDefaultBranch:()=>({getStringPref:(k,o)=>built||o})}}};"
                "vm.createContext(c);vm.runInContext(line.replace('const ','var '),c);process.stdout.write(c.miosHomeUrl);")
        def home(os_name, built=""):
            proc = subprocess.run(["node", "-e", node, json.dumps([line, os_name, built])], capture_output=True, text=True, timeout=15)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            return proc.stdout
        self.assertEqual(home("Linux", "https://portal.example.ts.net/"), local)
        self.assertEqual(home(None), local)
        # Windows: the build's own https homepage (the tailnet Portal, with its login), never a plain http one
        self.assertEqual(home("WINNT", "https://portal.example.ts.net/"), "https://portal.example.ts.net/")
        self.assertEqual(home("WINNT", "http://localhost:8700/"), local)
        self.assertEqual(home("WINNT"), local)
        self.assertIn("AboutNewTab.newTabURL = miosHomeUrl;", auto)
        self.assertIn('defaultPref("browser.startup.homepage", miosHomeUrl);', auto)
        # the terminal panel is built on miosHomeUrl and, on Windows, shows MiOS-DEV's shell
        self.assertIn("const miosTermUrl = miosHomeUrl.replace(", auto)
        self.assertEqual(gecko["layout"]["term_port_key_windows"], "ttyd_bash")
        self.assertLess(auto.index("const miosHomeUrl"), auto.index("const miosTermUrl"))

    def test_negative_a_host_windows_home_wins(self):
        self.root.edit("usr/share/mios/mios.toml", 'home_url_windows   = ""',
                       'home_url_windows   = "https://portal.example.ts.net/"')
        self.assertIn('const own = "https://portal.example.ts.net/";', self.auto())

    def test_negative_the_page_glass_refuses_a_page_that_is_not_the_portal(self):
        auto = self.auto()
        fn = re.search(r"^function miosWindowsPortalGlassCss[\s\S]*?^}", auto, re.M).group(0)
        proc = subprocess.run(["node", "-e", fn + """
const out=[miosWindowsPortalGlassCss('http://localhost:8640',85)!=='',miosWindowsPortalGlassCss('http://example.com/',85),
  miosWindowsPortalGlassCss('https://u:p@portal.example/',85),miosWindowsPortalGlassCss('https://portal.example/',0),
  miosWindowsPortalGlassCss('not a url',85)];process.stdout.write(JSON.stringify(out));"""], capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(json.loads(proc.stdout), [True, "", "", "", ""])


class TestMozconfigLanes(Case):
    """Compile-only options per OS: the Linux full lane links with lld; Windows (configure has no --enable-linker on
    WINNT) and the artifact lane (no compile environment) never see it."""

    def tree(self):
        return self.root.p(TREE)

    def test_positive_linux_full_lane_gets_lld(self):
        rc, opts, err = merged_mozconfig_options(self.tree(), "linux", "full")
        self.assertEqual(rc, 0, err)
        self.assertIn("--enable-linker=lld", opts)
        self.assertIn("--disable-lto", opts)

    def test_positive_windows_full_lane_and_artifact_lane_have_no_linker(self):
        for os_name, lane in (("windows", "full"), ("linux", "artifact"), ("windows", "artifact")):
            with self.subTest(os=os_name, lane=lane):
                rc, opts, err = merged_mozconfig_options(self.tree(), os_name, lane)
                self.assertEqual(rc, 0, err)
                self.assertFalse([o for o in opts if o.startswith("--enable-linker")], opts)
        rc, opts, _err = merged_mozconfig_options(self.tree(), "windows", "full")
        self.assertIn("--disable-lto", opts)
        self.assertIn("--enable-release", opts)

    def test_positive_the_windows_mozconfig_is_rendered_and_registered(self):
        reg = self.root.ssot()["dotfiles"]["registry"]["portal-mozconfig-windows"]
        self.assertEqual(reg["target"], f"{TREE}/configs/windows/mozconfig")
        self.assertOk(self.root.check())

    def test_negative_an_os_mozconfig_without_the_compile_options_fails_the_full_lane(self):
        self.root.edit(f"{TREE}/configs/windows/mozconfig", 'mios_portal_compile_options=""\n', "")
        rc, _opts, err = merged_mozconfig_options(self.tree(), "windows", "full")
        self.assertNotEqual(rc, 0)
        self.assertIn("mios_portal_compile_options", err)

    def test_negative_lld_back_in_the_shared_full_lane_fails_the_gate_and_the_windows_control(self):
        self.root.edit("usr/share/mios/theme/templates/portal-lane-full.mozconfig.tmpl",
                       "ac_add_options --disable-lto\n", "ac_add_options --disable-lto\nac_add_options --enable-linker=lld\n")
        self.assertFails(self.root.gate(), "--enable-linker belongs to the Linux mozconfig")
        self.assertOk(self.root.render("portal-lane-full"))
        _rc, opts, _err = merged_mozconfig_options(self.tree(), "windows", "full")
        self.assertIn("--enable-linker=lld", opts)   # the mutant the positive control above rejects

    def test_negative_a_windows_mozconfig_that_names_a_linker_fails_the_gate(self):
        self.root.edit("usr/share/mios/theme/templates/portal-mozconfig-windows.tmpl",
                       'mios_portal_compile_options=""', 'mios_portal_compile_options="--enable-linker=lld"')
        self.assertFails(self.root.gate(), "portal-mozconfig-windows.tmpl: --enable-linker")

    def test_stage_full_lane_ships_both_os_mozconfigs_and_verifies(self):
        try:
            import PIL  # noqa: F401
        except ImportError:
            self.skipTest("python3-pillow is not installed")
        versions = self.root.p("versions.txt")
        with open(versions, "w") as fh:
            fh.write("firefox_version=158.0\nfirefox_revision=" + "a" * 40 + "\nsurfer_version=1.14.9\n")
        out = self.root.p("stage")
        tool = self.root.p("usr/libexec/mios/mios-portal-tree")
        self.assertOk(self.root.run(tool, "stage", "--out", out, "--versions", versions, "--lane", "full"))
        for os_name in ("linux", "windows"):
            self.assertEqual(open(os.path.join(out, "configs", os_name, "mozconfig")).read(),
                             self.root.read(f"{TREE}/configs/{os_name}/mozconfig"))
        self.assertOk(self.root.run(tool, "verify-stage", "--stage", os.path.join(out, "mios-portal-stage.json")))
        # the staged project, as Surfer merges it on each OS
        merged = {}
        for os_name in ("linux", "windows"):
            parts = [os.path.join(out, "configs", "common", "mozconfig"),
                     os.path.join(out, "configs", os_name, "mozconfig"), os.path.join(out, "mozconfig")]
            text = "\n\n".join(open(p).read() for p in parts)
            proc = subprocess.run(["sh", "-c", 'ac_add_options() { for o; do printf "%s\\n" "$o"; done; }\n'
                                   'mk_add_options() { :; }\n' + text], capture_output=True, text=True, timeout=30)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            merged[os_name] = proc.stdout.split()
        self.assertIn("--enable-linker=lld", merged["linux"])
        self.assertNotIn("--enable-linker=lld", merged["windows"])


class TestWindowsBackdrop(Case):
    """Mica/Acrylic for every Windows build: the tree's own mios-portal.js carries them (the native full lane and the
    repack ship that file), from [desktop.portal.gecko.windows]."""

    PREFS = f"{TREE}/install/browser/defaults/preferences/mios-portal.js"

    def assert_backdrop(self, prefs):
        win = self.root.ssot()["desktop"]["portal"]["gecko"]["windows"]
        self.assertIn(f'pref("widget.windows.mica", {str(win["mica"]).lower()});', prefs)
        self.assertIn(f'pref("widget.windows.mica.toplevel-backdrop", {win["backdrop"]});', prefs)

    def test_positive_the_tree_and_the_installed_copy_carry_the_backdrop(self):
        self.assert_backdrop(self.root.read(self.PREFS))
        self.assert_backdrop(self.root.read("usr/lib/mios/portal/browser/defaults/preferences/mios-portal.js"))

    def test_negative_removing_the_mica_pref_from_the_tree_fails(self):
        self.root.edit("usr/share/mios/theme/templates/portal-prefs.js.tmpl",
                       'pref("widget.windows.mica", @MIOS:desktop.portal.gecko.windows.mica@);\n', "")
        self.assertFails(self.root.check(), "portal-prefs")
        self.assertOk(self.root.render("portal-prefs"))
        with self.assertRaises(AssertionError):
            self.assert_backdrop(self.root.read(self.PREFS))

    def test_negative_a_changed_backdrop_reaches_the_tree(self):
        self.root.edit("usr/share/mios/mios.toml", "backdrop         = 2 ", "backdrop         = 1 ")
        self.assertFails(self.root.check(), "portal-prefs")
        self.assertOk(self.root.render("portal-prefs"))
        self.assertIn('pref("widget.windows.mica.toplevel-backdrop", 1);', self.root.read(self.PREFS))

    def test_negative_a_backdrop_name_fails_the_gate(self):
        self.root.edit("usr/share/mios/mios.toml", "backdrop         = 2 ", 'backdrop         = "acrylic" ')
        self.assertFails(self.root.gate(), "backdrop must be 0..3")


class TestPortalPage(unittest.TestCase):
    """A page that asks is told that it is shown in the Portal, and which panels the Portal has; no other page is."""

    def page(self, meta, events=("DOMMetaAdded", "DOMContentLoaded")):
        payload = {"path": os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"), "meta": meta,
                   "panels": ["tabs", "chat", "term"], "events": list(events)}
        proc = subprocess.run(["node", "-e", PORTAL_PAGE_NODE], input=json.dumps(payload), capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def test_a_page_that_asks_learns_it_once_as_soon_as_its_head_has_the_meta(self):
        self.assertEqual(self.page(True), {"attrs": {"data-mios-portal": "tabs chat term"}, "fired": ["mios-portal"]})
        self.assertEqual(self.page(True, ["DOMContentLoaded"])["fired"], ["mios-portal"])

    def test_negative_a_page_that_does_not_ask_is_not_told(self):
        self.assertEqual(self.page(False), {"attrs": {}, "fired": []})

    def test_the_portal_names_its_own_panels(self):
        source = open(os.path.join(REPO, "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"), encoding="utf-8").read()
        self.assertIn('(${miosPageView})(${miosPanelOptions.transition}, ${JSON.stringify(["tabs", "chat", ...(sides.includes("bottom") ? ["term"] : [])])});', source)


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
  // The tab panel opens the browser's launcher expanded (Zen's tab panel has no launcher: tabs.opening is guarded).
  result.launcherExpanded=win.SidebarController._state.launcherExpanded===true;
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
        self.assertTrue(self.result["launcherExpanded"], "the Portal build's tab panel opens its launcher expanded")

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


ZEN_WINDOW_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const made=[];
class El {
  constructor(doc,tag,id){Object.assign(this,{ownerDocument:doc,localName:tag,id:id||'',className:'',attrs:new Map(),children:[],heard:{},
    parentNode:null,style:{setProperty(k,v){this[k]=v;}}});made.push(this);}
  setAttribute(k,v){this.attrs.set(k,String(v));} getAttribute(k){return this.attrs.has(k)?this.attrs.get(k):null;}
  hasAttribute(k){return this.attrs.has(k);} removeAttribute(k){this.attrs.delete(k);}
  toggleAttribute(k,on=!this.attrs.has(k)){if(on)this.attrs.set(k,'');else this.attrs.delete(k);return on;}
  appendChild(c){if(c.parentNode)c.parentNode.children=c.parentNode.children.filter(x=>x!==c);c.parentNode=this;this.children.push(c);return c;}
  append(...c){c.forEach(x=>this.appendChild(x));}
  addEventListener(t,f){(this.heard[t]=this.heard[t]||[]).push(f);}
  removeEventListener(t,f){this.heard[t]=(this.heard[t]||[]).filter(g=>g!==f);}
  fire(t,ev={}){for(const f of [...(this.heard[t]||[])])f({type:t,button:0,pointerId:1,preventDefault(){},stopPropagation(){},...ev});}
  contains(x){return x===this||this.children.some(c=>c.contains(x));}
  getBoundingClientRect(){return {};} setPointerCapture(){} focus(){} fixupAndLoadURIString(){}
}
const doc={activeElement:null,createElementNS:(ns,tag)=>new El(doc,tag),createXULElement:tag=>new El(doc,tag),
  getElementById:id=>made.find(e=>e.id===id)||null};
doc.documentElement=new El(doc,'html');
// A Zen window as Zen 1.26 lays it out: the sidebar box is inside the page's box.
const at=(parent,id,tag='box')=>{const e=new El(doc,tag,id);if(parent)parent.appendChild(e);return e;};
const wrapper=input.zen?at(doc.documentElement,'zen-main-app-wrapper'):null;
const browser=at(wrapper||doc.documentElement,'browser');
const toolbox=at(browser,'navigator-toolbox','toolbox');
at(toolbox,'zen-sidebar-top-buttons','toolbar');
at(toolbox,'zen-sidebar-foot-buttons','toolbar');
at(browser,'sidebar-container');
const tabbox=at(browser,'tabbrowser-tabbox','tabbox');
at(tabbox,'sidebar-box','vbox');
const pinned=new Map(),defaults=[],locked=[],sheets=[];
const prefs={getIntPref:(k,d)=>pinned.has(k)?pinned.get(k):d,getBoolPref:(k,d)=>pinned.has(k)?pinned.get(k):d,
  setIntPref(k,v){pinned.set(k,v);},setBoolPref(k,v){pinned.set(k,v);},clearUserPref(k){pinned.delete(k);},
  addObserver(){},removeObserver(){},PREF_INVALID:0,
  getDefaultBranch:()=>({getPrefType:k=>input.zen&&k.startsWith('zen.')?128:0})};
const compact={preference:false,sets:[]};
const win=new El(doc,'window');
Object.assign(win,{document:doc,SidebarController:{inSingleTabWindow:false},innerWidth:1600,innerHeight:1000,
  desktopToDeviceScale:1,devicePixelRatio:1,performance:{now:()=>0},setTimeout:()=>1,clearTimeout(){},
  windowUtils:{loadSheetUsingURIString(s){sheets.push(decodeURIComponent(s));},USER_SHEET:2},gBrowser:{selectedBrowser:{focus(){}}},
  MutationObserver:class{constructor(f){this.f=f;}observe(){}},
  gZenCompactModeManager:{get preference(){return compact.preference;},set preference(v){compact.preference=v;compact.sets.push(v);
    win.fire('ZenCompactMode:Toggled',{detail:v});}}});
const errors=[];
const ctx={win,Services:{prefs,appinfo:{OS:input.os||'Linux'}},Cu:{reportError:e=>errors.push(String(e))},encodeURIComponent,
  miosTermEnabled:true,miosTermUrl:'http://localhost/term',miosFillDefault:false,miosHomeUrl:'home',miosConfigUrl:'configure',
  miosChatOff:()=>false,miosPanelSheet:()=>'',miosPageBeyond:()=>()=>{},watchMiOSPanels(){},hydrateChatSidebar(){},
  defaultPref(k,v){defaults.push([k,v]);},lockPref(k,v){locked.push([k,v]);}};
vm.createContext(ctx);
const part=re=>{const m=text.match(re);if(!m)throw new Error('missing '+re);return m[0].replace(/^const /,'var ');};
for(const name of ['miosTry','miosOnZen','miosZenWindow','miosTermKey','miosFillKey','miosChatUrl','miosInferenceEndpoint'])
  vm.runInContext(part(new RegExp('^const '+name+' = [\\s\\S]*?;\\n','m')),ctx);
vm.runInContext(part(/^const miosApps = \[[\s\S]*?^\];/m),ctx);
vm.runInContext(part(/^const miosPanelOptions = [\s\S]*?\n\};\n/m),ctx);
vm.runInContext(part(/^const miosPixel = .*\n/m),ctx);
vm.runInContext(part(/^const miosAdd = [\s\S]*?;\n/m),ctx);
// The Windows frame (TestWindowsFrame) is not what this window is about.
ctx.miosWindowsWindowChrome=()=>{};
for(const name of ['miosPanelState','miosPanelPlaces','miosPanelSize','miosFillPins','miosKeyMatches','miosPinButton',
  'miosOpenLauncherApp','miosZenSheet','miosZenWindowBefore','hydrateZenChrome','hydrateMainWindowChrome','miosTermPanel'])
  vm.runInContext(part(new RegExp('^function '+name+'\\([^\\n]*\\n[\\s\\S]*?^}','m')),ctx);
// The Zen defaults: what the file sets before any window opens.
vm.runInContext(part(/^if \(miosOnZen\) \{[\s\S]*?^\}\n/m),ctx);
ctx.hydrateMainWindowChrome(win);
const root=doc.documentElement,panels=win._miosPanels||{};
const out=[];
const snap=what=>out.push({what,fill:root.hasAttribute('mios-fill'),compact:compact.preference,
  tabs:panels.tabs&&[panels.tabs.shown,panels.tabs.pinned],chat:panels.chat&&[panels.chat.shown,panels.chat.pinned]});
for(const [what,...args] of input.steps||[]){
  if(what==='pin'){panels[args[0]].show();panels[args[0]].pin(true);}
  else if(what==='fill')win._miosLayout.fill(args[0]);
  else if(what==='zen'){compact.preference=args[0];win.fire('ZenCompactMode:Toggled',{detail:args[0]});}
  else if(what==='key')win.fire('keydown',{key:'f',code:'KeyF',ctrlKey:true,altKey:true,shiftKey:false,metaKey:false,repeat:false,stopCrossProcessForwarding(){}});
  else if(what==='app')for(const f of doc.getElementById(args[0]).heard.command||[])f({});
  snap(what);
}
const top=doc.getElementById('zen-sidebar-top-buttons'),foot=doc.getElementById('zen-sidebar-foot-buttons');
const sheet=ctx.miosZenSheet?ctx.miosZenSheet():'';
process.stdout.write(JSON.stringify({errors,out,onZen:vm.runInContext('miosOnZen',ctx),termKey:vm.runInContext('miosTermKey',ctx),
  panels:Object.keys(panels),tabsBox:panels.tabs&&panels.tabs.box.id,chatBox:panels.chat&&panels.chat.box.id,
  chatParent:doc.getElementById('sidebar-box').parentNode.id,
  topPins:top.children.filter(c=>c.className==='mios-pin').length,
  footApps:foot.children.filter(c=>/mios-app/.test(c.className)).map(c=>c.id),
  defaults:Object.fromEntries(defaults),locked:Object.fromEntries(locked),
  navbarFixed:/#navigator-toolbox\[mios-side\] > #nav-bar \{ position: relative !important; \}/.test(sheet),
  splitterHidden:/#zen-sidebar-splitter[^{]*\{ display: none !important; \}/.test(sheet),
  zenSheetLoaded:sheets.some(s=>s.includes('#zen-sidebar-splitter'))}));
'''

# The window startup hook (browser-delayed-startup-finished) alone, with the functions it calls recorded.
ZEN_STARTUP_HOOK_NODE = r'''
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(fs.readFileSync(0,'utf8'));
const text=fs.readFileSync(input.path,'utf8');
const hook=text.match(/Services\.obs\.addObserver\((win => \{[\s\S]*?\n  \}), "browser-delayed-startup-finished"\);/);
if(!hook)throw new Error('no window startup hook');
const calls=[],errors=[],attrs=new Map();
const rec=name=>()=>{calls.push(name);};
const win={document:{documentElement:{setAttribute:(k,v)=>attrs.set(k,String(v))},
  getElementById:id=>input.zen&&id==='zen-main-app-wrapper'?{}:null}};
const ctx={win,Cu:{reportError:e=>errors.push(String(e))},
  Services:{prefs:{PREF_INVALID:0,getDefaultBranch:()=>({getPrefType:k=>input.zen&&k.startsWith('zen.')?128:0})}},
  ChromeUtils:{importESModule:()=>({AIWindow:{_startSchedulers:rec('_startSchedulers')}})}};
for(const name of ['ensureMiOSSmartWindowSubsystem','allowSidebarInSmartWindow','routeSidebarToPanels','hydrateSidebarFooter',
  'offerMiOSAgents'])ctx[name]=rec(name);
vm.createContext(ctx);
for(const name of ['miosTry','miosOnZen','miosZenWindow']){
  const m=text.match(new RegExp('^const '+name+' = [\\s\\S]*?;\\n','m'));
  if(!m)throw new Error('missing '+name);
  vm.runInContext(m[0].replace(/^const /,'var '),ctx);
}
vm.runInContext('('+hook[1]+')(win)',ctx);
process.stdout.write(JSON.stringify({errors,calls,aiWindow:attrs.has('ai-window')?attrs.get('ai-window'):null}));
'''


class TestZenPortal(Case):
    """The Windows Portal App (Zen, [browser.zen]) gets the Portal's chrome from the same template: Zen's sidebar is the
    tab panel, the browser's sidebar box the chat, Zen's compact mode is fill mode, the terminal on Windows is
    MiOS-DEV's shell, and none of it reaches the Portal build (no zen.* defaults, no Zen window)."""

    ZEN = f"{TREE}/install/mios-autoconfig.cfg"
    TMPL = "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"

    def zen(self, steps=(), zen=True, os_name="WINNT", rendered=None):
        if rendered is None:
            self.assertOk(self.root.render("portal-autoconfig"))
            rendered = self.ZEN
        payload = {"path": self.root.p(rendered), "zen": zen, "os": os_name, "steps": list(steps)}
        proc = subprocess.run(["node", "-e", ZEN_WINDOW_NODE], input=json.dumps(payload), capture_output=True, text=True,
                              timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    # The behaviour every mutant below must break; each assertion names the feature it guards.
    def assertZenPortal(self, r):
        self.assertEqual(r["errors"], [])
        self.assertTrue(r["onZen"], "Zen is recognised by its zen.* defaults")
        self.assertEqual(r["tabsBox"], "navigator-toolbox", "Zen's sidebar is the tab panel (no second sidebar over the page)")
        self.assertEqual(r["chatBox"], "sidebar-box")
        self.assertEqual(r["chatParent"], "browser", "the chat box stands beside the page, not inside its box")
        self.assertEqual(r["topPins"], 1, "the tab panel's pin is at the top of Zen's sidebar")
        self.assertEqual(r["footApps"], ["mios-app-portal", "mios-app-settings", "mios-app-ai-chat", "mios-app-terminal",
                                         "mios-app-fill"], "the MiOS apps are in Zen's footer")
        self.assertEqual(r["termKey"], "ttyd_bash", "the Windows terminal is MiOS-DEV's shell: nothing serves ttyd_powershell behind the tailnet Portal ([desktop.portal.gecko.layout])")
        steps = {s["what"]: s for s in r["out"]}
        self.assertTrue(steps["fill"]["fill"] and steps["fill"]["compact"], "fill mode turns Zen's compact mode on")
        self.assertFalse(steps["zen"]["fill"], "Zen's compact mode off ends fill mode")
        self.assertTrue(steps["key"]["fill"] and steps["key"]["compact"], "Ctrl+Alt+F is fill mode and Zen's compact mode")
        self.assertEqual(r["defaults"].get("zen.view.compact.show-sidebar-and-toolbar-on-hover"), False,
                         "Zen's own hover reveal gives way to the panels'")
        self.assertEqual(r["defaults"].get("zen.theme.content-element-separation"), 0)
        d = self.root.ssot()
        self.assertEqual(r["locked"].get("browser.smartwindow.endpoint"),
                         d["ai"]["endpoint"].replace("${MIOS_PORTS_AGENT_PIPE}", str(d["ports"]["agent_pipe"])),
                         "the chat stays with MiOS AI")
        self.assertTrue(r["navbarFixed"], "Zen's address bar keeps its row in the fixed sidebar")
        self.assertTrue(r["splitterHidden"], "Zen's sidebar splitter gives way to the MiOS grip")
        self.assertTrue(r["zenSheetLoaded"], "Zen's window loads the Zen sheet")

    STEPS = (["pin", "tabs"], ["fill", True], ["zen", False], ["key"])

    def test_positive_zen_window_has_the_portal_chrome(self):
        r = self.zen(self.STEPS)
        self.assertZenPortal(r)
        steps = {s["what"]: s for s in r["out"]}
        # A pin kept from before fill mode comes back when Zen's compact mode ends it.
        self.assertEqual(steps["pin"]["tabs"], [True, True])
        self.assertEqual(steps["zen"]["tabs"], [True, True])

    def test_positive_the_portal_chrome_is_mirrored_to_bootstrap_for_zen(self):
        """One file for both: the Windows chrome is the Portal build's, mirrored byte for byte, so the two cannot drift."""
        d = self.root.ssot()
        target = d["dotfiles"]["registry"]["portal-autoconfig"]["target"]
        self.assertEqual(target, self.ZEN)
        self.assertIn(target, d["bootstrap"]["sync"]["mirror_files"])
        self.assertTrue(d["browser"]["zen"]["autoconfig_file"].endswith(".cfg"))
        self.assertNotIn("/", d["browser"]["zen"]["autoconfig_file"])
        self.assertIn(d["desktop"]["portal"]["gecko"]["layout"]["term_port_key_windows"], d["ports"])
        self.assertOk(self.root.render("portal-autoconfig-installed", "portal-autoconfig"))
        self.assertEqual(self.root.read(self.ZEN), self.root.read("usr/lib/mios/portal/mios-autoconfig.cfg"))

    def test_negative_the_portal_build_is_left_as_it_is(self):
        """No zen.* defaults (the Portal build): no Zen pref, no Zen window, the Linux terminal on Linux."""
        r = self.zen(zen=False, os_name="Linux")
        self.assertEqual(r["errors"], [])
        self.assertFalse(r["onZen"])
        self.assertEqual(r["defaults"], {})
        self.assertEqual(r["locked"], {})
        self.assertEqual(r["tabsBox"], "sidebar-container")
        self.assertEqual(r["chatParent"], "tabbrowser-tabbox")
        self.assertEqual(r["topPins"], 0)
        self.assertEqual(r["footApps"], [])
        self.assertFalse(r["zenSheetLoaded"])
        self.assertEqual(r["termKey"], self.root.ssot()["desktop"]["portal"]["gecko"]["layout"]["term_port_key"])

    def test_negative_zen_on_linux_keeps_the_linux_terminal(self):
        r = self.zen(os_name="Linux")
        self.assertEqual(r["termKey"], self.root.ssot()["desktop"]["portal"]["gecko"]["layout"]["term_port_key"])

    def test_negative_each_mutant_breaks_one_feature_and_is_caught(self):
        mutants = {
            "zen sidebar not the tab panel": ('add("tabs", zen ? "navigator-toolbox" : "sidebar-container"',
                                              'add("tabs", zen ? "sidebar-container" : "sidebar-container"'),
            "chat box left in the page's box": ('if (box && box.parentNode.id !== "browser") doc.getElementById("browser").append(box);',
                                                ''),
            "zen compact mode does not end fill": ('win.addEventListener("ZenCompactMode:Toggled", ({ detail }) => layout.fill(Boolean(detail)));',
                                                   ''),
            "fill does not turn compact": ('if (manager && manager.preference !== on) manager.preference = on;', ''),
            "windows terminal is not the windows key": ('"@MIOS:desktop.portal.gecko.layout.term_port_key_windows@" :',
                                                        '"ttyd_powershell" :'),
            "zen window never recognised": ('miosOnZen && Boolean(win.document.getElementById("zen-main-app-wrapper"))', 'false'),
            "no pin in zen's sidebar": ('(doc.getElementById("zen-sidebar-top-buttons") || tabs.box).append(miosPinButton(doc, tabs));', ''),
            "zen hover reveal left on": ('["zen.view.compact.show-sidebar-and-toolbar-on-hover", false],', ''),
            "endpoint not locked": ('try { lockPref(name, miosInferenceEndpoint); }', 'try { }'),
            "address bar fixed out of the sidebar": ('#navigator-toolbox[mios-side] > #nav-bar { position: relative !important; }', ''),
            "zen splitter shown": ('#zen-sidebar-splitter, ', ''),
            "zen sheet never loaded": ('encodeURIComponent(miosZenSheet()), win.windowUtils.USER_SHEET);',
                                       '"", win.windowUtils.USER_SHEET);'),
        }
        original = self.root.read(self.TMPL)
        for name, (old, new) in mutants.items():
            with self.subTest(mutant=name):
                self.assertEqual(original.count(old), 1, name)
                self.root.write(self.TMPL, original.replace(old, new))
                self.assertOk(self.root.render("portal-autoconfig"))
                payload = {"path": self.root.p(self.ZEN), "zen": True, "os": "WINNT", "steps": list(self.STEPS)}
                proc = subprocess.run(["node", "-e", ZEN_WINDOW_NODE], input=json.dumps(payload), capture_output=True,
                                      text=True, timeout=15)
                caught = proc.returncode != 0
                if not caught:
                    try:
                        self.assertZenPortal(json.loads(proc.stdout))
                    except AssertionError:
                        caught = True
                self.assertTrue(caught, f"mutant not caught: {name}")
        self.root.write(self.TMPL, original)

    def startup_hook(self, zen):
        self.assertOk(self.root.render("portal-autoconfig"))
        payload = {"path": self.root.p(self.ZEN), "zen": zen}
        proc = subprocess.run(["node", "-e", ZEN_STARTUP_HOOK_NODE], input=json.dumps(payload), capture_output=True,
                              text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        r = json.loads(proc.stdout)
        self.assertEqual(r["errors"], [])
        return r

    def test_positive_the_portal_build_window_startup_is_as_before(self):
        """The Portal build's window still becomes a Smart Window and still gets its sidebar footer."""
        r = self.startup_hook(zen=False)
        self.assertEqual(r["aiWindow"], "true")
        self.assertEqual(r["calls"], ["ensureMiOSSmartWindowSubsystem", "allowSidebarInSmartWindow", "routeSidebarToPanels",
                                      "hydrateSidebarFooter", "offerMiOSAgents", "_startSchedulers"])

    def test_negative_a_zen_window_keeps_its_address_bar_and_footer(self):
        """Zen's address bar is not made the chat's question box, and its footer is hydrated by hydrateZenChrome only."""
        r = self.startup_hook(zen=True)
        self.assertIsNone(r["aiWindow"])
        self.assertNotIn("hydrateSidebarFooter", r["calls"])
        self.assertIn("routeSidebarToPanels", r["calls"])

    def test_negative_the_committed_zen_chrome_is_gated(self):
        self.root.edit(self.ZEN, "const miosOnZen", "const miosOnZenX")
        self.assertFails(self.root.check(), "portal-autoconfig")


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

    def test_negative_an_exception_that_drops_plugin_container_fails(self):
        self.root.edit("usr/share/mios/mios.toml", '  "plugin-container",\n', "")
        self.assertFails(self.root.gate(), "does not name 'plugin-container'")

    def test_negative_a_literal_colour_in_rendered_product_tree_fails(self):
        self.root.edit(f"{TREE}/src/browser/themes/custom/shared/shared.inc.css",
                       "--lwt-text-color: #E7DFD3 !important;",
                       "--lwt-text-color: #ff8800 !important;")
        self.assertFails(self.root.gate(), "not in [colors] SSOT palette")
        self.root.edit(f"{TREE}/src/browser/themes/custom/shared/shared.inc.css",
                       "--lwt-text-color: #ff8800 !important;",
                       "--lwt-text-color: #E7DFD3 !important;")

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


SHEET_NODE = r"""
const fs=require('fs'),vm=require('vm');
const text=fs.readFileSync(process.argv[1],'utf8');
const ctx={};
vm.createContext(ctx);
vm.runInContext(text.slice(text.indexOf('\nconst miosPanelOptions = ')).match(/^[\s\S]*?\n\};?\n/)[0],ctx);
const from=text.indexOf('\nconst miosGlassTheme = '),to=text.indexOf('\nfunction ensureMiOSChatProvider(');
process.stdout.write(vm.runInContext(text.slice(from,to)+'\nmiosPanelSheet();',ctx));
"""

# Firefox 162.0's own fullscreen rules, verbatim (FIREFOX_162_0_RELEASE,
# browser/themes/shared/tabbrowser/fullscreen-and-pointerlock.css lines 5-22; unchanged on 163 beta and 164 main).
# Browser fullscreen sets [inFullscreen], sizemode="fullscreen" and, once the toolbox has slid away,
# [fullscreenNavToolboxHidden]; a page in DOM fullscreen also sets [inDOMFullscreen].
FIREFOX_FULLSCREEN_CSS = """
:root[inDOMFullscreen] #navigator-toolbox,
:root[inDOMFullscreen] #fullscr-toggler,
:root[inDOMFullscreen] #sidebar-container,
:root[fullscreenNavToolboxHidden] #sidebar-launcher-splitter,
:root[inDOMFullscreen] #sidebar-box,
:root[inDOMFullscreen] #sidebar-splitter,
:root[inFullscreen]:not([macOSNativeFullscreen]) toolbar:not([fullscreentoolbar="true"]) {
  visibility: collapse;
}
:root[fullscreenNavToolboxHidden]:not([inDOMFullscreen]) #sidebar-container {
  content-visibility: hidden;
  flex-basis: 0;
  min-width: 0;
}
"""

# A Firefox-like window of 1280 x 800: the tab panel ([mios-side="left"] = #sidebar-container, sidebar-main and the
# vertical tabs in it) and its ground, the page under them (its own sidebar: Pinned, Open WebUI, Overview).
FULLSCREEN_DOM = """<!DOCTYPE html><html><head><style>
html, body { margin: 0; width: 1280px; height: 800px; font: 15px sans-serif; color: #eee; }
.page { position: absolute; inset: 0; background: linear-gradient(90deg, #3a6 0 260px, #fff 260px); }
.page nav { width: 260px; padding: 20px; box-sizing: border-box; line-height: 32px; color: #012; font-weight: bold; }
.tabbrowser-tab { height: 28px; line-height: 28px; padding: 0 8px; background: #f80; color: #000; }
</style></head><body><div id="browser">
<div class="mios-ground left"></div><div class="mios-ground left around"></div>
<div id="tabbrowser-tabbox"><div class="page"><nav>Pinned<br>Open WebUI<br>Overview<br>Models<br>Settings</nav></div></div>
<div id="sidebar-container" mios-side="left"><sidebar-main><div id="vertical-tabs">
<div class="tabbrowser-tab" id="mios-tab-probe">MiOS Portal</div><div class="tabbrowser-tab">Open WebUI</div>
</div></sidebar-main></div></div></body></html>"""

# Window states: the root's attributes as Firefox and draw() set them. "over" floats over the page, "beside" is pinned.
FULLSCREEN_STATES = {
    "maximized-shown": {"sizemode": "maximized", "mios-left": "over"},
    "fullscreen-shown": {"sizemode": "fullscreen", "inFullscreen": "true", "fullscreenNavToolboxHidden": "", "mios-left": "over"},
    "fullscreen-revealed": {"sizemode": "fullscreen", "inFullscreen": "true", "mios-left": "over"},
    "fullscreen-hidden": {"sizemode": "fullscreen", "inFullscreen": "true", "fullscreenNavToolboxHidden": ""},
    "fullscreen-pinned": {"sizemode": "fullscreen", "inFullscreen": "true", "fullscreenNavToolboxHidden": "", "mios-left": "beside"},
    "maximized-pinned": {"sizemode": "maximized", "mios-left": "beside"},
    "dom-fullscreen": {"sizemode": "fullscreen", "inFullscreen": "true", "inDOMFullscreen": "true",
                       "fullscreenNavToolboxHidden": "", "mios-left": "over"},
}

FULLSCREEN_PROBE_JS = """([attrs]) => {
  const root = document.documentElement;
  for (const [k, v] of Object.entries(attrs)) root.setAttribute(k, v);
  const shown = 'mios-left' in attrs, beside = attrs['mios-left'] === 'beside';
  // What draw() gives a 300 px panel 100 px below the top, 8 px from the edge, hidden 316 px away.
  root.style.setProperty('--mios-left-inset', beside ? '108px 980px 108px 16px' : '100px 972px 100px 8px');
  root.style.setProperty('--mios-left-ground', '100px 972px 100px 8px');
  root.style.setProperty('--mios-left-away', shown ? 'none' : '-316px 0px');
  root.style.setProperty('--mios-page-inset', beside ? '0px 0px 0px 300px' : '0px 0px 0px 0px');
}"""

# Read once the panel's transitions ([desktop.portal.gecko.layout] panel transition) have run out.
FULLSCREEN_MEASURE_JS = """() => {
  const panel = document.getElementById('sidebar-container');
  const tab = document.getElementById('mios-tab-probe');
  const ground = document.querySelector('.mios-ground.left:not(.around)');
  const r = panel.getBoundingClientRect(), t = tab.getBoundingClientRect();
  const page = document.getElementById('tabbrowser-tabbox').getBoundingClientRect();
  const hit = document.elementFromPoint(t.left + t.width / 2, t.top + t.height / 2);
  const cs = getComputedStyle(panel);
  return {
    panelDisplay: cs.display, panelVisibility: cs.visibility, contentVisibility: cs.contentVisibility,
    panelRight: r.right, groundDisplay: getComputedStyle(ground).display,
    tabVisible: tab.checkVisibility({ visibilityProperty: true }), tabHit: hit === tab,
    pageLeft: page.left, pageWidth: page.width,
  };
}"""


def find_chromium():
    """The Playwright Chromium to launch: its own, else one in $PLAYWRIGHT_BROWSERS_PATH; None where there is none."""
    import glob
    base = os.environ.get("PLAYWRIGHT_BROWSERS_PATH") or os.path.expanduser("~/.cache/ms-playwright")
    for pattern in ("chromium-*/chrome-linux64/chrome", "chromium-*/chrome-linux/chrome"):
        found = sorted(glob.glob(os.path.join(base, pattern)))
        if found:
            return found[-1]
    return None


class TestBrowserFullscreenPanels(Case):
    """In browser fullscreen a panel behaves as in a normal window: Firefox 162 skips #sidebar-container's subtree once
    the toolbox has slid away, which left the tab panel's glass over the page with no tabs in it. DOM fullscreen (a
    video) still hides every panel and ground."""

    def sheet(self):
        self.assertOk(self.root.render("portal-autoconfig"))
        proc = subprocess.run(["node", "-e", SHEET_NODE, self.root.p(f"{TREE}/install/mios-autoconfig.cfg")],
                              capture_output=True, text=True, timeout=15)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout

    RULE = "[mios-side] { content-visibility: visible !important; }"

    def has_rule(self, sheet):
        return re.search(r"(?m)^\s*" + re.escape(self.RULE) + r"$", sheet) is not None

    def test_a_panel_draws_its_contents_in_every_window_state(self):
        sheet = self.sheet()
        # Unscoped and important: a user sheet beats Firefox's author rule only with !important.
        self.assertTrue(self.has_rule(sheet))
        self.assertNotRegex(re.sub(r"/\*.*?\*/", "", sheet, flags=re.S), r"content-visibility:\s*(hidden|auto)")
        # DOM fullscreen still hides every panel and ground, and the page has the whole screen there.
        self.assertRegex(sheet, r":root\[inDOMFullscreen\] :is\(\[mios-side\], \.mios-ground\) \{\s*display: none !important;")
        self.assertIn(":root[inDOMFullscreen] #tabbrowser-tabbox { inset: 0 !important; }", sheet)

    def test_negative_a_sheet_without_the_rule_or_with_it_unimportant_fails(self):
        tmpl = "usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"
        for mutant in ("[mios-side] { content-visibility: visible; }", "[mios-side] { }",
                       ":root:not([inFullscreen]) [mios-side] { content-visibility: visible !important; }"):
            with self.subTest(mutant=mutant):
                original = self.root.read(tmpl)
                self.root.edit(tmpl, self.RULE, mutant)
                self.assertFalse(self.has_rule(self.sheet()))
                self.root.write(tmpl, original)

    def cascade(self, sheet):
        """Every FULLSCREEN_STATES state of the mocked window in Chromium, Firefox's rules first and the panel sheet
        over them: {state: probe}. Shots go to $MIOS_PORTAL_SHOTS/<state>.png when it is set."""
        try:
            from playwright.sync_api import sync_playwright
        except ImportError:
            self.skipTest("playwright is not installed")
        shots = os.environ.get("MIOS_PORTAL_SHOTS")
        settle = 2 * int(re.search(r"(\d+)ms ease", sheet).group(1)) + 100
        out = {}
        with sync_playwright() as pw:
            try:
                browser = pw.chromium.launch()
            except Exception:
                exe = find_chromium()
                if not exe:
                    self.skipTest("no Playwright Chromium")
                browser = pw.chromium.launch(executable_path=exe)
            try:
                for state, attrs in FULLSCREEN_STATES.items():
                    page = browser.new_page(viewport={"width": 1280, "height": 800})
                    page.set_content(FULLSCREEN_DOM)
                    page.add_style_tag(content=FIREFOX_FULLSCREEN_CSS)
                    page.add_style_tag(content=sheet)
                    page.evaluate(FULLSCREEN_PROBE_JS, [attrs])
                    page.wait_for_timeout(settle)
                    out[state] = page.evaluate(FULLSCREEN_MEASURE_JS)
                    if shots:
                        page.screenshot(path=os.path.join(shots, state + ".png"))
                    page.close()
            finally:
                browser.close()
        return out

    def test_in_fullscreen_a_shown_panel_shows_its_tabs_and_a_hidden_one_is_away(self):
        got = self.cascade(self.sheet())
        for state in ("maximized-shown", "fullscreen-shown", "fullscreen-revealed", "fullscreen-pinned", "maximized-pinned"):
            with self.subTest(state=state):
                self.assertEqual(got[state]["contentVisibility"], "visible", got[state])
                self.assertEqual(got[state]["panelVisibility"], "visible", got[state])
                self.assertTrue(got[state]["tabVisible"], got[state])
                self.assertTrue(got[state]["tabHit"], got[state])
        # Hidden: no glass left over the page, the panel lies beyond the window's edge.
        hidden = got["fullscreen-hidden"]
        self.assertEqual(hidden["panelVisibility"], "hidden", hidden)
        self.assertLessEqual(hidden["panelRight"], 0, hidden)
        # The page makes the same room for a pinned panel in fullscreen as in a maximized window.
        self.assertEqual(got["fullscreen-pinned"]["pageLeft"], got["maximized-pinned"]["pageLeft"])
        self.assertEqual(got["fullscreen-pinned"]["pageLeft"], 300)
        self.assertEqual(got["fullscreen-shown"]["pageLeft"], 0)
        # DOM fullscreen: no panel, no ground, the page has the whole screen.
        dom = got["dom-fullscreen"]
        self.assertEqual((dom["panelDisplay"], dom["groundDisplay"], dom["pageLeft"], dom["pageWidth"]),
                         ("none", "none", 0, 1280), dom)

    def test_negative_without_the_rule_fullscreen_leaves_empty_glass_over_the_page(self):
        # The fixture reproduces the bug: the same sheet less the rule draws the glass and skips the tabs.
        sheet = self.sheet()
        self.assertTrue(self.has_rule(sheet))
        got = self.cascade(sheet.replace(self.RULE, ""))
        bug = got["fullscreen-shown"]
        self.assertEqual((bug["panelVisibility"], bug["contentVisibility"], bug["tabVisible"], bug["tabHit"]),
                         ("visible", "hidden", False, False), bug)
        self.assertGreater(bug["panelRight"], 0, bug)
        # A normal window and a revealed toolbox were never affected.
        self.assertTrue(got["maximized-shown"]["tabVisible"])
        self.assertTrue(got["fullscreen-revealed"]["tabVisible"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
