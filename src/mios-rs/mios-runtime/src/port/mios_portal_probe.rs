// AI-hint: Checks a built MiOS Portal in a headless instance of its own (temporary profile, memory-capped user scope, Marionette): its panels against the SSOT layout, the page under its pinned panels, its way into web assistants, and that nothing leaves loopback.
// AI-related: usr/share/mios/mios.toml [desktop.portal.gecko], src/mios-rs/mios-runtime/src/port/mios_portal_probe/measure.js, src/mios-rs/mios-tests/src/portal/served_pages.rs, tests/test-portal-probe.py
use crate::support::{config, standard_flags, Outcome};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-portal-probe", main)];

const USAGE: &str = "Probe a MiOS-Portal build headless, in an instance of its own.

  mios-portal-probe layout --out DIR [--app DIR] [--url URL] [--width W] [--height H]
  mios-portal-probe beyond --out DIR [--app DIR] [--width W] [--height H]
  mios-portal-probe assistants --out DIR [--app DIR]
  mios-portal-probe egress --out DIR [--app DIR] [--url URL] [--seconds N] [--plant-url URL]

They start the app from --app (default [desktop.portal.gecko].install_dir) with a fresh profile in
DIR, inside `systemd-run --user --scope` (MemoryMax from --memory, default 3G, no swap), with no
display (the operator's session is never touched), and stop the scope afterwards. Every expectation
comes from the SSOT; nothing is defaulted. Exit 0 only when every check passed; each failure is
printed and recorded in DIR/result.json.

layout: five states (both side panels hidden, the tab panel shown by a pointer at its edge, the same
panel pinned, the chat panel shown by a pointer at the other edge, both hidden again), one screenshot
each. It checks that a hidden panel is not there for the eye or for a click, that a shown one has its
SSOT share of the window, stands on its side and lies on the page, which is seen through its glass,
that a pinned one fills its whole side beside the page, which goes on under it, that the tabs are
vertical, that every app and every part of the chat is inside its panel, and that the screenshots of
opposite states differ.

beyond: what comes next in a page lies under its pinned panels, scrolled, zoomed and in a list too.

assistants: the browser still puts a question into an assistant's text box and sends it.

egress: loads the URL (default home_url) and watches for --seconds (default 45): every socket of
every process in the scope's cgroup is sampled twice a second, and Gecko's own resolver log lists
every host name it resolved. Any non-loopback peer or name fails. It also fails when no browser was
ever tracked (the probe would prove nothing) and when the console shows a `Policies:` error or a
refused preference override. --plant-url opens an extra page: the negative control, which must fail.";

/// The same three that the builder's smoke test rejects (mios-portal-build-inner SMOKE_CONSOLE_FAILURES).
const CONSOLE_FAILURES: [&str; 3] = [
    "console.error: Policies:",
    "Preference not allowed for stability reasons",
    "Ignoring preference override",
];
const FIREFOX_BUILTIN_TOOLS: [&str; 6] = [
    "viewBookmarksSidebar",
    "viewHistorySidebar",
    "viewCustomizeSidebar",
    "viewTabsSidebar",
    "viewMegalistSidebar",
    "viewGenaiChatSidebar",
];
const MEASURE: &str = include_str!("mios_portal_probe/measure.js");
/// A canvas with what the person sees: the pages, and the glass over them. (Without the caret the browser paints it
/// anew, without both.)
const SEEN: &str = r#"
const canvas = document.createElementNS("http://www.w3.org/1999/xhtml", "canvas"), pen = canvas.getContext("2d");
canvas.width = innerWidth; canvas.height = innerHeight;
pen.drawWindow(window, 0, 0, innerWidth, innerHeight, "black",
               pen.DRAWWINDOW_DRAW_VIEW | pen.DRAWWINDOW_DRAW_CARET | pen.DRAWWINDOW_USE_WIDGET_LAYERS);
"#;

fn seconds(time: f64) -> Duration {
    Duration::from_secs_f64(time)
}

// ------------------------------------------------------------------ settings
/// The settings a probe reads: the merged SSOT and the names made from it.
struct Spec {
    settings: Value,
    names: BTreeMap<String, String>,
}
impl Spec {
    fn load() -> Outcome<Self> {
        let spec = Spec {
            settings: serde_json::to_value(config()?)?,
            names: mios_resolver::resolve_env(None)?,
        };
        let layout = spec.at("desktop.portal.gecko.layout")?;
        let needed = [
            "vertical_tabs",
            "tools",
            "chat_at_end",
            "tabs_min_width_px",
            "chat_min_width_px",
            "panel_min_height_px",
            "panel_reveal_px",
            "panel_reveal_delay_ms",
            "panel_transition_ms",
            "uidensity",
            "hide_window_controls",
        ];
        let lacking: Vec<_> = needed
            .into_iter()
            .filter(|key| layout.get(key).is_none())
            .collect();
        if !lacking.is_empty() {
            let lacking = lacking.join(", ");
            return Err(format!("[desktop.portal.gecko.layout] lacks {lacking}").into());
        }
        Ok(spec)
    }
    fn at(&self, dotted: &str) -> Outcome<&Value> {
        self.settings
            .pointer(&format!("/{}", dotted.replace('.', "/")))
            .ok_or_else(|| format!("mios.toml has no {dotted}").into())
    }
    fn number(&self, dotted: &str) -> Outcome<f64> {
        let value = self.at(dotted)?.as_f64();
        value.ok_or_else(|| format!("mios.toml: {dotted} is no number").into())
    }
    fn text(&self, dotted: &str) -> Outcome<&str> {
        let value = self.at(dotted)?.as_str().filter(|text| !text.is_empty());
        value.ok_or_else(|| format!("mios.toml: {dotted} is unset").into())
    }
    fn url(&self, name: &str) -> Outcome<&str> {
        let value = self.names.get(name).map_or("", String::as_str);
        if value.is_empty() || value.contains("${") {
            return Err(format!("{name} does not resolve ({value:?})").into());
        }
        Ok(value)
    }
    fn home_url(&self) -> Outcome<&str> {
        self.url("MIOS_DESKTOP_PORTAL_GECKO_HOME_URL")
    }
}

/// The SSOT's measures of the two side panels.
struct Panels {
    chat_at_end: bool,
    /// Shares of the window: the panels' height, the tabs' width and the chat's.
    height: f64,
    tabs: f64,
    chat: f64,
    tabs_least: f64,
    chat_least: f64,
    height_least: f64,
    gap: f64,
    /// A page's height for its width.
    paper: f64,
    radius: f64,
}
impl Panels {
    fn read(spec: &Spec) -> Outcome<Self> {
        let layout = |key: &str| spec.number(&format!("desktop.portal.gecko.layout.{key}"));
        Ok(Panels {
            chat_at_end: spec.at("desktop.portal.gecko.layout.chat_at_end")? == true,
            height: spec.number("browser.zen.compact_height_ratio")?,
            tabs: spec.number("terminal.desktop.layout.workspace.layout.monitor_share")?,
            chat: spec.number("terminal.desktop.layout.workspace.layout.column_share")?,
            tabs_least: layout("tabs_min_width_px")?,
            chat_least: layout("chat_min_width_px")?,
            height_least: layout("panel_min_height_px")?,
            gap: spec.number("theme.shell.edge_margin_px")?,
            paper: spec.number("desktop.hyprland.placement.aspect")?,
            radius: spec.number("desktop.hyprland.config.decoration.rounding")?,
        })
    }
    /// A panel's size in a landscape window: a golden part of it, never wider than an upright page.
    fn size(&self, chat: bool, width: f64, height: f64) -> (f64, f64) {
        let tall = self.height * height;
        let (share, least, part) = if chat {
            (self.chat, self.chat_least, 1.0)
        } else {
            (self.tabs, self.tabs_least, self.height)
        };
        let most = tall / self.paper * part;
        (
            (share * width).min(most).max(least),
            tall.max(self.height_least),
        )
    }
}

// ------------------------------------------------------------------ Marionette (protocol 3)
struct Marionette {
    socket: BufReader<TcpStream>,
    last: u64,
}
impl Marionette {
    fn connect(port: u16) -> Outcome<Self> {
        let until = Instant::now() + Duration::from_secs(90);
        let socket = loop {
            match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                Ok(socket) => break socket,
                Err(error) if Instant::now() > until => {
                    return Err(format!("marionette port {port} never opened: {error}").into())
                }
                Err(_) => sleep(seconds(0.5)),
            }
        };
        socket.set_read_timeout(Some(Duration::from_secs(120)))?;
        let mut browser = Marionette {
            socket: BufReader::new(socket),
            last: 0,
        };
        browser.receive()?;
        Ok(browser)
    }
    fn receive(&mut self) -> Outcome<Value> {
        let mut length = Vec::new();
        self.socket.read_until(b':', &mut length)?;
        if length.pop() != Some(b':') {
            return Err("marionette closed".into());
        }
        let mut message = vec![0; std::str::from_utf8(&length)?.parse()?];
        self.socket.read_exact(&mut message)?;
        Ok(serde_json::from_slice(&message)?)
    }
    fn command(&mut self, name: &str, params: Value) -> Outcome<Value> {
        self.last += 1;
        let message = json!([0, self.last, name, params]).to_string();
        write!(self.socket.get_mut(), "{}:{message}", message.len())?;
        loop {
            let mut answer = self.receive()?;
            if answer[0] == 1 && answer[1] == self.last {
                return match answer[2].take() {
                    Value::Null => Ok(answer[3].take()),
                    error => Err(format!("{name}: {error}").into()),
                };
            }
        }
    }
    fn script(&mut self, context: &str, script: &str, args: Value) -> Outcome<Value> {
        self.command("Marionette:SetContext", json!({ "value": context }))?;
        let asked = json!({ "script": script, "args": args });
        let mut answer = self.command("WebDriver:ExecuteScript", asked)?;
        Ok(answer.get_mut("value").map(Value::take).unwrap_or_default())
    }
    /// Runs a script in the browser's own window.
    fn window(&mut self, script: &str, args: Value) -> Outcome<Value> {
        self.script("chrome", script, args)
    }
    /// Runs a script in the page.
    fn page(&mut self, script: &str, args: Value) -> Outcome<Value> {
        self.script("content", script, args)
    }
    fn open(&mut self, url: &str) -> Outcome<()> {
        self.command("Marionette:SetContext", json!({ "value": "content" }))?;
        self.command("WebDriver:Navigate", json!({ "url": url }))?;
        Ok(())
    }
    /// Takes a picture of the window into `file` and gives its hash.
    fn picture(&mut self, file: &Path) -> Outcome<String> {
        let url = self.window(&format!("{SEEN}return canvas.toDataURL();"), json!([]))?;
        let picture = url.as_str().and_then(|url| url.split_once(','));
        let picture = picture.ok_or("the browser gave no picture")?.1;
        let picture = base64::engine::general_purpose::STANDARD.decode(picture)?;
        fs::write(file, &picture)?;
        Ok(format!("{:x}", Sha256::digest(&picture)))
    }
    /// A real (native) pointer move into the headless widget: :hover and the panels react exactly as they do under a
    /// mouse. A coordinate in (0, 1) is a fraction of the window, a negative one counts from the far edge, anything
    /// else is CSS pixels.
    fn hover(&mut self, x: f64, y: f64) -> Outcome<()> {
        let script = "const [x,y]=arguments; const wu=window.windowUtils; const s=window.devicePixelRatio;
            const at=(v,n)=> (v > 0 && v < 1) ? v*n : (v < 0 ? n + v : v);
            const X=(window.mozInnerScreenX + at(x, window.innerWidth))*s;
            const Y=(window.mozInnerScreenY + at(y, window.innerHeight))*s;
            wu.sendNativeMouseEvent(X, Y, wu.NATIVE_MOUSE_MESSAGE_MOVE, 0, 0, document.documentElement, null);
            return [X,Y];";
        self.window(script, json!([x, y]))?;
        Ok(())
    }
}

