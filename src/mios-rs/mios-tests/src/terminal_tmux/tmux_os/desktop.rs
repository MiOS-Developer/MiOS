// AI-hint: Tests of the native Tmux desktop: opening it, its panel, chat and metrics panes, window actions, and the tmux commands the MiOS patch adds. Most need the installed MiOS tmux.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux/tmux_os.rs, src/mios-rs/miosd/src/desktop.rs, tools/native/mios-gen/src/tmux_desktop.rs, tools/patches/tmux-desktop.patch
use super::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SAME: &str = "#{pane_id}|#{pane_pid}|#{pane_tty}";
const PLACE: &str = "#{pane_id}|#{pane_pid}|#{pane_tty}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{pane_floating_flag}";
const RECT: &str = "#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}";

/// Skips where tmux lacks the MiOS patch.
fn need_patch() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    let os = Os::new("")?;
    os.t("-f /dev/null new-session -d")?;
    match os.t("list-commands client-window-action") {
        Ok(_) => Ok(()),
        Err(_) => skip("this tmux has no MiOS desktop patch"),
    }
}
fn binary() -> Out<String> {
    Ok(which(&tmux_program())?.display().to_string())
}
fn numbers(text: &str) -> Vec<i64> {
    text.split('|').map(|n| n.parse().unwrap()).collect()
}

/// A desktop opened by `miosd desktop`, whose panel, chat and metrics run the stand-in program.
struct Desk {
    os: Os,
    first: Value,
}
impl Desk {
    fn new(panel: bool, sidebar: bool, extra: &str) -> Out<Desk> {
        need(&["mios-gen", "mios-unit-gen", "miosd"])?;
        if !Path::new("/usr/bin/mios-gen").is_file() {
            return skip("miosd desktop calls /usr/bin/mios-gen, which is not installed")
                .map(|_| unreachable!());
        }
        let os = Os::new("")?;
        let (dir, tui, binary) = (os.at(""), os.at("bin/fake-tui"), binary()?);
        let host = format!(
            r#"
[mcp]
python = "{tui}"
[mcp.tmux.workspace]
global_sessions = false
resource_command = "{tui} desktop-metrics"
[keybindings.tmux.desktop]
binary = "{binary}"
socket_name = "{INNER}"
session_name = "Desk"
command_timeout_ms = 20000
[keybindings.tmux.desktop.panel]
enabled = {panel}
argv = ["{tui}", "desktop-panel"]
[keybindings.tmux.desktop.sidebar]
enabled = {sidebar}
[terminal]
socket_root = "{dir}"
{extra}
"#
        );
        write(&os.dir.path().join("host.toml"), &host);
        let mut desk = Desk {
            os,
            first: Value::Null,
        };
        desk.first = desk.open()?;
        Ok(desk)
    }
    fn command(&self) -> Run {
        let args = ["desktop", "--root", root(), "--no-attach"];
        self.os.run("miosd").args(args)
    }
    fn open(&self) -> Out<Value> {
        Ok(serde_json::from_str(&self.command().ok()?)?)
    }
    fn id(&self, name: &str) -> &str {
        self.first[name].as_str().unwrap()
    }
    fn option(&self, name: &str) -> Out<String> {
        let window = self.id("window");
        self.os.t(&format!(
            "show-options -wqv -t {window} @mios-desktop-{name}"
        ))
    }
    fn host(&self, change: impl Fn(String) -> String) -> Check {
        let path = self.os.at("host.toml");
        let text = fs::read_to_string(&path)?;
        Ok(fs::write(path, change(text))?)
    }
    /// The canvas and the panes around it, each a different one.
    fn roles(&self) -> Out<BTreeMap<&'static str, String>> {
        let mut roles = BTreeMap::from([("canvas", self.id("canvas").to_string())]);
        for name in ["panel", "chat", "metrics"] {
            let pane = self.option(&format!("{name}-pane"))?;
            assert!(
                pane.starts_with('%') && !roles.values().any(|known| *known == pane),
                "{name}: {pane:?}"
            );
            roles.insert(name, pane);
        }
        Ok(roles)
    }
    fn who(&self, roles: &BTreeMap<&str, String>) -> Out<Vec<String>> {
        roles.values().map(|pane| self.os.ask(pane, SAME)).collect()
    }
    /// Every program around the canvas was started exactly once, whatever happened since.
    fn started_once(&self) -> Check {
        until("panel, chat and metrics run", || {
            Ok(self.os.tui_log().lines().count() >= 3)
        })?;
        pause(300);
        let log = self.os.tui_log();
        let count = |end: &str| {
            log.lines()
                .filter(|l| l.split('|').next().unwrap().ends_with(end))
                .count()
        };
        assert_eq!(
            [
                count("desktop-panel"),
                count("desktop-metrics"),
                count("--desktop-chat")
            ],
            [1; 3],
            "{log}"
        );
        assert_eq!(log.lines().count(), 3, "{log}");
        Ok(())
    }
}

