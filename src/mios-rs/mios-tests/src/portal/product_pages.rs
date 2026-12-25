// AI-hint: The Portal browser's page, tabs, AI features and release gate, as rows of the portal table.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    collections::BTreeSet, error::Error, fs, os::unix::fs::symlink, path::Path, sync::OnceLock,
};

type Got<T> = Result<T, Box<dyn Error>>;

const SETTINGS: &str = "usr/share/mios/mios.toml";
const STARTUP_FILE: &str = "src/mios-portal/install/mios-autoconfig.cfg";
const GECKO: [&str; 3] = ["desktop", "portal", "gecko"];

/// Runs a harness from fixtures/portal on a browser startup file.
fn node(harness: &str, argument: &str, startup: &str) -> Got<Value> {
    if !installed("node") {
        skip("node is not installed")?;
    }
    let script = format!("src/mios-rs/mios-tests/fixtures/portal/{harness}.js");
    let run = run("node")
        .args([&script, argument])
        .input(startup)
        .limit(30);
    Ok(from_str(&run.ok()?)?)
}

type Kept = OnceLock<Result<Value, String>>;
/// The same for the shipped file, run once for all the cases that look at it.
fn shipped(kept: &'static Kept, harness: &str, argument: &str) -> Got<&'static Value> {
    if !installed("node") {
        skip("node is not installed")?;
    }
    let result =
        kept.get_or_init(|| node(harness, argument, text(STARTUP_FILE)).map_err(|e| e.to_string()));
    Ok(result.as_ref().map_err(String::as_str)?)
}
fn beyond() -> Got<&'static Value> {
    static KEPT: Kept = Kept::new();
    shipped(&KEPT, "page_beyond", "")
}
fn started() -> Got<&'static Value> {
    static KEPT: Kept = Kept::new();
    shipped(&KEPT, "browser_startup", "false")
}
fn started_with_models() -> Got<&'static Value> {
    static KEPT: Kept = Kept::new();
    shipped(&KEPT, "browser_startup", "true")
}
fn assistants() -> Got<&'static Value> {
    static KEPT: Kept = Kept::new();
    shipped(&KEPT, "web_assistants", "false")
}
fn question_box() -> Got<&'static Value> {
    static KEPT: Kept = Kept::new();
    shipped(&KEPT, "question_box", "")
}

/// Compares parts of a result, named by JSON pointer, and says every one that differs.
fn expect(got: &Value, wanted: &[(&str, Value)]) -> Check {
    let differ: Vec<String> = wanted
        .iter()
        .map(|(at, want)| (at, got.pointer(at).unwrap_or(&Value::Null), want))
        .filter(|(_, is, want)| is != want)
        .map(|(at, is, want)| format!("{at} is {is}, expected {want}"))
        .collect();
    if differ.is_empty() {
        return Ok(());
    }
    Err(differ.join("\n").into())
}

fn port(name: &str) -> i64 {
    setting(&["ports", name]).as_integer().unwrap()
}
fn model() -> &'static str {
    setting(&["ai", "agent_model"]).as_str().unwrap()
}
fn gecko(path: &[&str]) -> &'static toml::Value {
    setting(&[&GECKO, path].concat())
}

/// A copy of what the renderer, the stager and the release gate read.
fn portal_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for path in files(
        r"^(usr/share/mios/(mios\.toml|theme/templates/.*|portal/icon-512\.png|reference/alias-derivation\.tsv)|src/mios-portal/.*|automation/67-bake-portal\.sh)$",
    ) {
        let to = dir.path().join(path);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(repo().join(path), to).unwrap();
    }
    dir
}
/// Replaces a text that must be there exactly once.
fn swap(whole: &str, old: &str, new: &str) -> String {
    assert_eq!(whole.matches(old).count(), 1, "{old}");
    whole.replace(old, new)
}
fn edit(tree: &Path, path: &str, old: &str, new: &str) {
    let path = tree.join(path);
    let body = fs::read_to_string(&path).unwrap();
    fs::write(path, swap(&body, old, new)).unwrap();
}
fn tool(tree: &Path, name: &str, args: &[&str]) -> Run {
    miosd(name)
        .args(args)
        .env("MIOS_THEME_ROOT", tree)
        .env("MIOS_TOML_ROOT", tree)
        .env("MIOS_VENDOR_TOML", tree.join(SETTINGS))
        .env("MIOS_HOST_TOML", "/nonexistent.toml")
        .env("MIOS_USER_TOML", "/nonexistent.toml")
}
/// The startup file of a Portal with one setting changed.
fn startup_with(old: &str, new: &str) -> Got<String> {
    let tree = portal_tree();
    edit(tree.path(), SETTINGS, old, new);
    tool(
        tree.path(),
        "mios-dotfiles-render",
        &["render", "portal-autoconfig"],
    )
    .ok()?;
    Ok(fs::read_to_string(tree.path().join(STARTUP_FILE))?)
}