// ------------------------------------------------------------------ the instance
/// One headless app in its own user scope; every process in the scope's cgroup is the app.
struct Instance {
    browser: Option<Marionette>,
    process: Child,
    scope: String,
    /// Every process ever seen in the scope.
    seen: BTreeMap<u32, String>,
    state: Option<String>,
    _profile: tempfile::TempDir,
}
impl Instance {
    fn start(asked: &Asked, spec: &Spec, url: &str, log: bool) -> Outcome<Self> {
        let app = asked.app(spec)?;
        let named = app.join(spec.text("desktop.portal.gecko.binary")?);
        let program = if named.exists() {
            named
        } else {
            app.join("firefox")
        };
        if !fs::metadata(&program)
            .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        {
            return Err(format!("{} is not executable", program.display()).into());
        }
        let profile = tempfile::Builder::new()
            .prefix("profile-")
            .tempdir_in(&asked.out)?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let own = format!("user_pref(\"marionette.port\", {port});\n");
        fs::write(profile.path().join("user.js"), own)?;
        let console = fs::File::create(asked.out.join("console.log"))?;
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let unit = format!("mios-portal-probe-{}-{time}", std::process::id());
        let mut run = Command::new("systemd-run");
        run.args(["--user", "--scope", "--quiet", "--collect", "--unit", &unit])
            .args(["-p", &format!("MemoryMax={}", asked.memory)])
            .args(["-p", "MemorySwapMax=0", "--"])
            .arg(program)
            .args(["--headless", "--marionette", "--remote-allow-system-access"])
            .args(["--no-remote", "--profile"])
            .arg(profile.path())
            .arg(url)
            .envs([
                ("MOZ_HEADLESS", "1"),
                ("MOZ_HEADLESS_WIDTH", &asked.width.to_string()),
                ("MOZ_HEADLESS_HEIGHT", &asked.height.to_string()),
                ("MOZ_DBUS_REMOTE", "0"),
                ("MOZ_CRASHREPORTER_DISABLE", "1"),
                ("MOZ_REMOTE_ALLOW_SYSTEM_ACCESS", "1"),
            ])
            .stdout(console.try_clone()?)
            .stderr(console);
        for name in ["WAYLAND_DISPLAY", "DISPLAY", "MOZ_LOG", "MOZ_LOG_FILE"] {
            run.env_remove(name);
        }
        if log {
            // sync: unbuffered, so a lookup right before quit is on disk (a buffered log lost its tail).
            run.env("MOZ_LOG", "sync,timestamp,nsHostResolver:5")
                .env("MOZ_LOG_FILE", asked.out.join(RESOLVER_LOG));
        }
        let process = run.spawn().map_err(|e| format!("systemd-run: {e}"))?;
        // From here on the scope is stopped however this ends.
        let mut instance = Instance {
            browser: None,
            process,
            scope: format!("{unit}.scope"),
            seen: BTreeMap::new(),
            state: None,
            _profile: profile,
        };
        let mut browser = Marionette::connect(port)?;
        let session = json!({"capabilities": {"alwaysMatch": {"moz:accessibilityChecks": false}}});
        browser.command("WebDriver:NewSession", session)?;
        let started = "return !!(window.gBrowserInit && gBrowserInit.delayedStartupFinished);";
        let until = Instant::now() + Duration::from_secs(60);
        while browser.window(started, json!([]))? != true {
            if Instant::now() > until {
                return Err("browser window never finished delayed startup".into());
            }
            sleep(seconds(0.5));
        }
        instance.browser = Some(browser);
        instance.look();
        Ok(instance)
    }
    fn browser(&mut self) -> Outcome<&mut Marionette> {
        Ok(self.browser.as_mut().ok_or("the browser is gone")?)
    }
    fn systemctl(&self, args: &[&str]) -> String {
        let mut ask = Command::new("systemctl");
        ask.arg("--user").args(args).arg(&self.scope);
        let answer = ask.stderr(Stdio::null()).output();
        answer.map_or_else(
            |_| String::new(),
            |done| String::from_utf8_lossy(&done.stdout).trim().to_owned(),
        )
    }
    fn processes(&self) -> Vec<u32> {
        let group = self.systemctl(&["show", "-p", "ControlGroup", "--value"]);
        if group.is_empty() {
            return Vec::new();
        }
        let list = fs::read_to_string(format!("/sys/fs/cgroup{group}/cgroup.procs"));
        let list = list.unwrap_or_default();
        list.lines().filter_map(|line| line.parse().ok()).collect()
    }
    /// Notes which processes the scope holds now.
    fn look(&mut self) -> Vec<u32> {
        let now = self.processes();
        for process in &now {
            if let Ok(name) = fs::read_to_string(format!("/proc/{process}/comm")) {
                let name = name.trim().to_owned();
                self.seen.entry(*process).or_insert(name);
            }
        }
        now
    }
    fn ends_within(&mut self, time: u64) -> bool {
        let until = Instant::now() + Duration::from_secs(time);
        while Instant::now() < until {
            if !matches!(self.process.try_wait(), Ok(None)) {
                return true;
            }
            sleep(seconds(0.1));
        }
        false
    }
    /// Ends the app and gives what is left of its scope.
    fn stop(&mut self) -> String {
        if let Some(state) = &self.state {
            return state.clone();
        }
        if let Some(browser) = &mut self.browser {
            // The browser may be gone before it answers.
            let _ = browser.command("Marionette:Quit", json!({"flags": ["eForceQuit"]}));
            self.ends_within(20);
        }
        self.systemctl(&["stop"]);
        if !self.ends_within(10) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
        let state = self.systemctl(&["is-active"]);
        let state = if state.is_empty() {
            "gone".into()
        } else {
            state
        };
        self.state.insert(state).clone()
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.stop();
    }
}
fn stopped(state: &str) -> bool {
    ["gone", "inactive", "failed"].contains(&state)
}