const CASES: &[Case] = &[
    (
        "an older app list gets the shipped shell and a broken one is refused",
        vendor_shell,
    ),
    (
        "the panel survives resizes and opening again, over an empty canvas",
        panel,
    ),
    (
        "panel, chat and metrics change places without a restart",
        rotation,
    ),
    (
        "a plain C locale opens the desktop and finds the same panes again",
        plain_locale,
    ),
    (
        "records keep a separator inside a title or a session name",
        records,
    ),
    (
        "window actions move an app and never restart it",
        window_actions,
    ),
    (
        "agents and the desktop's own panes are refused every window action",
        guards,
    ),
    (
        "a zoom ticket is good once, for the client and pane it names",
        zoom_tickets,
    ),
    (
        "a menu starts on the safe answer and takes only real rows",
        patched_menus,
    ),
];
#[test]
fn desktop() {
    table(CASES);
}

fn vendor_shell() -> Check {
    let desk = Desk::new(false, false, &popups::apps(""))?;
    let host = fs::read_to_string(desk.os.at("host.toml"))?;
    let canvas = desk.id("canvas");
    let same = desk.os.ask(canvas, SAME)?;
    let tuis = setting(&["terminal", "tuis"]).as_array().unwrap();
    let shell = tuis
        .iter()
        .find(|row| row["id"].as_str() == Some("terminal-shell"))
        .unwrap();
    let shell: Vec<&str> = shell["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let command = desk.os.t(&format!(
        "show-options -v -t {} default-command",
        desk.id("session")
    ))?;
    let split = run("sh")
        .args(["-c", &format!("printf '%s\\n' {command}")])
        .ok()?;
    assert_eq!(split.lines().collect::<Vec<_>>(), shell);
    assert_eq!(fs::read_to_string(desk.os.at("host.toml"))?, host);
    assert_eq!(desk.open()?, desk.first);
    assert_eq!(desk.os.ask(canvas, SAME)?, same);
    desk.host(|text| text + "\n[[terminal.tuis]]\nid = \"terminal-shell\"\nlabel = \"Broken\"\nsection = \"system\"\nmode = \"float\"\nargv = []\n")?;
    assert_ne!(
        desk.command().done()?.code,
        0,
        "a broken shell entry must not fall back"
    );
    assert_eq!(desk.os.ask(canvas, SAME)?, same);
    Ok(())
}

fn panel() -> Check {
    let desk = Desk::new(true, false, "")?;
    let os = &desk.os;
    let (canvas, panel) = (desk.id("canvas"), desk.option("panel-pane")?);
    let focus = || os.t("show-options -sqv focus-events");
    assert_eq!(focus()?, "on");
    let same = [os.ask(&panel, SAME)?, os.ask(canvas, SAME)?];
    let app = os.t(&format!(
        "new-pane -d -P -F #{{pane_id}} -t {canvas} -x 25 -y 8 -X 10 -Y 20 -- sleep 300"
    ))?;
    let app_place = os.ask(&app, PLACE)?;
    os.view("view", "xterm-256color", "Desk", (120, 40))?;
    for (columns, rows) in [(120, 40), (90, 30), (80, 24), (120, 40)] {
        os.resize(columns, rows)?;
        until("the panel fits the screen", || {
            let fits = os.ask(
                &panel,
                "#{==:#{pane_height},#{E:@mios-desktop-panel-height}}",
            )?;
            let wide = os.ask(&panel, "#{window_width}")? == columns.to_string();
            let seen = os.ask(&panel, "#{pane_width}x#{window_height}")?;
            Ok(fits == "1" && wide && desk.option("panel-viewport")? == seen)
        })?;
    }
    os.t("set-option -s focus-events off")?;
    assert_eq!(desk.open()?, desk.first);
    assert_eq!(focus()?, "on");
    assert_eq!([os.ask(&panel, SAME)?, os.ask(canvas, SAME)?], same);
    assert_eq!(os.ask(&app, PLACE)?, app_place);
    until("the panel program runs", || {
        Ok(os.started("desktop-panel") > 0)
    })?;
    assert_eq!(os.started("desktop-panel"), 1);
    let header = os.ask(&panel, "#{E:pane-border-format}")?;
    let label = setting(&["keybindings", "tmux", "desktop", "labels", "topbar"]);
    has(&header, &[label.as_str().unwrap()])?;
    lacks(&header, &["#{"])?;
    until("the canvas is empty", || {
        Ok(os
            .t(&format!("capture-pane -p -t {canvas}"))?
            .trim()
            .is_empty())
    })
}

