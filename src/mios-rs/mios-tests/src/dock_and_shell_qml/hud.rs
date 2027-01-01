// AI-hint: The HUD, reserved edges and the sign-in popup, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    thread,
};

const QML: &str = "usr/share/mios/quickshell";
const FIXTURES: &str = "src/mios-rs/mios-tests/fixtures/dock_and_shell_qml";

fn qml(name: &str) -> &'static str {
    text(&format!("{QML}/{name}.qml"))
}

/// The source without its comments.
fn code(source: &str) -> String {
    let source = Regex::new(r"(?s)/\*.*?\*/")
        .unwrap()
        .replace_all(source, "");
    Regex::new(r"(?m)(^|[^:])//.*$")
        .unwrap()
        .replace_all(&source, "$1")
        .into_owned()
}

/// Runs one suite of shell_logic.js: right on the shipped QML files, and it refuses its list of broken ones.
fn logic(suite: &str, more: &str) -> Check {
    if !installed("node") {
        return skip("node is not installed");
    }
    let script = format!("{FIXTURES}/shell_logic.js");
    run("node").args([&script, suite, QML, more]).ok().map(drop)
}

/// The theme files the shell reads, made from this tree's settings and an optional host layer.
pub fn theme(host: &str) -> Result<(Value, String), Box<dyn Error>> {
    let tmp = tempfile::tempdir()?;
    let at = |name: &str| tmp.path().join(name);
    write(&at("host.toml"), host);
    let engine = format!(
        "#!/bin/sh\nexec bash '{}' mios-dotfiles-render \"$@\"\n",
        repo().join("tools/lib/miosd.sh").display()
    );
    run("bash")
        .args(["usr/libexec/mios/mios-sync-theme", "--bridge-only"])
        .env(
            "MIOS_DOTFILES_RENDER",
            stand_in(tmp.path(), "engine", &engine),
        )
        .env("MIOS_TOML_ROOT", repo())
        .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
        .env("MIOS_HOST_TOML", at("host.toml"))
        .env("MIOS_USER_TOML", at("none"))
        .env("MIOS_HOST_TOML_D", at("none"))
        .env("MIOS_USER_TOML_D", at("none"))
        .env("MIOS_THEME_OUT_DIR", at("out"))
        .ok()?;
    Ok((
        serde_json::from_str(&fs::read_to_string(at("out/theme.json"))?)?,
        fs::read_to_string(at("out/mios-theme.css"))?,
    ))
}

