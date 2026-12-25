// AI-hint: Tests of the Tmux OS key tables, menus, floating panes, hidden sessions and launcher, driven through real terminals.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux/tmux_os.rs, tools/native/mios-unit-gen/src/tmux_os.rs, src/mios-rs/miosd/src/launcher.rs
use super::*;
use std::collections::BTreeSet;

const MENUS: &str =
    "[terminal.popups]\nenabled = false\n[keybindings.tmux.launcher]\nenabled = false\n";
const PLAIN: &str = "[terminal.popups]\nenabled = false\n";
const APPS: &str = r#"
[terminal.tui_launcher]
popup_scope = SCOPE
[[terminal.tuis]]
id = "ok"
label = "Fake OK"
section = "system"
mode = "window"
argv = ["fake-tui", "window"]
[[terminal.tuis]]
id = "missing"
label = "Fake Missing"
section = "system"
mode = "window"
argv = ["no-such-tui"]
[[terminal.tuis]]
id = "pop"
label = "Fake Popup"
section = "mios"
mode = "popup"
argv = ["fake-tui", "popup"]
[[terminal.tuis]]
id = "novt"
label = "Fake NoVT"
section = "files"
mode = "window"
vt_ok = false
argv = ["fake-tui", "novt"]
[[terminal.tuis]]
id = "vtrow"
label = "Fake VT"
section = "edit"
mode = "window"
argv = ["fake-tui", "gui"]
argv_vt = ["fake-tui", "vt"]
"#;
/// The stand-in apps, with `extra` settings, popups started without a scope of their own.
pub(super) fn apps(extra: &str) -> String {
    format!("{extra}{}", APPS.replace("SCOPE", r#"["env", "--"]"#))
}
fn tmux_setting(path: &[&str]) -> &'static toml::Value {
    setting(&[&["keybindings", "tmux"], path].concat())
}
fn word(value: &toml::Value) -> &str {
    value.as_str().unwrap()
}

/// The keys bound in the prefix table.
fn prefix_keys(os: &Os) -> Out<BTreeSet<String>> {
    let key = regex::Regex::new(r"(?m)^bind-key\s+(?:-r\s+)?-T prefix\s+(\S+)")?;
    let listing = os.t("list-keys -T prefix")?;
    let keys = key.captures_iter(&listing);
    Ok(keys.map(|found| found[1].replace('\\', "")).collect())
}
fn menu_aliases(os: &Os) -> Out<usize> {
    let alias = regex::Regex::new(r#"(?m)^command-alias\[\d+\] "?mios-menu"#)?;
    let all = os.t("show -s command-alias")?;
    Ok(alias.find_iter(&all).count())
}
/// Columns and rows of a floating app where there is room: the set width, and its height by the set shape.
pub(super) fn window_size() -> (i64, i64) {
    let popups = setting(&["terminal", "popups"]);
    let source = |name: &str| {
        let path = word(&popups[name]);
        setting(&path.split('.').collect::<Vec<_>>())
    };
    let number = |value: &toml::Value| match value.as_float() {
        Some(number) => number,
        None => value.as_integer().unwrap() as f64,
    };
    let (width, most) = (
        number(&source("window_size_source")[0]),
        number(&source("window_size_source")[1]),
    );
    let (cell, line) = (
        number(source("font_width_source")),
        number(source("font_height_source")),
    );
    let shaped = width * cell / (line * number(source("aspect_source")));
    (width as i64, shaped.floor().min(most) as i64)
}
/// Where a text stands on the screen: column and row counted from 1, for [`Os::click`].
fn place(screen: &str, text: &str) -> Out<(usize, usize)> {
    for (row, line) in screen.lines().enumerate() {
        if let Some(at) = line.find(text) {
            // Inside a popup: the status line may name the same window.
            if line[..at].contains('│') {
                return Ok((line[..at].chars().count() + 2, row + 1));
            }
        }
    }
    Err(format!("{text:?} is not in a popup:\n{screen}").into())
}
fn floats(os: &Os, target: &str, format: &str) -> Out<Vec<String>> {
    let rows = os.panes(target, &format!("#{{pane_floating_flag}}|{format}"))?;
    let floating = rows.iter().filter_map(|row| row.strip_prefix("1|"));
    Ok(floating.map(String::from).collect())
}
fn two_columns(screen: &str) -> bool {
    let row = regex::Regex::new(r"\S ─{5,}.*\S ─{5,}").unwrap();
    screen.lines().any(|line| row.is_match(line))
}

const CASES: &[Case] = &[
    (
        "the key tables match the settings and a reload leaves nothing old",
        tables,
    ),
    ("a key's job runs on the pane it was pressed in", run_shell),
    (
        "menus follow keyboard, controller, mouse and console",
        menus,
    ),
    ("a right-click menu opens wherever it fits", right_click),
    (
        "the float shell hides, keeps its content, takes a pane and gives it back",
        float_shell,
    ),
    (
        "a float shell ends with its session and no other",
        float_reaper,
    ),
    (
        "hidden sessions are neither listed nor cycled to",
        hidden_sessions,
    ),
    (
        "the apps menu lists what is installed and starts it by its mode",
        apps_menu,
    ),
    (
        "the launcher is organised and follows keys, controller and mouse",
        launcher,
    ),
    (
        "without the launcher the menu is a single column",
        launcher_off,
    ),
    (
        "find in the launcher types literally and opens the match",
        launcher_find,
    ),
    (
        "find on a small terminal: no match, cancel, click",
        launcher_find_small,
    ),
    (
        "the launcher starts the found app, by key and by click, and floats a pane",
        launcher_starts,
    ),
    (
        "popups open centred as floating panes and leave the pane under them",
        centred,
    ),
];
#[test]
fn popups() {
    table(CASES);
}

fn tables() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(PLAIN, 100, 30)?;
    let kb = |path: &[&str]| word(setting(&[&["keybindings"], path].concat())).to_string();
    let mut want: BTreeSet<String> = [
        kb(&["tmux", "menu_key"]),
        kb(&["tmux", "launcher_key"]),
        kb(&["tmux", "float", "new_key"]),
        kb(&["tmux", "float", "toggle_key"]),
        kb(&["tmux", "float", "lift_key"]),
        kb(&["agent", "accept_key"]),
        kb(&["tmux_prefix"]),
    ]
    .into();
    for rows in [
        setting(&["keybindings", "actions"]),
        tmux_setting(&["bindings"]),
    ] {
        let rows = rows.as_array().unwrap().iter();
        want.extend(rows.map(|row| word(&row["key"]).to_string()));
    }
    assert_eq!(prefix_keys(&os)?, want);
    let root = os.t("list-keys -T root")?;
    has(&root, &["S-Enter"])?;
    let right_click = regex::Regex::new(r"MouseDown3Pane\s+select-pane -t = \\; if-shell")?;
    assert!(right_click.is_match(&root), "{root}");
    let count = || -> Out<_> {
        let features = os.t("show -s terminal-features")?;
        let hooks = os.t("show-hooks -g")?;
        let extended = features.matches("extkeys").count();
        Ok((menu_aliases(&os)?, extended, hooks.lines().count()))
    };
    let first = count()?;
    let length = |path: &[&str]| tmux_setting(path).as_array().unwrap().len();
    // Desktop and console for every menu, the same again for the right-click menus (pane and root), and mios-menu.
    assert_eq!(first.0, 2 * length(&["menus"]) + 2 * 2 + 1);
    assert_eq!(first.1, length(&["extended_key_terms"]));
    for _ in 0..2 {
        os.tmux(&["source-file", &os.at("runtime/test.conf")])?;
    }
    assert_eq!(count()?, first, "a reload adds nothing");
    assert_eq!(
        os.t("show -sv extended-keys")?,
        kb(&["tmux", "extended_keys"])
    );

    let small = r#"
[mcp.tmux.workspace]
global_sessions = false
[terminal.popups]
enabled = false
[keybindings]
mouse = false
[keybindings.tmux]
extended_key_terms = ["xterm*"]
menus = [
  { id = "root", title = "MiOS", items = [ { label = "Keys", key = "?" } ] },
  { id = "kill-pane", title = "Kill?", start = 1, items = [ { label = "Yes", key = "y", command = "kill-pane" }, { label = "No", key = "n", command = "" } ] },
  { id = "kill-window", title = "Kill?", start = 1, items = [ { label = "Yes", key = "y", command = "kill-window" }, { label = "No", key = "n", command = "" } ] },
]
[keybindings.tmux.float]
enabled = false
"#;
    write(&os.dir.path().join("host.toml"), small);
    let small = os.render("smaller")?;
    os.t(&format!("source-file {small}"))?;
    lacks(&os.t("show -s command-alias")?, &["mios-menu-pane"])?;
    let after = count()?;
    assert_eq!((after.0, after.1), (7, 1));
    assert!(!right_click.is_match(&os.t("list-keys -T root")?));
    lacks(&os.t("show-hooks -g")?, &["\nsession-closed["])?;
    assert!(!prefix_keys(&os)?.contains(&kb(&["tmux", "float", "new_key"])));
    Ok(())
}

fn run_shell() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(PLAIN, 100, 30)?;
    let conf = fs::read_to_string(os.at("runtime/test.conf"))?;
    let menu = os
        .run("mios-gen")
        .args(["tmux-menu", "apps", "--rows", "60"]);
    let menu = menu.ok()?;
    let jobs = |text: &str| -> Out<usize> {
        // `run-shell -C` is a tmux command inside the server: no job, so nothing inherits TMUX_PANE.
        let rest = text.split("run-shell").skip(1);
        let mut found = 0;
        for job in rest.filter(|job| !job.starts_with(" -C ")) {
            has(job, &["TMUX_PANE=#{pane_id}"])?;
            found += 1;
        }
        Ok(found)
    };
    for (lines, least) in [
        (conf.lines().collect::<Vec<_>>(), 11),
        (menu.split('\0').collect(), 1),
    ] {
        let mut seen = 0;
        for line in lines {
            seen += jobs(line).map_err(|e| format!("{e} in {line}"))?;
        }
        assert!(seen >= least, "only {seen} jobs");
    }
    os.look(100, 30)?;
    let (named, bare) = (os.at("named"), os.at("bare"));
    // Single quotes: inside double quotes tmux itself would expand $TMUX_PANE.
    let job =
        format!("run-shell -b 'TMUX_PANE=#{{pane_id}} sh -c \"echo \\$TMUX_PANE > {named}\"'");
    os.tmux(&["bind-key", "Z", &job])?;
    let job = format!("run-shell -b 'sh -c \"echo x\\$TMUX_PANE > {bare}\"'");
    os.tmux(&["bind-key", "Y", &job])?;
    let second = os.t("split-window -P -F #{pane_id} -t main")?;
    os.keys("C-b Z")?;
    os.keys("C-b Y")?;
    let answer = |file: &str| {
        wait("the job writes its pane", 25, || {
            let text = fs::read_to_string(file)?;
            Ok(text.ends_with('\n').then(|| text.trim().to_string()))
        })
    };
    assert_eq!(answer(&named)?, second);
    assert_ne!(
        answer(&bare)?,
        format!("x{second}"),
        "a job alone does not know its pane"
    );
    Ok(())
}

