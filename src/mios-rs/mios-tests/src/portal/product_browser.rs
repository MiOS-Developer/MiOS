// AI-hint: The Portal browser's frame, panels and themes, as rows of the portal table.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/fixtures/portal/browser.js
use crate::support::*;
use serde_json::{json, Value};
use std::{error::Error, fs, path::PathBuf};

const TREE: &str = "src/mios-portal";
const TOML: &str = "usr/share/mios/mios.toml";
const STARTUP: &str = "src/mios-portal/install/mios-autoconfig.cfg";
const PREFS: &str = "src/mios-portal/install/browser/defaults/preferences/mios-portal.js";
const POLICIES: &str = "src/mios-portal/install/distribution/policies.json";
const GECKO: [&str; 3] = ["desktop", "portal", "gecko"];

/// A throwaway copy of what renders, stages and gates the browser.
struct Copy(tempfile::TempDir);

impl Copy {
    fn new() -> Copy {
        let copy = Copy(tempfile::tempdir().unwrap());
        for path in files(
            r"(?x)^(src/mios-portal/.*|usr/share/mios/theme/templates/.*|usr/lib/mios/portal/.*
            |usr/share/mios/(mios\.toml|portal/icon-512\.png|reference/alias-derivation\.tsv)
            |usr/bin/mios-portal|automation/67-bake-portal\.sh)$",
        ) {
            let to = copy.path(path);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(repo().join(path), to).unwrap_or_else(|e| panic!("{path}: {e}"));
        }
        copy
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }
    fn edit(&self, path: &str, old: &str, new: &str) {
        let now = self.read(path);
        assert_eq!(now.matches(old).count(), 1, "{path}: {old}");
        write(&self.path(path), &now.replace(old, new));
    }
    /// Changes the value at the end of a unique `key = value` text of mios.toml.
    fn set(&self, key: &str, value: &str) {
        let (name, _) = key.rsplit_once(' ').unwrap();
        self.edit(TOML, key, &format!("{name} {value}"));
    }
    fn here(&self, run: Run) -> Run {
        ["MIOS_THEME_ROOT", "MIOS_TOML_ROOT", "MIOS_DRIFT_ROOT"]
            .iter()
            .fold(run, |run, name| run.env(name, self.0.path()))
            .env("MIOS_VENDOR_TOML", self.path(TOML))
            .env("MIOS_HOST_TOML", "/nonexistent.toml")
            .env("MIOS_USER_TOML", "/nonexistent.toml")
    }
    fn tool(&self, name: &str, args: &[&str]) -> Run {
        let start = repo().join("tools/lib/miosd.sh");
        let run = run("bash").args([start.to_str().unwrap(), name]).args(args);
        self.here(run.dir(self.0.path()))
    }
    fn render(&self, surfaces: &[&str]) -> Run {
        self.tool("mios-dotfiles-render", &[&["render"], surfaces].concat())
    }
    fn check(&self) -> Run {
        self.tool("mios-dotfiles-render", &["check"]).args(SURFACES)
    }
}

/// Every file the settings render for the browser; the last three are what a machine installs.
const SURFACES: [&str; 14] = [
    "portal-surfer",
    "portal-mozconfig-common",
    "portal-mozconfig-linux",
    "portal-mozconfig-windows",
    "portal-lane-artifact",
    "portal-lane-full",
    "portal-branding-prefs",
    "portal-chrome",
    "portal-policies",
    "portal-prefs",
    "portal-autoconfig",
    "portal-policies-installed",
    "portal-prefs-installed",
    "portal-autoconfig-installed",
];

/// Runs one part of the startup file in node; `path` in the input names another file than the shipped one.
fn browser(what: &str, mut input: Value) -> Result<Value, Box<dyn Error>> {
    if !installed("node") {
        skip("node is not installed")?;
    }
    input["what"] = what.into();
    if input["path"].is_null() {
        input["path"] = json!(repo().join(STARTUP));
    }
    let harness = "src/mios-rs/mios-tests/fixtures/portal/browser.js";
    let out = run("node").args(["--no-warnings", harness]);
    Ok(serde_json::from_str(&out.input(&input.to_string()).ok()?)?)
}

fn is(what: &str, got: &Value, wanted: &Value) -> Check {
    if got == wanted {
        return Ok(());
    }
    Err(format!("{what}\n  is     {got}\n  wanted {wanted}").into())
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

/// The text from `from` up to the next `to` after it.
fn part<'a>(whole: &'a str, from: &str, to: &str) -> &'a str {
    let at = whole.find(from).unwrap_or_else(|| panic!("no {from}"));
    let rest = &whole[at..];
    &rest[..rest[from.len()..]
        .find(to)
        .map_or(rest.len(), |end| end + from.len())]
}

fn matches(whole: &str, pattern: &str) -> Check {
    if regex::Regex::new(pattern)?.is_match(whole) {
        return Ok(());
    }
    Err(format!("no match: {pattern}").into())
}

fn gecko(path: &[&str]) -> &'static toml::Value {
    setting(&[&GECKO, path].concat())
}

fn port(key: &str) -> i64 {
    setting(&["ports", key]).as_integer().unwrap()
}

/// The style sheet of the panels with every run of white space as one space.
fn sheet(input: Value) -> Result<String, Box<dyn Error>> {
    let values = browser("values", input)?;
    let words = values["sheet"].as_str().unwrap().split_whitespace();
    Ok(words.collect::<Vec<_>>().join(" "))
}

type Layout = (
    &'static str,
    u32,
    u32,
    &'static str,
    &'static str,
    &'static str,
);
/// Each row: why, the window, its tabs, chat and terminal (S shown, P pinned, - away), the person's sizes, and where each panel lies.
fn layouts(fill: bool, rows: &[Layout]) -> Check {
    let cases = rows.iter().map(|(_, width, height, states, sizes, _)| {
        let sizes: Value = serde_json::from_str(&format!("{{{sizes}}}")).unwrap();
        json!(["places", { "sizes": sizes }, width, height, states, fill])
    });
    let got = browser("layout", json!({ "cases": cases.collect::<Vec<_>>() }))?;
    for ((why, width, height, states, _, wanted), got) in rows.iter().zip(list(&got)) {
        is(
            &format!("{why} ({width}x{height} {states})"),
            got,
            &json!(wanted),
        )?;
    }
    Ok(())
}

/// Layout questions and their answers.
fn answers(rows: &[(Value, Value)]) -> Check {
    let cases: Vec<_> = rows.iter().map(|row| &row.0).collect();
    let got = browser("layout", json!({ "cases": cases }))?;
    rows.iter()
        .zip(list(&got))
        .try_for_each(|((asked, wanted), got)| is(&asked.to_string(), got, wanted))
}