// ------------------------------------------------------------------ layout
/// A measure of a box, or `other` when the box or the measure is missing.
fn measure(of: &Value, key: &str, other: f64) -> f64 {
    of[key].as_f64().unwrap_or(other)
}

fn check_footer_tools(name: &str, state: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let none = Vec::new();
    let tools = state["tools"].as_array().unwrap_or(&none);
    let bottom = measure(&state["inner"], "h", 0.0);
    let right = measure(&state["boxes"]["#sidebar-container"], "right", 0.0);
    if tools.len() < 3 {
        let (count, tools) = (tools.len(), &state["tools"]);
        return vec![format!(
            "{name}: apps footer has {count} button(s), expected >= 3 MiOS apps: {tools}"
        )];
    }
    for tool in tools {
        let view = tool["view"].as_str().unwrap_or_default();
        let ours = tool["miosApp"].as_str().is_some_and(|app| !app.is_empty());
        if FIREFOX_BUILTIN_TOOLS.contains(&view) || !view.starts_with("mios-app-") || !ours {
            problems.push(format!(
                "{name}: footer button '{view}' is a Firefox built-in tool, not a MiOS app: {tool}"
            ));
        }
        let at = |key: &str, other: f64| measure(tool, key, other);
        let inside = tool["shown"] == true
            && at("w", 0.0) > 0.0
            && at("h", 0.0) > 0.0
            && at("x", -1.0) >= -0.5
            && at("y", -1.0) >= -0.5
            && at("y", 0.0) + at("h", 0.0) <= bottom + 0.5
            && at("x", 0.0) + at("w", 0.0) <= right + 0.5;
        if !inside {
            problems.push(format!("{name}: footer MiOS app '{view}' is clipped or off-screen (box={tool}, window_h={bottom}, rail_right={right})"));
        }
    }
    problems
}