fn menus() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(MENUS, 80, 24)?;
    let client = os.look(80, 24)?;
    // Keys sent as the client's own, which is how the controller arrives.
    let pad = |keys: &str| os.t(&format!("send-keys -c {client} -K {keys}"));
    os.keys("C-b Space")?;
    has(&os.see("Detach")?, &["MiOS", "╭"])?;
    pad("Down Down Enter")?;
    let float = wait("New floating pane", 25, || {
        Ok(floats(&os, "main", "#{pane_id}")?.pop())
    })?;
    os.t(&format!("kill-pane -t {float}"))?;

    let victim = os.t("split-window -d -P -F #{pane_id} -t main")?;
    os.t(&format!("select-pane -t {victim}"))?;
    let alive = || Ok(os.panes("main", "#{pane_id}")?.contains(&victim));
    os.keys("C-b x")?;
    os.see("Kill pane")?;
    pad("Enter")?;
    os.gone("Kill pane")?;
    assert!(alive()?, "the question starts on No");
    os.keys("C-b x")?;
    os.see("Kill pane")?;
    pad("Up Enter")?;
    until("Yes kills the pane", || alive().map(|alive: bool| !alive))?;

    os.t("copy-mode -t main")?;
    os.click(2, 10, 3)?;
    has(&os.see("Go to top")?, &["MiOS pane"])?;
    pause(400);
    has(&os.screen("view")?, &["Go to top"])?;
    os.keys("Escape")?;
    os.gone("Go to top")?;
    os.t("send-keys -t main -X cancel").ok();

    // The Linux console: single borders, named colours, no private glyphs.
    let console = os.view("vt", "linux", "main", (80, 20))?;
    os.keys_in("vt", "C-b Space")?;
    let screen = os.see_in("vt", "Detach")?;
    has(&screen, &["┌"])?;
    lacks(&screen, &["╭"])?;
    os.keys_in("vt", "Escape")?;
    until("Escape closes the console menu", || {
        Ok(!os.screen("vt")?.contains('┌'))
    })?;
    let of = |client: &str, format: &str| os.t(&format!("display -p -c {client} {format}"));
    for (client, is_console) in [(&console, "1"), (&client, "0")] {
        assert!(!of(client, "#{T:status-left}")?.trim().is_empty());
        assert_eq!(of(client, "#{E:@mios-console-client}")?, is_console);
    }
    lacks(&of(&console, "#{T:status-left}")?, &["#[fg=#"])?;

    os.resize(80, 10)?;
    pause(400);
    os.keys("C-b Space")?;
    os.see("too small").map(|_| ())
}