fn rotation() -> Check {
    let desk = Desk::new(true, true, "")?;
    let os = &desk.os;
    let window = desk.id("window");
    let roles = desk.roles()?;
    let same = desk.who(&roles)?;
    os.view("view", "xterm-256color", "Desk", (240, 70))?;
    let mode = |wanted: &str| until(wanted, || Ok(desk.option("layout-mode")? == wanted));
    mode("landscape-metrics")?;
    let canvas = &roles["canvas"];
    let app = os.t(&format!(
        "new-pane -d -P -F #{{pane_id}} -t {canvas} -x 30 -y 8 -X 120 -Y 30 -- sleep 300"
    ))?;
    let app_place = os.ask(&app, PLACE)?;
    let here = |name: &str| {
        Ok::<_, Box<dyn std::error::Error>>(os.ask(&roles[name], "#{window_id}")? == window)
    };
    let rect =
        |name: &str| Ok::<_, Box<dyn std::error::Error>>(numbers(&os.ask(&roles[name], RECT)?));
    let share = setting(&["mcp", "tmux", "workspace", "layout", "column_share"])
        .as_float()
        .unwrap();
    for (columns, rows, compact) in [
        (80, 30, true),
        (240, 70, false),
        (130, 42, true),
        (240, 70, false),
    ] {
        os.resize(columns, rows)?;
        mode(if compact {
            "compact"
        } else {
            "landscape-metrics"
        })?;
        let chat = if compact {
            columns.into()
        } else {
            (f64::from(columns - 1) * share).round() as i64
        };
        until("the panes have the new width", || {
            let wide = os.ask(&roles["panel"], "#{window_width}")? == columns.to_string();
            Ok(wide && rect("chat")?[2] == chat && (!compact || rect("panel")?[2] == chat))
        })?;
        let workarea = desk.option("workarea-pane")?;
        let (panel, chat) = (rect("panel")?, rect("chat")?);
        assert!(here("panel")? && here("chat")?);
        assert_eq!([here("canvas")?, here("metrics")?], [!compact; 2]);
        if compact {
            assert_eq!(workarea, "", "an app must not cover the chat's input");
            assert!(panel[1] < chat[1]);
            for name in ["canvas", "metrics"] {
                let origin = format!(
                    "show-options -wqv -t {} @mios-desktop-storage-origin",
                    roles[name]
                );
                assert_ne!(os.t(&origin)?, "", "{name}");
            }
        } else {
            let (metrics, middle) = (rect("metrics")?, rect("canvas")?);
            assert_eq!(&workarea, canvas);
            assert!(chat[0] == metrics[0] && chat[1] < metrics[1]);
            assert!(chat[0] < middle[0] && panel[1] < middle[1]);
        }
    }
    desk.host(|text| {
        text.replace(
            "resource_command =",
            "resource_min_columns = 100\nresource_command =",
        )
    })?;
    assert_eq!(desk.open()?, desk.first);
    mode("landscape")?;
    assert!(
        !here("metrics")? && here("canvas")?,
        "metrics without room are parked"
    );
    assert_eq!(desk.who(&roles)?, same);
    assert_eq!(os.ask(&app, PLACE)?, app_place);
    desk.started_once()
}

fn plain_locale() -> Check {
    let mut desk = Desk::new(true, true, "cols = 157\nrows = 41\n")?;
    // The first opening above ran under UTF-8; this one starts from nothing.
    desk.os.t("kill-server")?;
    fs::remove_file(desk.os.at("tui.log")).ok();
    desk.os.set("LANG", "C");
    desk.os.set("LC_ALL", "C");
    desk.first = desk.open()?;
    for (name, sign) in [("session", '$'), ("window", '@'), ("canvas", '%')] {
        let id = desk.id(name).strip_prefix(sign).unwrap();
        assert!(
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
            "{name} {id}"
        );
    }
    let user = run("id").args(["-u"]).ok()?;
    let receipt = desk.os.at(&format!(
        "mios-desktop-{}/{INNER}/reservation.json",
        user.trim()
    ));
    let read = || {
        Ok::<Value, Box<dyn std::error::Error>>(serde_json::from_str(&fs::read_to_string(
            &receipt,
        )?)?)
    };
    let details = read()?;
    assert!(details["login"].is_null(), "nobody signed in");
    for (role, pane) in desk.roles()? {
        let (id, pid) = match role {
            "canvas" => (&details["canvas"], &details["canvas_pid"]),
            _ => (&details[role]["pane"], &details[role]["pid"]),
        };
        assert_eq!(id, &json!(pane));
        assert_eq!(desk.os.ask(&pane, "#{pane_pid}")?, pid.to_string());
    }
    assert_eq!(
        desk.os
            .ask(desk.id("window"), "#{window_width}|#{window_height}")?,
        "157|41"
    );
    assert_eq!(desk.open()?, desk.first);
    let again = read()?;
    for key in ["canvas", "canvas_pid", "canvas_start"] {
        assert_eq!(again[key], details[key]);
    }
    for (role, key) in ["panel", "chat", "metrics"]
        .iter()
        .flat_map(|r| [(r, "pid"), (r, "start")])
    {
        assert_eq!(again[role][key], details[role][key]);
    }
    desk.started_once()
}