/// What the Portal parts must not do: files ; pattern ; a planted offence.
const FORBIDDEN: &str = r##"
DockExpanded AppLaunch PortalData ServicesView SwarmView ; (?i)Qt\.openUrlExternally\s*\(|\bxdg-open\b|\bgio\s+open\b|\bsensible-browser\b|\bopen_url\b|webPortalFallback|iframe ; execDetached(["xdg-open", "u"])
DockExpanded AppLaunch PortalData ServicesView SwarmView ; (?i)\bWebEngine|\bWebView\b|QtWebEngine|QtWebView ; WebEngineView { }
DockExpanded AppLaunch PortalData ServicesView SwarmView ; (?i)"(?:firefox|chromium|zen|mios-zen)" ; command: ["firefox"]
PortalLoginPopup PortalData PortalLogin PortalSession ; \bFileView\b|\b(?:setText|writeFile|write_text)\s*\( ; FileView { path: "/tmp/token" }
PortalLoginPopup PortalData PortalLogin PortalSession ; \bSettings\s*\{|Qt\.labs\.settings|\blocalStorage\b|\bopenDatabaseSync\b ; localStorage.setItem("token", portal.token)
PortalLoginPopup PortalData PortalLogin PortalSession ; (?i)\b(?:secret-tool|gnome-keyring|kwallet)\b ; command: ["secret-tool", "store"]
PortalLoginPopup PortalData PortalLogin PortalSession ; (?i)\bproperty\s+\w+\s+(?:saved|stored)?password\b ; property string password: "x"
PortalLoginPopup PortalData PortalLogin PortalSession ; (?i)console\.\w+\([^)]*\b(?:password|token|secret)\b ; console.log(portal.token)
PortalLoginPopup PortalData PortalLogin PortalSession ; (?:127\.0\.0\.1|localhost):\d{2,5}|\|\|\s*["']\d{4,5}["'] ; url: "http://127.0.0.1:1234"
PortalLoginPopup PortalData PortalLogin PortalSession ; https?://[^1] ; url: "https://api.example.com/v1"
ServicesView SwarmView ; (?i)https?://|wss?://|\b(?:127\.0\.0\.1|localhost|0\.0\.0\.0)\b|:\d{4,5}\b ; text: "localhost:1234"
ServicesView SwarmView ; #[0-9a-fA-F]{3,8}\b|\bQt\.(?:rgba|rgb|hsla|hsva|hsl|hsv)\s*\( ; color: "#abc"
"##;

/// A stand-in Portal on a free port. It knows one password; the second question for the status finds the session expired.
struct Portal {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
}
impl Portal {
    fn start() -> Result<Portal, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                thread::spawn(move || answer(stream, &log));
            }
        });
        Ok(Portal { port, asked })
    }
}
fn answer(mut stream: TcpStream, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    loop {
        let (mut first, mut line, mut length, mut auth) = (String::new(), String::new(), 0, false);
        if reader.read_line(&mut first)? == 0 {
            return Ok(());
        }
        while reader.read_line(&mut line)? > 2 {
            let lower = line.to_lowercase();
            if let Some(n) = lower.strip_prefix("content-length:") {
                length = n.trim().parse().unwrap_or(0);
            }
            auth |= line.trim_end().ends_with("Bearer the-session-token");
            line.clear();
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let what = format!(
            "{} {}",
            first.rsplit_once(' ').map_or("", |(what, _)| what),
            String::from_utf8_lossy(&body)
        );
        let what = what.trim();
        let mut log = log.lock().unwrap();
        log.push(what.into());
        let stats = log.iter().filter(|a| *a == "GET /portal/stats").count();
        drop(log);
        let (code, reply) = match what {
            "POST /portal/login password=right-pass" => {
                (200, json!({"token": "the-session-token"}))
            }
            "POST /portal/login password=wrong-pass" => {
                (401, json!({"error": "Invalid portal credentials"}))
            }
            _ if !auth => (401, json!({"error": "unauthorized"})),
            "GET /portal/stats" if stats == 2 => (401, json!({"error": "session expired"})),
            "GET /portal/stats" => (
                200,
                json!({"cpu": 12, "services": [
                {"name": "mios-agent-pipe", "state": "active"},
                {"id": 7, "label": "Forge", "systemd_unit": "mios-forge.service", "active": "FAILED", "substate": "exit 1", "port": 8300},
                {"name": "Search", "ok": true, "state": "", "port": 8301}, {"name": "Files", "ok": false, "state": "", "port": 8302}]}),
            ),
            "GET /portal/swarm" => (
                200,
                json!({"nodes": [
                {"agent_id": "a1", "kind": "Head", "session_name": "main", "state": "Working", "load": 0.5}, {"name": "blade-1"}, {"name": "up", "reachable": true}, {"name": "gone", "reachable": false}]}),
            ),
            "GET /portal/service/8300" => (
                200,
                json!({"port": 8300, "ok": false, "container": "mios-forge", "state": "exited", "image": "forge:1", "logs": "1\n2\n3\n4\n5\nlast line\n"}),
            ),
            _ => (404, json!({"error": "not found"})),
        };
        let reply = reply.to_string();
        write!(
            stream,
            "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        )?;
    }
}

/// Runs portal_sign_in.qml in a real Quickshell without a screen: what it saw at each step, and the files it left.
fn sign_in(port: Option<u16>) -> Result<(String, String), Box<dyn Error>> {
    let tmp = tempfile::tempdir()?;
    let (home, config) = (tmp.path().join("home"), tmp.path().join("qs"));
    let runtime = home.join("run");
    fs::create_dir_all(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    for path in files(&format!("^{QML}/")) {
        let to = config.join(path.strip_prefix(QML).unwrap().trim_start_matches('/'));
        fs::create_dir_all(to.parent().unwrap())?;
        fs::copy(repo().join(path), to)?;
    }
    // Without a compositor there are no layer surfaces: the popup becomes a plain window here.
    let layer = Regex::new(r"(?m)^    (WlrLayershell\.|exclusi|anchors\.).*\n")?;
    let popup = layer.replace_all(qml("PortalLoginPopup"), "").replacen(
        "QS.PanelWindow {",
        "QS.FloatingWindow {\n    property alias input: passwordInput",
        1,
    );
    write(&config.join("PortalLoginPopup.qml"), &popup);
    write(
        &config.join("shell.qml"),
        text(&format!("{FIXTURES}/portal_sign_in.qml")),
    );
    let mut shell = run("quickshell")
        .args(["--no-color", "-p"])
        .args([config.join("shell.qml")])
        .dir(&home)
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("QT_QUICK_BACKEND", "software")
        .env("MIOS_TOML_GET", "/bin/false")
        .limit(40);
    if let Some(port) = port {
        shell = shell.env("MIOS_PORTS_AGENT_PIPE", port.to_string());
    }
    let out = shell.ok()?;
    let seen = |l: &str| Some(l.split_once("SAW ")?.1.trim_end().to_owned());
    let saw: Vec<String> = out.lines().filter_map(seen).collect();
    if saw.is_empty() {
        return Err(format!("nothing seen:\n{out}").into());
    }
    let mut left = String::new();
    let mut folders = vec![home];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)?.flatten() {
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                left += &String::from_utf8_lossy(&fs::read(entry.path())?);
            }
        }
    }
    Ok((saw.join("\n"), left))
}