fn check_chat_surface(state: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let (chat, panel) = (&state["chat"], &state["boxes"]["#sidebar-box"]);
    let bottom = measure(&state["inner"], "h", 0.0);
    let address = chat["href"].as_str().unwrap_or_default();
    let known = [
        "chrome://browser/content/aiwindow/aiWindow.html",
        "chrome://browser/content/genai/chat.html",
    ];
    if chat["loaded"] != true || !known.iter().any(|page| address.starts_with(page)) {
        return vec![format!("chat-shown: chat document not loaded: {chat}")];
    }
    for (key, problem) in [
        (
            "summarizeShown",
            "Firefox 'Summarize page' button (#summarize-button) is still visible",
        ),
        (
            "hasNotFound",
            "chat panel contains 'Not Found' 404 error text",
        ),
        (
            "remoteBrowserShown",
            "nested remote <browser> is still visible in #browser-container",
        ),
    ] {
        if chat[key] == true {
            problems.push(format!("chat-shown: {problem}: {chat}"));
        }
    }
    for (key, least) in [
        ("panel", 150.0),
        ("messages", 150.0),
        ("input", 100.0),
        ("send", 30.0),
    ] {
        let part = &chat[key];
        let at = |key: &str, other: f64| measure(part, key, other);
        let inside = part["shown"] == true
            && at("w", 0.0) >= least
            && at("h", 0.0) >= 20.0
            && at("x", -1.0) >= measure(panel, "x", 0.0) - 2.0
            && at("x", 0.0) + at("w", 0.0) <= measure(panel, "right", 0.0) + 2.0
            && at("y", 0.0) + at("h", 0.0) <= bottom + 2.0;
        if !inside {
            problems.push(format!("chat-shown: chat '{key}' is missing, hidden, or out of #sidebar-box bounds: {part} vs {panel}"));
        }
    }
    if chat["smartWindow"] == true || chat.get("modelSelect").is_some() {
        let menu = &chat["modelSelect"];
        let usable = menu["shown"] == true
            && measure(menu, "w", 0.0) >= 40.0
            && measure(menu, "h", 0.0) >= 18.0
            && menu["miosAi"] == true;
        if !usable {
            problems.push(format!(
                "chat-shown: native Smart Window MiOS-AI model selector invalid or hidden: {menu}"
            ));
        }
    }
    problems
}

/// The two side panels in the states of `layout`.
fn check_panels(states: &Map<String, Value>, wanted: &Panels) -> Vec<String> {
    let mut problems = Vec::new();
    let first = &states["panels-hidden"];
    let (width, height) = (
        measure(&first["inner"], "w", 0.0),
        measure(&first["inner"], "h", 0.0),
    );
    let px = measure(first, "px", 1.0);
    let (tabs, chat) = ("#sidebar-container", "#sidebar-box");
    for (name, shown) in [
        ("panels-hidden", None),
        ("tabs-shown", Some(tabs)),
        ("tabs-pinned", Some(tabs)),
        ("chat-shown", Some(chat)),
        ("panels-hidden-again", None),
    ] {
        let state = &states[name];
        for panel in [tabs, chat] {
            let hidden = &state["boxes"][panel]["hidden"];
            if hidden.as_bool() == Some(shown == Some(panel)) {
                let seen = if *hidden == true { "hidden" } else { "shown" };
                problems.push(format!("{name}: {panel} is {seen}"));
            }
        }
        let mut page = (0.0, width);
        if let Some(panel) = shown {
            let pinned = name == "tabs-pinned";
            let at_left = (panel == tabs) == wanted.chat_at_end;
            let place = &state["boxes"][panel];
            let at = |key: &str, other: f64| measure(place, key, other);
            let mut want = wanted.size(panel == chat, width / px, height / px);
            if pinned {
                want.1 = height / px;
            }
            let size = (at("w", 0.0) / px, at("h", 0.0) / px);
            if (size.0 - want.0).abs().max((size.1 - want.1).abs()) > 1.0 {
                problems.push(format!(
                    "{name}: {panel} is {:.0}x{:.0}, SSOT {:.0}x{:.0}",
                    size.0, size.1, want.0, want.1
                ));
            }
            if (2.0 * at("y", 0.0) + at("h", 0.0) - height).abs() > 2.0 {
                problems.push(format!(
                    "{name}: {panel} is not in the middle of the window's height: {place}"
                ));
            }
            let (side, out) = if at_left {
                ("left", at("x", -1.0))
            } else {
                ("right", width - at("right", width + 1.0))
            };
            let free = |length: f64| if pinned { 0.0 } else { length };
            if (out / px - free(wanted.gap)).abs() > 1.0 {
                problems.push(format!("{name}: {panel} is not on the {side}: {place}"));
            }
            if place["light"] != true || (at("radius", 0.0) / px - free(wanted.radius)).abs() > 0.5
            {
                problems.push(format!(
                    "{name}: {panel} has not the edge of the desktop's windows: {place}"
                ));
            }
            let address = &state["address"];
            let (shown, host) = (address["shown"].as_str(), address["page"].as_str());
            if !shown
                .unwrap_or_default()
                .starts_with(host.unwrap_or("no page"))
            {
                problems.push(format!(
                    "{name}: the address starts with what does not tell pages apart: {address}"
                ));
            }
            if place["glass"] != true {
                problems.push(format!(
                    "{name}: the glass of {panel} does not see the page"
                ));
            }
            if pinned {
                let taken = at("w", 0.0);
                page = (if at_left { taken } else { 0.0 }, width - taken);
            }
            if state["goesOn"] != pinned {
                let wrong = if pinned {
                    "nothing of the page is"
                } else {
                    "the page is drawn a second time"
                };
                problems.push(format!("{name}: {wrong} under {panel}"));
            }
        } else if state["edgesArePage"] != json!([true, true]) {
            let edges = &state["edgesArePage"];
            problems.push(format!(
                "{name}: a hidden panel takes clicks at an edge: {edges}"
            ));
        }
        if state["pageCut"] != false {
            problems.push(format!("{name}: a part of the page is left out"));
        }
        let content = &state["content"];
        let off = [("x", page.0), ("y", 0.0), ("w", page.1), ("h", height)];
        if off
            .iter()
            .any(|(key, want)| (measure(content, key, f64::MAX) - want).abs() > 1.0)
        {
            problems.push(format!(
                "{name}: the page is not at {:.0}, {:.0}x{height}: {content}",
                page.0, page.1
            ));
        }
    }
    problems
}