/// A plain window made into a desktop canvas, looked at by one client.
struct Canvas {
    os: Os,
    client: String,
    canvas: String,
    socket: String,
}
impl Canvas {
    fn new(host: &str, columns: u32, rows: u32) -> Out<Canvas> {
        let host = format!(
            "{host}\n[keybindings.tmux.desktop]\nbinary = \"{}\"\n",
            binary()?
        );
        let os = Os::start(&host, columns, rows)?;
        let client = os.look(columns, rows)?;
        let canvas = os.ask("main", "#{pane_id}")?;
        os.t(&format!(
            "set-option -w -t {canvas} @mios-desktop-enabled 1"
        ))?;
        os.t(&format!("set-option -p -t {canvas} @mios-desktop-canvas 1"))?;
        let socket = os.t("display -p #{socket_path}")?;
        Ok(Canvas {
            os,
            client,
            canvas,
            socket,
        })
    }
    /// `mios-gen tmux-os desktop VERB` on a pane.
    fn act(&self, verb: &str, pane: &str) -> Run {
        let args = [
            "tmux-os",
            "--root",
            root(),
            "desktop",
            verb,
            "--socket",
            &self.socket,
        ];
        let run = self.os.run("mios-gen").args(args);
        run.args(["--client", &self.client, "--pane", pane])
    }
    /// The pane the client's keys go to.
    fn focus(&self) -> Out<String> {
        self.os
            .tmux(&["display", "-p", "-c", &self.client, "#{client_pane_id}"])
    }
    fn set(&self, pane: &str, option: &str, value: &str) -> Check {
        self.os
            .t(&format!("set-option -p -t {pane} {option} {value}"))
            .map(|_| ())
    }
    fn unset(&self, pane: &str, option: &str) -> Check {
        self.os
            .t(&format!("set-option -p -u -t {pane} {option}"))
            .map(|_| ())
    }
}

fn records() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let mut c = Canvas::new("", 157, 41)?;
    let app = c.os.tmux(&[
        "split-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &c.canvas,
        "sleep 300",
    ])?;
    let title = "MiOS \u{3c6} | window";
    c.os.tmux(&["select-pane", "-t", &app, "-T", title])?;
    let prefix = setting(&["keybindings", "tmux", "float", "session_prefix"])
        .as_str()
        .unwrap();
    let parent = c.os.ask(&c.canvas, "#{session_id}")?;
    let (live, orphan) = (format!("{prefix}live|c"), format!("{prefix}orphan|c"));
    for (name, origin) in [(&live, &parent[..]), (&orphan, "$999999999")] {
        c.os.tmux(&["new-session", "-d", "-s", name, "sleep 300"])?;
        c.os.tmux(&[
            "set-option",
            "-t",
            &format!("={name}:"),
            "@mios-float-parent",
            origin,
        ])?;
    }
    let same = c.os.ask(&app, SAME)?;
    let server = c.os.t("display -p #{pid}")?;
    c.os.set("LANG", "C");
    c.os.set("LC_ALL", "C");
    let args = [
        "tmux-os",
        "--root",
        root(),
        "desktop",
        "dock-state",
        "--socket",
        &c.socket,
    ];
    let dock =
        c.os.run("mios-gen")
            .args(args)
            .args(["--client", &c.client, "--format", "json"]);
    let rows: Vec<Value> = serde_json::from_str(&dock.ok()?)?;
    let row = rows.iter().find(|row| row["pane"] == json!(app)).unwrap();
    assert_eq!(row["title"], title);
    assert_eq!(row["pid"].to_string(), same.split('|').nth(1).unwrap());
    let reap =
        c.os.run("mios-gen")
            .args(["tmux-os", "--root", root(), "float", "reap"]);
    let reap = reap.env("TMUX", format!("{},{server},0", c.socket));
    reap.env("TMUX_PANE", &c.canvas).ok()?;
    let left = c.os.sessions()?;
    assert!(left.contains(&live) && !left.contains(&orphan), "{left:?}");
    assert_eq!(c.os.ask(&app, SAME)?, same);
    Ok(())
}