/// The image build's check of C++ that opens update groups: accepts the source, or refuses it saying `why`.
fn update_groups(source: &str, why: Option<&str>) -> Check {
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("x.cpp"), source);
    let check = run("python3")
        .args(["-I", "src/quickshell/check-update-groups.py"])
        .args([dir.path()]);
    match why {
        Some(why) => check.refused(why).map(drop),
        None => check.ok().map(drop),
    }
}

/// What portal_sign_in.qml sees against [`Portal`], and without a port.
const SIGN_IN: &str = r#"
start: shut out [] {"window":true,"rows":0}
asked: open out [] {"window":true,"second":false,"hidden":true}
empty: open out [Enter your Portal password.]
blank: open out [Password is required]
sending: open out [] {"left":""}
refused: open out [Invalid portal credentials]
signed in: shut token in [] {"window":true,"cpu":12,"services":[{"id":"mios-agent-pipe","name":"mios-agent-pipe","unit":"mios-agent-pipe","state":"active","health":"healthy","summary":"active","port":0},{"id":"7","name":"Forge","unit":"mios-forge.service","state":"failed","health":"unhealthy","summary":"exit 1","port":8300},{"id":"Search","name":"Search","unit":"Search","state":"active","health":"healthy","summary":"active","port":8301},{"id":"Files","name":"Files","unit":"Files","state":"inactive","health":"degraded","summary":"inactive","port":8302}],"swarm":[{"id":"a1","name":"a1","role":"head","lane":"main","status":"working","load":"0.5"},{"id":"1","name":"blade-1","role":"worker","lane":"default","status":"idle","load":""},{"id":"2","name":"up","role":"worker","lane":"default","status":"online","load":""},{"id":"3","name":"gone","role":"worker","lane":"default","status":"offline","load":""}],"shown":[4,4]}
a service: shut token in [] {"unfolded":[true,"Does not answer on port 8300\nmios-forge · exited · forge:1\n2\n3\n4\n5\nlast line"],"folded":true}
expired: shut out [session expired] {"ask":true,"detail":null}
signed out: shut out [] {"ask":false,"left":0,"stats":{}}
closed: shut out [] {"window":true}
"#;
const NO_PORT: &str = r#"
no port: shut out [Portal port unavailable. Check [ports].agent_pipe.] {"sent":false,"url":""}
ports: shut out [Portal port unavailable. Check [ports].agent_pipe.] {"urls":["http://127.0.0.1:8123","","",""]}
"#;