fn right_click() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(MENUS, 80, 30)?;
    os.look(80, 30)?;
    // tmux drops a menu that would run off the screen, so a low click must open it above the pointer.
    let mut top = Vec::new();
    for y in [3, 15, 26] {
        os.typed(&format!("\x1b[<2;10;{y}M"))?;
        let screen = os.see("╭")?;
        top.push(screen.lines().position(|line| line.contains('╭')).unwrap());
        os.typed(&format!("\x1b[<2;0;{y}m"))?;
        os.keys("Escape")?;
        os.gone("╭")?;
        pause(300);
    }
    assert_eq!(top[0], 2, "right below a high click: {top:?}");
    assert!(top[2] < 25, "above a low click: {top:?}");
    Ok(())
}

fn float_shell() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(PLAIN, 100, 30)?;
    let client = os.look(100, 30)?;
    let title = word(tmux_setting(&["float", "shell_title"]));
    let id = os.ask("main", "#{session_id}")?;
    let name = float_name(&id);
    os.keys("C-b `")?;
    os.see(title)?;
    let bare = format!("show -qv -t ={name}: @mios-bare");
    until("the float shell is bare", || Ok(os.t(&bare)? == "1"))?;
    os.typed("echo FLOAT$((40+2))MARK")?;
    os.keys("Enter")?;
    os.see("FLOAT42MARK")?;
    os.keys("C-b `")?;
    os.gone(title)?;
    assert!(os.sessions()?.contains(&name), "hiding keeps it");
    assert_eq!(
        os.t(&format!("display -p -c {client} #{{client_session}}"))?,
        "main"
    );
    os.keys("C-b `")?;
    os.see("FLOAT42MARK")?;
    os.keys("C-b `")?;
    os.gone(title)?;

    let lifted = os.t("split-window -P -F #{pane_id} -t main sleep 300")?;
    let window = os.ask(&lifted, "#{window_id}")?;
    os.keys("C-b F")?;
    until("the pane is lifted", || {
        Ok(os.ask(&lifted, "#{session_name}")? == name)
    })?;
    os.see(title)?;
    assert_eq!(
        os.t(&format!("show -pqv -t {lifted} @mios-float-origin"))?,
        window
    );
    assert_eq!(os.ask(&window, "#{window_panes}")?, "1");
    os.keys("C-b F")?;
    until("the pane is docked", || {
        Ok(os.ask(&lifted, "#{window_id}")? == window)
    })?;
    os.gone(title)?;

    let panes = os.panes("main", "#{pane_id}")?;
    let shell = panes.iter().find(|pane| **pane != lifted).unwrap();
    os.t(&format!("select-pane -t {shell}"))?;
    os.t(&format!("send-keys -t {shell} cd Space /usr/share Enter"))?;
    until("cd", || {
        Ok(os.ask(shell, "#{pane_current_path}")? == "/usr/share")
    })?;
    os.keys("C-b *")?;
    let path = wait("a floating pane", 25, || {
        Ok(floats(&os, "main", "#{pane_current_path}")?
            .pop()
            .filter(|p| !p.is_empty()))
    })?;
    assert_eq!(path, "/usr/share", "a new floating pane keeps the folder");
    Ok(())
}
fn float_name(session: &str) -> String {
    let prefix = word(tmux_setting(&["float", "session_prefix"]));
    format!("{prefix}{}", session.trim_start_matches('$'))
}