fn window_actions() -> Check {
    need_patch()?;
    let c = Canvas::new(&popups::apps(""), 200, 60)?;
    let (os, canvas) = (&c.os, &c.canvas);
    let format = |name: &str| os.t(&format!("show-options -gqv @mios-desktop-{name}-format"));
    os.t(&format!("set-option -w -t {canvas} pane-scrollbars off"))?;
    os.t(&format!("set-option -w -t {canvas} pane-border-status top"))?;
    os.tmux(&[
        "set-option",
        "-w",
        "-t",
        canvas,
        "pane-border-format",
        &format("border")?,
    ])?;
    os.t("set-option -t main status 2")?;
    os.t("set-option -t main status-position bottom")?;
    os.tmux(&[
        "set-option",
        "-t",
        "main",
        "status-format[1]",
        &format("dock")?,
    ])?;
    let app = os.t(&format!(
        "new-pane -P -F #{{pane_id}} -t {canvas} -x 60 -y 20 -X 20 -Y 10 -- fake-tui desktop"
    ))?;
    until("the app runs", || Ok(os.started("desktop") == 1))?;
    let same = os.ask(&app, SAME)?;
    let rect = || Ok::<_, Box<dyn std::error::Error>>(numbers(&os.ask(&app, RECT)?));
    let act = |verb: &str| c.act(verb, &app).ok();
    let under = os.ask(canvas, RECT)?;
    act("center")?;
    let (width, height) = popups::window_size();
    assert_eq!(rect()?[2..], [width, height]);
    act("snap-left")?;
    let left = rect()?;
    act("snap-right")?;
    let right = rect()?;
    assert_eq!(left[0] + left[2], right[0]);
    assert_eq!(os.ask(canvas, RECT)?, under);
    act("maximize")?;
    assert_eq!(os.ask(&app, "#{window_zoomed_flag}")?, "1");
    act("restore")?;
    assert_eq!(rect()?, right);
    for (verb, floating) in [("tile", "0"), ("float", "1")] {
        act(verb)?;
        assert_eq!(os.ask(&app, "#{pane_floating_flag}")?, floating);
    }
    let away = || Ok(os.ask(&app, "#{session_name}")?.starts_with("mios-float-"));
    act("minimize")?;
    until("minimized", away)?;
    let dock: Vec<Value> = serde_json::from_str(&act("dock-state")?)?;
    assert!(dock
        .iter()
        .any(|row| row["pane"] == json!(app) && row["minimized"] == true));
    act("focus")?;
    assert_eq!(os.ask(&app, "#{session_name}")?, "main");
    assert_eq!(os.ask(&app, SAME)?, same);
    c.set(&app, "@mios-mcp-owner", "somebody")?;
    let before = rect()?;
    assert_ne!(
        c.act("snap-left", &app).done()?.code,
        0,
        "an agent's pane stays"
    );
    assert_eq!(rect()?, before);
    c.unset(&app, "@mios-mcp-owner")?;

    act("center")?;
    let at = rect()?;
    let (x, y) = (at[0], at[1]);
    os.typed(&format!(
        "\x1b[<0;{};{y}M\x1b[<32;{};{}M\x1b[<0;{};{}m",
        x + 20,
        x + 25,
        y + 2,
        x + 25,
        y + 2
    ))?;
    until("dragging the border moves the window", || {
        Ok(rect()?[..2] != at[..2])
    })?;
    assert_eq!(os.ask(&app, SAME)?, same);
    // The title's left end holds close, minimize and maximize.
    let at = rect()?;
    os.click(0, at[0] as usize + 7, at[1] as usize)?;
    until("a click minimizes", away)?;
    act("focus")?;
    let apps = format!(
        "mios-gen tmux-os --root {} desktop dock-click --socket {} --client {} --item apps",
        root(),
        c.socket,
        c.client
    );
    os.job(canvas, &apps)?;
    os.see("/ or Ctrl+F")?;
    os.typed("/fake ok")?;
    os.see("Fake OK")?;
    os.keys("Escape Escape")?;
    assert_eq!(os.ask(&app, SAME)?, same);
    Ok(())
}