fn layout(asked: &Asked) -> Outcome<bool> {
    let spec = Spec::load()?;
    let wanted = Panels::read(&spec)?;
    let of = |key: &str| spec.number(&format!("desktop.portal.gecko.layout.{key}"));
    let on = |key: &str| {
        spec.at(&format!("desktop.portal.gecko.layout.{key}"))
            .map(|value| *value == true)
    };
    let chat_url = spec.url("MIOS_DESKTOP_PORTAL_GECKO_CHAT_URL")?;
    let endpoint = spec.url("MIOS_AI_ENDPOINT")?;
    let url = asked.url.as_deref().map_or_else(|| spec.home_url(), Ok)?;
    // A hidden panel has waited and slid out; a shown one has loaded its content.
    let moves = spec.number("theme.shell.dock_hide_delay_ms")?
        + of("panel_reveal_delay_ms")?
        + 3.0 * of("panel_transition_ms")?;
    let settle = 1.5 + moves / 1000.0;
    let near = (of("panel_reveal_px")? / 2.0).floor().max(1.0);
    let (tabs_edge, chat_edge) = if wanted.chat_at_end {
        (near, -near)
    } else {
        (-near, near)
    };
    let pin = r#"document.querySelector("sidebar-main").shadowRoot.querySelector(".mios-pin").click(); return 1;"#;

    let (mut states, mut pictures) = (Map::new(), Map::new());
    let mut instance = Instance::start(asked, &spec, url, false)?;
    sleep(seconds(settle + 2.0));
    for (name, pointer) in [
        ("panels-hidden", Some(0.5)),
        ("tabs-shown", Some(tabs_edge)),
        ("tabs-pinned", None),
        ("chat-shown", Some(chat_edge)),
        ("panels-hidden-again", Some(0.5)),
    ] {
        let browser = instance.browser()?;
        if let Some(x) = pointer {
            browser.hover(0.5, 0.5)?;
            sleep(seconds(settle));
            browser.hover(x, 0.5)?;
        } else {
            browser.window(pin, json!([]))?;
        }
        sleep(seconds(settle));
        states.insert(name.into(), browser.window(MEASURE, json!([]))?);
        let file = asked.out.join(format!("{name}.png"));
        pictures.insert(name.into(), browser.picture(&file)?.into());
        if pointer.is_none() {
            browser.window(pin, json!([]))?;
        }
    }
    let scope = instance.stop();

    let mut problems = check_panels(&states, &wanted);
    let mut check = |passed: bool, problem: String| {
        if !passed {
            problems.push(problem);
        }
    };
    let (hidden, tabs, chat) = (
        &states["panels-hidden"],
        &states["tabs-shown"],
        &states["chat-shown"],
    );
    let prefs = &hidden["prefs"];
    let gone = |place: &Value| place.is_null() || place["hidden"] == true;
    if on("vertical_tabs")? {
        let pref = &prefs["sidebar.verticalTabs"];
        check(
            *pref == true,
            format!("sidebar.verticalTabs is {pref} (SSOT vertical_tabs=true)"),
        );
        let list = &tabs["boxes"]["#vertical-tabs"];
        let there = !gone(list) && measure(list, "w", 0.0) > 0.0 && measure(list, "h", 0.0) > 0.0;
        check(
            there,
            format!("#vertical-tabs is not in the tab panel: {list}"),
        );
        let bar = &hidden["boxes"]["#TabsToolbar"];
        check(
            gone(bar) || measure(bar, "h", 0.0) <= 1.0,
            format!("horizontal #TabsToolbar still rendered: {bar}"),
        );
    }
    check(
        chat["chat"]["smartWindow"] == true,
        format!(
            "chat panel is not running native Smart Window (aiWindow.html): {}",
            chat["chat"]
        ),
    );
    if on("hide_window_controls")? {
        let controls = &hidden["boxes"][".titlebar-buttonbox-container"];
        check(
            gone(controls),
            format!("window controls are rendered: {controls}"),
        );
    }
    if of("uidensity")? == 1.0 {
        let density = &hidden["uidensity"];
        check(
            density == "compact",
            format!("uidensity attribute is {density}, SSOT uidensity=1 (compact)"),
        );
    }
    for (pref, wanted, named) in [
        ("browser.ml.chat.provider", chat_url, "chat_url"),
        ("browser.smartwindow.endpoint", endpoint, "[ai].endpoint"),
    ] {
        let value = &prefs[pref];
        check(
            value == wanted,
            format!("{pref} {value} is not SSOT {named} {wanted:?}"),
        );
    }
    let auto = &hidden["autoconfig"];
    let file = auto["file"].as_str().unwrap_or_default();
    check(
        !file.is_empty() && auto["lockedServer"] == true,
        format!("the autoconfig file did not run (general.config.filename={file:?}, lockPref not applied)"),
    );
    for (one, other) in [
        ("panels-hidden", "tabs-shown"),
        ("panels-hidden-again", "chat-shown"),
    ] {
        check(
            pictures[one] != pictures[other],
            format!("{one} and {other} screenshots are identical"),
        );
    }
    check(
        stopped(&scope),
        format!("probe scope still {scope} after quit"),
    );
    problems.extend(check_footer_tools("tabs-shown", tabs));
    problems.extend(check_chat_surface(chat));

    let shots: Vec<_> = pictures
        .iter()
        .map(|(name, hash)| format!("{name}={:.12}", hash.as_str().unwrap_or_default()))
        .collect();
    let more = format!("; {}; scope {scope}", shots.join(", "));
    asked.report(
        problems,
        json!({
            "app": asked.app(&spec)?, "ssot_layout": spec.at("desktop.portal.gecko.layout")?, "chat_url": chat_url,
            "screenshots": pictures, "states": states, "scope_after": scope,
        }),
        &more,
    )
}

// ------------------------------------------------------------------ beyond
/// The side of a coloured square of the page.
const CELL: f64 = 90.0;

/// A `data:` address that holds this text.
fn data_url(kind: &str, text: &str) -> String {
    let mut url = format!("data:{kind},");
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            url.push(byte.into());
        } else {
            url += &format!("%{byte:02X}");
        }
    }
    url
}

/// A page of coloured squares, larger than the window in both directions: as a page, or as a list inside a page.
fn grid(kind: &str) -> String {
    let row = |row: usize| {
        let stops: Vec<_> = (0..3)
            .map(|at| {
                let colour = ["red", "lime", "blue"][(row + at) % 3];
                let (from, to) = (at as f64 * CELL, (at + 1) as f64 * CELL);
                format!("{colour} {from}px {to}px")
            })
            .collect();
        let stops = stops.join(", ");
        format!("<p style='background: repeating-linear-gradient(90deg, {stops})'></p>")
    };
    let rows: String = (0..60).map(row).collect();
    data_url("text/html", &format!("<style>html, body, main {{ margin: 0; height: 100%; }} .list {{ overflow: auto; }} p {{ margin: 0; width: 3000px; height: {CELL}px; }}</style><main class={kind}>{rows}</main>"))
}

/// Where the page lies and is scrolled to.
struct View {
    x: f64,
    y: f64,
    zoom: f64,
    left: f64,
}