pub const CASES: &[Case] = &[
    (
        "lost bar and Dock rows are asked for again, then left alone",
        || logic("guard", ""),
    ),
    (
        "the bar and the Dock reserve the rows the theme gives them",
        || logic("zones", &theme("")?.0["shell"].to_string()),
    ),
    (
        "the bar and the Dock are watched, and answer on the command line",
        || {
            has(
                qml("PanelWindow"),
                &["onRevealChanged: if (reveal) reveal.topSurface = pill"],
            )?;
            has(
                qml("Sidebar"),
                &["if (root.reveal) root.reveal.bottomSurface = dock"],
            )?;
            has(
                qml("EdgeReveal"),
                &[
                    "property var topSurface: null",
                    "property var bottomSurface: null",
                    "onTopSurfaceChanged: reserveSettle.restart()",
                    "onBottomSurfaceChanged: reserveSettle.restart()",
                    r#"target: "reserve-" + (edge.screen ? edge.screen.name : "")"#,
                    "function state(): string",
                    "function reassert(): string",
                ],
            )
        },
    ),
    (
        "the theme files follow the bar, Dock and gap settings of every layer",
        || {
            let (shipped, css) = theme("")?;
            let shell = setting(&["theme", "shell"]);
            assert_eq!(shipped["shell"], serde_json::to_value(shell)?);
            assert_eq!(
                shipped["design"]["bar_px"],
                shipped["shell"]["top_height_px"]
            );
            assert_eq!(
                shipped["design"]["gap_px"],
                shipped["shell"]["edge_margin_px"]
            );
            has(
                &css,
                &[
                    &format!("--mios-bar: {}px;", shell["top_height_px"]),
                    &format!("--mios-gap: {}px;", shell["edge_margin_px"]),
                    &format!("--mios-accent: {};", shipped["accent"].as_str().unwrap()),
                ],
            )?;
            let (changed, css) = theme(
                "[theme.shell]\ntop_height_px = 32\ndock_height_px = 60\nedge_margin_px = 11\n",
            )?;
            let rows = ["top_height_px", "dock_height_px", "edge_margin_px"]
                .map(|k| changed["shell"][k].as_i64());
            assert_eq!(rows, [Some(32), Some(60), Some(11)]);
            has(&css, &["--mios-bar: 32px;", "--mios-gap: 11px;"])
        },
    ),
    (
        "the wheel over the bar steps the volume and shows the percentage",
        || logic("volume", ""),
    ),
    (
        "each battery shows what it belongs to and how full it is",
        || logic("battery", ""),
    ),
    (
        "what does not fit in the HUD goes to More, and the clock stays in the middle",
        || {
            let mobile = setting(&["desktop", "mobile"]);
            assert_eq!(mobile["status_area"]["hide"].as_array(), Some(&vec![]));
            lacks(
                qml("PanelWindow"),
                &["statusCfg.hide", "Sysmon.mobileItems"],
            )?;
            has(
                qml("PanelWindow"),
                &[
                    "headerOn ? statusInset",
                    "Mobile.statusInset(screen.name)",
                    "text: pill.displayMode",
                    "readonly property bool compactHud: true",
                    "model: morePanel.entries",
                ],
            )?;
            logic("fit", &json!(mobile["island_yield"]).to_string())
        },
    ),
    (
        "each output shows its own frame rate, a remote one what its viewer gets",
        || logic("rate", ""),
    ),
    ("Terminals opens the configured terminal", || {
        assert!(!setting(&["desktop", "launch", "terminal_command"])
            .as_array()
            .unwrap()
            .is_empty());
        logic("terminal", "")
    }),
    (
        "the volume settings are on the Settings page and within its limits",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            let keys = [
                "volume_scroll",
                "volume_scroll_step_pct",
                "volume_max_pct",
                "volume_osd_ms",
            ];
            let names = keys.map(|k| format!("desktop.topbar.{k}"));
            let page =
                run("node").args(["--no-warnings", &format!("{FIXTURES}/settings_fields.mjs")]);
            let shown: serde_json::Value =
                serde_json::from_str(&page.input(&serde_json::to_string(&names)?).ok()?)?;
            let fields = names.map(|name| shown[name].to_string());
            let wanted = [
                r#"["switch",null,null]"#,
                r#"["whole",1,25]"#,
                r#"["whole",1,150]"#,
                r#"["whole",0,null]"#,
            ];
            assert_eq!(fields, wanted);
            let topbar = setting(&["desktop", "topbar"]);
            assert!(topbar[keys[0]].is_bool());
            for (key, limits) in keys[1..].iter().zip([1..=25, 1..=150, 0..=i64::MAX]) {
                assert!(
                    limits.contains(&topbar[*key].as_integer().unwrap()),
                    "{key}"
                );
            }
            Ok(())
        },
    ),
    (
        "fullscreen and maximize keys, and focus over fullscreen, reach Hyprland",
        || {
            let config = setting(&[
                "desktop",
                "hyprland",
                "config",
                "misc",
                "on_focus_under_fullscreen",
            ]);
            assert_eq!(
                config.as_integer(),
                Some(2),
                "a focused window comes to the front"
            );
            let radius = setting(&["desktop", "hyprland", "hyprbars", "config", "reveal_radius"])
                .as_integer()
                .unwrap();
            assert!(
                (0..=12).contains(&radius),
                "the window controls react only close by"
            );
            let binds = setting(&["desktop", "hyprland", "bindings"])
                .as_array()
                .unwrap();
            let labels: Vec<&str> = binds
                .iter()
                .filter_map(|b| b.get("label")?.as_str())
                .filter(|l| !l.is_empty())
                .collect();
            let plain = Regex::new("^[A-Z][a-z]")?;
            assert_eq!(
                labels.iter().find(|l| !plain.is_match(l)),
                None,
                "labels read like the keymap"
            );
            // Each key has one binding, with its own action and its own label.
            let keys_are_right = |binds: &[toml::Value]| {
                [
                    ("SUPER + F11", "fullscreen", "Toggle fullscreen"),
                    ("SUPER + SHIFT + F11", "maximized", "Toggle maximized"),
                ]
                .iter()
                .all(|(key, mode, label)| {
                    let of_key: Vec<_> = binds
                        .iter()
                        .filter(|b| b["key"].as_str() == Some(key))
                        .map(|b| json!(b))
                        .collect();
                    of_key
                        == [json!({"key": key, "dispatcher": "window.fullscreen",
                            "args": {"mode": mode, "action": "toggle"}, "label": label})]
                })
            };
            assert!(keys_are_right(binds), "SUPER + F11, SUPER + SHIFT + F11");
            let at = binds
                .iter()
                .position(|b| b["key"].as_str() == Some("SUPER + F11"))
                .unwrap();
            for (field, bad) in [
                ("dispatcher", "window.float"),
                ("label", "Toggle maximized"),
                ("key", "SUPER + F12"),
            ] {
                let mut broken = binds.clone();
                broken[at][field] = bad.into();
                assert!(!keys_are_right(&broken), "{field}");
                broken.push(binds[at].clone());
                assert_eq!(keys_are_right(&broken), field == "key", "twice: {field}");
            }
            const LUA: &str = "usr/share/mios/hyprland/hyprland.lua";
            let root = tree(&["usr/share/mios/mios.toml"]);
            for dir in ["usr/share/mios/hyprland", "etc/skel/.config/hypr"] {
                fs::create_dir_all(root.path().join(dir))?;
            }
            let render = || {
                native("mios-gen")
                    .args(["render-hyprland", "--root"])
                    .args([root.path()])
            };
            render().ok()?;
            let lua = fs::read_to_string(root.path().join(LUA))?;
            assert!(lua == text(LUA), "{LUA} is not what mios.toml renders to");
            for line in [
                r#"hl.bind("SUPER + F11", hl.dsp.window.fullscreen({["mode"] = "fullscreen", ["action"] = "toggle"}))"#,
                r#"hl.bind("SUPER + SHIFT + F11", hl.dsp.window.fullscreen({["mode"] = "maximized", ["action"] = "toggle"}))"#,
                r#"["on_focus_under_fullscreen"] = 2"#,
                &format!(r#"["reveal_radius"] = {radius}"#),
            ] {
                assert_eq!(lua.matches(line).count(), 1, "{line}");
            }
            let toml = text("usr/share/mios/mios.toml");
            let bad = toml.replacen(
                r#"dispatcher = "window.fullscreen", args = { mode = "fullscreen""#,
                r#"dispatcher = "window.fullscreen);bad(", args = { mode = "fullscreen""#,
                1,
            );
            assert_ne!(bad, toml);
            write(&root.path().join("usr/share/mios/mios.toml"), &bad);
            render().refused("dispatcher")?;
            if !installed("luajit") {
                return skip("luajit is not installed");
            }
            run("luajit").args(["-bl", LUA]).ok().map(drop)
        },
    ),
    (
        "stopping the shell leaves the apps it started running",
        || {
            let unit = setting(&["user_units", "mios-shell.service", "Service", "KillMode"]);
            assert_eq!(unit.as_str(), Some("process"));
            let shipped = text("usr/lib/systemd/user/mios-shell.service");
            assert_eq!(unit_values(shipped, "Service", "KillMode"), ["process"]);
            Ok(())
        },
    ),
    (
        "search, the key map and the password prompt are one glass",
        || {
            // The first glass surface with this start is the body; its corner and fill are the shared ones, with no outline.
            // Only the search box, one row high, may be a capsule.
            let fault = |file: &str, source: &str, start: &str| {
                let Some(at) = source.find(start) else {
                    return "no glass body";
                };
                let body: Vec<&str> = source[at..]
                    .lines()
                    .skip(1)
                    .take(12)
                    .map(str::trim)
                    .collect();
                let value = |name: &str| body.iter().find_map(|l| l.strip_prefix(name));
                match () {
                    _ if value("radius:").is_some_and(|r| {
                        !(r.contains("Glass.cornerFor(height)")
                            || file == "Search" && r.contains("Glass.capsule("))
                    }) =>
                    {
                        "own corner"
                    }
                    _ if value("color:").is_some_and(|c| !c.contains("Glass.fill")) => "own fill",
                    _ if body.iter().any(|l| l.contains("outlineColor")) => "own outline",
                    _ => "",
                }
            };
            for (file, start) in [
                (
                    "Search",
                    "GlassSurface {\n        id: box\n        anchors.fill: parent\n",
                ),
                ("Keymap", "GlassSurface {\n        id: card\n"),
                ("SecretPrompt", "GlassSurface {\n            id: modalBox\n"),
            ] {
                let source = qml(file);
                assert_eq!(fault(file, source, start), "", "{file}");
                let capsule = ["own corner", ""][usize::from(file == "Search")];
                for (bad, why) in [
                    ("radius: Glass.capsule(height)\n", capsule),
                    ("radius: theme.radius\n", "own corner"),
                    ("color: theme.bg\n", "own fill"),
                    ("border.color: theme.outlineColor\n", "own outline"),
                ] {
                    assert_eq!(
                        fault(
                            file,
                            &source.replacen(start, &format!("{start}{bad}"), 1),
                            start
                        ),
                        why,
                        "{file}"
                    );
                }
                assert_eq!(
                    fault(
                        file,
                        &source.replacen(start, &start.replace("GlassSurface", "Rectangle"), 1),
                        start
                    ),
                    "no glass body"
                );
            }
            Ok(())
        },
    ),
    (
        "the nested desktop shows the same app menus, when asked",
        || {
            has(
                qml("Nested"),
                &[
                    r#"(QS.Quickshell.env("MIOS_NESTED_TOPBAR_ITEMS") || "clock,fps,workspaces")"#,
                    "MiOS.AppMenu { screen: modelData; shellState: state; reveal: reveal }",
                ],
            )?;
            has(
                qml("AppMenu"),
                &[
                    r#"shellState.topbarShown("app_menu")"#,
                    "component Pill: GlassSurface",
                ],
            )
        },
    ),
    (
        "the password prompt shows its caller's title and message",
        || {
            has(
                qml("SecretPrompt"),
                &[
                    r#"Quickshell.env("MIOS_SECRET_PROMPT_TITLE")"#,
                    r#"Quickshell.env("MIOS_SECRET_PROMPT_MSG")"#,
                ],
            )?;
            lacks(qml("SecretPrompt"), &["Process.env"])
        },
    ),
    (
        "the Quickshell fixes are sound and the image build applies them",
        || {
            const PATCHES: &str = "src/quickshell/patches";
            let group = text("src/quickshell/patches/hyprland-toplevel-update-group.patch");
            // The file before and after the fix, as far as the patch shows it.
            let side = |skip: char| -> String {
                let lines = group.lines().skip_while(|l| !l.starts_with("@@"));
                let shown: String = lines
                    .filter(|l| !l.starts_with(['@', skip]))
                    .map(|l| l.get(1..).unwrap_or("").to_owned() + "\n")
                    .collect();
                format!("void f() {{\n Qt::beginPropertyUpdateGroup();\n{shown}")
            };
            let early = "return inside an open property update group";
            update_groups(&side('+'), Some(early))?;
            // The fixed early return closes the group itself, so only the later leak is judged here.
            let fixed = side('-');
            let (_, rest) = fixed
                .split_once("\t}\n")
                .ok_or("no early return in the patch")?;
            update_groups(&format!("void f() {{\n Qt::beginPropertyUpdateGroup();\n auto g = [=]() {{ return 1; }};\n{rest}"), None)?;
            update_groups(
                "void f() {\n Qt::beginPropertyUpdateGroup();\n}\n",
                Some("never closed"),
            )?;
            let reconnect = text("src/quickshell/patches/hyprland-event-socket-reconnect.patch");
            has(
                reconnect,
                &[
                    "src/wayland/hyprland/ipc/connection.cpp",
                    "scheduleEventReconnect",
                    "QLocalSocket::ClosingState",
                    "refreshToplevels",
                ],
            )?;
            // A refresh keeps nothing that a deleted request or window still owns.
            has(
                text("src/quickshell/patches/hyprland-refresh-use-after-free.patch"),
                &[
                    "-\t\t\tdelete requestSocket;",
                    "-\tthis->bLastIpcObject = object;",
                ],
            )?;
            for name in [
                "hyprland-toplevel-update-group",
                "hyprland-event-socket-reconnect",
                "hyprland-refresh-use-after-free",
            ] {
                let counted = run("git")
                    .args(["apply", "--numstat", &format!("{PATCHES}/{name}.patch")])
                    .ok()?;
                has(&counted, &["src/wayland/hyprland/ipc/"])?;
            }
            has(
                text("automation/66-bake-quickshell.sh"),
                &[
                    r#"python3 -I "$check_tool" "$BUILD_DIR/src""#,
                    r#"git -C "$BUILD_DIR" apply --verbose "$qs_src/patches/hyprland-toplevel-update-group.patch""#,
                    r#"git -C "$BUILD_DIR" apply --verbose "$qs_src/patches/hyprland-event-socket-reconnect.patch""#,
                    r#"git -C "$BUILD_DIR" apply --verbose "$qs_src/patches/hyprland-refresh-use-after-free.patch""#,
                ],
            )
        },
    ),
    (
        "no browser, no kept secret, no fixed address or colour in the Portal parts",
        || {
            for line in FORBIDDEN.trim().lines() {
                let [files, pattern, planted] = line.split(" ; ").collect::<Vec<_>>()[..] else {
                    return Err(format!("not a rule: {line}").into());
                };
                let rule = Regex::new(pattern)?;
                assert!(rule.is_match(planted), "{planted}");
                for file in files.split(' ') {
                    if let Some(found) = rule.find(&code(qml(file))) {
                        return Err(format!("{file}.qml: {}", found.as_str()).into());
                    }
                }
            }
            Ok(())
        },
    ),
    (
        "the Services and Swarm pages use the shared glass and theme colours",
        || {
            let theme = code(qml("Theme"));
            let known = |name: &str| {
                Regex::new(&format!(
                    r"\b(?:property\s+[\w<>.:]+|function)\s+{name}\s*[:(]"
                ))
                .unwrap()
                .is_match(&theme)
            };
            let used = Regex::new(r"\btheme\.([A-Za-z_]\w*)")?;
            assert!(!known("brandCyanFake"));
            for (file, own) in [
                ("ServicesView", "function describe("),
                ("SwarmView", "signal refreshRequested("),
            ] {
                let source = code(qml(file));
                has(
                    &source,
                    &[
                        "\nGlassSurface {",
                        "color: Glass.fill",
                        "required property QtObject portal",
                        "required property QtObject theme",
                        "PortalLogin.request()",
                        own,
                    ],
                )?;
                let names: Vec<&str> = used
                    .captures_iter(&source)
                    .map(|c| c.get(1).unwrap().as_str())
                    .collect();
                assert_eq!(
                    names.iter().find(|n| !known(n)),
                    None,
                    "{file}: no such theme value"
                );
                for colour in [
                    "fg", "subtle", "muted", "success", "warning", "error", "accent",
                ] {
                    assert!(names.contains(&colour), "{file} does not use {colour}");
                    setting(&["colors", colour]);
                }
            }
            Ok(())
        },
    ),
    ("the whole shell signs in to the Portal once", || {
        let dock = code(qml("DockExpanded"));
        let client = Regex::new(r"\bPortalData\s*\{")?;
        for (source, clients) in [
            (&*dock, 0),
            (&code(qml("PortalLoginPopup")), 0),
            (&code(qml("Config")), 0),
            (&code(qml("PortalSession")), 1),
        ] {
            assert_eq!(client.find_iter(source).count(), clients);
        }
        has(
            &dock,
            &[
                "portalData: PortalSession.portal",
                "loginWindow: PortalLogin.promptWindow",
                "ServicesView { portal: portalData;",
                "SwarmView { portal: portalData;",
                r#"AppLaunch.openTerminal("MiOS")"#,
            ],
        )?;
        let config = code(qml("Config"));
        has(
            &config,
            &[
                "portalData: MiOS.PortalSession.portal",
                "MiOS.PortalLoginPopup {",
                "portalData: shellRoot.portalData",
            ],
        )?;
        let ipc = config
            .split(r#"target: "portal""#)
            .nth(1)
            .ok_or("no portal command")?;
        let ipc = &ipc[..ipc.find("\n    }").unwrap()];
        has(
            ipc,
            &[
                "function login()",
                "function toggle()",
                "function close()",
                "function logout()",
            ],
        )
    }),
    ("the sign-in goes to an address the server answers", || {
        let data = code(qml("PortalData"));
        let path = Regex::new(r#"loginPath:\s*"([^"]+)""#)?
            .captures(&data)
            .ok_or("no loginPath")?[1]
            .to_owned();
        let server = text("usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py");
        let posts = |path: &str| server.contains(&format!("@portal_router.post(\"{path}\")"));
        assert!(posts(&path), "{path}");
        assert!(!posts("/login"), "/login is only the page");
        // Everything else the shell asks the Portal for has a page there, asked the same way.
        let ask = Regex::new(r#"_request\("([A-Z]+)", "([^"]+)""#)?;
        let asks: Vec<_> = ask.captures_iter(&data).collect();
        assert!(asks.len() >= 3, "{}", asks.len());
        for asked in asks {
            let start = format!("@portal_router.{}(\"{}", asked[1].to_lowercase(), &asked[2]);
            let known = server.lines().any(|line| {
                line.strip_prefix(&start)
                    .is_some_and(|rest| rest.starts_with(['"', '{']))
            });
            assert!(known, "the Portal has no {}", &asked[0]);
        }
        Ok(())
    }),
    (
        "signing in, a wrong password, an expired session and signing out",
        || {
            if !installed("quickshell") {
                return skip("quickshell is not installed");
            }
            let portal = Portal::start()?;
            let (saw, left) = sign_in(Some(portal.port))?;
            assert_eq!(saw, SIGN_IN.trim());
            let asked = portal.asked.lock().unwrap();
            let logins: Vec<&str> = asked
                .iter()
                .filter_map(|a| a.strip_prefix("POST "))
                .collect();
            let login = |password| format!("/portal/login password={password}");
            assert_eq!(
                logins,
                [
                    login("wrong-pass"),
                    login("right-pass"),
                    login("right-pass")
                ],
                "nothing empty is sent, and a click on a service changes nothing on the server"
            );
            assert!(asked.iter().filter(|a| *a == "GET /portal/swarm").count() >= 2);
            assert!(!left.is_empty(), "Quickshell keeps its log");
            lacks(&left, &["wrong-pass", "right-pass", "the-session-token"])
        },
    ),
    ("without a valid port nobody gets the password", || {
        if !installed("quickshell") {
            return skip("quickshell is not installed");
        }
        let (saw, _) = sign_in(None)?;
        assert_eq!(saw, NO_PORT.trim());
        Ok(())
    }),
];