fn float_reaper() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(PLAIN, 100, 30)?;
    let hook = os.t("show-hooks -g session-closed")?;
    has(&hook, &["run-shell -C"])?;
    lacks(&hook, &["run-shell -b", "mios-terminal", "python"])?;
    let mut shells = Vec::new();
    for parent in ["main", "second", "third"] {
        if parent != "main" {
            os.t(&format!("new-session -d -s {parent} sleep 300"))?;
        }
        if parent != "third" {
            let id = os.ask(&format!("={parent}:"), "#{session_id}")?;
            let shell = float_name(&id);
            os.t(&format!("new-session -d -s {shell}"))?;
            os.t(&format!("set -t ={shell}: @mios-float-parent {id}"))?;
            shells.push(shell);
        }
    }
    os.t("kill-session -t =second")?;
    until("its float shell ends too", || {
        Ok(!os.sessions()?.contains(&shells[1]))
    })?;
    os.t("kill-session -t =third")?;
    pause(400);
    let mut left = os.sessions()?;
    left.sort();
    assert_eq!(left, ["main", &shells[0]]);
    Ok(())
}

fn hidden_sessions() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(PLAIN, 100, 30)?;
    let client = os.look(100, 30)?;
    for name in ["mios-workspace-9", "mios-float-77", "zz-visible"] {
        os.t(&format!("new-session -d -s {name} sleep 300"))?;
    }
    os.keys("C-b w")?;
    let screen = os.see("zz-visible")?;
    has(&screen, &["main"])?;
    lacks(&screen, &["mios-workspace-9", "mios-float-77"])?;
    os.keys("q")?;
    os.gone("zz-visible")?;
    for (key, lands_on) in [(")", "zz-visible"), (")", "main"), ("(", "zz-visible")] {
        os.keys(&format!("C-b {key}"))?;
        until(lands_on, || {
            Ok(os.t(&format!("display -p -c {client} #{{client_session}}"))? == lands_on)
        })?;
    }
    os.t("choose-tree -t main -f #{==:1,0}").ok();
    assert!(
        os.sessions()?.contains(&"main".into()),
        "a tree without a match does no harm"
    );
    Ok(())
}