/// The colour at each point of the window is the one that the page has there.
fn check_beyond(name: &str, view: &View, points: &[[f64; 2]], colours: &[Vec<f64>]) -> Vec<String> {
    let (mut seen, mut wrong) = (0, 0);
    for ([x, y], colour) in points.iter().zip(colours) {
        let cells = [view.x + (x - view.left) / view.zoom, view.y + y / view.zoom];
        // A blurred edge says nothing, and neither does what lies beyond the page's own end.
        if cells
            .iter()
            .any(|at| *at < 0.0 || (at / CELL % 1.0 - 0.5).abs() > 0.25)
        {
            continue;
        }
        seen += 1;
        let most = colour.iter().copied().fold(f64::MIN, f64::max);
        let strongest = colour.iter().position(|part| *part == most);
        let square: f64 = cells.iter().map(|at| (at / CELL).floor()).sum();
        wrong += usize::from(strongest != Some(square as usize % 3));
    }
    if seen < 5 {
        vec![format!(
            "{name}: only {seen} points of the page could be compared"
        )]
    } else if wrong > 0 {
        vec![format!(
            "{name}: {wrong} of {seen} points under the panels are not what the page has there"
        )]
    } else {
        Vec::new()
    }
}

fn beyond(asked: &Asked) -> Outcome<bool> {
    let spec = Spec::load()?;
    let mut problems = Vec::new();
    let mut instance = Instance::start(asked, &spec, "about:blank", false)?;
    let browser = instance.browser()?;
    sleep(seconds(3.0));
    browser.window("for (const panel of Object.values(window._miosPanels)) { panel.show(); panel.pin(true); } return 1;", json!([]))?;
    sleep(seconds(2.0));
    for (name, kind, x, y, zoom) in [
        ("top", "page", 0, 0, 1.0),
        ("scrolled", "page", 0, 1234, 1.0),
        ("sideways", "page", 700, 2000, 1.0),
        ("zoomed", "page", 400, 1000, 1.5),
        ("list", "list", 0, 1500, 1.0),
    ] {
        browser.open(&grid(kind))?;
        let zoomed = "window.windowUtils.setResolutionAndScaleTo(arguments[0]);";
        browser.command(
            "WebDriver:ExecuteScript",
            json!({"sandbox": "system", "args": [zoom], "script": zoomed}),
        )?;
        browser.page(
            "(document.querySelector('.list') || window).scrollTo(arguments[0], arguments[1]);",
            json!([x, y]),
        )?;
        sleep(seconds(2.5));
        let page = browser.page(
            "const list = document.querySelector('.list'), v = visualViewport;
             return {x: v.pageLeft, y: v.pageTop + (list ? list.scrollTop : 0), zoom: v.scale * devicePixelRatio};",
            json!([]),
        )?;
        let place = browser.window(
            r#"const g = [...document.querySelectorAll(".mios-ground:not(.around)")].map(e => e.getBoundingClientRect());
             return {left: gBrowser.selectedBrowser.getBoundingClientRect().x, dpr: devicePixelRatio,
                     boxes: g.map(r => [r.x, r.y, r.width, r.height])};"#,
            json!([]),
        )?;
        let told = |of: &Value, key: &str| {
            let value = of[key].as_f64();
            value.ok_or_else(|| format!("{name}: the browser did not tell {key}"))
        };
        let view = View {
            x: told(&page, "x")?,
            y: told(&page, "y")?,
            zoom: told(&page, "zoom")? / told(&place, "dpr")?,
            left: told(&place, "left")?,
        };
        let boxes: Vec<[f64; 4]> = serde_json::from_value(place["boxes"].clone())?;
        // Clear of the rows at the top and bottom of a panel, its text and its question box.
        let mut points = Vec::new();
        for [x, y, w, h] in boxes {
            for part in [0.06, 0.12, 0.16, 0.84, 0.88, 0.94] {
                for down in [0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55] {
                    points.push([x + w * part, y + h * down]);
                }
            }
        }
        let read = "return arguments[0].map(([x, y]) => [...pen.getImageData(x, y, 1, 1).data].slice(0, 3));";
        let colours = browser.window(&format!("{SEEN}{read}"), json!([points]))?;
        let colours: Vec<Vec<f64>> = serde_json::from_value(colours)?;
        problems.extend(check_beyond(name, &view, &points, &colours));
        browser.picture(&asked.out.join(format!("{name}.png")))?;
    }
    drop(instance);
    asked.report(problems, json!({}), "")
}

// ------------------------------------------------------------------ assistants
/// A text box and a button like those of the assistants on the web.
const ASSISTANT: &str = r#"<!doctype html><div id="prompt-textarea" contenteditable="true"></div><button data-testid="send-button">Send</button>
<script>const box = document.querySelector("div"), sent = window.sent = [];
document.querySelector("button").onclick = () => { sent.push(box.textContent); box.textContent = ""; };</script>"#;