fn guards() -> Check {
    need_patch()?;
    let c = Canvas::new("", 157, 41)?;
    let (os, canvas) = (&c.os, &c.canvas);
    os.t("set-option -g @mios-desktop-origin fixture")?;
    let mut roles = vec![canvas.clone()];
    for name in ["panel", "chat", "metrics"] {
        let pane = os.t(&format!(
            "split-window -d -t {canvas} -P -F #{{pane_id}} -- sleep 300"
        ))?;
        c.set(&pane, &format!("@mios-desktop-{name}"), "1")?;
        if name == "panel" {
            c.set(&pane, "@mios-desktop-panel-origin", "fixture")?;
        } else {
            c.set(&pane, "@mios-desktop-role-origin", "fixture")?;
            c.set(&pane, "@mios-desktop-role", name)?;
        }
        roles.push(pane);
    }
    os.t(&format!("select-layout -t {canvas} tiled"))?;
    os.t(&format!("select-pane -t {canvas}"))?;
    let keys = text("usr/share/mios/tmux/mios-keys.tmux.conf");
    let rule = || os.t("show-options -gqv @mios-managed-pane");
    let policy = rule()?;
    has(keys, &[&format!("set -g @mios-managed-pane '{policy}'")])?;
    for pane in &roles {
        assert_eq!(os.ask(pane, "#{E:@mios-managed-pane}")?, "1");
    }
    let count =
        || Ok::<usize, Box<dyn std::error::Error>>(os.ask(canvas, "#{window_panes}")?.parse()?);
    let places =
        |panes: &[String]| -> Out<Vec<String>> { panes.iter().map(|p| os.ask(p, PLACE)).collect() };
    let start = places(&roles)?;
    assert_eq!(count()?, 4);
    // Refused for `why`, and nothing moved.
    let refused = |verb: &str, pane: &str, why: &str, all: &[String]| -> Check {
        let before = (places(all)?, count()?);
        c.act(verb, pane).refused(why)?;
        assert_eq!((places(all)?, count()?), before, "{verb} {pane}");
        Ok(())
    };
    let fresh = |known: &str| {
        wait("the new app has the focus", 25, || {
            let pane = c.focus()?;
            Ok((pane != known && !roles.contains(&pane)).then_some(pane))
        })
    };

    c.act("new", canvas).ok()?;
    let app = fresh("")?;
    let same = os.ask(&app, SAME)?;
    assert_eq!(os.ask(&app, "#{pane_floating_flag}")?, "1");
    c.act("center", &app).ok()?;
    let app_place = os.ask(&app, PLACE)?;
    for pane in [&roles[2], &app] {
        c.act("focus", pane).ok()?;
        assert_eq!(&c.focus()?, pane);
    }
    assert_eq!(
        (os.ask(&app, PLACE)?, places(&roles)?, count()?),
        (app_place, start.clone(), 5)
    );
    let mut all = roles.clone();
    all.push(app.clone());
    for pane in &roles {
        for verb in ["close-confirm", "center", "snap-left"] {
            refused(verb, pane, "desktop roles cannot be rearranged", &all)?;
        }
    }
    // A second app is no agent either.
    c.act("new", &app).ok()?;
    let second = fresh(&app)?;
    assert_eq!(
        (os.ask(&second, "#{pane_floating_flag}")?, count()?),
        ("1".into(), 6)
    );
    for (moved, other) in [(&app, &second), (&second, &app)] {
        let (same, stays) = (os.ask(moved, SAME)?, os.ask(other, PLACE)?);
        c.act("center", moved).ok()?;
        assert_eq!((os.ask(moved, SAME)?, os.ask(other, PLACE)?), (same, stays));
        assert_eq!(places(&roles)?, start);
    }
    os.t(&format!("kill-pane -t {second}"))?;
    c.act("focus", &app).ok()?;
    assert_eq!(
        (c.focus()?, count()?, places(&roles)?),
        (app.clone(), 5, start.clone())
    );

    // A floating agent protects the window, whether this tmux lists floating panes or only counts them.
    let agent = os.t(&format!(
        "new-pane -d -t {canvas} -P -F #{{pane_id}} -- sleep 300"
    ))?;
    c.set(&agent, "@mios-workspace-worker", "1")?;
    let listed = os
        .t("list-panes -a -F #{pane_id}")?
        .lines()
        .any(|pane| pane == agent);
    let why = if listed {
        "managed agent workspace layout is protected"
    } else {
        "unobserved panes"
    };
    all.push(agent.clone());
    refused("center", &app, why, &all)?;
    refused("new", canvas, why, &all)?;
    os.t(&format!("kill-pane -t {agent}"))?;
    c.act("center", &app).ok()?;
    assert_eq!(os.ask(&app, SAME)?, same);
    os.t(&format!("kill-pane -t {app}"))?;

    // A pane marked as an agent's stays one, also when it claims to be part of the desktop.
    let split = || {
        os.t(&format!(
            "split-window -d -t {canvas} -P -F #{{pane_id}} -- sleep 300"
        ))
    };
    let (plain, agent) = (split()?, split()?);
    let all = [&roles[..], &[plain.clone(), agent.clone()]].concat();
    for mark in [
        "@mios-workspace-head",
        "@mios-mcp-owner",
        "@mios-workspace-worker",
    ] {
        c.set(&agent, mark, "1")?;
        c.set(&agent, "@mios-desktop-canvas", "1")?;
        for (verb, pane) in [
            ("new", canvas),
            ("center", &plain),
            ("close-confirm", &agent),
            ("center", &agent),
        ] {
            refused(verb, pane, "managed", &all)?;
        }
        c.unset(&agent, mark)?;
        c.unset(&agent, "@mios-desktop-canvas")?;
    }
    c.set(&agent, "@mios-managed-pane", "1")?;
    c.set(&agent, "@mios-desktop-panel", "1")?;
    refused("center", &agent, "", &all)?;
    assert_eq!(rule()?, policy);
    Ok(())
}