fn apps_menu() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    // A scope of its own needs the user's service manager.
    let manager = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let probe = run("systemd-run").args(["--user", "--scope", "--quiet", "--collect", "true"]);
    let probe = probe.env("XDG_RUNTIME_DIR", &manager).done();
    let scoped = !manager.is_empty() && probe.is_ok_and(|done| done.code == 0);
    let mut host = apps(PLAIN);
    if scoped {
        let scope = setting(&["terminal", "tui_launcher", "popup_scope"]).to_string();
        let scope = scope.replacen(
            '[',
            &format!("[\"env\", \"XDG_RUNTIME_DIR={manager}\", "),
            1,
        );
        host = format!("{PLAIN}{}", APPS.replace("SCOPE", &scope));
    }
    let os = Os::start(&host, 100, 30)?;
    let client = os.look(100, 30)?;
    os.keys("C-b e")?;
    let screen = os.see("Fake OK")?;
    has(&screen, &["MiOS AI"])?;
    lacks(&screen, &["Fake Missing"])?;
    os.keys("Escape")?;
    os.gone("Fake OK")?;
    let pane = os.ask("main", "#{pane_id}")?;
    let start = |app: &str, console: u32| {
        let args = format!("mios-terminal --app {app} --console {console} --client {client}");
        os.job(&pane, &args)
    };
    start("ok", 0)?;
    until("a window for the app", || {
        Ok(os
            .t("list-windows -t main -F #{window_name}|")?
            .contains("Fake OK|"))
    })?;
    start("vtrow", 1)?;
    until("the console's own command", || Ok(os.started("vt") == 1))?;
    start("novt", 1)?;
    start("pop", 0)?;
    has(&os.see("FAKE-TUI popup")?, &["Fake Popup"])?;
    assert_eq!(
        (os.started("novt"), os.started("gui")),
        (0, 0),
        "not for a console"
    );
    if scoped {
        let server = os.t("display -p #{pid}")?;
        let server = fs::read_to_string(format!("/proc/{server}/cgroup"))?;
        let log = os.tui_log();
        let popup = log.lines().find_map(|line| line.strip_prefix("popup|"));
        let popup = popup.unwrap();
        assert!(
            popup != server.trim() && popup.ends_with(".scope"),
            "{popup}"
        );
    }
    Ok(())
}