/// The parts of the browser that the Smart Window needs to ask an assistant on the web. A browser update may change them.
fn assistants(asked: &Asked) -> Outcome<bool> {
    let spec = Spec::load()?;
    let mut instance = Instance::start(asked, &spec, "about:blank", false)?;
    let browser = instance.browser()?;
    browser.window(
        "window._miosPanels.chat.show(); window._miosPanels.chat.pin(true); return 1;",
        json!([]),
    )?;
    browser.open(&data_url("text/html;charset=utf-8", ASSISTANT))?;
    sleep(seconds(5.0));
    let mut has = browser.window(r#"
        const {GenAI} = ChromeUtils.importESModule("moz-src:///browser/components/genai/GenAI.sys.mjs");
        const smart = document.getElementById("ai-window-browser")?.contentDocument?.querySelector("ai-window");
        const bar = smart?.shadowRoot.getElementById("ai-window-smartbar");
        return {"assistants with auto-submit": [...GenAI.chatProviders.values()].some(p => p.supportAutoSubmit && p.name && p.id),
            "the browser's questions": ["handleAskChat", "buildAskChatMenu", "buildChatPrompt", "getPageUrl"].every(f => GenAI[f]),
            "the Smart Window with MiOS' agents": Boolean(smart?.miosArrange),
            "its model menu": Boolean(bar?.querySelector("input-model-select")),
            "its chat": ["submitChatMessage", "onCreateNewChatClick", "availableModels"].every(f => smart?.[f])};"#, json!([]))?;
    // The second one as MiOS repeats it.
    for question in ["one", "two"] {
        browser.window(r#"
            gBrowser.selectedBrowser.messageManager.loadFrameScript("data:application/javascript," + encodeURIComponent(
              `content._autosent = false; content.windowGlobalChild.getActor("GenAI").autoSubmitClick({promptText: "${arguments[0]}"})`), false);
            return 1;"#, json!([question]))?;
        sleep(seconds(3.0));
    }
    let sent = browser.page(
        "return window.wrappedJSObject ? [...window.wrappedJSObject.sent] : [...window.sent];",
        json!([]),
    )?;
    let parts = has.as_object_mut().ok_or("the browser told nothing")?;
    parts.insert("auto-submit".into(), (sent == json!(["one", "two"])).into());
    let problems = parts
        .iter()
        .filter(|(_, there)| **there != true)
        .map(|(part, _)| format!("the browser no longer has {part}"))
        .collect();
    drop(instance);
    asked.report(problems, json!({ "has": has }), "")
}

// ------------------------------------------------------------------ egress
const RESOLVER_LOG: &str = "moz-resolver.log";

/// An address of /proc/net: each group of four bytes is turned round.
fn kernel_address(hex: &str) -> Option<IpAddr> {
    let mut bytes = Vec::new();
    for at in (0..hex.len()).step_by(8) {
        let group = u32::from_str_radix(hex.get(at..at + 8)?, 16).ok()?;
        bytes.extend(group.to_le_bytes());
    }
    let long = <[u8; 16]>::try_from(bytes.as_slice()).map(|b| Ipv6Addr::from(b).into());
    let short = <[u8; 4]>::try_from(bytes.as_slice()).map(|b| Ipv4Addr::from(b).into());
    long.or(short).ok()
}

/// A row of /proc/net/{tcp,udp}{,6}: the socket's inode, its peer, the peer's port and the state.
fn kernel_socket(row: &str) -> Option<(u64, IpAddr, u16, String)> {
    let fields: Vec<&str> = row.split_whitespace().collect();
    let (address, port) = fields.get(2)?.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let inode = fields.get(9)?.parse().ok()?;
    let state = (*fields.get(3)?).to_owned();
    Some((inode, kernel_address(address)?, port, state))
}

fn is_local(address: IpAddr) -> bool {
    let address = address.to_canonical();
    address.is_loopback() || address.is_unspecified()
}

/// The peers off this machine of every socket that the processes hold.
fn outside_peers(processes: &[u32]) -> BTreeSet<String> {
    let mut table = HashMap::new();
    for kind in ["tcp", "tcp6", "udp", "udp6"] {
        let rows = fs::read_to_string(format!("/proc/net/{kind}")).unwrap_or_default();
        let rows = rows.lines().skip(1).filter_map(kernel_socket);
        table.extend(rows.map(|(inode, peer, port, state)| (inode, (peer, port, state))));
    }
    let mut peers = BTreeSet::new();
    for process in processes {
        let Ok(files) = fs::read_dir(format!("/proc/{process}/fd")) else {
            continue;
        };
        for link in files.flatten().filter_map(|f| fs::read_link(f.path()).ok()) {
            let inode = link.to_str().and_then(|link| {
                let inode = link.strip_prefix("socket:[")?.strip_suffix(']')?;
                inode.parse::<u64>().ok()
            });
            if let Some((peer, port, state)) = inode.and_then(|inode| table.get(&inode)) {
                if !is_local(*peer) {
                    peers.insert(format!("{peer}:{port} (state {state}, pid {process})"));
                }
            }
        }
    }
    peers
}

/// The resolver logs of the browser and its children.
fn resolver_logs(out: &Path) -> Outcome<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for file in fs::read_dir(out)? {
        let file = file?;
        if file.file_name().to_string_lossy().starts_with(RESOLVER_LOG) {
            logs.push(file.path());
        }
    }
    Ok(logs)
}

fn is_local_name(host: &str) -> bool {
    let own = [
        "localhost",
        "localhost.localdomain",
        "ip6-localhost",
        "ip6-loopback",
    ];
    own.contains(&host)
        || host.ends_with(".localhost")
        || host
            .trim_matches(|c| c == '[' || c == ']')
            .parse()
            .is_ok_and(is_local)
}

/// The host of an address, as the resolver writes it; empty when it has none.
fn host_of(url: &str) -> String {
    let place = url.split_once("://").map_or("", |(_, rest)| rest);
    let place = place.split(['/', '?', '#']).next().unwrap_or_default();
    let place = place.rsplit('@').next().unwrap_or_default();
    let host = match place.strip_prefix('[') {
        Some(long) => long.split(']').next(),
        None => place.split(':').next(),
    };
    host.unwrap_or_default().to_lowercase()
}

fn egress(asked: &Asked) -> Outcome<bool> {
    let spec = Spec::load()?;
    for log in resolver_logs(&asked.out)? {
        fs::remove_file(log)?;
    }
    let url = asked.url.as_deref().map_or_else(|| spec.home_url(), Ok)?;
    let (mut peers, mut samples) = (BTreeSet::new(), 0);
    let mut instance = Instance::start(asked, &spec, url, true)?;
    if let Some(planted) = &asked.plant_url {
        instance.browser()?.window("gBrowser.addTab(arguments[0], {triggeringPrincipal: Services.scriptSecurityManager.getSystemPrincipal()}); return 1;", json!([planted]))?;
    }
    let until = Instant::now() + Duration::from_secs(asked.seconds);
    while Instant::now() < until {
        let now = instance.look();
        peers.extend(outside_peers(&now));
        samples += 1;
        sleep(seconds(0.5));
    }
    let scope = instance.stop();
    let logs = resolver_logs(&asked.out)?;
    let resolving = Regex::new(r"Resolving host \[([^\]<]+)\]")?;
    let mut hosts = BTreeSet::new();
    for log in &logs {
        let log = fs::read(log)?;
        for line in String::from_utf8_lossy(&log).lines() {
            let found = resolving.captures_iter(line);
            hosts.extend(found.map(|host| host[1].trim().to_lowercase()));
        }
    }
    let outside: Vec<_> = hosts.iter().filter(|host| !is_local_name(host)).collect();
    let console = fs::read(asked.out.join("console.log"))?;
    let console = String::from_utf8_lossy(&console);
    let refused: Vec<_> = console
        .lines()
        .filter(|line| CONSOLE_FAILURES.iter().any(|bad| line.contains(bad)))
        .map(str::trim_end)
        .collect();

    let mut problems = Vec::new();
    let tracked = &instance.seen;
    if !tracked.values().any(|name| name.starts_with("firefox")) {
        problems.push(format!("no firefox-bin process was ever tracked in the scope ({tracked:?}); the probe proved nothing"));
    }
    // The page that the probe itself loaded must show up as a lookup, or the log saw nothing.
    let own = host_of(url);
    if logs.is_empty() {
        problems.push("Gecko wrote no resolver log; DNS lookups were not observable".into());
    } else if !own.is_empty() && !hosts.contains(&own) {
        problems.push(format!("the resolver log does not show the probe's own page host '{own}'; DNS observation is broken"));
    }
    let listed = |rows: &mut dyn Iterator<Item = &String>, none: &str| {
        let rows: Vec<_> = rows.map(String::as_str).collect();
        if rows.is_empty() {
            none.to_owned()
        } else {
            rows.join(", ")
        }
    };
    if !outside.is_empty() {
        let names = listed(&mut outside.iter().copied(), "");
        problems.push(format!("DNS lookups of non-loopback hosts: {names}"));
    }
    if !peers.is_empty() {
        let names = listed(&mut peers.iter(), "");
        problems.push(format!("sockets to non-loopback peers: {names}"));
    }
    if !refused.is_empty() {
        let first = &refused[..refused.len().min(5)];
        problems.push(format!("console: {}", first.join(" | ")));
    }
    if !stopped(&scope) {
        problems.push(format!("probe scope still {scope} after quit"));
    }
    let programs: BTreeSet<_> = tracked.values().collect();
    let more = format!(
        "; {} process(es) tracked ({}), {samples} socket sample(s) over {}s, {} resolved name(s) ({}); scope {scope}",
        tracked.len(),
        listed(&mut programs.into_iter(), "none"),
        asked.seconds,
        hosts.len(),
        listed(&mut hosts.iter(), "none"),
    );
    asked.report(
        problems,
        json!({
            "app": asked.app(&spec)?, "url": url, "plant_url": asked.plant_url, "seconds": asked.seconds, "samples": samples,
            "canary_host": own, "tracked_processes": tracked, "resolved_hosts": hosts, "non_loopback_hosts": outside,
            "non_loopback_peers": peers, "console_failures": refused, "scope_after": scope,
        }),
        &more,
    )
}

// ------------------------------------------------------------------ the command line
struct Asked {
    mode: String,
    out: PathBuf,
    app: Option<PathBuf>,
    url: Option<String>,
    width: u32,
    height: u32,
    memory: String,
    seconds: u64,
    plant_url: Option<String>,
}
impl Asked {
    fn read(args: &[String]) -> Result<Self, String> {
        let (mode, mut rest) = args.split_first().ok_or("which check?")?;
        if !["layout", "beyond", "assistants", "egress"].contains(&mode.as_str()) {
            return Err(format!("no such check: {mode}"));
        }
        let (width, height) = if mode == "beyond" {
            (960, 964)
        } else {
            (1440, 900)
        };
        let mut asked = Asked {
            mode: mode.clone(),
            out: PathBuf::new(),
            app: None,
            url: None,
            width,
            height,
            memory: "3G".into(),
            seconds: 45,
            plant_url: None,
        };
        let number = |name: &str, value: &str| {
            let read = value.parse::<u32>();
            read.map_err(|_| format!("{name}: not a number: {value}"))
        };
        while let Some((flag, after)) = rest.split_first() {
            let (name, value) = match flag.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (flag.as_str(), after.first().map(String::as_str)),
            };
            rest = &after[usize::from(!flag.contains('=')).min(after.len())..];
            let value = value.ok_or_else(|| format!("{name} needs a value"))?;
            match name {
                "--out" => asked.out = value.into(),
                "--app" => asked.app = Some(value.into()),
                "--url" => asked.url = Some(value.into()),
                "--width" => asked.width = number(name, value)?,
                "--height" => asked.height = number(name, value)?,
                "--memory" => asked.memory = value.into(),
                "--seconds" if mode == "egress" => asked.seconds = number(name, value)?.into(),
                "--plant-url" if mode == "egress" => asked.plant_url = Some(value.into()),
                _ => return Err(format!("{mode} does not know {flag}")),
            }
        }
        if asked.out.as_os_str().is_empty() {
            return Err("--out DIR is required".into());
        }
        Ok(asked)
    }
    fn app(&self, spec: &Spec) -> Outcome<PathBuf> {
        let own = || {
            spec.text("desktop.portal.gecko.install_dir")
                .map(PathBuf::from)
        };
        self.app.clone().map_or_else(own, Ok)
    }
    fn run(&mut self) -> Outcome<bool> {
        self.out = std::path::absolute(&self.out)?;
        fs::create_dir_all(&self.out)?;
        match self.mode.as_str() {
            "layout" => layout(self),
            "beyond" => beyond(self),
            "assistants" => assistants(self),
            _ => egress(self),
        }
    }
    /// Writes result.json and says what was found; whether every check passed.
    fn report(&self, problems: Vec<String>, found: Value, more: &str) -> Outcome<bool> {
        let (mode, passed) = (&self.mode, problems.is_empty());
        let mut result = Map::from_iter([("mode".to_owned(), json!(mode))]);
        if let Value::Object(found) = found {
            result.extend(found);
        }
        result.insert("problems".into(), json!(problems));
        result.insert("ok".into(), passed.into());
        let text = serde_json::to_string_pretty(&result)?;
        fs::write(self.out.join("result.json"), text)?;
        for problem in &problems {
            eprintln!("[mios-portal-probe] {mode}: {problem}");
        }
        let word = if passed { "OK" } else { "FAILED" };
        let count = problems.len();
        println!("[mios-portal-probe] {mode} {word}: {count} problem(s){more}");
        Ok(passed)
    }
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-portal-probe", USAGE, args) {
        return code;
    }
    let mut asked = match Asked::read(args) {
        Ok(asked) => asked,
        Err(error) => {
            eprintln!("{USAGE}\n\nmios-portal-probe: {error}");
            return 2;
        }
    };
    match asked.run() {
        Ok(passed) => i32::from(!passed),
        Err(error) => {
            eprintln!("[mios-portal-probe] FAIL: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_is_read_from_the_kernels_table() {
        let row = "   1: 0100007F:1F90 010200C0:0050 01 00000000:00000000 02:00000000 00000000  1000        0 4242 1";
        let (inode, peer, port, state) = kernel_socket(row).unwrap();
        assert_eq!(
            (inode, peer.to_string().as_str(), port, state.as_str()),
            (4242, "192.0.2.1", 80, "01")
        );
        for (hex, address, local) in [
            ("0100007F", "127.0.0.1", true),
            ("00000000", "0.0.0.0", true),
            ("00000000000000000000000001000000", "::1", true),
            ("0000000000000000FFFF00000100007F", "::ffff:127.0.0.1", true),
            ("B80D0120000000000000000001000000", "2001:db8::1", false),
        ] {
            let read = kernel_address(hex).unwrap();
            assert_eq!(
                (read.to_string().as_str(), is_local(read)),
                (address, local)
            );
        }
        assert_eq!(kernel_address("0100"), None);
    }

    #[test]
    fn arguments_and_addresses_are_read() {
        for (url, host) in [
            ("http://localhost:8700/", "localhost"),
            ("https://me@App.Example?x", "app.example"),
            ("http://[::1]:80/", "::1"),
            ("about:blank", ""),
        ] {
            assert_eq!(host_of(url), host);
        }
        let read = |line: &str| {
            let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            Asked::read(&args)
        };
        let beyond = read("beyond --out x --height=50").unwrap();
        assert_eq!((beyond.width, beyond.height), (960, 50));
        let egress = read("egress --seconds 3 --plant-url http://x --out x").unwrap();
        assert_eq!((egress.seconds, egress.width), (3, 1440));
        for wrong in [
            "",
            "look --out x",
            "layout",
            "layout --out",
            "layout --out x --seconds 3",
            "layout --out x --width wide",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