/// Two clients on one window with two tiled panes and a floating one. F9 selects `split`, F10 `float`, F11 `base`.
struct Focus {
    os: Os,
    base: String,
    split: String,
    float: String,
}
impl Focus {
    fn new() -> Out<Focus> {
        need_patch()?;
        let os = Os::new("")?;
        os.tmux(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "main",
            "-x",
            "100",
            "-y",
            "32",
            "sleep 300",
        ])?;
        os.t("set-option -g status off")?;
        os.t("set-option -g mouse on")?;
        let base = os.ask("main", "#{pane_id}")?;
        let split = os.t(&format!(
            "split-window -d -h -t {base} -P -F #{{pane_id}} sleep 300"
        ))?;
        let float = os.t(&format!(
            "split-window -d -f -t {base} -P -F #{{pane_id}} sleep 300"
        ))?;
        os.t(&format!("float-pane -d -t {float} -x 48 -y 16 -X 8 -Y 6"))?;
        for (key, pane) in [("F9", &split), ("F10", &float), ("F11", &base)] {
            os.t(&format!("bind-key -T root {key} select-pane -t {pane}"))?;
        }
        for name in ["view", "other"] {
            os.view(name, "xterm-256color", "main", (100, 32))?;
        }
        let focus = Focus {
            os,
            base,
            split,
            float,
        };
        assert_eq!(
            focus
                .os
                .t("list-clients -F #{client_window_action_version}")?,
            "1\n1"
        );
        assert!(!focus
            .os
            .t("list-clients -F #{client_flags}")?
            .contains("active-pane"));
        focus.press("view", "F9", &focus.split)?;
        Ok(focus)
    }
    fn client(&self, name: &str) -> Out<String> {
        let tty = self
            .os
            .outer(&["display", "-p", "-t", &format!("=v:{name}"), "#{pane_tty}"])?;
        Ok(tty.trim().into())
    }
    /// The focus is shared: both clients see the pane a key selects.
    fn press(&self, name: &str, key: &str, pane: &str) -> Check {
        self.os.keys_in(name, key)?;
        until("the focus moves", || {
            Ok(self
                .os
                .t("list-clients -F #{client_pane_id}|#{pane_id}")?
                .lines()
                .all(|row| row == format!("{pane}|{pane}")))
        })
    }
    /// The zoom request that names this client and everything it looks at now.
    fn ticket(&self, name: &str) -> Out<Vec<String>> {
        let mut ticket = vec!["client-window-action".to_string()];
        let client = self.client(name)?;
        for (flag, format) in [
            ("-t", "client_name"),
            ("-C", "client_pid"),
            ("-I", "client_instance"),
            ("-s", "session_id"),
            ("-w", "client_window_id"),
            ("-p", "client_pane_id"),
            ("-P", "client_pane_pid"),
        ] {
            let value =
                self.os
                    .tmux(&["display", "-p", "-c", &client, &format!("#{{{format}}}")])?;
            ticket.extend([flag.into(), value]);
        }
        ticket.push("zoom".into());
        Ok(ticket)
    }
    fn send(&self, ticket: &[String]) -> Out<String> {
        self.os
            .tmux(&ticket.iter().map(String::as_str).collect::<Vec<_>>())
    }
    fn zoom(&self, name: &str, zoomed: &str) -> Check {
        assert_eq!(self.send(&self.ticket(name)?)?, "ok");
        assert_eq!(self.os.ask(&self.base, "#{window_zoomed_flag}")?, zoomed);
        Ok(())
    }
    /// Refused, and no pane changed.
    fn refuse(&self, ticket: &[String]) -> Check {
        let before = self.panes()?;
        assert!(self.send(ticket).is_err(), "accepted: {ticket:?}");
        assert_eq!(self.panes()?, before);
        Ok(())
    }
    fn panes(&self) -> Out<Vec<String>> {
        self.os
            .panes("main", &format!("{PLACE}|#{{window_zoomed_flag}}"))
    }
}