fn launcher() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    let os = Os::start(&apps(PLAIN), 120, 36)?;
    os.t("new-window -d -t main: -n editor sleep 300")?;
    os.t("split-window -d -t main:editor sleep 300")?;
    let client = os.look(120, 36)?;
    let pad = |keys: &str| os.t(&format!("send-keys -c {client} -K {keys}"));
    let open = || -> Out<String> {
        os.keys("C-b Space")?;
        os.see("Running ─")
    };
    let screen = open()?;
    for header in [
        "Running",
        "AI and agents",
        "Tmux-OS",
        "Pane",
        "Window",
        "Session",
    ] {
        has(&screen, &[&format!("{header} ─────")])?;
    }
    assert!(two_columns(&screen), "{screen}");
    has(&screen, &["Fake OK"])?;
    lacks(&screen, &["Fake Missing"])?;
    let top: Vec<char> = screen
        .lines()
        .find(|l| l.contains('╭'))
        .unwrap()
        .chars()
        .collect();
    let left = top.iter().position(|c| *c == '╭').unwrap();
    let right = 120 - 1 - top.iter().rposition(|c| *c == '╮').unwrap();
    assert!(left.abs_diff(right) <= 2, "not centred: {left} and {right}");

    let window = || os.t(&format!("display -p -c {client} #{{window_name}}"));
    assert_eq!(window()?, "bash");
    // The d-pad types on the virtual keyboard; tmux drops cursor keys that -K aims at a popup.
    os.keys("Down")?;
    pad("Enter")?;
    until("Enter on a running window goes to it", || {
        Ok(window()? == "editor")
    })?;
    os.gone("Running ─")?;
    open()?;
    pad("Escape")?;
    os.gone("Running ─")?;

    // A right-click on a running window offers what can be done with it.
    let (x, y) = place(&open()?, "editor")?;
    os.click(2, x, y)?;
    let screen = os.see("Float the pane")?;
    has(
        &screen,
        &[
            "Options",
            "Pop out to its own window",
            "Move to window...",
            "Move to session...",
            "Close...",
        ],
    )?;
    for _ in 0..2 {
        pad("Escape")?;
        pause(300);
    }
    os.gone("Running ─")?;

    // Without a desktop, popping out makes a session of its own.
    open()?;
    pad("Tab")?;
    let (x, y) = place(
        &os.see("Pop out to its own window")?,
        "Pop out to its own window",
    )?;
    os.click(0, x, y)?;
    until("popped out", || {
        Ok(os.sessions()?.iter().any(|name| name.starts_with("pop-")))
    })?;
    os.gone("Pop out")?;

    let panes = || os.t("list-panes -a -F #{pane_id}");
    let before = panes()?;
    let ask_close = || -> Check {
        open()?;
        os.keys("Tab")?;
        os.see("Close...")?;
        os.keys("End Enter")?;
        os.see("Close it?").map(|_| ())
    };
    ask_close()?;
    pad("Enter")?;
    os.gone("Close it?")?;
    assert_eq!(panes()?, before, "No keeps it");
    for _ in 0..2 {
        pad("Escape")?;
        pause(300);
    }
    os.gone("Running ─")?;
    ask_close()?;
    os.keys("Down Enter")?;
    until("Yes closes it", || {
        panes().map(|now: String| now.len() < before.len())
    })
}