fn zen_window(startup: &str, zen: bool, os: &str) -> Got<Value> {
    let steps = json!([["pin", "tabs"], ["fill", true], ["zen", false], ["key"]]);
    let window = json!({"zen": zen, "os": os, "steps": steps});
    node("zen_window", &window.to_string(), startup)
}
const FOOTER: [&str; 5] = [
    "mios-app-portal",
    "mios-app-settings",
    "mios-app-ai-chat",
    "mios-app-terminal",
    "mios-app-fill",
];
/// What a Zen window with the Portal's chrome does not do as it should.
fn zen_faults(window: &Value) -> Vec<&'static str> {
    let layout = |key| gecko(&["layout", key]).as_str().unwrap();
    let endpoint = setting(&["ai", "endpoint"]).as_str().unwrap();
    let endpoint = endpoint.replace("${MIOS_PORTS_AGENT_PIPE}", &port("agent_pipe").to_string());
    let step = |n: usize, fill: bool| {
        let is = &window["out"][n];
        is["fill"] == fill && is["compact"] == fill
    };
    [
        ("runs without errors", window["errors"] == json!([])),
        ("Zen is recognised", window["onZen"] == true),
        (
            "Zen's sidebar is the tab panel",
            window["tabsBox"] == "navigator-toolbox",
        ),
        (
            "the chat box is a panel",
            window["chatBox"] == "sidebar-box",
        ),
        (
            "the chat stands beside the page",
            window["chatParent"] == "browser",
        ),
        ("the pin is on top of the sidebar", window["topPins"] == 1),
        (
            "the apps are in the footer",
            window["footApps"] == json!(FOOTER),
        ),
        (
            "the terminal is the one for Windows",
            window["termKey"] == "ttyd_bash" && layout("term_port_key_windows") == "ttyd_bash",
        ),
        ("fill mode is compact mode", step(1, true)),
        ("compact mode off ends fill mode", step(2, false)),
        ("the key is fill mode", step(3, true)),
        (
            "a pin outlives fill mode",
            [0, 2]
                .iter()
                .all(|n| window["out"][n]["tabs"] == json!([true, true])),
        ),
        (
            "Zen's hover gives way",
            window["defaults"]["zen.view.compact.show-sidebar-and-toolbar-on-hover"] == false,
        ),
        (
            "Zen leaves no gap",
            window["defaults"]["zen.theme.content-element-separation"] == 0,
        ),
        (
            "the chat stays with MiOS AI",
            window["locked"]["browser.smartwindow.endpoint"] == json!(endpoint),
        ),
        (
            "the address bar keeps its row",
            window["navbarFixed"] == true,
        ),
        ("Zen's splitter is hidden", window["splitterHidden"] == true),
        ("the Zen sheet is loaded", window["zenSheetLoaded"] == true),
    ]
    .into_iter()
    .filter_map(|(what, good)| (!good).then_some(what))
    .collect()
}

const PANEL_RULE: &str = "[mios-side] { content-visibility: visible !important; }";
fn panel_sheet() -> Got<String> {
    let sheet = node("panel_sheet", "", text(STARTUP_FILE))?;
    Ok(sheet.as_str().unwrap().into())
}

/// The versions the stager is told, and a staging run.
fn stage(tree: &Path, versions: &str) -> Run {
    write(&tree.join("versions"), versions);
    let [out, list] = ["stage", "versions"].map(|name| tree.join(name).display().to_string());
    let args = ["stage", "--out", &out, "--versions", &list];
    tool(tree, "mios-portal-tree", &args)
}
const VERSIONS: &str = "firefox_version=158.0\nfirefox_revision=aaaa\nsurfer_version=1.14.9\n";

/// What a feature asked its model, all of it asked of MiOS AI on this computer.
fn asked_here<'a>(got: &'a Value, feature: &str) -> Got<&'a [Value]> {
    let local = format!("http://localhost:{}/v1/", port("agent_pipe"));
    let asked = got[feature]["asked"].as_array().ok_or("nothing asked")?;
    assert!(!asked.is_empty(), "{feature} asked nothing");
    for request in asked {
        let url = request["url"].as_str().unwrap_or_default();
        assert!(url.starts_with(&local), "{feature}: {request}");
    }
    Ok(asked)
}