fn zoom_tickets() -> Check {
    let f = Focus::new()?;
    let before = f.panes()?;
    f.zoom("view", "1")?;
    f.zoom("other", "0")?;
    assert_eq!(f.panes()?, before);
    f.press("view", "F10", &f.float)?;
    f.zoom("view", "1")?;
    f.zoom("view", "0")?;
    assert_eq!(f.panes()?, before);

    f.press("view", "F9", &f.split)?;
    let ticket = f.ticket("view")?;
    let next = |at: usize| (ticket[at].parse::<i64>().unwrap() + 1).to_string();
    f.press("view", "F11", &f.base)?;
    f.refuse(&ticket)?;
    f.press("view", "F9", &f.split)?;
    let wrong = [
        "/dev/pts/unknown",
        &next(4),
        &next(6),
        "$4294967295",
        "@4294967295",
        &f.base,
        "2147483647",
    ];
    for (field, wrong) in wrong.iter().enumerate() {
        let mut changed = ticket.clone();
        changed[2 * field + 2] = wrong.to_string();
        f.refuse(&changed)?;
        changed.drain(2 * field + 1..2 * field + 3);
        f.refuse(&changed)?;
    }
    let mut changed = ticket.clone();
    *changed.last_mut().unwrap() = "unsupported".into();
    f.refuse(&changed)?;

    // Another client's key makes a ticket stale.
    let stale = f.ticket("other")?;
    f.press("view", "F11", &f.base)?;
    f.refuse(&stale)?;
    f.zoom("other", "1")?;
    f.zoom("view", "0")?;
    let attach = format!("TERM=xterm-256color tmux -L {INNER} attach -f read-only -t =main");
    f.os.terminal("reader", &attach, 100, 32)?;
    until("a third client", || {
        Ok(f.os.t("list-clients -F #{client_pid}")?.lines().count() == 3)
    })?;
    f.refuse(&f.ticket("reader")?)
}

fn patched_menus() -> Check {
    let f = Focus::new()?;
    let client = f.client("view")?;
    // Opens a menu, answers with raw input and returns what was chosen.
    let answer = |options: &str, yes_first: bool, input: &str| -> Out<String> {
        f.os.t("set-option -gu @choice")?;
        let no = ["Cancel", "n", "set-option -g @choice cancel"];
        let yes = ["Yes", "y", "set-option -g @choice yes"];
        let rows = if yes_first { [yes, no] } else { [no, yes] }.concat();
        let mut args = vec![
            "display-menu",
            "-c",
            &client,
            "-t",
            &f.split,
            "-x",
            "8",
            "-y",
            "20",
            "-T",
            "ProofMenu",
        ];
        args.extend(options.split_whitespace());
        args.extend(rows);
        args.extend(["", "-Unavailable", "d", "set-option -g @choice BAD"]);
        std::thread::scope(|scope| -> Check {
            let menu = scope.spawn(|| f.os.tmux(&args).map(|_| ()).map_err(|e| e.to_string()));
            let typed = f.os.see("ProofMenu").and_then(|_| f.os.typed(input));
            menu.join().unwrap()?;
            typed
        })?;
        f.os.gone("ProofMenu")?;
        f.os.t("show-options -gqv @choice")
    };
    for (options, yes_first, input, chosen) in [
        ("-C 1", true, "\r", "cancel"),
        ("-C -", false, "\r", ""),
        ("-C 0", false, "\x1b", ""),
        ("-C 0", false, "\x07", ""),
        // Without -C the first row stays the keyboard's default.
        ("", false, "\r", "cancel"),
    ] {
        assert_eq!(
            answer(options, yes_first, input)?,
            chosen,
            "{options} {input:?}"
        );
    }
    for stay in ["-C 0", "-C 0 -O"] {
        // Yes, the separator, the disabled row, the border, and far outside; -O keeps the menu open after a miss.
        let leave = if stay.ends_with("-O") { "\x1b" } else { "" };
        for (x, y, chosen) in [
            (11, 17, "yes"),
            (11, 18, ""),
            (11, 19, ""),
            (9, 16, ""),
            (3, 3, ""),
        ] {
            let leave = if chosen.is_empty() { leave } else { "" };
            let click = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m{leave}");
            assert_eq!(answer(stay, false, &click)?, chosen, "{stay} at {x},{y}");
        }
    }
    Ok(())
}