fn launcher_off() -> Check {
    need(&["mios-gen", "mios-unit-gen"])?;
    let os = Os::start(MENUS, 120, 36)?;
    os.look(120, 36)?;
    os.keys("C-b Space")?;
    let screen = os.see("Detach")?;
    lacks(&screen, &["Running ─────"])?;
    assert!(!two_columns(&screen), "{screen}");
    Ok(())
}

fn launcher_find() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    let os = Os::start(&apps(""), 120, 36)?;
    os.look(120, 36)?;
    os.keys("C-b Space")?;
    os.see("/ or Ctrl+F")?;
    os.keys("C-f")?;
    os.typed("q 2")?;
    has(&os.see("Find: q 2")?, &["No available matches"])?;
    assert_eq!(os.tui_log(), "", "typing starts nothing");
    os.keys("C-u")?;
    os.typed("fake ok")?;
    os.see("Find: fake ok")?;
    lacks(&os.see("Fake OK")?, &["Fake Popup"])?;
    os.keys("Tab")?;
    has(&os.see("Options: Fake OK")?, &["Esc back"])?;
    os.keys("Escape")?;
    os.gone("Options: Fake OK")?;
    os.see("Find: fake ok").map(|_| ())
}

fn launcher_find_small() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    let os = Os::start(&apps(""), 80, 30)?;
    os.view("view", "vt220", "main", (80, 30))?;
    os.keys("C-b Space")?;
    os.see("/ or Ctrl+F")?;
    os.typed("/")?;
    os.typed("zzzz-missing")?;
    os.see("No available matches")?;
    os.keys("Enter")?;
    pause(500);
    os.see("Find: zzzz-missing")?;
    os.keys("Escape")?;
    os.see("/ or Ctrl+F")?;
    assert_eq!(os.tui_log(), "");
    os.typed("/fake ok")?;
    os.see("Find: fake ok")?;
    lacks(&os.see("Fake OK")?, &["Fake Popup"])
}

fn launcher_starts() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd"])?;
    // The launcher starts only this path, so a checkout alone cannot do it.
    let terminal = "/usr/libexec/mios/mios-terminal";
    if !Path::new(terminal).is_file() {
        return skip(format!("{terminal} is not installed"));
    }
    let os = Os::start(&apps(PLAIN), 120, 36)?;
    os.t("new-window -d -t main: -n editor sleep 300")?;
    os.t("split-window -d -t main:editor sleep 300")?;
    os.look(120, 36)?;
    for count in 1..=2 {
        os.keys("C-b Space")?;
        os.see("/ or Ctrl+F")?;
        os.typed("/fake ok")?;
        os.see("Find: fake ok")?;
        if count == 1 {
            os.keys("Enter")?;
        } else {
            let (x, y) = place(&os.see("Fake OK")?, "Fake OK")?;
            os.click(0, x + 1, y)?;
        }
        until("the match starts", || Ok(os.started("window") == count))?;
        os.gone("Find:")?;
        // Else the launcher finds the running window instead of the app.
        os.tmux(&["kill-window", "-t", "main:Fake OK"])?;
    }
    assert_eq!(os.started("popup"), 0);
    os.keys("C-b Space")?;
    let (x, y) = place(&os.see("Running ─")?, "editor")?;
    os.click(2, x, y)?;
    let (x, y) = place(&os.see("Float the pane")?, "Float the pane")?;
    os.click(0, x, y)?;
    let prefix = word(tmux_setting(&["float", "session_prefix"]));
    until("the pane is in the float shell", || {
        let all = os.t("list-panes -a -F #{session_name}|#{pane_current_command}")?;
        Ok(all
            .lines()
            .any(|l| l.starts_with(prefix) && l.ends_with("|sleep")))
    })
}