type Steps = (&'static str, &'static str, &'static str);
fn steps(rows: &[Steps]) -> Check {
    let cases: Vec<_> = rows.iter().map(|row| row.1).collect();
    let got = browser("steps", json!({ "cases": cases }))?;
    rows.iter()
        .zip(list(&got))
        .try_for_each(|((why, _, wanted), got)| is(why, got, &json!(wanted)))
}

/// Runs steps in a window and compares what it shows after some of them; `wanted` holds (step, {what: value}).
fn window(input: Value, wanted: &[(usize, Value)]) -> Check {
    let what = input["steps"].to_string();
    let got = browser("window", input)?;
    for (step, wanted) in wanted {
        for (key, value) in wanted.as_object().unwrap() {
            is(
                &format!("{what}: {key} after step {step}"),
                &got["seen"][step][key],
                value,
            )?;
        }
    }
    Ok(())
}

/// The options that sh hands to configure from these mozconfigs, merged in order as Surfer does.
fn configure(mozconfigs: &[String]) -> Run {
    let head = "ac_add_options() { for o; do echo \"$o\"; done; }\nmk_add_options() { :; }\n";
    run("sh").args(["-c", &format!("{head}{}", mozconfigs.join("\n\n"))])
}

fn mozconfigs(os: &str, lane: &str) -> Vec<String> {
    [
        "common/mozconfig",
        &format!("{os}/mozconfig"),
        &format!("lanes/{lane}.mozconfig"),
    ]
    .iter()
    .map(|name| text(&format!("{TREE}/configs/{name}")).to_string())
    .collect()
}

const LINKER: &str = "--enable-linker";

pub const CASES: &[Case] = &[
    ("the browser's chat list names MiOS AI and leaves the person's own entries alone", || {
        let url = "http://localhost:8200";
        let own = json!(["https://operator.example/", {"id": "operator", "name": "Private provider", "custom": {"keep": true}}]);
        let named = json!([url, {"id": "custom", "name": "Operator name", "iconUrl": "", "custom": {"keep": true}}]);
        let empty = json!([url, {"id": null, "name": null, "iconUrl": null, "custom": {"keep": true}}]);
        let mut cases = vec![
            json!({"url": url, "providers": [own]}),
            json!({"url": url, "providers": [named]}),
            json!({"url": url, "providers": [empty]}),
            json!({"url": url, "providers": [[url, {"name": "Operator name"}]]}),
        ];
        for refused in ["javascript:alert(1)", "http://u:p@localhost:8200", "not a URL"] {
            cases.push(json!({"url": refused, "providers": [own]}));
        }
        cases.push(json!({"url": url, "providers": [own], "unsupported": true}));
        cases.push(json!({"url": url, "providers": [own], "throws": true}));
        let got = browser("provider", json!({ "cases": cases }))?;
        for (i, got) in list(&got).iter().enumerate() {
            let taken = json!(i < 4);
            is("first and second call", &json!([got["first"], got["second"]]), &json!([taken, taken]))?;
            is("the second call changes nothing", &got["stable"], &json!(true))?;
            lacks(&got["errors"].to_string(), &["private"])?;
            if i > 3 {
                is("a refused address changes nothing", &got["providers"], &json!([own]))?;
            }
        }
        is("the person's provider", &got[0]["providers"][0], &own)?;
        is("the new provider", &got[0]["providers"][1][1]["name"], &json!("MiOS AI"))?;
        is("a named provider", &got[1]["providers"], &json!([named]))?;
        let half = &got[3]["providers"][0][1];
        is("a half-filled provider", &json!([half["id"], half["name"]]), &json!(["mios", "Operator name"]))?;
        let filled = &got[2]["providers"][0][1];
        is("empty fields", &json!([filled["id"], filled["name"], filled["custom"]]), &json!(["mios", "MiOS AI", {"keep": true}]))
    }),
    ("the Settings page has a field for each web address of the assistants", || {
        let keys = json!(["browser_ai.provider_url", "desktop.portal.gecko.chat_url", "ai.endpoint"]);
        let mut asked = keys.clone();
        asked.as_array_mut().unwrap().push(json!("ai.no_such_setting"));
        is("fields", &browser("fields", json!({"root": repo().canonicalize()?, "keys": asked}))?, &keys)
    }),
    ("the tab panel has buttons for the Portal, AI chat, settings, terminal and fill", || {
        let got = browser("footer", json!({"panels": {"term": {}}}))?;
        let all = ["mios-app-fill", "mios-app-portal", "mios-app-settings", "mios-app-terminal", "viewGenaiChatSidebar"];
        is("buttons", &got["buttons"], &json!(all))?;
        is("what they do", &got["did"], &json!(["viewGenaiChatSidebar", "panel:term", "fill"]))?;
        is("errors", &got["errors"], &json!([]))?;
        let none = browser("footer", json!({"panels": {}}))?;
        let rest: Vec<_> = all.iter().filter(|name| !name.ends_with("terminal")).collect();
        is("no terminal button without its panel", &none["buttons"], &json!(rest))
    }),
    ("the build lock lies in the build folder", || {
        let builder = setting(&["desktop", "portal", "builder"]);
        let lock = std::path::Path::new(builder["heavy_lock"].as_str().unwrap());
        assert_eq!(lock.parent().unwrap().to_str(), builder["work_root"].as_str());
        Ok(())
    }),
    ("the shipped browser files are what the settings render, and what a machine installs", || {
        Copy::new().check().ok()?;
        for path in ["mios-autoconfig.cfg", "distribution/policies.json", "browser/defaults/preferences/mios-portal.js"] {
            assert_eq!(text(&format!("usr/lib/mios/portal/{path}")), text(&format!("{TREE}/install/{path}")), "{path}");
        }
        assert_eq!(
            setting(&["dotfiles", "registry", "portal-mozconfig-windows", "target"]).as_str().unwrap(),
            format!("{TREE}/configs/windows/mozconfig")
        );
        lacks(text(STARTUP), &["@MIOS:"])
    }),
    ("the browser's name, colours, addresses and layout come from the settings", || {
        let surfer: Value = serde_json::from_str(text(&format!("{TREE}/surfer.json")))?;
        for (key, from) in [("name", "name"), ("appId", "app_id"), ("binaryName", "binary")] {
            assert_eq!(surfer[key].as_str(), gecko(&[from]).as_str(), "{key}");
        }
        assert_eq!(surfer["version"]["version"], "@BUILD:firefox_version@");
        let brands = surfer["brands"].as_object().unwrap();
        assert_eq!(brands.keys().map(String::as_str).collect::<Vec<_>>(), [gecko(&["brand"]).as_str().unwrap()]);
        let paint = brands.values().next().unwrap()["backgroundColor"].as_str().unwrap();
        assert!(paint.eq_ignore_ascii_case(setting(&["colors", "bg"]).as_str().unwrap()));
        let home = format!("http://localhost:{}", port("agent_pipe"));
        has(text(STARTUP), &[
            &format!(r#"const miosInferenceEndpoint = "{home}/v1";"#),
            &format!(r#"const miosChatUrl = "http://localhost:{}";"#, port("open_webui")),
        ])?;
        let policies: Value = serde_json::from_str(text(POLICIES))?;
        assert_eq!(policies["policies"]["Homepage"]["URL"], format!("{home}/"));
        assert!(!regex::Regex::new(r"mozilla\.(org|com|net)|firefox\.com")?.is_match(&policies.to_string()));
        // In defaults/pref the browser's own firefox.js would win over every sidebar setting.
        assert!(!repo().join(TREE).join("install/defaults/pref/mios-portal.js").exists());
        let windows = gecko(&["windows"]);
        has(text(PREFS), &[
            r#"pref("sidebar.verticalTabs", true);"#,
            r#"pref("sidebar.position_start", true);"#,
            r#"pref("mios.portal.chat.end", true);"#,
            &format!(r#"pref("widget.windows.mica", {});"#, windows["mica"]),
            &format!(r#"pref("widget.windows.mica.toplevel-backdrop", {});"#, windows["backdrop"]),
        ])?;
        let common = text("src/mios-portal/configs/common/mozconfig");
        has(common, &["ac_add_options --with-distribution-id=${appId}"])?;
        lacks(common, &["MOZ_APP_PROFILE"])?;
        has(text("usr/bin/mios-portal"), &["--profile"])
    }),
    ("every AI feature is on, answers from this computer, and can be turned off by the person", || {
        let policies: Value = serde_json::from_str(text(POLICIES))?;
        let policies = &policies["policies"];
        // Either of these policies would grey the switches out.
        assert!(policies["GenerativeAI"].is_null() && policies["AIControls"].is_null());
        assert_eq!(policies["DisableAppUpdate"], true);
        let prefs = &policies["Preferences"];
        for name in [
            "smartwindow.enabled", "ml.chat.enabled", "ml.linkPreview.enabled", "ml.linkPreview.optin", "tabs.groups.smart.enabled",
            "tabs.groups.smart.userEnabled", "tabs.groups.smart.optin", "translations.enable",
        ] {
            is(name, &prefs[format!("browser.{name}")], &json!({"Value": true, "Status": "default"}))?;
        }
        for name in ["enableAltText", "enableGuessAltText", "enableAltTextModelDownload"] {
            is(name, &prefs[format!("pdfjs.{name}")], &json!({"Value": true, "Status": "default"}))?;
        }
        let endpoint = format!("http://localhost:{}/v1", port("agent_pipe"));
        for name in ["endpoint", "customEndpoint"] {
            is(name, &prefs[format!("browser.smartwindow.{name}")], &json!({"Value": endpoint, "Status": "locked"}))?;
        }
        is("machine learning", &prefs["browser.ml.enable"]["Value"], &json!(true))?;
        // Else the chat's field sends what the person types to the search engine.
        is("search suggestions", &prefs["browser.search.suggest.enabled"]["Value"], &json!(false))?;
        let chat = format!("http://localhost:{}", port("open_webui"));
        is("chat", &prefs["browser.ml.chat.provider"], &json!({"Value": chat, "Status": "default"}))?;
        is("chats", &prefs["browser.ml.chat.providers"], &json!({"Value": "mios", "Status": "locked"}))
    }),
    ("startup shows no panel, and every window offers the assistants", || {
        let whole = text(STARTUP);
        let startup = &whole[whole.rfind("\ntry {").unwrap()..];
        has(startup, &[r#""browser-window-before-show""#, "offerMiOSAgents(win);"])?;
        lacks(startup, &[".show(", ".pin(", "expanded", "-pinned", "-open"])?;
        has(whole, &[r##""#ai-window-browser, .browserStack > browser""##])?;
        let window = browser("window", json!({"size": [1920, 964], "steps": "hide tabs"}))?;
        is("page", &window["seen"][0]["page"], &json!([0, 0, 0, 0]))?;
        is("terminal page", &window["seen"][0]["loaded"], &json!([]))?;
        matches(&sheet(json!({"os": "Linux"}))?, r"(^|\} )\[mios-side\] \{[^}]*visibility: hidden !important;")
    }),
    ("the panels are glass over the page, and every rule about them is in one sheet", || {
        let sheet = sheet(json!({"os": "Linux"}))?;
        // The page is never cut out, only the dimmed picture under a round panel has its shape.
        for rule in sheet.split('}').filter(|rule| rule.contains("clip-path")) {
            has(rule, &[".mios-ground"])?;
        }
        for side in ["left", "right", "bottom"] {
            matches(&sheet, &format!(r"\.mios-ground\.{side}:not\(\.around\)[^{{]*\{{ clip-path: inset\(.* round"))?;
        }
        matches(&sheet, r"\.mios-ground \{[^}]*background: var\(--mios-bg\);")?;
        let panel = sheet.split('}').find(|rule| rule.trim_start().starts_with("[mios-side] {") && rule.contains("z-index")).unwrap();
        matches(panel, r"backdrop-filter: [^;]*blur\(")?;
        // A transition name of its own would blind the glass.
        has(panel, &[
            "view-transition-name: none !important;",
            "background: linear-gradient(var(--mios-fill), var(--mios-fill)), var(--mios-tint) !important;",
        ])?;
        let inset = setting(&["theme", "shell", "inset_px"]);
        has(&sheet, &[
            ".mios-ground.around { background: none; }",
            r#"[mios-side="bottom"] { inset: var(--mios-bottom-inset) !important; translate: var(--mios-bottom-away)"#,
            ".mios-ground.bottom { inset: var(--mios-bottom-ground)",
            r#":root[mios-bottom] [mios-side="bottom"]"#,
            "#mios-term-box > browser {",
            // A page in its own full screen has the whole screen.
            ":root[inDOMFullscreen] :is([mios-side], .mios-ground)",
            // The page never takes the pointer while an edge is dragged.
            ":root[mios-dragging] :is(#tabbrowser-tabbox, [mios-side] browser) { pointer-events: none !important; }",
            &format!("--mios-inset: calc({inset} * var(--mios-px));"),
        ])?;
        matches(&sheet, r#"\.mios-grip:is\(\[edge="left"\], \[edge="right"\]\) \{[^}]*width: var\(--mios-inset\); cursor: col-resize;"#)?;
        matches(&sheet, r#"\.mios-grip\[edge="top"\] \{[^}]*height: var\(--mios-inset\); cursor: row-resize;"#)?;
        let baked = text("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css");
        lacks(baked, &["position: fixed", "backdrop-filter", "::before", ".tabbrowser-tab"])?;
        // The browser paints the theme's colour over both ends of a long conversation; they fade out instead.
        let chat = part(text(STARTUP), r#"url("about:aichatcontent")"#, "`)");
        has(chat, &[".chat-content-wrapper::before, .chat-content-wrapper::after { display: none !important; }"])?;
        matches(chat, r"\[overflowing\] \{\s*mask-image: linear-gradient\(transparent, black \d+px")
    }),
    ("the glass is the desktop's: its frost, its tint and a level for each window state", || {
        let preset = setting(&["desktop", "hyprland", "hyprglass", "presets", "mios"]);
        let passes = preset["blur_iterations"].as_integer().unwrap() as f64;
        let frost = 4.0 * preset["blur_strength"].as_float().unwrap() * passes.sqrt();
        // What mios-gen gives the tab of the window controls.
        assert!((frost - 1.41).abs() < 0.005, "{frost}");
        let dark = &preset["dark"];
        let tint = setting(&["colors", dark["palette_tint"].as_str().unwrap()]).as_str().unwrap();
        let alpha = 100.0 * dark["tint_alpha"].as_float().unwrap();
        let level = |state: &str| {
            let percent = setting(&["theme", "shell", "glass_states", &format!("{state}_pct")]);
            let bg = setting(&["colors", "bg"]).as_str().unwrap();
            format!("--mios-fill: color-mix(in srgb, {bg} {percent}%, transparent);")
        };
        has(&sheet(json!({"os": "Linux"}))?, &[
            &format!("blur(calc({frost} * var(--mios-device-px, 1px)))"),
            &format!("--mios-tint: color-mix(in srgb, {tint} {alpha}%, transparent)"),
            &level("focused"),
            &format!(r#":root[sizemode="maximized"] {{ {}"#, level("maximized")),
            &format!(r#":root[sizemode="fullscreen"] {{ {}"#, level("fullscreen")),
        ])?;
        let sharp = browser("window", json!({"size": [1920, 964], "dpr": 2}))?;
        is("the frost is in screen pixels", &sharp["pixel"], &json!("0.5px"))
    }),
    ("a changed setting is reported as drift and reaches the rendered browser", || {
        let copy = Copy::new();
        let bg = setting(&["colors", "bg"]).as_str().unwrap();
        let old = regex::Regex::new(&format!(r#"(?m)^bg\s*=\s*"{bg}""#))?;
        let toml = copy.read(TOML);
        write(&copy.path(TOML), &old.replace(&toml, "bg = \"#123456\""));
        let home = r#""https://portal.example.ts.net/""#;
        let rows = [
            ("panel_reveal_px      = 24", "31", "revealPx: 31,"),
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
            ("\nbevel_strength = 0.12", "0.13", r#"layer("light", 0.13 *"#),
            ("\nbevel_shadow = 0.12", "0.14", r#"layer("shade", 0.14,"#),
            ("\nbevel_angle = 0.0", "45.0", r#"gradientTransform="rotate(45.0 0.5 0.5)""#),
            ("\nfocused_pct        = 22", "29", "--mios-fill: color-mix(in srgb, #123456 29%"),
            ("\nmaximized_pct      = 22", "31", "--mios-fill: color-mix(in srgb, #123456 31%"),
            ("\nfullscreen_pct     = 22", "33", "--mios-fill: color-mix(in srgb, #123456 33%"),
            ("\nblur_strength = 0.25", "0.5", "const blur = `calc(${4 * 0.5 *"),
            ("\nblur_iterations = 2", "3", "Math.sqrt(3)} * var(--mios-device-px, 1px))`"),
            ("panel_resizable      = true", "false", "resizable: false,"),
            ("term_share           = 0.382", "0.4", "termShare: 0.4,"),
            ("term_min_height_px   = 160", "171", "termMinPx: 171,"),
            ("fill_mode_default    = false", "true", "const miosFillDefault = true;"),
            (r#"fill_key             = "Ctrl+Alt+F""#, r#""Ctrl+Alt+M""#, r#"const miosFillKey = "Ctrl+Alt+M";"#),
            ("\n[theme.windows]\nopacity_pct = 85", "61", "miosWindowsPortalGlassCss(miosHomeUrl, 61);"),
            (r#"home_url_windows   = """#, home, &format!("const own = {home};")),
            // This blur is the desktop's own; it must not reach the frost, checked below.
            ("\n[desktop.hyprland.config.decoration.blur]\nenabled = true\nsize = 10", "17", "pageBlur: 17 * 3,"),
        ];
        for (key, value, _) in &rows {
            copy.set(key, value);
        }
        copy.edit(TOML, "chat_at_end          = true", "chat_at_end          = false");
        copy.edit(TOML, "backdrop         = 2 ", "backdrop         = 1 ");
        let drift = copy.check().refused("portal-prefs")?;
        has(&drift, &["portal-chrome", "portal-autoconfig"])?;
        copy.render(&["portal-prefs", "portal-chrome", "portal-autoconfig"]).ok()?;
        let startup = copy.read(STARTUP);
        for (_, _, rendered) in &rows {
            has(&startup, &[rendered])?;
        }
        has(&copy.read(PREFS), &[
            r#"pref("mios.portal.chat.end", false);"#,
            r#"pref("widget.windows.mica.toplevel-backdrop", 1);"#,
        ])?;
        has(&copy.read("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css"), &["#123456"])?;
        let path = copy.path(STARTUP);
        let frost = format!("blur(calc({} * var(--mios-device-px, 1px)))", 4.0 * 0.5 * 3f64.sqrt());
        has(&sheet(json!({"path": path, "os": "Linux"}))?, &[&frost])?;
        let windows = browser("values", json!({"path": path, "os": "WINNT", "built": "https://other.example/"}))?;
        is("the person's own Windows address", &windows["home"], &serde_json::from_str(home)?)?;
        let low = json!([["places", {}, 1000, 600, "--P"], ["places", {}, 1000, 400, "--P"]]);
        let got = browser("layout", json!({"path": path, "cases": low}))?;
        is("the terminal's share and least height", &got, &json!(["term 0-1000,360-600", "term~ 8-992,221-392"]))
    }),
    ("a template or setting that names something missing does not render", || {
        let copy = Copy::new();
        copy.edit(
            "usr/share/mios/theme/templates/portal-prefs.js.tmpl",
            r#"pref("browser.startup.page", 1);"#,
            r#"pref("x", "@MIOS:desktop.portal.gecko.no_such_key@");"#,
        );
        copy.render(&["portal-prefs"]).refused("no_such_key")?;
        let copy = Copy::new();
        copy.render(&["portal-prefs"]).ok()?;
        let home = "home_url     = \"http://localhost:${MIOS_PORTS_";
        copy.edit(TOML, &format!("{home}AGENT_PIPE}}/\""), &format!("{home}NO_SUCH_PORT}}/\""));
        copy.render(&["portal-prefs"]).refused("unresolved reference")?;
        Ok(())
    }),
    ("a panel shows when the pointer rests at its edge and hides after it left", || {
        steps(&[
            ("away until the pointer comes", "5000", ".."),
            ("shown after 100 ms", "edge 99 1", "..S"),
            ("not when the pointer only passes", "edge 50 away 5000", "..."),
            ("stays while the pointer is inside", "edge 100 panel 5000", ".SS"),
            ("hides 600 ms after it left", "edge 100 away 599 away 1", ".SS."),
            ("coming back keeps it", "edge 100 away 500 panel 5000", ".SSS"),
            ("an open menu holds it", "edge 100 menu+ away 5000 menu- 600", ".SS."),
            ("a dragged tab holds it", "edge 100 drag+ away 5000 drag- 600", ".SS."),
            ("typing holds it", "edge 100 typing+ away 5000 typing- 600", ".SS."),
            ("holding does not show it", "typing+ 5000", ".."),
            ("a click on the page hides it at once", "edge 100 typing+ away leave 0", ".S."),
            ("a click at the edge is for the page", "edge leave edge 5000 away edge 100", "..S"),
            ("one that is turned off stays away", "off edge 5000 show 0", "..."),
            ("the pin holds it", "edge 100 pin away leave 5000", ".SP"),
            ("until it is released", "edge 100 pin away leave 5000 unpin 600", ".SP."),
            ("hiding it takes the pin away", "edge 100 pin away leave 5000 hide 0", ".SP."),
        ])
    }),
    ("fill mode puts the pins aside and gives them back", || {
        steps(&[
            ("pins go and come back, a shown panel stays", "show pin term:show term:pin chat:show all fill all unfill all", ". PSP .S. PSP"),
            ("a pin made in fill mode stays, no other appears", "fill chat:show chat:pin unfill all", ". .P."),
            ("given back every time", "show pin fill hide unfill all fill all unfill all", ". P.. ... P.."),
        ])
    }),
    ("each panel floats over its part of the window, or takes a whole side when pinned", || {
        layouts(false, &[
            ("floating", 1920, 964, "SS-", "", "tabs~ 8-268,184-780 chat~ 1491-1912,184-780"),
            ("floating", 960, 964, "S--", "", "tabs~ 8-235,184-780"),
            ("floating", 960, 964, "-S-", "", "chat~ 585-952,184-780"),
            ("floating", 950, 685, "S--", "", "tabs~ 8-208,131-554"),
            ("floating", 950, 685, "-S-", "", "chat~ 642-942,131-554"),
            ("pinned", 1920, 964, "P--", "", "tabs 0-260,0-964"),
            ("pinned", 1920, 964, "-P-", "", "chat 1499-1920,0-964"),
            ("pinned", 960, 964, "P--", "", "tabs 0-227,0-964"),
            ("pinned", 960, 964, "-P-", "", "chat 593-960,0-964"),
            ("pinned", 950, 685, "P--", "", "tabs 0-200,0-685"),
            ("pinned", 950, 685, "-P-", "", "chat 650-950,0-685"),
            ("a low window keeps the chat at its side", 563, 296, "-S-", "", "chat~ 255-555,36-260"),
            ("both fit", 950, 685, "PP-", "", "tabs 0-200,0-685 chat 650-950,0-685"),
            ("tabs leave a page", 412, 900, "P--", "", "below tabs 0-200,0-900"),
            ("tabs would leave no page, so they float", 390, 900, "P--", "", "below tabs~ 8-208,172-728"),
        ])
    }),
    ("a narrow or upright window has the chat as its lower pane", || {
        layouts(false, &[
            ("edge to edge under the tabs", 768, 1024, "PP-", "", "below tabs 0-200,0-633 chat 0-768,633-1024"),
            ("edge to edge under the tabs", 412, 900, "PP-", "", "below tabs 0-200,0-556 chat 0-412,556-900"),
            ("edge to edge under the tabs", 960, 964, "PP-", "", "below tabs 0-227,0-596 chat 0-960,596-964"),
            ("floating, a gap apart", 768, 1024, "SS-", "", "below tabs~ 8-208,8-617 chat~ 8-760,625-1016"),
            ("floating, a gap apart", 412, 900, "SS-", "", "below tabs~ 8-208,8-540 chat~ 8-404,548-892"),
            ("a floating chat leaves pinned tabs alone", 768, 1536, "PS-", "", "below tabs 0-200,0-1536 chat~ 208-760,941-1528"),
            ("a floating chat leaves pinned tabs alone", 412, 824, "PS-", "", "below tabs 0-200,0-824 chat~ 208-404,501-816"),
            ("a floating chat leaves pinned tabs alone", 960, 1920, "PS-", "", "below tabs 0-227,0-1920 chat~ 235-952,1179-1912"),
        ])
    }),
    ("the terminal lies along the bottom edge and moves no pinned panel", || {
        layouts(false, &[
            ("between pinned tabs and chat", 1920, 964, "PPP", "", "tabs 0-260,0-964 chat 1499-1920,0-964 term 260-1499,596-964"),
            ("floating between them", 1920, 964, "PPS", "", "tabs 0-260,0-964 chat 1499-1920,0-964 term~ 268-1491,588-956"),
            ("away", 1920, 964, "PP-", "", "tabs 0-260,0-964 chat 1499-1920,0-964"),
            ("floating panels keep above it", 1920, 964, "SSP", "", "tabs~ 8-268,8-588 chat~ 1491-1912,8-588 term 0-1920,596-964"),
            ("under a lower pane of chat", 768, 1024, "PPP", "", "below tabs 0-200,0-242 chat 0-768,242-633 term 0-768,633-1024"),
            ("under a lower pane of chat", 960, 964, "PPP", "", "below tabs 0-227,0-228 chat 0-960,228-596 term 0-960,596-964"),
            ("floating in the same order", 768, 1024, "-SS", "", "below chat~ 8-760,226-617 term~ 8-760,625-1016"),
            ("floating in the same order", 960, 964, "-SS", "", "chat~ 585-952,8-580 term~ 8-952,588-956"),
            ("low: the panels lie over it as they are", 800, 300, "SSP", "", "tabs~ 8-208,38-262 chat~ 492-792,38-262 term~ 8-792,132-292"),
            ("low: the panels without it", 800, 300, "SS-", "", "tabs~ 8-208,38-262 chat~ 492-792,38-262"),
            ("pinned where it would leave no page", 412, 900, "PPP", "", "below tabs 0-200,0-556 chat 0-412,556-900 term~ 208-404,204-548"),
            ("pinned where there is room", 412, 1400, "PPP", "", "below tabs 0-200,0-330 chat 0-412,330-865 term 0-412,865-1400"),
            ("a pinned chat stays as it comes", 768, 1024, "PPS", "", "below tabs 0-200,0-633 chat 0-768,633-1024 term~ 208-760,234-625"),
        ])
    }),
    ("in fill mode every panel floats and the page has the whole window", || {
        layouts(true, &[
            ("wide", 1920, 964, "PPP", "", "fill tabs~ 8-268,8-580 chat~ 1491-1912,8-580 term~ 8-1912,588-956"),
            ("upright", 768, 1024, "PPP", "", "below fill tabs~ 8-208,8-218 chat~ 8-760,226-617 term~ 8-760,625-1016"),
            ("phone", 412, 900, "PPP", "", "below fill tabs~ 8-208,8-188 chat~ 8-404,196-540 term~ 8-404,548-892"),
        ])?;
        let window = |prefs: Value, steps: &str, wanted: &[(usize, Value)]| {
            window(json!({"size": [1920, 964], "prefs": prefs, "steps": steps}), wanted)
        };
        window(json!({}), "pin tabs; fill-key; fill-key", &[
            (0, json!({"page": [0, 0, 0, 258], "fill": false, "prefs": {}})),
            (1, json!({"page": [0, 0, 0, 0], "fill": true, "prefs": {"fill": true}})),
            (2, json!({"page": [0, 0, 0, 258], "fill": false, "prefs": {"fill": false}})),
        ])?;
        window(json!({"mios.portal.fill": true}), "pin tabs", &[(0, json!({"page": [0, 0, 0, 0], "fill": true}))])?;
        // The setting is the start of a window; what the person chose last wins over it.
        for (default, stored, fill) in [(false, None, false), (true, None, true), (true, Some(false), false), (false, Some(true), true)] {
            let prefs = stored.map_or(json!({}), |on| json!({"mios.portal.fill": on}));
            let input = json!({"size": [1920, 964], "prefs": prefs, "fillDefault": default, "steps": "hide tabs"});
            self::window(input, &[(0, json!({"fill": fill}))])?;
        }
        let other_key = json!({"size": [1920, 964], "fillKey": "Ctrl+Alt+M", "steps": "fill-key"});
        self::window(other_key, &[(0, json!({"fill": false}))])?;
        is("key and start", &browser("values", json!({"os": "Linux"}))?["fill"], &json!(["Ctrl+Alt+F", false]))?;
        let key = |name: &str, key: &str, code: &str, held: &str| {
            json!(["key", name, {"key": key, "code": code, "ctrlKey": held.contains('c'), "altKey": held.contains('a'),
                "shiftKey": held.contains('s'), "metaKey": held.contains('m')}])
        };
        answers(&[
            (key("Ctrl+Alt+F", "f", "KeyF", "ca"), json!(true)),
            (key("Ctrl+Alt+F", "F", "KeyF", "ca"), json!(true)),
            (key("Ctrl+Alt+F", "\u{192}", "KeyF", "ca"), json!(true)),
            (key("Accel+Alt+F", "f", "KeyF", "ca"), json!(true)),
            (key("Ctrl+Alt+F", "f", "KeyF", "c"), json!(false)),
            (key("Ctrl+Alt+F", "f", "KeyF", "cas"), json!(false)),
            (key("Ctrl+Alt+F", "g", "KeyG", "ca"), json!(false)),
            (key("Ctrl+Alt+F", "f", "KeyF", "cam"), json!(false)),
        ])
    }),
    ("each panel answers to its own edge of the window", || {
        let low = json!({"side": "right", "edge": "bottom"});
        let by_term = json!({"side": "right", "edge": "bottom", "reach": "right"});
        let term = json!({"side": "bottom", "edge": "bottom", "reach": "bottom"});
        // Pinned tabs and chat stand at the corners; the bottom of their columns is theirs.
        let spanned = json!({"side": "bottom", "edge": "bottom", "reach": "bottom", "span": [300, 700]});
        answers(&[
            (json!(["edge", low, 500, 590]), json!(10)),
            (json!(["edge", low, 980, 300]), json!(20)),
            (json!(["edge", {"side": "right", "edge": "right"}, 500, 590]), json!(500)),
            (json!(["edge", term, 500, 590]), json!(10)),
            (json!(["edge", term, 5, 300]), json!(300)),
            (json!(["edge", by_term, 500, 590]), json!(500)),
            (json!(["edge", by_term, 980, 590]), json!(20)),
            (json!(["edge", spanned, 500, 590]), json!(10)),
            (json!(["edge", spanned, 200, 590]), json!(null)),
            (json!(["edge", spanned, 800, 595]), json!(null)),
            (json!(["edge", spanned, 300, 595]), json!(5)),
        ])
    }),
    ("a size of the person's own changes only that panel, within what the page needs", || {
        layouts(false, &[
            ("wider tabs", 1920, 964, "PPP", r#""tabs":333"#, "tabs 0-333,0-964 chat 1499-1920,0-964 term 333-1499,596-964"),
            ("floating", 1920, 964, "SSS", r#""tabs":333,"chat":555,"term":300"#, "tabs~ 8-341,30-626 chat~ 1357-1912,30-626 term~ 8-1912,656-956"),
            ("pinned", 1920, 964, "PPP", r#""tabs":333,"chat":555,"term":300"#, "tabs 0-333,0-964 chat 1365-1920,0-964 term 333-1365,664-964"),
            ("floating lower pane", 768, 1024, "-S-", r#""below":500"#, "below chat~ 8-760,516-1016"),
            ("pinned lower pane", 768, 1024, "-P-", r#""below":500"#, "below chat 0-768,524-1024"),
            ("too small", 1920, 964, "PPP", r#""tabs":50,"chat":50,"term":20"#, "tabs 0-200,0-964 chat 1620-1920,0-964 term 200-1620,804-964"),
            ("too large", 1920, 964, "P-P", r#""tabs":5000,"term":5000"#, "tabs 0-1520,0-964 term 1520-1920,224-964"),
            ("lower pane too small", 768, 1024, "-P-", r#""below":10"#, "below chat 0-768,800-1024"),
            // Sizes kept from a larger window shrink; they never move a panel to another place.
            ("from a larger window", 1200, 800, "PP-", r#""tabs":900,"chat":900,"below":400,"term":600"#, "tabs 0-500,0-800 chat 900-1200,0-800"),
            ("from a larger window", 500, 400, "-P-", r#""tabs":900,"chat":900,"below":400,"term":600"#, "chat 200-500,0-400"),
            ("from a larger window", 600, 800, "-PP", r#""tabs":900,"chat":900,"below":400,"term":600"#, "below chat 0-600,224-624 term 0-600,624-800"),
        ])?;
        let mut cases = Vec::new();
        let windows = [(1920, 964), (960, 964), (768, 1024), (412, 900), (950, 685), (563, 296)];
        for (width, height) in windows {
            for states in ["SSS", "PPP", "PS-", "-PP"] {
                for fill in [false, true] {
                    cases.push((width, height, states, fill));
                }
            }
        }
        let places = |more: Value| {
            let all = cases.iter().map(|(w, h, states, fill)| json!(["places", more, w, h, states, fill]));
            browser("layout", json!({ "cases": all.collect::<Vec<_>>() }))
        };
        let golden = places(json!({}))?;
        let none = json!({"sizes": {"tabs": null, "chat": null, "below": null, "term": null}});
        is("without a size", &places(none)?, &golden)?;
        let off = json!({"resizable": false, "sizes": {"tabs": 333, "chat": 444, "below": 300, "term": 250}});
        is("turned off", &places(off)?, &golden)
    }),
    ("a dragged edge snaps to the golden split and to half the window, and keeps the page usable", || {
        let size = |key: &str, size: f64, golden: u32, whole: u32| json!(["size", key, size, golden, whole]);
        answers(&[
            (size("tabs", 244., 260, 1920), json!(null)),
            (size("tabs", 276., 260, 1920), json!(null)),
            (size("tabs", 243., 260, 1920), json!(243)),
            (size("tabs", 277., 260, 1920), json!(277)),
            (size("term", 466., 368, 964), json!(482)),
            (size("term", 498., 368, 964), json!(482)),
            (size("term", 465., 368, 964), json!(465)),
            (size("chat", 10., 421, 1920), json!(300)),
            (size("chat", 1800., 421, 1920), json!(1520)),
            (size("below", 0., 391, 1024), json!(224)),
            (size("chat", 777.4, 421, 1920), json!(777)),
            // Beside pinned tabs the chat has only what they leave.
            (json!(["size", "chat", 1800, 421, 1920, 1920 - 260]), json!(1920 - 260 - 400)),
        ])
    }),
    ("dragging a panel's inner edge resizes it live and keeps the size", || {
        let golden = json!({"page": [0, 0, 0, 258], "prefs": {}});
        let kept = json!({"mios.portal.size.tabs": 333});
        let wide = |prefs: &Value, steps: &str, wanted: &[(usize, Value)]| {
            window(json!({"size": [1920, 964], "prefs": prefs, "steps": steps}), wanted)
        };
        let upright = |steps: &str, wanted: &[(usize, Value)]| window(json!({"size": [768, 1024], "steps": steps}), wanted);
        let none = json!({});
        wide(&none, "pin tabs; pin chat; down tabs 259 400; move 400 400; move 333 500; up", &[
            (1, json!({"edges": ["right", "left", "top"], "page": [0, 419, 0, 258]})),
            (2, json!({"drag": "col", "resizing": true})),
            // The page's edge follows the pointer, less the gap.
            (3, json!({"page": [0, 419, 0, 398]})),
            (4, json!({"page": [0, 419, 0, 331], "prefs": {}})),
            (5, json!({"drag": null, "prefs": {"size.tabs": 333}})),
        ])?;
        wide(&none, "pin chat; down chat 1500 400; move 1400 400; up", &[(3, json!({"prefs": {"size.chat": 520}}))])?;
        wide(&none, "show term; down term 900 600; move 900 500; up", &[(3, json!({"prefs": {"size.term": 456}}))])?;
        wide(&none, "show tabs; down tabs 267 400; move 400 400; up", &[(3, json!({"prefs": {"size.tabs": 392}}))])?;
        upright("pin chat; down chat 300 633; move 300 600; up", &[
            (0, json!({"edges": ["right", "top", "top"]})),
            (1, json!({"drag": "row"})),
            (3, json!({"drag": null, "prefs": {"size.below": 424}})),
        ])?;
        upright("pin chat; down chat 300 633; move 300 524; up", &[(3, json!({"prefs": {"size.below": 512}}))])?;
        wide(&kept, "pin tabs; dblclick tabs", &[(0, json!({"page": [0, 0, 0, 331]})), (1, golden.clone())])?;
        wide(&kept, "pin tabs; down tabs 332 400; move 265 400; up", &[(3, golden)])?;
        wide(&none, "pin tabs; other tabs 345", &[(1, json!({"page": [0, 0, 0, 343]}))])?;
        let off = json!({"size": [1920, 964], "prefs": kept, "options": {"resizable": false}, "steps": "pin tabs"});
        window(off, &[(0, json!({"edges": [null, null, null], "page": [0, 0, 0, 258]}))])
    }),
    ("the terminal panel loads its page when it is first shown, and has a pin", || {
        let page = json!([["http://localhost/term", "mios-term-box", "browser"]]);
        let steps = "pin tabs; show term; click-pin term; hide term; show term";
        window(json!({"size": [1920, 964], "steps": steps}), &[
            (0, json!({"loaded": []})),
            (1, json!({"loaded": page, "page": [0, 0, 0, 258]})),
            (2, json!({"page": [0, 0, 366, 258]})),
            (4, json!({"loaded": page})),
        ])?;
        for (more, boxes) in [
            (json!({}), json!(["sidebar-container left", "sidebar-box right", "mios-term-box bottom"])),
            (json!({"terminal": false}), json!(["sidebar-container left", "sidebar-box right"])),
            (json!({"zen": true}), json!(["navigator-toolbox left", "sidebar-box right", "mios-term-box bottom"])),
        ] {
            let mut input = json!({"size": [1920, 964]});
            input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            is(&format!("the panels' boxes {more}"), &browser("window", input)?["panels"], &boxes)?;
        }
        let term = part(text(STARTUP), "\nfunction miosTermPanel(", "\n}\n");
        // A page of its own process, and Escape is for the shell in it.
        has(term, &[r#"remote: "true""#, "panel.listed = () => true;"])?;
        lacks(term, &[r#""browsers""#])
    }),
    ("the terminal panel shows the web terminal that the settings name", || {
        let copy = Copy::new();
        let page = |port: i64| json!(format!("http://localhost:{}/portal/terminal/{port}", self::port("agent_pipe")));
        let shown = |os: &str| -> Result<Value, Box<dyn Error>> {
            copy.render(&["portal-autoconfig"]).ok()?;
            Ok(browser("values", json!({"path": copy.path(STARTUP), "os": os}))?["term"].clone())
        };
        let shipped = gecko(&["layout", "term_port_key"]).as_str().unwrap();
        is("shipped", &shown("Linux")?, &page(port(shipped)))?;
        assert_eq!(gecko(&["layout", "term_port_key_windows"]).as_str(), Some("ttyd_bash"));
        copy.set(r#"term_port_key        = "ttyd_bash""#, r#""ttyd_powershell""#);
        is("another", &shown("Linux")?, &page(port("ttyd_powershell")))?;
        is("Windows has its own", &shown("WINNT")?, &page(port("ttyd_bash")))?;
        copy.set(r#"term_port_key        = "ttyd_powershell""#, r#""no_such_port""#);
        is("no such port", &shown("Linux")?, &json!(false))?;
        copy.set(r#"term_port_key        = "no_such_port""#, r#""ttyd_bash""#);
        copy.set("term_enabled         = true", "false");
        is("turned off", &shown("Linux")?, &json!(false))
    }),
    ("only a Windows window of the Portal has the grip and the see-through page", || {
        let look = |more: Value| {
            let mut input = json!({"size": [1920, 964], "prefs": {"browser.tabs.allow_transparent_browser": true}});
            input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            browser("window", input)
        };
        for (more, panels) in [
            (json!({"os": "Linux"}), 3),
            (json!({"os": null}), 3),
            (json!({"os": "WINNT", "zen": true}), 3),
            (json!({"os": "WINNT", "popup": true}), 0),
        ] {
            let got = look(more.clone())?;
            is(&more.to_string(), &json!([got["grips"], list(&got["sheets"]).len(), list(&got["panels"]).len()]), &json!([0, 1, panels]))?;
        }
        let windows = look(json!({"os": "WINNT"}))?;
        is("grip", &windows["grips"], &json!(1))?;
        let layout = gecko(&["layout"]);
        has(windows["sheets"][1].as_str().unwrap(), &[
            "-moz-window-dragging: drag;",
            ":root#main-window { background-color: transparent !important; }",
            &format!("width: {}px;", layout["window_grip_width_px"]),
            &format!("opacity: calc({} / 100);", layout["window_grip_bar_opacity_pct"]),
        ])?;
        let (bg, level) = (setting(&["colors", "bg"]).as_str().unwrap(), setting(&["theme", "windows", "opacity_pct"]));
        has(windows["sheets"][2].as_str().unwrap(), &[
            r#"url-prefix("https://portal.example/")"#,
            &format!("color-mix(in srgb, {bg} {level}%, transparent)"),
        ])?;
        // Any page that is not the Portal, and a level out of range, get no glass.
        let glass = json!([["http://localhost:8640", 85], ["http://example.com/", 85], ["https://u:p@portal.example/", 85],
            ["https://portal.example/", 0], ["not a url", 85]]);
        let got = browser("values", json!({"os": "WINNT", "glass": glass}))?;
        is("glass", &got["glass"], &json!([true, false, false, false, false]))
    }),
    ("on Windows the Portal is the build's https address, elsewhere this computer's", || {
        assert_eq!(gecko(&["home_url_windows"]).as_str(), Some(""));
        let local = format!("http://localhost:{}/", port("agent_pipe"));
        let far = "https://portal.example.ts.net/";
        for (os, built, wanted) in [
            (Some("Linux"), far, local.as_str()),
            (None, "", &local),
            (Some("WINNT"), far, far),
            (Some("WINNT"), "http://portal.example/", &local),
            (Some("WINNT"), "", &local),
        ] {
            let got = browser("values", json!({"os": os, "built": built}))?;
            is(&format!("{os:?} {built}"), &got["home"], &json!(wanted))?;
            let term = format!("{wanted}portal/terminal/{}", port("ttyd_bash"));
            is("the terminal is on the same Portal", &got["term"], &json!(term))?;
        }
        has(text(STARTUP), &[
            "AboutNewTab.newTabURL = miosHomeUrl;",
            r#"defaultPref("browser.startup.homepage", miosHomeUrl);"#,
        ])
    }),
    ("only the full Linux build names a linker", || {
        for (os, lane) in [("linux", "full"), ("windows", "full"), ("linux", "artifact"), ("windows", "artifact")] {
            let options = configure(&mozconfigs(os, lane)).ok()?;
            assert_eq!(options.contains(LINKER), (os, lane) == ("linux", "full"), "{os} {lane}: {options}");
            has(&options, if lane == "full" { &["--disable-lto", "--enable-release"] } else { &["--enable-artifact-builds"] })?;
            lacks(&options, &["--enable-lto"])?;
        }
        has(&configure(&mozconfigs("linux", "full")).ok()?, &["--enable-linker=lld\n"])?;
        let mut unset = mozconfigs("windows", "full");
        unset[1] = unset[1].replace("mios_portal_compile_options=\"\"\n", "");
        configure(&unset).refused("mios_portal_compile_options")?;
        Ok(())
    }),
    ("a staged full build has the mozconfigs of both systems and passes its own check", || {
        let copy = Copy::new();
        let versions = format!("firefox_version=158.0\nfirefox_revision={}\nsurfer_version=1.14.9\n", "a".repeat(40));
        write(&copy.path("versions.txt"), &versions);
        copy.tool("mios-portal-tree", &["stage", "--out", "stage", "--versions", "versions.txt", "--lane", "full"]).ok()?;
        copy.tool("mios-portal-tree", &["verify-stage", "--stage", "stage/mios-portal-stage.json"]).ok()?;
        for os in ["linux", "windows"] {
            let own = copy.read(&format!("stage/configs/{os}/mozconfig"));
            assert_eq!(own, text(&format!("{TREE}/configs/{os}/mozconfig")));
            let merged = [copy.read("stage/configs/common/mozconfig"), own, copy.read("stage/mozconfig")];
            assert_eq!(configure(&merged).ok()?.contains("--enable-linker=lld"), os == "linux", "{os}");
        }
        Ok(())
    }),
];
