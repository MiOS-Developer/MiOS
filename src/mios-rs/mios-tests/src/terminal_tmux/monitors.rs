// AI-hint: Tests of the session selector, the agent workspace view and the dashboard entry, each in a private tmux server.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux.rs, src/mios-rs/miosd/src/sessions.rs, tools/native/mios-agent-relay/src/main.rs, usr/libexec/mios/mios-dashboard
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    thread,
    time::{Duration, Instant},
};

type Got<T> = Result<T, Box<dyn Error>>;

/// A tmux server of its own in a private folder; it ends with the case.
struct Tmux {
    dir: tempfile::TempDir,
    socket: String,
}
impl Tmux {
    fn new() -> Tmux {
        let private = fs::Permissions::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .permissions(private)
            .tempdir()
            .unwrap();
        let socket = dir.path().join("mios-test").display().to_string();
        Tmux { dir, socket }
    }
    fn file(&self, name: &str) -> String {
        self.dir.path().join(name).display().to_string()
    }
    fn tmux(&self, args: &[&str]) -> Got<String> {
        let run = run("tmux").args(["-S", &self.socket, "-f", "/dev/null"]);
        let out = run.args(args).env("TERM", "xterm-256color").ok()?;
        Ok(out.trim_end().into())
    }
    /// Runs one tmux command given as words.
    fn words(&self, command: &str) -> Got<String> {
        self.tmux(&command.split(' ').collect::<Vec<_>>())
    }
    fn screen(&self) -> String {
        self.words("capture-pane -p -t =m:")
            .unwrap_or_else(|e| e.to_string())
    }
    /// Presses a key by its name, or types a text that starts with a slash.
    fn key(&self, key: &str) -> Got<String> {
        match key.starts_with('/') {
            true => self.tmux(&["send-keys", "-t", "=m:", "-l", key]),
            false => self.tmux(&["send-keys", "-t", "=m:", key]),
        }
    }
    fn sees(&self, what: &str, ready: impl Fn(&str) -> bool) -> Got<String> {
        let mut screen = String::new();
        let shown = until(what, || {
            screen = self.screen();
            ready(&screen)
        });
        shown.map_err(|e| format!("{e}; the screen shows:\n{screen}"))?;
        Ok(screen)
    }
}
impl Drop for Tmux {
    fn drop(&mut self) {
        self.words("kill-server").ok();
    }
}