fn centred() -> Check {
    need(&["mios-gen", "mios-unit-gen", "miosd", "mios-toml-get"])?;
    let os = Os::start(&apps(""), 240, 67)?;
    if os
        .t("list-commands new-pane")
        .is_ok_and(|usage| !usage.contains("[-T"))
    {
        return skip("this tmux gives a new floating pane no title");
    }
    let client = os.look(240, 67)?;
    let pane = os.ask("main", "#{pane_id}")?;
    let process = os.ask(&pane, "#{pane_pid}")?;
    // The menu opens when the button is released, or the release would choose from it.
    let root_keys = os.t("list-keys -T root")?;
    let released = root_keys
        .lines()
        .find(|line| line.contains("MouseUp3Pane "));
    has(released.unwrap_or_default(), &["mios-menu-pane-mouse"])?;
    let (width, height) = window_size();
    let middle = |format: &str| -> Out<i64> { Ok(os.ask(&pane, format)?.parse()?) };
    let left = (middle("#{window_width}")? - width) / 2;
    let top = (middle("#{window_height}")? - height) / 2;
    let want = format!("|{width}|{height}|{left}|{top}");
    let whole = "#{pane_id}|#{pane_width}|#{pane_height}|#{pane_left}|#{pane_top}";
    let opened = || -> Out<String> {
        let float = wait("a floating pane", 25, || {
            Ok(floats(&os, "main", whole)?.pop())
        })?;
        assert!(float.ends_with(&want), "{float}, expected {want}");
        assert_eq!(os.ask(&pane, "#{pane_pid}")?, process);
        Ok(float.split('|').next().unwrap().into())
    };
    let root = root();
    os.job(
        &pane,
        &format!("mios-gen tmux-os --root {root} app ok --client {client}"),
    )?;
    let float = opened()?;
    until("the app runs in it", || Ok(os.started("window") == 1))?;
    os.keys("C-b Space")?;
    let screen = os.see("/ or Ctrl+F")?;
    let box_at = |line: &str| {
        let line: Vec<char> = line.chars().collect();
        let left = line.iter().position(|c| *c == '╭')?;
        Some((left, line.iter().rposition(|c| *c == '╮')? - left + 1))
    };
    let boxes = screen.lines().skip(1).filter_map(box_at);
    assert!(
        boxes
            .clone()
            .any(|(left, wide)| left > 0 && wide <= width as usize),
        "{screen}"
    );
    os.keys("Escape")?;
    os.gone("/ or Ctrl+F")?;
    os.t(&format!("kill-pane -t {float}"))?;
    os.t(&format!("select-pane -t {pane}"))?;
    os.t(&format!("copy-mode -t {pane}"))?;
    // The release of the click that opened a centred menu must not choose the row under the pointer.
    for (x, y) in [(10, 3), (120, 32), (230, 60)] {
        os.click(2, x, y)?;
        let screen = os.see("Go to top")?;
        let menu = screen
            .lines()
            .filter_map(box_at)
            .map(|(_, wide)| wide)
            .max();
        assert!(
            menu.is_some_and(|wide| (54..=60).contains(&wide)),
            "{menu:?}\n{screen}"
        );
        assert!(os.panes("main", "#{pane_id}")?.contains(&pane));
        os.keys("Escape")?;
        os.gone("Go to top")?;
    }
    os.t(&format!("send-keys -t {pane} -X cancel"))?;
    os.job(
        &pane,
        &format!("mios-gen tmux-os --root {root} float new --client {client}"),
    )?;
    let float = opened()?;
    os.t(&format!("kill-pane -t {float}"))?;

    // From a terminal outside tmux the app waits for its own client and floats there.
    let entry = format!(
        "{} --app ok --console 0; sleep 30",
        os.at("bin/mios-terminal")
    );
    os.terminal("entry", &entry, 240, 67)?;
    let base = word(setting(&["terminal", "sessions", "new_session_name"]));
    let target = format!("={base}:");
    let float = wait("the app floats in the new session", 40, || {
        Ok(floats(&os, &target, "#{pane_width}|#{pane_height}")?.pop())
    })?;
    assert_eq!(float, format!("{width}|{height}"));
    assert_eq!(os.t(&format!("show -qv -t {target} @mios-bare"))?, "1");
    assert_eq!(os.ask(&pane, "#{pane_pid}")?, process);
    Ok(())
}