pub const CASES: &[Case] = &[
    ("a page that asks learns once that it is in the Portal, and with which panels", || {
        let told = json!({"attrs": {"data-mios-portal": "tabs chat term"}, "fired": ["mios-portal"]});
        for (asks, events, wanted) in [
            (true, json!(["DOMMetaAdded", "DOMContentLoaded"]), &told),
            (true, json!(["DOMContentLoaded"]), &told),
            (false, json!(["DOMMetaAdded", "DOMContentLoaded"]), &json!({"attrs": {}, "fired": []})),
        ] {
            let page = json!({"meta": asks, "panels": ["tabs", "chat", "term"], "events": events});
            let got = node("page_told", &page.to_string(), text(STARTUP_FILE))?;
            expect(&got, &[("", wanted.clone())])?;
        }
        has(text(STARTUP_FILE), &[r#"(${miosPageView})(${miosPanelOptions.transition}, ${JSON.stringify(["tabs", "chat", ...(sides.includes("bottom") ? ["term"] : [])])});"#])
    }),
    ("what comes next in the page lies under a pinned panel, moves with it and is seldom painted again", || {
        let first = json!(["first", "first", "first", "first"]);
        let at = |y: i32| json!([[0, y], [0, y], [0, y], [0, y]]);
        expect(beyond()?, &[
            // The lower pane from 1400 on with a window's height to spare each way; beside the tabs the page's last strip.
            ("/taken", json!([["first", 0, 400, 20, 1600], ["first", 0, 800, 800, 1400]])),
            ("/shown", first.clone()),
            ("/at", at(600)),
            ("/moved", at(750)),
            ("/still", json!(0)),
            ("/jump", json!([first, "first"])),
            ("/after", json!([2400, 2800])),
            ("/next", json!(2000)),
        ])
    }),
    ("the picture under a panel never outlives its tab", || {
        let none = json!([null, null, null, null]);
        expect(beyond()?, &[
            ("/other", none.clone()),
            ("/late", none.clone()),
            ("/stopped", json!(["first", 0])),
            ("/hidden", json!([none, ["second", 0]])),
        ])
    }),
    ("the browser's AI features ask only MiOS AI, and the startup file runs without an error", || {
        let got = started()?;
        let local = format!("http://localhost:{}/v1/", port("agent_pipe"));
        for feature in ["tools", "chatName", "keyPoints", "groupName", "vectors", "page"] {
            asked_here(got, feature)?;
        }
        expect(got, &[
            ("/errors", json!([])),
            ("/requests", json!([[format!("{local}chat/completions"), model()]])),
            ("/said", json!("local answer")),
            ("/intent", json!("chat")),
        ])
    }),
    ("whatever model the browser chooses, it is MiOS AI, in a record that fits the browser's version", || {
        let records = started()?["records"].as_array().unwrap();
        let mut choices = BTreeSet::new();
        for record in records {
            assert_ne!(record["model"], "cloud");
            if record["model"] == model() {
                expect(record, &[("/version", json!("12.4")), ("/modules", json!("kept"))])?;
            }
            if record["version"] == "12.4" && !record["model_choice_id"].is_null() {
                choices.insert(record["model_choice_id"].as_str().unwrap());
                let named = record["model_details"].as_object().unwrap().values();
                assert!(named.chain([&record["model"]]).all(|name| name == model()), "{record}");
            }
        }
        assert_eq!(choices, BTreeSet::from(["0", "1", "2", "3"]));
        Ok(())
    }),
    ("the chat gets the page's tools only when the setting allows it, and never the browser's web search", || {
        let request = &started()?["tools"]["asked"][0];
        expect(request, &[
            ("/tools", Value::Null),
            ("/tool_choice", Value::Null),
            ("/messages", json!([
                {"role": "system", "content": "The person has this page open: Harbour https://x.example/a"},
                {"role": "user", "content": "x"},
            ])),
        ])?;
        let startup = startup_with("page_tools         = false", "page_tools         = true")?;
        let got = node("browser_startup", "false", &startup)?;
        let request = &asked_here(&got, "tools")?[0];
        assert_eq!(request["messages"].as_array().unwrap().len(), 2);
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        expect(request, &[("/tools/0/function/name", json!("get_page_content"))])
    }),
    ("a small job of the chat starts no tools, and key points come piece by piece", || {
        expect(started()?, &[
            ("/chatName/asked/0/tool_choice", json!("none")),
            ("/keyPoints/asked/0/tool_choice", json!("none")),
            ("/keyPoints/out", json!(["One. ", "Two.", ""])),
            ("/llama", json!(false)),
            ("/canRun", json!(true)),
        ])
    }),
    ("a tab group gets a name and its tabs, and likeness comes from the embedding model", || {
        expect(started()?, &[
            ("/groupName/out", json!([{"generated_text": "Linux News"}])),
            ("/tabs", json!([{"label": "three"}])),
            ("/vectors/asked/0/model", json!(setting(&["ai", "embed_model"]).as_str())),
            ("/vectors/out", json!([[[1], [2]]])),
        ])
    }),
    ("Summarize page carries as much of the page's text as the setting allows", || {
        let got = started()?;
        expect(got, &[
            ("/addresses/0/content", json!("Summarize page: https://x.example/a")),
            ("/page/out/text", json!("about harbours")),
            ("/page/asked/0/tool_choice", json!("none")),
        ])?;
        let asked = got["page"]["asked"][0]["messages"][0]["content"].as_str().unwrap();
        let page = asked.split("\n\n").nth(1).unwrap();
        assert!(page.starts_with("https://x.example/ax"));
        assert_eq!(Some(page.len() as i64), gecko(&["ai", "page_chars"]).as_integer());
        Ok(())
    }),
    ("pages are translated text by text, and an answer that does not fit translates nothing", || {
        let got = started()?;
        expect(got, &[
            ("/languages", json!([
                {"sourceLanguage": "de", "targetLanguage": "en"},
                {"sourceLanguage": "en", "targetLanguage": "fr"},
            ])),
            ("/translation/ready", json!(true)),
            // What was thrown away before its turn is never asked.
            ("/translation/asked", json!([r#"["<b>Hafen</b>"]"#, r#"["Stadt","Land"]"#, r#"["anders"]"#, r#"["weg"]"#])),
        ])?;
        let sent = got["translation"]["sent"].as_array().unwrap();
        for (id, wanted) in [(1, json!("<b>harbour</b>")), (2, Value::Null), (3, Value::Null), (6, Value::Null)] {
            let answer = sent.iter().rev().find(|m| m["translationId"] == id).ok_or("no answer")?;
            assert_eq!(answer["targetText"], wanted, "{id}");
        }
        Ok(())
    }),
    ("speech is written down unless it is turned off", || {
        expect(started()?, &[
            ("/speech/spoken", json!([{"id": 1, "text": "spoken de"}, {"id": 1, "text": null}])),
            ("/speech/everyProcess", json!([true])),
            ("/speech/url", json!("data:")),
        ])
    }),
    ("the browser's settings name MiOS, and nothing is looked up outside", || {
        let got = started()?;
        let texts = got["texts"].as_str().unwrap();
        has(texts, &["managed-notice-nav =\n    .label = MiOS "])?;
        let foreign = regex::Regex::new("= .*(organization|[Cc]hatbot|download to your device)")?;
        assert_eq!(foreign.find(texts).map(|m| m.as_str()), None);
        expect(&got["locked"], &[
            ("/browser.smartwindow.location.enabled", json!(false)),
            ("/places.semanticHistory.smartwindow.featureGate", json!(false)),
            ("/extensions.getAddons.cache.enabled", json!(false)),
        ])
    }),
    ("a question from the page opens the chat panel, not a sidebar of the browser", || {
        expect(started()?, &[
            ("/sidebar", json!({"before": false, "after": true, "opened": ["talk"], "ownTabs": true})),
            ("/launcherExpanded", json!(true)),
            // The Smart Window turned off in the settings turns the chat off.
            ("/off", json!([false, true])),
        ])
    }),
    ("a pinned panel and the conversation come back after a restart, until the person closes them", || {
        expect(started()?, &[
            ("/pin", json!([true, "chat", true, false, ""])),
            ("/conversation", json!(["kept", ["kept"], 0, ""])),
        ])
    }),
    ("the browser's own models are off until a person switches them on, and nobody accepts terms for them", || {
        let consent = ("/chosen/browser.smartwindow.tos.consentTime", Value::Null);
        for got in [started()?, started_with_models()?] {
            assert!(got["chosen"].as_object().unwrap().contains_key("browser.smartwindow.tos.consentTime"));
            expect(got, std::slice::from_ref(&consent))?;
        }
        assert_eq!(gecko(&["ai", "builtin_models"]).as_bool(), Some(false));
        has(text("usr/bin/mios-portal"), &["builtin_models"])?;
        assert!(started()?["chosen"].get("browser.smartwindow.endpoint").is_none());
        expect(started()?, &[("/native", json!([]))])
    }),
    ("switched on, only a chat with such a model reaches the browser's own service", || {
        expect(started_with_models()?, &[
            ("/errors", json!([])),
            ("/native", json!([["https://service.example/v1", "chat"]])),
            ("/local", json!([false, true, true, true])),
            ("/graded", json!([])),
            ("/chosen/browser.smartwindow.endpoint", json!("own value")),
            ("/chosen/browser.smartwindow.searchQuery.endpointURL", json!("own value")),
            ("/chosen/identity.fxaccounts.enabled", json!(true)),
        ])
    }),
    ("MiOS AI stays the default and needs no account", || {
        let got = started_with_models()?;
        let records = got["records"].as_array().unwrap();
        assert!(records.contains(&json!(["0", model()])) && records.contains(&json!(["1", "cloud"])));
        expect(got, &[
            ("/locked/browser.smartwindow.firstrun.modelChoice", json!("0")),
            ("/mios", json!(["mios-local", "mios-local"])),
            ("/unasked", json!(0)),
            ("/maker", json!(["person", "person"])),
            ("/after", json!("mios-local")),
            // Without a sign-in the service is not even asked for a token.
            ("/stranger", json!([null])),
            // Learning follows the person's setting and needs no terms.
            ("/memories", json!([true, false])),
        ])
    }),
    ("pages of this computer and what MiOS AI learned stay here", || {
        let got = started_with_models()?;
        let public = json!([{"url": "https://page.example/"}]);
        let prompt = json!(["x", null, {"memoriesEnabled": false, "contextMentions": public}]);
        assert_eq!(got["https://service.example/v1"], json!([prompt, public, public, [false, true]]));
        for part in &got["http://localhost:8700/v1"].as_array().unwrap()[1..] {
            assert_eq!(part.as_array().unwrap().len(), 2, "{part}");
        }
        Ok(())
    }),
    ("the assistant menu lists MiOS AI first and the others by name and icon, all in view in a low panel", || {
        let web_ui = format!("http://localhost:{}/static/favicon.png", port("open_webui"));
        expect(assistants()?, &[
            ("/rows", json!([
                ["MiOS AI", "chrome://global/skin/icons/highlights.svg", true],
                ["Open WebUI", web_ui, false],
                ["Big Alpha", "chrome://icons/Big Alpha", false],
                ["Zeta", "chrome://icons/Zeta", false],
            ])),
            ("/titles", json!(["On this computer", "On the web"])),
        ])?;
        let height = regex::Regex::new(r"\.mios-assistants \.model-item \{ height: clamp\((\d+)px, \(100vh - (\d+)px\) / 7,")?;
        let found = height.captures(text(STARTUP_FILE)).ok_or("the menu's rows have no height")?;
        let [least, rest] = [1, 2].map(|n| found[n].parse::<f64>().unwrap());
        // As measured: the chat bar under the menu takes 87 px, and the menu has 88 px besides its seven rows.
        for room in [354.0, 395.0] {
            assert!(7.0 * f64::max(least, (room - rest) / 7.0) + 87.0 + 88.0 <= room, "{room}");
        }
        Ok(())
    }),
    ("the web assistants can be turned off in the settings", || {
        let startup = startup_with("web_assistants     = true", "web_assistants     = false")?;
        let got = node("web_assistants", "false", &startup)?;
        assert_eq!(got["rows"].as_array().unwrap().len(), 1);
        expect(&got, &[("/rows/0/0", json!("MiOS AI")), ("/titles", json!([]))])
    }),
    ("a chosen assistant shows its page at once, under a row with its name and the way back", || {
        expect(assistants()?, &[
            ("/chosen", json!([[["https://zeta.example/new", null]], true, "Zeta", "https://zeta.example/new"])),
            ("/header_row", json!(["Back to MiOS AI", "chrome://icons/Zeta", "Zeta",
                "Summarize the open page with Zeta", "Keep this panel open"])),
            ("/backButton", json!([null, "", true])),
        ])
    }),
    ("a question goes into the assistant's text box, and the panel says once that it leaves this computer", || {
        let got = assistants()?;
        let (zeta, start) = ("zeta.example", json!([["https://zeta.example/new", null]]));
        let pages = "two\n\n<pageUrl>https://page.example/a</pageUrl>\n\n<pageUrl>https://page.example/b</pageUrl>";
        let five = json!([start, [[zeta, "send", "five"]]]);
        expect(got, &[
            ("/first/0", json!([])),
            ("/first/1", json!([[zeta, "send", "one"]])),
            // The note goes away with the first answer.
            ("/answered", json!("")),
            // The second question stays in the page and names only the public pages.
            ("/second", json!([[], [[zeta, "send", pages]], ""])),
            // Without auto-submit it goes once with the address.
            ("/header", json!([[["https://alpha.example/", "X-Ask: three\r\n"]], [], "Alpha", true])),
            // The page went to another site: the assistant's own page is loaded again first.
            ("/elsewhere", json!([five, five])),
            ("/typed/0", json!([[zeta, "send", "six"]])),
        ])?;
        has(got["first"][2].as_str().unwrap(), &["This leaves your computer for Zeta: questions, chosen text and page addresses."])?;
        has(got["typed"][1].as_str().unwrap(), &["Press Enter"])
    }),
    ("a question waits for the sign-in at the assistant", || {
        let got = assistants()?;
        expect(got, &[
            ("/renewed", json!([true, [["https://zeta.example/new", null]], []])),
            ("/signIn/0", json!([])),
            ("/signIn/1", json!([])),
            ("/signedIn", json!([[], [["zeta.example", "send", "seven"]]])),
        ])?;
        has(got["signIn"][2].as_str().unwrap(), &["Sign in here"])
    }),
    ("MiOS AI and each assistant keep their own conversation", || {
        expect(assistants()?, &[
            ("/back", json!([null, [true, false, false, false]])),
            ("/mios", json!([["four", "new chat"], []])),
            ("/again", json!([true, []])),
            ("/kept", json!([["https://zeta.example/chat/kept1234", null]])),
            // An old chat with MiOS AI is shown by MiOS AI.
            ("/old", json!([null, ""])),
        ])
    }),
    ("the Open WebUI of this computer may see its pages", || {
        let own = format!("http://localhost:{}", port("open_webui"));
        let asked = "eight\n\n<pageUrl>http://localhost:8700/</pageUrl>";
        expect(assistants()?, &[
            ("/local", json!([[[own, null]], [["localhost", "send", asked]], ""])),
        ])
    }),
    ("selected text goes to the chosen assistant, but a page of this computer to MiOS AI", || {
        expect(assistants()?, &[
            ("/selected", json!([true, [["zeta.example", "send", "What is this"]], []])),
            ("/page", json!([[["zeta.example", "send", "Summarize https://page.example/a"]], ["Summarize "], ""])),
        ])
    }),
    ("only the assistant in view may ask for the microphone, and the model settings are MiOS's", || {
        let settings = format!("http://localhost:{}/configure", port("agent_pipe"));
        expect(assistants()?, &[
            ("/asks", json!([true, false])),
            ("/settings", json!([[settings, "tab"]])),
        ])
    }),
    ("the browser's own models answer in the chat after the sign-in, and MiOS AI when there is none", || {
        static KEPT: Kept = Kept::new();
        let got = shipped(&KEPT, "web_assistants", "true")?;
        let rows = got["rows"].as_array().unwrap().iter().map(|row| &row[0]);
        assert_eq!(json!(rows.collect::<Vec<_>>()), json!(["MiOS AI", "Gemini 3", "Qwen 3", "Open WebUI", "Big Alpha", "Zeta"]));
        expect(got, &[
            ("/titles", json!(["In this chat, through Mozilla", "On this computer", "On the web"])),
            ("/refused", json!([null, "", 1])),
            ("/signedIn", json!(["1", "1", 2])),
            ("/heard", json!(["one", "new chat", "two"])),
            ("/tick", json!(["Gemini 3"])),
            ("/back", json!([null, "", 2])),
            // What MiOS AI has learned is for MiOS AI.
            ("/own", json!([null, "", ["own"]])),
            ("/gone", json!([null, "", ["three"], []])),
        ])
    }),
    ("in the assistant's page a question is sent, or left in the text box when it cannot be", || {
        let left = json!(["typed", "what is it?", ["auto", "focus", "Enter"]]);
        expect(question_box()?, &[
            ("/look/0", json!(true)),
            ("/none/0", json!(false)),
            ("/sent", json!(["sent", "", ["auto"]])),
            ("/notFound", left.clone()),
            ("/broken", left),
            ("/entered", json!(["sent", "", ["auto", "focus", "Enter"]])),
            ("/plain", json!(["sent", "", ["focus", "Enter"]])),
            ("/left", json!(["typed", "what is it?", ["focus"]])),
        ])
    }),
    ("the person's own words in the text box are never sent or lost", || {
        let draft = json!(["typed", "my own words\nwhat is it?", ["focus"]]);
        expect(question_box()?, &[("/draft", draft)])
    }),
    ("a Zen window on Windows has the Portal's chrome, and each broken part is noticed", || {
        let shipped = text(STARTUP_FILE);
        let window = zen_window(shipped, true, "WINNT")?;
        assert_eq!(zen_faults(&window), [""; 0]);
        // Its address bar is not the chat's question box, and hydrateZenChrome alone fills its footer.
        expect(&window, &[("/aiWindow", Value::Null)])?;
        let called = window["calls"].as_array().unwrap();
        assert!(called.contains(&json!("routeSidebarToPanels")));
        assert!(!called.contains(&json!("hydrateSidebarFooter")));

        for (old, new, fault) in [
            (r#"add("tabs", zen ? "navigator-toolbox" :"#, r#"add("tabs", zen ? "sidebar-container" :"#, "Zen's sidebar is the tab panel"),
            (r#"if (box && box.parentNode.id !== "browser") doc.getElementById("browser").append(box);"#, "", "the chat stands beside the page"),
            (r#"win.addEventListener("ZenCompactMode:Toggled", ({ detail }) => layout.fill(Boolean(detail)));"#, "", "compact mode off ends fill mode"),
            ("if (manager && manager.preference !== on) manager.preference = on;", "", "fill mode is compact mode"),
            (r#""WINNT" ? "ttyd_bash""#, r#""WINNT" ? "ttyd_powershell""#, "the terminal is the one for Windows"),
            (r#"miosOnZen && Boolean(win.document.getElementById("zen-main-app-wrapper"))"#, "false", "Zen's sidebar is the tab panel"),
            (r#"(doc.getElementById("zen-sidebar-top-buttons") || tabs.box).append(miosPinButton(doc, tabs));"#, "", "the pin is on top of the sidebar"),
            (r#"["zen.view.compact.show-sidebar-and-toolbar-on-hover", false],"#, "", "Zen's hover gives way"),
            ("try { lockPref(name, miosInferenceEndpoint); }", "try { }", "the chat stays with MiOS AI"),
            ("#navigator-toolbox[mios-side] > #nav-bar { position: relative !important; }", "", "the address bar keeps its row"),
            ("#zen-sidebar-splitter, ", "", "Zen's splitter is hidden"),
            ("encodeURIComponent(miosZenSheet()), win.windowUtils.USER_SHEET);", r#""", win.windowUtils.USER_SHEET);"#, "the Zen sheet is loaded"),
        ] {
            let faults = zen_faults(&zen_window(&swap(shipped, old, new), true, "WINNT")?);
            assert!(faults.contains(&fault), "{fault}: {faults:?}");
        }
        Ok(())
    }),
    ("nothing of Zen reaches the Portal build, and Zen on Linux keeps the Linux terminal", || {
        let terminal = json!(gecko(&["layout", "term_port_key"]).as_str());
        let window = zen_window(text(STARTUP_FILE), false, "Linux")?;
        expect(&window, &[
            ("/errors", json!([])),
            ("/onZen", json!(false)),
            ("/defaults", json!({})),
            ("/locked", json!({})),
            ("/tabsBox", json!("sidebar-container")),
            ("/chatParent", json!("tabbrowser-tabbox")),
            ("/topPins", json!(0)),
            ("/footApps", json!([])),
            ("/zenSheetLoaded", json!(false)),
            ("/termKey", terminal.clone()),
            // Its window still becomes a Smart Window with its own sidebar footer.
            ("/aiWindow", json!("true")),
            ("/calls", json!(["ensureMiOSSmartWindowSubsystem", "allowSidebarInSmartWindow", "routeSidebarToPanels",
                "hydrateSidebarFooter", "offerMiOSAgents", "_startSchedulers"])),
        ])?;
        expect(&zen_window(text(STARTUP_FILE), true, "Linux")?, &[("/termKey", terminal)])
    }),
    ("Zen on Windows runs the Portal's own startup file, byte for byte, and a hand-made change in it is refused", || {
        let target = setting(&["dotfiles", "registry", "portal-autoconfig", "target"]);
        assert_eq!(target.as_str(), Some(STARTUP_FILE));
        assert!(setting(&["bootstrap", "sync", "mirror_files"]).as_array().unwrap().contains(target));
        assert!(text(STARTUP_FILE) == text("usr/lib/mios/portal/mios-autoconfig.cfg"));
        let name = setting(&["browser", "zen", "autoconfig_file"]).as_str().unwrap();
        assert!(name.ends_with(".cfg") && !name.contains('/'), "{name}");
        port(gecko(&["layout", "term_port_key_windows"]).as_str().unwrap());

        let tree = portal_tree();
        let check = || tool(tree.path(), "mios-dotfiles-render", &["check", "portal-autoconfig"]);
        check().ok()?;
        edit(tree.path(), STARTUP_FILE, "const miosOnZen", "const miosOnZenX");
        check().refused("portal-autoconfig").map(drop)
    }),
    ("staging fills the resolved versions into the build copy only", || {
        let tree = portal_tree();
        let read = |path: &str| fs::read_to_string(tree.path().join(path)).unwrap();
        stage(tree.path(), VERSIONS).ok()?;
        expect(&from_str(&read("stage/surfer.json"))?, &[("/version/version", json!("158.0"))])?;
        has(&read("src/mios-portal/surfer.json"), &["@BUILD:firefox_version@"])?;
        let lane = setting(&["desktop", "portal", "builder", "lane"]).as_str().unwrap();
        assert_eq!(read("stage/mozconfig"), read(&format!("src/mios-portal/configs/lanes/{lane}.mozconfig")));
        let brand = gecko(&["brand"]).as_str().unwrap();
        let brand = tree.path().join("stage/configs/branding").join(brand);
        for icon in ["logo.png", "logo-mac.png", "firefox.ico", "firefox64.ico", "logo16.png", "logo512.png"] {
            assert!(brand.join(icon).is_file(), "{icon}");
        }
        assert!(brand.join("content").is_dir());
        let manifest = from_str(&read("stage/mios-portal-stage.json"))?;
        expect(&manifest, &[("/resolved", json!({"firefox_version": "158.0"}))])
    }),
    ("staging refuses a version that is not resolved and a tree that is not rendered again", || {
        let tree = portal_tree();
        stage(tree.path(), "surfer_version=1.14.9\n").refused("@BUILD:firefox_version@")?;
        edit(tree.path(), SETTINGS, r#"short_name   = "Portal""#, r#"short_name   = "Portal X""#);
        stage(tree.path(), VERSIONS).refused("drifted").map(drop)
    }),
    ("an import counts only when every product file is in the engine", || {
        let tree = portal_tree();
        let project = tree.path().join("src/mios-portal");
        let engine = project.join("engine");
        fs::create_dir(&engine)?;
        let import = || tool(tree.path(), "mios-portal-tree", &["check-import", "--project", project.to_str().unwrap()]);
        import().refused("did not place")?;
        for path in files(r"^src/mios-portal/src/").into_iter().filter(|path| !path.ends_with(".patch")) {
            let to = engine.join(path.strip_prefix("src/mios-portal/src/").unwrap());
            fs::create_dir_all(to.parent().unwrap())?;
            symlink(tree.path().join(path), to)?;
        }
        import().ok().map(drop)
    }),
    ("the panels' sheet draws a panel in every window state and hides them all from a video in fullscreen", || {
        let sheet = panel_sheet()?;
        assert!(sheet.lines().any(|line| line.trim() == PANEL_RULE), "{PANEL_RULE}");
        let rules = regex::Regex::new(r"(?s)/\*.*?\*/")?.replace_all(&sheet, "");
        assert!(!regex::Regex::new(r"content-visibility:\s*(hidden|auto)")?.is_match(&rules));
        let hides = r":root\[inDOMFullscreen\] :is\(\[mios-side\], \.mios-ground\) \{\s*display: none !important;";
        assert!(regex::Regex::new(hides)?.is_match(&sheet));
        has(&sheet, &[":root[inDOMFullscreen] #tabbrowser-tabbox { inset: 0 !important; }"])
    }),
    ("in fullscreen a shown panel shows its tabs, a hidden one is away, and without the rule the glass is empty", || {
        let Some(browser) = ["chromium", "chromium-browser", "google-chrome"].into_iter().find(|name| installed(name)) else {
            return skip("chromium is not installed");
        };
        let sheet = panel_sheet()?;
        let mut sheets = vec![sheet.clone()];
        for broken in [
            "",
            "[mios-side] { content-visibility: visible; }",
            ":root:not([inFullscreen]) [mios-side] { content-visibility: visible !important; }",
        ] {
            sheets.push(swap(&sheet, PANEL_RULE, broken));
        }
        let page = text("src/mios-rs/mios-tests/fixtures/portal/fullscreen_panels.html");
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("panels.html");
        write(&file, &swap(page, "@SHEETS@", &json!(sheets).to_string()));
        let seen = run(browser)
            .args(["--headless", "--no-sandbox", "--disable-gpu", "--virtual-time-budget=20000", "--dump-dom"])
            .args([format!("file://{}", file.display())])
            .ok()?;
        let result = seen.split_once("<pre>").and_then(|(_, rest)| rest.split_once("</pre>"));
        let result = result.ok_or("the page wrote no result")?.0;
        let got: Value = from_str(result).map_err(|_| format!("the page failed: {result}"))?;
        for state in ["maximized", "maximizedPinned", "shown", "revealed", "pinned"] {
            let left = if state.to_lowercase().contains("pinned") { 300 } else { 0 };
            expect(&got[0][state], &[
                ("/panel/1", json!("visible")),
                ("/panel/2", json!("visible")),
                ("/tab", json!(true)),
                ("/page/0", json!(left)),
            ])?;
        }
        expect(&got[0], &[
            ("/hidden/panel/1", json!("hidden")),
            ("/hidden/away", json!(true)),
            ("/video/panel/0", json!("none")),
            ("/video/ground", json!("none")),
            ("/video/page", json!([0, 1280])),
        ])?;
        for broken in &got.as_array().unwrap()[1..] {
            expect(broken, &[
                ("/shown/panel/1", json!("visible")),
                ("/shown/panel/2", json!("hidden")),
                ("/shown/away", json!(false)),
                ("/shown/tab", json!(false)),
                ("/maximized/tab", json!(true)),
                ("/revealed/tab", json!(true)),
            ])?;
        }
        Ok(())
    }),
];