fn until(what: &str, mut ready: impl FnMut() -> bool) -> Check {
    let end = Instant::now() + Duration::from_secs(30);
    while !ready() {
        if Instant::now() > end {
            return Err(format!("never happened: {what}").into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
/// The content of a file once its last line is complete.
fn written(path: &str) -> Got<String> {
    let mut content = String::new();
    until(&format!("{path} is written"), || {
        content = fs::read_to_string(path).unwrap_or_default();
        content.ends_with('\n')
    })?;
    Ok(content.trim().into())
}

// The session selector.

const UID: u32 = 1000;
const NO_NAMESPACE: &str = "no private mount namespace here";
const WIDE: (&str, &str) = ("100", "30");
const APPS: [&str; 4] = ["Console", "Flatpak", "Missing", "Native"];
const TUIS: &str = "TUI apps - this terminal";

fn tabs() -> Vec<&'static str> {
    let tabs = setting(&["terminal", "sessions", "menu", "tabs"]);
    let tabs = tabs.as_array().unwrap().iter();
    tabs.map(|tab| tab.as_str().unwrap()).collect()
}
/// The rows inside the selector's border, without the selection mark.
fn rows(screen: &str) -> Vec<&str> {
    let inside = screen.lines().filter_map(|line| line.strip_prefix('│'));
    let bare = inside.map(|line| line.trim_end_matches('│').trim());
    bare.map(|row| row.trim_start_matches('›').trim()).collect()
}
/// The rows of the section under this header; None until the header shows.
fn section<'a>(screen: &'a str, header: &str) -> Option<Vec<&'a str>> {
    let rows = rows(screen);
    let start = rows.iter().position(|row| *row == header)? + 1;
    let rest = rows[start..].iter().copied();
    Some(rest.take_while(|row| !row.is_empty()).collect())
}
/// One row names every tab, a long name perhaps cut short, and the bottom row explains the keys.
fn has_tabs(screen: &str) -> bool {
    let named = |row: &str| {
        let mut rest = row;
        tabs().iter().all(|tab| {
            let at = rest.find(tab.split(' ').next().unwrap());
            rest = at.map_or("", |at| &rest[at..]);
            at.is_some()
        })
    };
    rows(screen).into_iter().any(named) && screen.lines().any(|line| line.starts_with("Enter open"))
}

/// Runs `miosd sessions` as user 1000 with its own /run, /usr/bin and /usr/libexec; false where that is not allowed.
fn selector(tmux: &Tmux, user: &str, options: &str, (w, h): (&str, &str)) -> Got<bool> {
    let space = ["-m", "--map-user=1000", "--map-group=1000", "--keep-caps"];
    if run("unshare").args(space).args(["true"]).done()?.code != 0 {
        return Ok(false);
    }
    native("mios-gen").args(["--help"]).ok()?;
    let (dir, top) = (tmux.dir.path(), repo().canonicalize()?);
    let native = format!("bash {}/tools/lib/native.sh", top.display());
    let generator = format!("#!/bin/sh\nexec {native} mios-gen \"$@\"\n");
    stand_in(dir, "usr/bin/mios-gen", &generator);
    let terminal = "usr/libexec/mios/mios-terminal";
    stand_in(dir, terminal, text(terminal));
    stand_in(dir, "bin/tailscale", "#!/bin/sh\nexit 1\n");
    write(&dir.join("user.toml"), user);
    let script = format!(
        "set -e; mkdir -p $D/run; chmod 700 $D/run; mount -t tmpfs t /run
        mkdir -p $XDG_RUNTIME_DIR; mount --bind $D/run $XDG_RUNTIME_DIR
        for d in bin libexec; do
            mkdir -p $D/old/$d; mount --rbind /usr/$d $D/old/$d
            ln -s $D/old/$d/* $D/usr/$d 2>/dev/null || true; mount --bind $D/usr/$d /usr/$d
        done
        exec $(command -v tmux) -S {} -f /dev/null new-session -d -s m -x {w} -y {h} \
        'PATH=$D/bin:$PATH {native} miosd sessions --root {} {options}; sleep 60'",
        tmux.socket,
        top.display()
    );
    let start = run("unshare").args(space).args(["sh", "-c", &script]);
    start
        .env("D", dir)
        .env("HOME", dir)
        .env("TERM", "xterm-256color")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{UID}"))
        .env("MIOS_VENDOR_TOML", top.join("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", dir.join("none"))
        .env("MIOS_USER_TOML", dir.join("user.toml"))
        .env("MIOS_USER_TOML_D", dir.join("none"))
        .env("MIOS_TERMINAL_TEST_SOCKET_DIR", dir)
        .env("MIOS_TERMINAL_TEST_SOCKET", "mios-tmuxos-test-selector")
        .ok()?;
    tmux.sees("the selector's tabs", has_tabs)?;
    Ok(true)
}

/// What the stand-in world of a selector case holds.
struct World {
    more_apps: usize,
    desktop: bool,
    windows_answers: bool,
    size: (&'static str, &'static str),
}
const WORLD: World = World {
    more_apps: 0,
    desktop: true,
    windows_answers: true,
    size: WIDE,
};

/// Presses `last` over that world: on the first screen, or on the Apps tab after steps that each bring up their text.
/// The selector must then have chosen `wanted`, or still be waiting when that is null.
fn pick(world: World, steps: &[(&str, &str)], last: &str, wanted: Value) -> Check {
    let tmux = Tmux::new();
    let dir = tmux.dir.path();
    let mut apps = vec![
        ("Native".to_string(), ""),
        ("Flatpak".into(), "X-Flatpak=org.fixture.Flatpak\n"),
        ("Console".into(), "Terminal=true\n"),
        ("Hidden".into(), "Hidden=true\n"),
        ("Private".into(), "NoDisplay=true\n"),
        ("Missing".into(), "TryExec=/nowhere/absent\n"),
    ];
    apps.extend((0..world.more_apps).map(|index| (format!("Scroll{index:02}"), "")));
    for (id, more) in apps {
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Fixture {id}\nExec={} %U\n{more}",
            tmux.file("bin/app")
        );
        write(&dir.join(format!("apps/org.fixture.{id}.desktop")), &entry);
    }
    let receipt = json!({"execution_target": {"id": "windows-session", "platform": "windows",
        "session_id": "fixture", "backend": "os-control"}, "windows": []});
    let answer = match world.windows_answers {
        true => format!("echo '{receipt}'"),
        false => "exit 1".into(),
    };
    let probe = format!(
        "[ \"$MIOS_EXECUTION_SESSION\" = os_control.nodes.fixture-windows ] || exit 1\n{answer}"
    );
    for (name, script) in [
        ("app", format!("touch {}", tmux.file("app-ran"))),
        (
            "getent",
            format!("echo fixture:x:{UID}:{UID}:f:/fixture:/bin/sh"),
        ),
        ("mons", "exit 0".into()),
        ("tmux", r"printf 'mios\t2\t1\ntmux-os\t1\t0\n'".into()),
        ("probe", probe),
    ] {
        stand_in(&dir.join("bin"), name, &format!("#!/bin/sh\n{script}\n"));
    }
    if world.desktop {
        let folder = dir.join("run/hypr/mios-fixture");
        fs::create_dir_all(&folder)?;
        let socket = UnixListener::bind(folder.join(".socket.sock"))?;
        thread::spawn(move || {
            for mut client in socket.incoming().flatten() {
                if client.read(&mut [0; 1024]).is_ok_and(|asked| asked > 0) {
                    client.write_all(br#"{"tag":"v0.56.2"}"#).ok();
                }
            }
        });
    }
    let user = format!(
        "[desktop.launch]\napplication_dirs=['{0}/apps']\n[terminal]\nsocket_root='{0}'\n\
        [terminal.sessions]\nssh_timeout_s=1\n[terminal.sessions.menu]\ninventory_program='{0}/usr/bin/mios-gen'\n\
        probe_program='{0}/bin/probe'\n[os_control.nodes.fixture-windows]\nendpoint='http://127.0.0.1:1'\n\
        [[terminal.tuis]]\nid='fixture-tui'\nlabel='Fixture TUI'\nsection='mios'\nmode='window'\nvt_ok=true\n\
        argv=['{0}/bin/mons']\n",
        dir.display()
    );
    let choice = tmux.file("choice.json");
    let options = format!("--selection-output {choice}");
    if !selector(&tmux, &user, &options, world.size)? {
        return skip(NO_NAMESPACE);
    }
    tmux.sees("this node's sessions", |screen| {
        screen.contains("mios 2 window(s), attached")
    })?;
    if !steps.is_empty() {
        visible_apps(&tmux, &world)?;
    }
    for (key, wanted) in steps {
        tmux.key(key)?;
        let screen = tmux.sees(&format!("{wanted} after {key}"), |s| s.contains(wanted))?;
        assert!(has_tabs(&screen) && screen.contains("/ Find"), "{screen}");
        if *key == "End" {
            let tuis = section(&screen, TUIS).ok_or("no terminal apps")?.len();
            let total = tabs().len() + 2 + APPS.len() + world.more_apps + tuis;
            has(&screen, &[&format!("\n{total}/{total}\n")])?;
        }
    }
    tmux.key(last)?;
    let chosen = || {
        let saved: Value = serde_json::from_str(&fs::read_to_string(&choice).ok()?).ok()?;
        Some(saved["choice"].clone())
    };
    if wanted.is_null() {
        thread::sleep(Duration::from_secs(2));
        assert_eq!(chosen(), None);
        assert!(has_tabs(&tmux.screen()), "{}", tmux.screen());
    } else {
        tmux.sees("a choice", |_| chosen().is_some())?;
        assert_eq!(chosen(), Some(wanted));
    }
    assert!(!dir.join("app-ran").exists(), "the selector ran an app");
    Ok(())
}
/// Opens the Apps tab, which lists every app that may be shown and no other.
fn visible_apps(tmux: &Tmux, world: &World) -> Check {
    open_apps(tmux)?;
    let title = setting(&["terminal", "sessions", "menu", "apps_title"]);
    let header = format!("{} - local catalogue", title.as_str().unwrap());
    let screen = tmux.sees("exactly the visible apps", |screen| {
        let Some(mut apps) = section(screen, &header) else {
            return false;
        };
        let end = apps.iter().position(|row| *row == TUIS);
        apps.truncate(end.unwrap_or(apps.len()));
        // More apps than fit: the last case below counts them.
        (world.more_apps > 0 || end.is_some() && apps.len() == APPS.len())
            && !apps.is_empty()
            && apps
                .iter()
                .zip(APPS)
                .all(|(row, app)| row.starts_with(&format!("Fixture {app}")))
    })?;
    lacks(&screen, &["Fixture Hidden", "Fixture Private"])
}
fn open_apps(tmux: &Tmux) -> Check {
    tmux.key("Home")?;
    for _ in tabs().iter().take_while(|tab| **tab != "Apps") {
        tmux.key("Right")?;
    }
    tmux.key("Enter")?;
    Ok(())
}

fn launch(session: &str, name: &str) -> Value {
    json!({"GlobalLaunch": {"session": session, "name": name}})
}
fn here(name: &str) -> Value {
    let socket = format!("/run/user/{UID}/hypr/mios-fixture/.socket.sock");
    launch(&socket, &format!("org.fixture.{name}"))
}

/// Starts a registered terminal app from the selector while `clients` terminals show the selector's session.
fn starts_app(clients: usize, other: bool, refusal: Option<&str>) -> Check {
    let (tmux, viewers) = (Tmux::new(), Tmux::new());
    let (game, marker) = (tmux.file("bin/game"), tmux.file("launched"));
    let script = format!("#!/bin/sh\necho $$ > {marker}\nexec sleep 120\n");
    stand_in(tmux.dir.path(), "bin/game", &script);
    let real = run("sh").args(["-c", "command -v tmux"]).ok()?;
    // An older tmux cannot name a floating pane, so there the app gets a window.
    let floats = run("tmux")
        .args(["list-commands", "new-pane"])
        .done()?
        .out
        .contains("[-T");
    let user = format!(
        "[terminal.popups]\nenabled=true\n[keybindings]\nsocket_name='mios-elsewhere'\n[keybindings.tmux.desktop]\nbinary='{}'\n\
        [terminal]\nsocket_root='{}'\n[[terminal.tuis]]\nid='fixture-game'\nlabel='Private game'\n\
        section='mios'\nmode='window'\nvt_ok=true\nargv=['{game}']\n",
        real.trim(),
        tmux.dir.path().display()
    );
    if !selector(&tmux, &user, "", ("110", "32"))? {
        return skip(NO_NAMESPACE);
    }
    let mut sessions = vec!["m"; clients];
    if other {
        tmux.tmux(&["new-session", "-d", "-s", "other", "sleep 120"])?;
        sessions.push("other");
    }
    for session in &sessions {
        let attach = format!(
            "env -u TMUX -u TMUX_PANE tmux -S {} attach -t ={session}",
            tmux.socket
        );
        viewers.tmux(&["new-session", "-d", "-x", "110", "-y", "33", &attach])?;
    }
    let seen = || {
        tmux.tmux(&["list-clients", "-F", "#{session_name} #{window_id}"])
            .unwrap_or_default()
    };
    until("the attached clients", || {
        seen().lines().count() == sessions.len()
    })?;
    let elsewhere = || {
        seen()
            .lines()
            .find(|line| line.starts_with("other"))
            .map(String::from)
    };
    let before = elsewhere();
    open_apps(&tmux)?;
    tmux.sees("the terminal apps", |screen| {
        section(screen, TUIS).is_some()
    })?;
    tmux.key("/Private game")?;
    tmux.sees("the game's row", |screen| {
        screen.contains("/ Private game")
            && rows(screen).iter().any(|row| row.contains("Private game"))
    })?;
    tmux.key("Enter")?;
    if let Some(why) = refusal {
        tmux.sees(why, |screen| screen.contains(why))?;
        assert!(!Path::new(&marker).exists(), "the app ran");
        assert_eq!(tmux.words("list-windows -t =m:")?.lines().count(), 1);
        return Ok(());
    }
    let pid = written(&marker).map_err(|e| format!("{e}; the screen shows:\n{}", tmux.screen()))?;
    let format = "#{pane_pid} #{pane_current_command} #{?pane_floating_flag,1,0}";
    let panes = || {
        tmux.tmux(&["list-panes", "-s", "-t", "=m:", "-F", format])
            .unwrap_or_default()
    };
    let own = format!("{pid} sleep {}", u8::from(floats));
    until("the app in a pane of its own", || {
        panes().lines().any(|pane| pane == own)
    })
    .map_err(|e| format!("{e}: {}", panes()))?;
    assert_eq!(elsewhere(), before, "the other session's window changed");
    Ok(())
}

const SELECTOR: &[Case] = &[
    ("Tab opens a new session", || {
        pick(WORLD, &[], "Tab", json!({"New": {"node": 0}}))
    }),
    ("Shift-Tab opens nothing", || {
        pick(WORLD, &[], "BTab", Value::Null)
    }),
    ("a row opens with Enter", || {
        // Past the tabs come the two systems, then the first app.
        let down = [
            ("Home", "\n1/"),
            ("Down", "\n5/"),
            ("Down", "\n6/"),
            ("Down", "\n7/"),
        ];
        pick(WORLD, &down, "Enter", here("Console"))
    }),
    (
        "a small window keeps the tabs, scrolls the whole list and searches",
        || {
            let world = World {
                more_apps: 40,
                size: ("50", "20"),
                ..WORLD
            };
            let steps = [
                ("End", "Fixture TUI"),
                ("Home", "\n1/"),
                ("/Fixture Native", "/ Fixture Native"),
            ];
            pick(world, &steps, "Enter", here("Native"))
        },
    ),
    (
        "an app keeps its desktop id and the selected session",
        || {
            pick(
                WORLD,
                &[("/Fixture Native", "/ Fixture Native")],
                "Enter",
                here("Native"),
            )
        },
    ),
    ("a Flatpak app starts the same way", || {
        pick(
            WORLD,
            &[("/Fixture Flatpak", "/ Fixture Flatpak")],
            "Enter",
            here("Flatpak"),
        )
    }),
    ("a registered terminal app opens as itself", || {
        pick(
            WORLD,
            &[("/Fixture TUI", "/ Fixture TUI")],
            "Enter",
            json!({"App": {"id": "fixture-tui"}}),
        )
    }),
    (
        "a Windows system that answers gets the app's name as asked",
        || {
            // The second app is not installed here, which must not matter there.
            for (name, row) in [
                ("Remote App", "Launch by name: Remote App"),
                ("Fixture Missing", "resolve remotely"),
            ] {
                let steps = [
                    ("/fixture-windows", "probe required"),
                    ("Enter", "not installed locally; resolve remotely"),
                    (&*format!("/{name}"), row),
                ];
                pick(WORLD, &steps, "Enter", launch("windows-session", name))?;
            }
            Ok(())
        },
    ),
    (
        "a Windows system that does not answer never falls back to this machine",
        || {
            let steps = [
                ("/fixture-windows", "probe required"),
                ("Enter", "Session unavailable"),
                ("/", "/ fixture-windows"),
                ("Escape", TUIS),
                ("/Fixture Native", "/ Fixture Native"),
            ];
            pick(
                World {
                    windows_answers: false,
                    ..WORLD
                },
                &steps,
                "Enter",
                Value::Null,
            )
        },
    ),
    ("without a running desktop no graphical app starts", || {
        let world = World {
            desktop: false,
            ..WORLD
        };
        pick(
            world,
            &[("/Fixture Native", "/ Fixture Native")],
            "Enter",
            Value::Null,
        )
    }),
    ("a terminal app starts for the one attached client", || {
        starts_app(1, false, None)
    }),
    ("another session keeps its window", || {
        starts_app(1, true, None)
    }),
    ("a terminal app needs an attached client", || {
        starts_app(0, false, Some("No attached tmux client"))
    }),
    ("two attached clients are refused", || {
        starts_app(2, false, Some("Multiple attached tmux clients"))
    }),
];

// The agent workspace with twelve workers.

fn workspace(tmux: &Tmux, head: Option<&str>, action: &str, view: Option<&str>) -> Run {
    let mut settings = json!(setting(&["mcp", "tmux", "workspace"]));
    settings["resource_command"] = json!("exec /usr/bin/sleep 3600");
    let mut request = json!({
        "action": action, "view": view, "head": head, "workspace": settings,
        "socket": tmux.socket, "human_socket": "mios-test", "session": "mios-ai-test",
        "directory": tmux.dir.path(), "latch": "mios-test-latch",
        "command": "/usr/bin/sleep 3600", "observer_command": "/usr/bin/sleep 3600",
        "adapter": "/usr/libexec/mios/mios-mcp-server", "adapter_python": "/usr/bin/python3",
    });
    request
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    native("mios-agent-relay")
        .args(["--workspace"])
        .input(&request.to_string())
}
fn asked(run: Run) -> Got<Value> {
    let reply: Value = serde_json::from_str(&run.ok()?)?;
    assert_ne!(reply["ok"], false, "{reply}");
    Ok(reply.get("result").unwrap_or(&reply).clone())
}
/// Opens a workspace in a window of 192 by 51; gives its head pane and window.
fn open_workspace(tmux: &Tmux) -> Got<(String, String)> {
    tmux.words("new-session -d -s base -x 192 -y 51 /usr/bin/sleep 3600")?;
    let open = asked(workspace(tmux, None, "open", None))?;
    let head = open["head"].as_str().ok_or("no head pane")?.to_string();
    let window = tmux.words(&format!("display-message -p -t {head} #{{window_id}}"))?;
    tmux.words(&format!("resize-window -t {window} -x 192 -y 51"))?;
    Ok((head, window))
}

struct Pane {
    window: String,
    size: (i64, i64),
    /// Process, terminal, owner, head, slot and task.
    identity: String,
}
fn panes(tmux: &Tmux) -> Got<HashMap<String, Pane>> {
    let format = "#{pane_id}|#{window_id}|#{pane_width}|#{pane_height}|#{pane_pid} #{pane_tty} \
        #{@mios-mcp-owner} #{@mios-workspace-worker} #{@mios-workspace-slot} #{@mios-task-id}";
    let mut all = HashMap::new();
    for line in tmux.tmux(&["list-panes", "-a", "-F", format])?.lines() {
        let part: Vec<&str> = line.split('|').collect();
        let pane = Pane {
            window: part[1].into(),
            size: (part[2].parse()?, part[3].parse()?),
            identity: part[4].into(),
        };
        all.insert(part[0].into(), pane);
    }
    Ok(all)
}

fn twelve_workers() -> Check {
    let layout = setting(&["mcp", "tmux", "workspace", "layout"]);
    let least = |key: &str| layout[key].as_integer().unwrap();
    assert!(layout.get("spiral_depth").is_none());
    let tmux = Tmux::new();
    let (head, window) = open_workspace(&tmux)?;
    let anchor = tmux.words(&format!(
        "display-message -p -t {window} #{{@mios-workspace-anchor}}"
    ))?;
    let mut workers = Vec::new();
    for slot in 1..=12 {
        let receipt = tmux.file(&format!("slot-{slot}"));
        let work = format!("echo $$ > {receipt}; exec sleep 3600");
        let pane = tmux.tmux(&[
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &anchor,
            &work,
        ])?;
        tmux.words(&format!("select-layout -t {anchor} tiled"))?;
        for option in [
            format!("@mios-workspace-worker {head}"),
            format!("@mios-workspace-slot {slot}"),
            "@mios-mcp-owner mios-team".into(),
            format!("@mios-task-id task-{slot}"),
        ] {
            tmux.words(&format!("set-option -p -t {pane} {option}"))?;
        }
        let identity = panes(&tmux)?[&pane].identity.clone();
        assert!(
            identity.starts_with(&format!("{} ", written(&receipt)?)),
            "{identity}"
        );
        assert!(
            identity.ends_with(&format!(" mios-team {head} {slot} task-{slot}")),
            "{identity}"
        );
        workers.push((pane, identity));
    }
    // The sizes of the panes in the operator's window; every worker must still be the same one, in it or not.
    let shown = || -> Got<HashMap<String, (i64, i64)>> {
        let all = panes(&tmux)?;
        for (pane, identity) in &workers {
            assert_eq!(&all[pane].identity, identity, "{pane} changed");
        }
        let here = all.into_iter().filter(|(_, pane)| pane.window == window);
        Ok(here.map(|(id, pane)| (id, pane.size)).collect())
    };
    let windows = || tmux.words("list-windows -t =mios-ai-test -F #{window_id}");
    let change = |action, view| asked(workspace(&tmux, Some(&head), action, view));
    let is = |answer: &Value, view: &str, layout: &str, visible: i64| {
        let keys = [
            "view",
            "layout",
            "visible_workers",
            "parked_workers",
            "all_workers_visible",
        ];
        let wanted = json!([view, layout, visible, 12 - visible, visible == 12]);
        assert_eq!(json!(keys.map(|key| &answer[key])), wanted);
    };
    let normal = |answer: &Value| -> Check {
        is(answer, "auto", "desktop", 12);
        let shown = shown()?;
        for side in ["observer", "resource"] {
            assert!(
                shown.contains_key(answer[side].as_str().unwrap()),
                "no {side}: {shown:?}"
            );
        }
        let width = layout["column_share"].as_float().unwrap() * 192.0;
        assert!((shown[&head].0 as f64 - width).abs() < 4.0, "{shown:?}");
        Ok(())
    };
    let all_shown = |answer: &Value| -> Check {
        is(answer, "workers", "workers_expanded", 12);
        let shown = shown()?;
        assert_eq!(shown.len(), 13, "{shown:?}");
        assert_eq!(shown[&head].0, least("all_workers_head_columns"));
        for (pane, _) in &workers {
            let (w, h) = shown[pane];
            assert!(
                w >= least("all_workers_min_columns") && h >= least("all_workers_min_rows"),
                "{w} by {h}"
            );
        }
        Ok(())
    };
    let before = windows()?;
    normal(&change("resize", None)?)?;
    let wide = change("view", Some("workers"))?;
    all_shown(&wide)?;
    assert_eq!(
        json!([wide["include_head"], wide["grid"]]),
        json!([true, {"cols": 4, "rows": 3}])
    );
    assert_eq!(windows()?, before, "an extra window");

    tmux.words(&format!("resize-window -t {window} -x 72 -y 22"))?;
    is(&change("resize", None)?, "workers", "workers_scroll", 6);
    let small = shown()?;
    assert_eq!(
        workers
            .iter()
            .filter(|(pane, _)| small.contains_key(pane))
            .count(),
        6
    );
    tmux.words(&format!("resize-window -t {window} -x 192 -y 51"))?;
    all_shown(&change("resize", None)?)?;

    normal(&change("view", Some("toggle-workers"))?)?;
    all_shown(&change("view", Some("toggle-workers"))?)
}

const WORKSPACE: &[Case] = &[
    (
        "all twelve workers can be shown, scrolled and shown again",
        twelve_workers,
    ),
    (
        "the view keys, the view's other name and a wrong one",
        || {
            let bindings = setting(&["keybindings", "tmux", "bindings"])
                .as_array()
                .unwrap();
            for (key, wanted) in [
                ("f", "--workspace-view toggle"),
                ("W", "--workspace-view toggle-workers"),
            ] {
                let found = bindings.iter().find(|b| b["key"].as_str() == Some(key));
                let command = found.ok_or("no such key")?["command"].as_str().unwrap();
                assert!(command.ends_with(&format!("{wanted}\"")), "{command}");
            }
            let tmux = Tmux::new();
            let (head, _) = open_workspace(&tmux)?;
            let view = |name| workspace(&tmux, Some(&head), "view", Some(name));
            assert_eq!(asked(view("all-workers"))?["view"], "workers");
            view("not-a-view").refused("invalid workspace view")?;
            Ok(())
        },
    ),
];

// The dashboard entry: one snapshot from the native program, or the monitor on a terminal.

/// Runs the entry over stand-ins without `broken`; gives its exit code, its messages and what it started.
fn dashboard(args: &str, terminal: bool, broken: &str) -> Got<(i32, String, String)> {
    let tmux = Tmux::new();
    let dir = tmux.dir.path();
    let program = "usr/libexec/mios/mios-dashboard";
    stand_in(dir, program, text(program));
    for (path, name) in [
        ("bin/mios-gen", "native"),
        ("usr/libexec/mios/mios-mon.py", "monitor"),
    ] {
        let started = format!(
            "#!/bin/sh\necho {name} \"$@\" | tee -a {}\n",
            tmux.file("started")
        );
        if path != broken {
            stand_in(dir, path, &started);
        }
    }
    for module in ["rich", "textual", "psutil", "mios_toml", "mios_agent_tui"] {
        let body = if module == broken {
            "raise ImportError('private')\n"
        } else {
            ""
        };
        write(&dir.join(format!("usr/lib/mios/{module}.py")), body);
    }
    let command = format!(
        "cd {}; export MIOS_ROOT=/fixture MIOS_NATIVE_BIN_DIR=$PWD/bin; {program} {args}",
        dir.display()
    );
    let (code, messages) = if terminal {
        let command = format!("{command} 2>messages; echo $? >code");
        tmux.tmux(&["new-session", "-d", &command])?;
        (
            written(&tmux.file("code"))?.parse()?,
            fs::read_to_string(tmux.file("messages"))?,
        )
    } else {
        let done = run("sh").args(["-c", &command]).done()?;
        (done.code, done.out + &done.err)
    };
    let started = fs::read_to_string(tmux.file("started")).unwrap_or_default();
    Ok((code, messages, started.trim().into()))
}

const DASHBOARD: &[Case] = &[(
    "the dashboard starts the right program, or says what is missing",
    || {
        let snapshot = "native dashboard --root /fixture";
        let narrow = format!("{snapshot} --width 47 --no-probe");
        for (args, terminal, broken, wanted, why) in [
            (
                "--once --width 47 --no-probe",
                false,
                "",
                (0, &*narrow),
                &*narrow,
            ),
            ("--monitor", false, "", (0, snapshot), snapshot),
            ("--monitor", true, "", (0, "monitor --monitor"), ""),
            ("--monitor --once", true, "", (0, snapshot), ""),
            (
                "--once",
                false,
                "bin/mios-gen",
                (127, ""),
                "Required native dashboard",
            ),
            (
                "--monitor",
                true,
                "rich",
                (1, ""),
                "Required monitor dependencies",
            ),
        ] {
            let (code, messages, started) = dashboard(args, terminal, broken)?;
            assert_eq!((code, started.as_str()), wanted, "{args}: {messages}");
            has(&messages, &[why])?;
            assert!(
                code != 0 || messages.lines().count() <= 1,
                "more than one snapshot: {messages}"
            );
        }
        Ok(())
    },
)];

#[test]
fn monitors() {
    table(&[SELECTOR, WORKSPACE, DASHBOARD].concat());
}
