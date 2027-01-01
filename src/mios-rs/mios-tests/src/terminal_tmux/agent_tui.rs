// AI-hint: Tests of the monitor and client chooser: the real program runs in a private tmux with stand-ins for every program it calls.
// AI-related: tools/native/mios-mon/src/lib.rs, src/mios-rs/mios-tests/src/terminal_tmux.rs, src/mios-rs/mios-tests/src/support.rs
use super::{NO_NAMESPACE, OWN_PROGRAMS, SPACE};
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    net::{TcpListener, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread::sleep,
    time::{Duration, Instant},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;
const CLIENTS: [&str; 7] = ["one", "two", "three", "four", "five", "six", "seven"];
const PROGRAM: &str = "usr/libexec/mios/mios-mon.py";
const OFFLINE: &str = "Relay unavailable";

/// One run of the monitor in a terminal of its own. Every stand-in writes its arguments to NAME.log
/// and waits while the file hold-NAME exists.
struct Tui {
    d: PathBuf,
    _dir: tempfile::TempDir,
}

impl Tui {
    /// The program between stand-ins at the fixed paths it calls, and settings as shipped plus CHANGES.
    fn new(changes: &str) -> Res<Tui> {
        static SPACES: OnceLock<bool> = OnceLock::new();
        if !installed("tmux") {
            skip("needs tmux")?;
        }
        let spaces = || run("unshare").args(SPACE).args(["true"]).ok().is_ok();
        if !SPACES.get_or_init(spaces) {
            skip(NO_NAMESPACE)?;
        }
        let dir = tempfile::tempdir()?;
        let d = dir.path().canonicalize()?;
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
        let tui = Tui { d, _dir: dir };
        let d = tui.d.display();
        let program = format!(
            "#!/bin/sh\nexec bash {}/tools/lib/native.sh miosd run mios-mon.py \"$@\"\n",
            repo().canonicalize()?.display()
        );
        stand_in(&tui.d, PROGRAM, &program);
        for (name, body) in [
            ("relay", "cat receipt"),
            ("observer", "echo $$ > observer.pid; while cat frame; do sleep 1; done"),
            ("systemctl", "case \"$*\" in *--user*) exit 1;; *) cat units;; esac"),
            ("journalctl", "case \"$*\" in *-f*) exec tail -n +1 -f journal;; esac; echo '2026-12-21T10:11:12+0000 host unit: hello'"),
            ("podman", "exit 125"),
            ("git", "exit 1"),
            ("mios", "echo \"CLIENT $MIOS_AGENT_ROLE $*\"; while [ -e hold-client ]; do sleep .05; done"),
            ("mios-task", "cat tasks"),
            ("mios-mcp-server", "cat server-reply"),
            // The program reads its request from a pipe and then /dev/tty, so that is the terminal it compares.
            ("desktop-tmux", "tmux \"$@\" | sed -e 's#/dev/pts/[0-9]*#/dev/tty#' -f forge"),
        ] {
            let script = format!(
                "#!/bin/sh\ncd {d}\necho \"$*\" >> {name}.log\nwhile [ -e hold-{name} ]; do sleep .05; done\n{body}\n"
            );
            let place = match name {
                "mios" | "mios-task" => "usr/bin",
                "mios-mcp-server" => "usr/libexec/mios",
                _ => "bin",
            };
            stand_in(&tui.d.join(place), name, &script);
        }
        let keep = [
            "colors",
            "theme",
            "terminal",
            "logging",
            "bootstrap",
            "keybindings",
            "mcp",
        ];
        let vendor: toml::Table = keep
            .map(|k| (k.into(), setting(&[k]).clone()))
            .into_iter()
            .collect();
        tui.put("vendor.toml", &toml::to_string(&vendor)?);
        tui.put(
            ".config/mios/mios.toml",
            &format!("keybindings.tmux.desktop.binary = '{d}/bin/desktop-tmux'\n{changes}"),
        );
        for (name, body) in [
            ("units", ""),
            ("journal", ""),
            ("forge", ""),
            ("tasks", "[]"),
        ] {
            tui.put(name, body);
        }
        tui.observed(&json!({}));
        tui.relay(&json!({}));
        fs::create_dir(tui.d.join("run"))?;
        Ok(tui)
    }
    /// Replaces a file in one step: the stand-ins may be reading it.
    fn put(&self, name: &str, body: &str) {
        write(&self.d.join("new"), body);
        fs::create_dir_all(self.d.join(name).parent().unwrap()).unwrap();
        fs::rename(self.d.join("new"), self.d.join(name)).unwrap();
    }
    fn remove(&self, name: &str) {
        fs::remove_file(self.d.join(name)).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.d.join(name)).unwrap_or_default()
    }
    /// How often a stand-in was called.
    fn calls(&self, name: &str) -> usize {
        self.read(&format!("{name}.log")).lines().count()
    }
    /// What the relay reports from now on.
    fn relay(&self, rows: &Value) {
        self.put(
            "receipt",
            &json!({"ok": true, "result": snapshot(rows)}).to_string(),
        );
    }
    fn observed(&self, rows: &Value) {
        self.put("frame", &format!("{}\n", snapshot(rows)));
    }
    fn request(&self) -> Value {
        let clients =
            CLIENTS.map(|n| json!({"name": n, "installed": n != "two", "mcp": n != "seven"}));
        let mut agents = clients.to_vec();
        agents.push(json!({"name": "x;touch y", "installed": true}));
        json!({"agents": agents, "state": self.d, "observation_command": [self.d.join("bin/observer")],
            "observation_request": {"observation": {"refresh_s": 0.2},
                "config": {"binary": self.d.join("bin/relay"), "max_state_bytes": 1 << 20}}})
    }
    fn tmux(&self, args: &[&str]) -> Res<String> {
        self.run(run("tmux"), args)
            .map_err(|e| format!("tmux {args:?}: {e}").into())
    }
    fn run(&self, tmux: Run, args: &[&str]) -> Res<String> {
        let path = format!("{}/bin:{}", self.d.display(), std::env::var("PATH")?);
        tmux.args(["-f", "tmux.conf", "-S"])
            .args([self.d.join("socket")])
            .args(args)
            .dir(&self.d)
            .env("PATH", path)
            .env("HOME", &self.d)
            .env("XDG_RUNTIME_DIR", self.d.join("run"))
            .env("MIOS_VENDOR_TOML", self.d.join("vendor.toml"))
            .env("MIOS_HOST_TOML", self.d.join("none"))
            .env("D", &self.d)
            .ok()
    }
    /// Starts the program with this request on stdin, or without one. IN_PANE leaves it the tmux environment.
    fn open(&self, size: (u16, u16), args: &str, request: Option<Value>, in_pane: bool) -> Check {
        let clean = if in_pane {
            ""
        } else {
            "env -u TMUX -u TMUX_PANE"
        };
        let piped = match request {
            Some(request) => {
                self.put("request", &request.to_string());
                "--ui-request-stdin < request"
            }
            None => "",
        };
        // The pane's own process must be the monitor: the desktop check compares process numbers.
        let line = format!("exec {clean} /{PROGRAM} {args} {piped}");
        let (w, h) = (size.0.to_string(), size.1.to_string());
        let options = ["status off", "remain-on-exit on", "allow-set-title off"];
        let options: String = options.iter().map(|o| format!("set -g {o}\n")).collect();
        self.put("tmux.conf", &options);
        // The server and its panes stay in the namespace it starts in.
        let script = format!("set -e\n{OWN_PROGRAMS}\nexec tmux \"$@\"");
        let tmux = run("unshare").args(SPACE).args(["sh", "-c", &script, "sh"]);
        self.run(tmux, &["new-session", "-d", "-x", &w, "-y", &h, &line])?;
        // Not in the settings file: with it, tmux 3.4 crashes as it makes its first session.
        self.tmux(&["set", "-g", "window-size", "manual"])?;
        self.tmux(&["set", "-p", "@mios-desktop-panel", "1"])?;
        Ok(())
    }
    fn screen(&self) -> Res<String> {
        self.tmux(&["capture-pane", "-p"])
    }
    fn until(&self, what: &str, seen: impl Fn(&str) -> bool) -> Res<String> {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let screen = self.screen()?;
            if seen(&screen) {
                return Ok(screen);
            }
            if Instant::now() > end {
                return Err(format!("never seen: {what}\n{screen}").into());
            }
            sleep(Duration::from_millis(50));
        }
    }
    /// Waits for a screen with all of SHOWN and none of GONE.
    fn shows(&self, shown: &[&str], gone: &[&str]) -> Res<String> {
        self.until(&format!("{shown:?} without {gone:?}"), |s| {
            has(s, shown).is_ok() && lacks(s, gone).is_ok()
        })
    }
    /// Waits for N more calls of a stand-in.
    fn more(&self, name: &str, n: usize) -> Check {
        let before = self.calls(name);
        self.until(&format!("{n} more calls of {name}"), |_| {
            self.calls(name) >= before + n
        })?;
        Ok(())
    }
    /// The number of calls of a stand-in after a pause long enough for several more.
    fn settled(&self, name: &str) -> usize {
        sleep(Duration::from_millis(1200));
        self.calls(name)
    }
    fn keys(&self, keys: &[&str]) -> Check {
        self.tmux(&[&["send-keys"], keys].concat()).map(drop)
    }
    /// Bytes as a terminal sends them, such as a mouse report.
    fn raw(&self, bytes: &str) -> Check {
        let hex: Vec<String> = bytes.bytes().map(|b| format!("{b:02x}")).collect();
        let hex: Vec<&str> = hex.iter().map(String::as_str).collect();
        self.tmux(&[&["send-keys", "-H"], &hex[..]].concat())
            .map(drop)
    }
    fn wheel(&self, down: bool, times: usize, x: u16, y: u16) -> Check {
        let button = if down { 65 } else { 64 };
        // tmux limits the length of one command.
        let turn = format!("\x1b[<{button};{x};{y}M");
        (0..times)
            .step_by(20)
            .try_for_each(|done| self.raw(&turn.repeat(20.min(times - done))))?;
        // The reports arrive one by one, and each may be drawn.
        sleep(Duration::from_millis(300));
        Ok(())
    }
    /// Clicks the first place on the screen that shows this text.
    fn click(&self, label: &str) -> Check {
        let screen = self.shows(&[label], &[])?;
        let found = screen
            .lines()
            .enumerate()
            .find_map(|(y, l)| Some((y, l.find(label)?, l)));
        let (y, at, line) = found.unwrap();
        let (x, y) = (line[..at].chars().count() + 1, y + 1);
        self.raw(&format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m"))
    }
    /// Presses a key that changes the view and waits until it has and the keyboard followed.
    fn view(&self, key: &str, shown: &[&str], gone: &[&str]) -> Check {
        self.keys(&[key])?;
        self.shows(shown, gone)?;
        sleep(Duration::from_millis(500));
        Ok(())
    }
    fn search(&self, words: &str) -> Check {
        self.keys(&["C-f"])?;
        // The last view change may still be moving the keyboard.
        sleep(Duration::from_millis(300));
        self.keys(&["C-f"])?;
        self.keys(&["-l", words])?;
        self.shows(&[words], &["Search name"]).map(drop)
    }
    fn size(&self, w: u16, h: u16) -> Check {
        let (w, h) = (w.to_string(), h.to_string());
        self.tmux(&["resize-window", "-x", &w, "-y", &h])?;
        sleep(Duration::from_millis(300));
        Ok(())
    }
    /// Opens the selected row's details, wants these texts in them, and closes them.
    fn selected(&self, wanted: &[&str]) -> Check {
        self.keys(&["Enter"])?;
        let asked = std::cell::Cell::new(Instant::now());
        self.until(&format!("details with {wanted:?}"), |s| {
            let open = s.contains("Close (Esc)");
            // The first key may only have moved the keyboard to the table.
            if !open && asked.get().elapsed().as_secs() > 3 {
                asked.set(Instant::now());
                self.keys(&["Enter"]).unwrap();
            }
            open && has(s, wanted).is_ok()
        })?;
        self.keys(&["Escape"])?;
        self.shows(&[], &["Close (Esc)"]).map(drop)
    }
    /// Waits for the client to start, then for the chooser that follows it.
    fn started(&self, client: &str) -> Check {
        self.shows(&[&format!("CLIENT head agent {client}")], &[])?;
        self.remove("hold-client");
        self.shows(&["Client number"], &["CLIENT"])?;
        self.put("hold-client", "");
        self.listens()
    }
    /// Waits until the chooser's input takes the keyboard, a moment after the list shows.
    fn listens(&self) -> Check {
        self.until("typed text", |s| {
            let typed = s.contains("\n z");
            if !typed {
                self.keys(&["z"]).unwrap();
                sleep(Duration::from_millis(500));
            }
            typed
        })?;
        self.keys(&["C-u"])?;
        self.shows(&["Client number"], &[]).map(drop)
    }
    fn is_open(&self) -> Check {
        let dead = self.tmux(&["display", "-p", "#{pane_dead}"])?;
        if dead.trim() == "0" {
            Ok(())
        } else {
            Err(format!("closed:\n{}", self.screen()?).into())
        }
    }
}
impl Drop for Tui {
    fn drop(&mut self) {
        self.tmux(&["kill-server"]).ok();
    }
}

/// An observation with every list the monitor needs.
fn snapshot(rows: &Value) -> Value {
    let mut all = json!({"agents": [], "messages": [], "panes": [], "sessions": [], "subagents": [], "sources": [], "errors": []});
    for (key, value) in rows.as_object().unwrap() {
        all[key] = value.clone();
    }
    all
}
fn agent(id: &str, label: &str) -> Value {
    json!({"agent_id": id, "label": label, "online": true})
}
fn rows(n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| agent(&format!("id-{i:03}"), &format!("Row {i:03}")))
        .collect()
}
/// The first text on the screen that starts with this word and three digits.
fn top(screen: &str, word: &str) -> String {
    let line = regex::Regex::new(&format!(r"{word} \d\d\d")).unwrap();
    line.find(screen)
        .map_or(String::new(), |m| m.as_str().into())
}
fn alive(pid: &str) -> bool {
    Path::new("/proc").join(pid.trim()).exists()
}
fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn chooser(lean: bool) -> Check {
    let t = Tui::new("")?;
    t.put("hold-client", "");
    t.open(
        (35, 19),
        if lean {
            "--client-chooser"
        } else {
            "--ui-mode clients"
        },
        Some(t.request()),
        false,
    )?;
    let all = t.shows(
        &[
            "1   one         MCP",
            "2   two         Missing",
            "7   seven       CLI",
        ],
        &["touch"],
    )?;
    assert!(all.contains("Arrows + Enter"));
    t.listens()?;

    // Only an installed, listed client starts.
    for refused in ["2", "two", "8", "x;touch y", "unknown"] {
        t.keys(&["-l", refused])?;
        t.keys(&["Enter"])?;
        t.shows(&["Choose an installed client", refused], &[])?;
        t.keys(&["C-u"])?;
        t.shows(&["Client number / name"], &[])?;
    }
    t.is_open()?;
    assert_eq!(t.calls("mios"), 0);

    // Function key 1 asks which clients are installed, once at a time, and keeps the list on failure.
    if !lean {
        t.view("F3", &["CPU"], &["Client number"])?;
    }
    assert_eq!(t.calls("mios-mcp-server"), 0);
    t.put("hold-mios-mcp-server", "");
    t.view("F1", &["Checking clients"], &[])?;
    t.keys(&["F1", "t"])?;
    t.shows(&["\n t"], &["Client number"])?;
    assert_eq!(t.calls("mios-mcp-server"), 1);
    t.remove("hold-mios-mcp-server");
    t.shows(
        &[
            "Refresh failed",
            "2   two         Missing",
            "3   three       MCP",
        ],
        &[],
    )?;
    let mut now: Vec<Value> = CLIENTS
        .iter()
        .rev()
        .map(|n| json!({"name": n, "installed": *n != "one"}))
        .collect();
    now.push(json!({"name": "outside", "installed": true}));
    t.put("server-reply", &json!({"agents": now}).to_string());
    // The selected row and the typed text stay; Enter in the list starts the row.
    // The first arrow only moves the keyboard to the list.
    t.keys(&["Down"])?;
    sleep(Duration::from_millis(500));
    t.keys(&["Down", "F1"])?;
    t.shows(
        &[
            "Clients updated",
            "1   one         Missing",
            "2   two         MCP",
            "\n t",
        ],
        &["outside"],
    )?;
    assert_eq!(
        t.read("mios-mcp-server.log"),
        "--monitor-request\n".repeat(2)
    );
    t.keys(&["Enter"])?;
    t.started("two")?;

    // By name, by number, by arrows (the last one is reachable in a short pane) and by mouse.
    t.keys(&["-l", "three"])?;
    t.keys(&["Enter"])?;
    t.started("three")?;
    t.keys(&["7", "Enter"])?;
    t.started("seven")?;
    t.size(35, 10)?;
    t.keys(&["Down"; 9])?;
    t.keys(&["Enter"])?;
    t.started("seven")?;
    t.click("one")?;
    t.started("one")?;
    if lean {
        // No key, size or time leads from the lean chooser to the monitor or starts a collector.
        for (w, h) in [(35, 10), (20, 5), (90, 24), (50, 16)] {
            t.size(w, h)?;
            t.keys(&["Down", "Up", "F2", "C-Right", "-", "C-u"])?;
            t.shows(&["Client"], &["CPU", "Search", "MiOS Monitor"])?;
        }
        sleep(Duration::from_secs(1));
        for collector in [
            "relay",
            "observer",
            "systemctl",
            "journalctl",
            "mios-task",
            "podman",
        ] {
            assert_eq!(t.calls(collector), 0, "{collector}");
        }
    }
    Ok(())
}

const CASES: &[Case] = &[
    ("the lean chooser", || chooser(true)),
    ("the chooser inside the monitor", || chooser(false)),
    (
        "a client that fails is told, tried again on request, and left for the chooser",
        || {
            let t = Tui::new("")?;
            let body = format!(
                "#!/bin/sh\ncd {}\necho \"$*\" >> mios.log\nexit 69\n",
                t.d.display()
            );
            stand_in(&t.d.join("usr/bin"), "mios", &body);
            t.open((60, 24), "--client-chooser", Some(t.request()), false)?;
            t.shows(&["Client number"], &[])?;
            t.listens()?;
            t.keys(&["-l", "one"])?;
            t.keys(&["Enter"])?;
            let question = ["one exited with status 69.", "R then Enter to retry"];
            t.shows(&question, &[])?;
            t.keys(&["r", "Enter"])?;
            t.until("a second start", |s| {
                t.calls("mios") == 2 && s.matches(question[1]).count() == 2
            })?;
            // Ctrl-C leaves the question, not the program.
            t.keys(&["r", "C-c"])?;
            t.shows(&["Client number"], &[question[1]])?;
            assert_eq!(t.read("mios.log"), "agent one\nagent one\n");
            Ok(())
        },
    ),
    ("one program shows every view at every size", || {
        let t = Tui::new("")?;
        let mut agents = rows(1);
        agents.push(agent("id-two", "[red]x\u{1b}\u{202e}y"));
        t.relay(&json!({"agents": agents}));
        t.open((80, 24), "--ui-mode agents", Some(t.request()), false)?;
        t.shows(&["Row 000", "[red]xy  "], &["Choose a head CLI"])?;
        // The table has the keyboard from the start.
        t.keys(&["Down"])?;
        t.shows(&["id-000 · source"], &[])?;
        t.selected(&["id-000"])?;
        for (w, h) in [(44, 19), (46, 30), (80, 20), (180, 50), (35, 12)] {
            t.size(w, h)?;
            for back in ["F2", "4"] {
                t.view("F3", &["CPU"], &["Row 000"])?;
                t.view(back, &["Row 000", "[red]xy"], &["Choose a head CLI"])?;
            }
        }
        // Raw input: a mouse report is not echoed.
        let tty = t.tmux(&["display", "-p", "#{pane_tty}"])?;
        has(
            &run("stty").args(["-F", tty.trim(), "-a"]).ok()?,
            &[" -echo ", "-icanon"],
        )?;
        t.raw("\x1b[<35;4;4M\x1bOP")?;
        t.shows(&["Choose a head CLI"], &["35;4;4"])?;
        t.raw("\x1b")?;
        let status = "#{pane_dead} #{pane_dead_status}";
        t.until("exit 0", |_| {
            // tmux 3.4 may miss the end of a pane's program until another child ends.
            t.tmux(&["run-shell", "true"]).is_ok()
                && t.tmux(&["display", "-p", status])
                    .is_ok_and(|s| s == "1 0\n")
        })?;
        Ok(())
    }),
    (
        "a refresh keeps the selection and the first visible row",
        || {
            let t = Tui::new("")?;
            let mut agents = rows(70);
            t.relay(&json!({"agents": agents}));
            t.open((80, 24), "--ui-mode agents", Some(t.request()), false)?;
            t.shows(&["Row 000"], &[])?;
            t.keys(&["Down"; 45])?;
            t.shows(&["id-045"], &[])?;
            t.wheel(false, 5, 10, 12)?;
            let before = t.until("the wheel moves the rows", |s| !s.contains("Row 045"))?;
            let first: usize = top(&before, "Row")[4..].parse()?;
            assert!(first > 1 && before.contains("id-045"), "{before}");
            // A row from below the view moves to the front.
            agents[55]["label"] = json!("A first");
            agents[45]["pending"] = json!(9);
            t.relay(&json!({"agents": agents}));
            let after = t.shows(&["id-045", "Q:9"], &[])?;
            assert_eq!(top(&after, "Row"), format!("Row {first:03}"));
            // Without both rows their next neighbours take over.
            agents.remove(45);
            agents.remove(first);
            t.relay(&json!({"agents": agents}));
            let next = format!("Row {:03}", first + 1);
            assert_eq!(top(&t.shows(&["id-046"], &[])?, "Row"), next);
            t.size(70, 16)?;
            t.more("relay", 3)?;
            assert_eq!(top(&t.shows(&["id-046"], &[])?, "Row"), next);
            t.relay(&json!({}));
            t.shows(&["No matching rows"], &["Row ", OFFLINE]).map(drop)
        },
    ),
    (
        "a slow relay is asked once and does not block the keyboard",
        || {
            let t = Tui::new("")?;
            t.relay(&json!({"agents": rows(9)}));
            t.open((80, 24), "--ui-mode agents", Some(t.request()), false)?;
            t.shows(&["Row 000"], &[])?;
            t.put("hold-relay", "");
            let calls = t.settled("relay");
            t.search("id-007")?;
            t.shows(&["Row 007"], &["Row 000"])?;
            assert_eq!(t.settled("relay"), calls);
            t.remove("hold-relay");
            t.more("relay", 2)
        },
    ),
    ("agents of other machines join the local ones", || {
        let t = Tui::new("")?;
        t.relay(
            &json!({"agents": [{"agent_id": "local", "source": "local-relay", "online": true}],
            "sources": [{"source": "local-relay", "state": "ready"}]}),
        );
        t.observed(&json!({"agents": [{"agent_id": "far", "source": "system/root-relay", "online": true},
            {"agent_id": "again", "source": "local-relay", "online": true}],
            "sources": [{"source": "local-relay", "state": "ready"}, {"source": "system", "state": "ready"}]}));
        t.open((80, 24), "--ui-mode agents", Some(t.request()), false)?;
        t.shows(
            &["relay 2/2", "Source system", "far", "Sources: 2"],
            &["again"],
        )?;
        t.click("Agents   ")?;
        t.shows(&["  far", "  local"], &["Source system", "again"])
            .map(drop)
    }),
    ("a worker's receipt shows what became of its mail", || {
        let t = Tui::new("")?;
        t.relay(&json!({"agents": [agent("worker-native", "Native registration")]}));
        let mut request = t.request();
        // Without a stream command the program draws this view itself.
        request["observation_command"] = Value::Null;
        t.open((60, 24), "--ui-mode agents", Some(request), true)?;
        let launch = "a".repeat(64);
        t.tmux(&[
            "set",
            "-p",
            "@mios-worker-launch-id",
            &launch,
            ";",
            "select-pane",
            "-T",
            "Existing task title",
        ])?;
        t.shows(&["Native registration"], &[])?;
        for (turn, status, wanted) in [
            ("t0", Value::Null, None),
            ("t1", json!("submitted"), Some("Peer mail: turn submitted")),
            (
                "t2",
                json!("terminal_unacked"),
                Some("Peer mail: still unacked"),
            ),
            (
                "t3",
                json!("terminal_not_in_queue"),
                Some("Peer mail: no longer queued"),
            ),
            ("t4", json!("arbitrary unsafe text"), None),
            ("t5", json!(["terminal_unacked"]), None),
        ] {
            let receipt = json!({"launch_id": launch, "pane": "%0", "worker_id": "worker-native", "task_id": "T-1",
                "state": "cli_started", "headless_status": turn, "peer_wake_status": status});
            t.put(
                &format!("worker-launches/{launch}.json"),
                &receipt.to_string(),
            );
            // The labels are read again on request; the details keep what they showed when they opened.
            let turn = format!("turn: {turn}");
            let details = t.until(&turn, |s| {
                let closed = !s.contains("Close (Esc)");
                t.keys(if closed {
                    &["F7", "Enter"]
                } else {
                    &["Escape"]
                })
                .unwrap();
                sleep(Duration::from_millis(400));
                s.contains(&turn)
            })?;
            has(
                &details,
                &[
                    "Existing task title",
                    "Online",
                    "Agent",
                    "registration: Native registration",
                ],
            )?;
            lacks(&details, &["unsafe"])?;
            match wanted {
                // It stands before the identity.
                Some(mail) => assert!(
                    details.find(mail) < details.find("worker-native") && details.contains(mail),
                    "{details}"
                ),
                None => lacks(&details, &["Peer mail"])?,
            }
        }
        // Only a desktop panel asks whether it is visible.
        assert_eq!(t.calls("desktop-tmux"), 0);
        Ok(())
    }),
    ("search and scopes cover the whole inventory", || {
        let t = Tui::new("")?;
        let agents: Vec<Value> = (0..96).map(|i| json!({"agent_id": format!("node:agent:{i:03}"),
            "label": format!("Agent {i:03}"), "online": i == 95, "source": "tailnet-node", "pending": i})).collect();
        let sessions: Vec<Value> = (0..48)
            .map(|i| {
                json!({"session_id": format!("session:{i}"),
            "session_name": format!("Session {i:03}"), "source": "tailnet-node"})
            })
            .collect();
        t.relay(&json!({"agents": agents, "sessions": sessions, "subagents": [{"agent_id": "child:one", "label": "Child one",
            "parent_agent_id": "node:agent:095", "online": true, "source": "second-node"}]}));
        t.open((44, 24), "--ui-mode agents", Some(t.request()), false)?;
        let all = t.shows(
            &["All", "Agents", "Sessions", "Subagents", "Session 000"],
            &[],
        )?;
        assert_eq!(top(&all, "Agent"), "Agent 095", "online first: {all}");
        t.keys(&["C-End"])?;
        // The selection stays on the last row through refreshes.
        t.shows(&["Agent 094", "node:agent:094"], &["Agent 000"])?;
        t.more("relay", 3)?;
        t.shows(&["Agent 094", "node:agent:094"], &[])?;
        t.keys(&["F6"])?;
        t.shows(&["Agent 094"], &["Session 0", "Child one"])?;
        t.keys(&["F6"])?;
        t.shows(&["Session 0"], &["Agent 0", "Child one"])?;
        t.keys(&["F6"])?;
        t.shows(&["Child one"], &["Agent 0", "Session 0"])?;
        t.keys(&["F6"])?;
        t.shows(&["Child one", "Session 0"], &[])?;
        t.search("node:agent:095")?;
        // Search also finds the child by its parent.
        t.shows(&["Agent 095", "Child one"], &["Agent 000", "Session 0"])?;
        t.keys(&["C-u"])?;
        t.shows(&["Search name"], &[])?;
        t.search("second-node")?;
        t.shows(&["Child one", "node:agent:095"], &["Agent 0"])?;
        t.keys(&["Enter"])?;
        t.selected(&["child:one", "source: second-node", "parent: node:agent:095"])?;
        for (w, h) in [(35, 12), (80, 24), (180, 50)] {
            t.size(w, h)?;
            t.shows(&["Child one"], &["Agent 0"])?;
        }
        Ok(())
    }),
    (
        "missing coverage is named and nobody it hides counts as online",
        || {
            let t = Tui::new("")?;
            let mut stale = agent("id-stale", "Stale one");
            stale["stale"] = json!(true);
            t.relay(&json!({"agents": [stale, agent("id-live", "Live one")],
            "panes": [{"socket": "/private", "pane": "%1", "role": "W1", "command": "sleep"},
                {"socket": "/private", "pane": "%2", "role": "W2", "command": "sh", "dead": true}],
            "messages": [{"status": "queued"}, {"status": "received"}],
            "sources": [{"source": "far-node", "state": "unavailable"}], "errors": [{"error": "incomplete"}]}));
            t.put("units", "Id=mios-ai-pod.service\nActiveState=failed\n\nId=miosd.service\nActiveState=active\n");
            // The old name of the view still opens it.
            t.open((100, 24), "--tab ai", Some(t.request()), false)?;
            let screen = t.shows(
                &[
                    "Coverage partial",
                    "relay 1 online / 2",
                    "1 mail queued",
                    "Per-agent mail: Q queued / R received / ? unknown",
                    "●miosd",
                    "×AI",
                ],
                &[],
            )?;
            for (row, state) in [
                ("Stale one", "Unknown"),
                ("Live one", "Online"),
                ("W1 %1", "Empty"),
                ("W2 %2", "Exited"),
            ] {
                assert!(
                    screen.lines().any(|l| l.contains(row) && l.contains(state)),
                    "{row}: {screen}"
                );
            }
            // Panes belong to the sessions.
            t.click("Sessions   ")?;
            t.shows(&["W1 %1", "W2 %2"], &["Live one"])?;
            // One click on a row that is not selected opens it.
            t.click("W2 %2")?;
            t.shows(&["Close (Esc)", "/private%2", "Exited"], &[])
                .map(drop)
        },
    ),
    (
        "a bad relay answer keeps the last rows until the next good one",
        || {
            let t = Tui::new("")?;
            let good = |n: usize| {
                let mut two = rows(2);
                two[1]["pending"] = json!(n);
                t.relay(&json!({"agents": two, "messages": [{"status": "queued"}]}));
            };
            good(100);
            t.open((80, 24), "--ui-mode agents", Some(t.request()), false)?;
            t.shows(&["Row 001"], &[])?;
            t.keys(&["Down"])?;
            t.shows(&["Q:100"], &[OFFLINE])?;
            let mut bad = [
                "",
                "not-json",
                "[]",
                r#"{"ok": false, "error": "registry unavailable"}"#,
                r#"{"ok": true, "result": []}"#,
                r#"{"ok": 1, "result": {}}"#,
                r#"{"ok": true, "result": {}}"#,
            ]
            .map(String::from)
            .to_vec();
            for key in ["agents", "panes", "messages", "errors"] {
                let mut broken = snapshot(&json!({}));
                broken[key] = Value::Null;
                bad.push(json!({"ok": true, "result": broken}).to_string());
            }
            for (i, receipt) in bad.iter().enumerate() {
                t.put("receipt", receipt);
                let old = format!("Q:{}", 100 + i);
                let screen = t
                    .shows(
                        &[
                            OFFLINE,
                            "Row 000",
                            "Row 001",
                            &old,
                            "1 mail queued",
                            "relay ?/2",
                        ],
                        &["Online"],
                    )
                    .map_err(|e| format!("{receipt}: {e}"))?;
                has(&screen, &["Unknown"])?;
                good(101 + i);
                t.shows(&[&format!("Q:{}", 101 + i), "Online"], &[OFFLINE])?;
            }
            // A failed or missing relay program, even one that printed a good answer.
            let relay = t.d.join("bin/relay");
            let script = fs::read_to_string(&relay)?;
            for broken in [format!("{script}exit 7\n"), String::new()] {
                fs::remove_file(&relay)?;
                if !broken.is_empty() {
                    stand_in(&t.d.join("bin"), "relay", &broken);
                }
                t.shows(&[OFFLINE, "Row 001"], &["Online"])?;
                stand_in(&t.d.join("bin"), "relay", &script);
                t.shows(&["Online"], &[OFFLINE])?;
            }
            // One that hangs is given up after its time limit.
            t.put("hold-relay", "");
            t.shows(&[OFFLINE, "Row 001"], &["Online"]).map(drop)
        },
    ),
    ("without a relay to ask the agents view says so", || {
        for request in [json!({}), json!({"observation_request": {"config": {}}})] {
            let t = Tui::new("")?;
            t.open((80, 24), "--ui-mode agents", Some(request), false)?;
            t.shows(&[OFFLINE], &[])?;
        }
        Ok(())
    }),
    (
        "the monitor shows services and listeners as they are",
        || {
            let (udp, tcp) = (
                UdpSocket::bind("0.0.0.0:0")?,
                TcpListener::bind("127.0.0.1:0")?,
            );
            let (node, open, closed) = (
                udp.local_addr()?.port(),
                tcp.local_addr()?.port(),
                free_port(),
            );
            let t = Tui::new(&format!(
                "[ports]\nnode = {node}\nopen = {open}\nother = {closed}\nweb_internal = {node}\n"
            ))?;
            t.put("units", "Id=miosd.service\nActiveState=inactive\nUnitFileState=disabled\nUnitFilePreset=disabled\n\n\
            Id=mios-agent-pipe.service\nActiveState=inactive\nUnitFileState=disabled\nUnitFilePreset=enabled\n\n\
            Id=mios-ai-pod.service\nActiveState=failed\nUnitFileState=disabled\nUnitFilePreset=disabled\n");
            t.open((100, 60), "", Some(t.request()), true)?;
            // The user's service manager did not answer, so its unit is unknown.
            t.shows(
                &[
                    "miosd (preset)  disabled",
                    "Pipe  disabled",
                    "AI  failed",
                    "Daemon  unknown",
                    "Dispatch  unknown",
                    &format!("● node  {node}  UDP bound"),
                    &format!("● open  {open}  TCP listen"),
                    &format!("○ other  {closed}  no local TCP"),
                    &format!("○ web_internal  {node}  container port"),
                ],
                &[],
            )?;
            has(&t.read("systemctl.log"), &["--user show"])
        },
    ),
    (
        "the system log is bounded, keeps the reader's place and follows at its end",
        || {
            let t = Tui::new("terminal.scrollback_rows = 100")?;
            let lines = |to: usize| {
                (0..to)
                    .map(|i| format!("Line {i:03}\n"))
                    .collect::<String>()
            };
            t.put("journal", &lines(300));
            t.open((140, 40), "--tab global", Some(t.request()), false)?;
            t.shows(&["Line 299"], &[])?;
            let add = |from: usize, to: usize| -> Check {
                use std::io::Write;
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(t.d.join("journal"))?;
                Ok(file.write_all(&lines(to).as_bytes()[from * 9..])?)
            };
            t.wheel(false, 200, 100, 30)?;
            t.shows(&["Line 200"], &["Line 199"])?;
            t.wheel(true, 10, 100, 30)?;
            let held = top(
                &t.until("the wheel moves the log", |s| *top(s, "Line") > *"Line 210")?,
                "Line",
            );
            sleep(Duration::from_millis(500));
            let held = held.max(top(&t.screen()?, "Line"));
            add(300, 310)?;
            sleep(Duration::from_secs(1));
            assert_eq!(top(&t.screen()?, "Line"), held);
            t.size(136, 38)?;
            add(310, 311)?;
            sleep(Duration::from_secs(1));
            assert_eq!(top(&t.screen()?, "Line"), held);
            t.wheel(true, 200, 100, 30)?;
            t.shows(&["Line 310"], &[])?;
            add(311, 312)?;
            t.shows(&["Line 311"], &[]).map(drop)
        },
    ),
    (
        "a hidden desktop panel stops collecting, and only then",
        || {
            let t = Tui::new("terminal.desktop.views.agents.panel.poll_s = 0.2")?;
            t.relay(&json!({"agents": rows(3)}));
            t.put("forge", "s/|0|1$/|1|1/");
            t.open((60, 16), "--desktop-panel", Some(t.request()), true)?;
            t.shows(&["Row 000"], &[])?;
            t.until("the observer", |_| alive(&t.read("observer.pid")))?;
            let observer = t.read("observer.pid");
            // Hidden, but with one thing in the answer that is not this panel: it goes on.
            for forged in [
                "s/^/x/",
                "s/|/|9/",
                "s/%/%9/",
                "s/|%0|/|%0|9/",
                "s#/dev/tty#/dev/null#",
                "s/|0|1$/|x|1/",
                "s/|0|1$/|0|/",
            ] {
                t.put("forge", forged);
                t.more("desktop-tmux", 3)?;
                t.more("relay", 2).map_err(|e| format!("{forged}: {e}"))?;
            }
            // A socket folder others can read is not even asked about.
            t.put("forge", "");
            fs::set_permissions(&t.d, fs::Permissions::from_mode(0o755))?;
            sleep(Duration::from_millis(600));
            t.put("forge", "s/|0|1$/|2|1/");
            let asked = t.settled("desktop-tmux");
            t.more("relay", 2)?;
            assert_eq!(t.calls("desktop-tmux"), asked);
            fs::set_permissions(&t.d, fs::Permissions::from_mode(0o700))?;
            t.more("desktop-tmux", 2)?;
            t.more("relay", 2)?;
            assert_eq!(t.read("observer.pid"), observer);
            assert!(t
                .read("desktop-tmux.log")
                .lines()
                .all(|l| l.starts_with(&format!(
                    "-S {}/socket display-message -p -t %0 ",
                    t.d.display()
                ))));

            // An unknown answer starts it again, just as a visible panel does.
            for back in ["s/^/x/", "s/|0|1$/|1|1/"] {
                let observer = t.read("observer.pid");
                t.put("forge", "");
                t.until("the observer stops", |_| !alive(&observer))?;
                let calls = t.settled("relay");
                t.keys(&["F7"])?;
                assert_eq!(t.settled("relay"), calls);
                t.shows(&["Row 000", "Row 002"], &[OFFLINE])?;
                t.view("F4", &["Ready tasks"], &["Row 000"])?;
                assert_eq!(t.settled("mios-task"), 0);
                t.view("F1", &["Row 000"], &["Ready tasks"])?;
                t.put("forge", back);
                t.more("relay", 2)?;
                t.until("a new observer", |_| {
                    t.read("observer.pid") != observer && alive(&t.read("observer.pid"))
                })?;
            }
            Ok(())
        },
    ),
    (
        "a slow desktop answer is asked for once and does not block the keyboard",
        || {
            let t = Tui::new("terminal.desktop.views.agents.panel.poll_s = 0.2\nkeybindings.tmux.desktop.command_timeout_ms = 60000")?;
            t.relay(&json!({"agents": rows(9)}));
            t.put("hold-desktop-tmux", "");
            t.open((80, 16), "--desktop-panel", Some(t.request()), true)?;
            t.until("the question", |_| t.calls("desktop-tmux") == 1)?;
            t.shows(&["Row 000"], &[])?;
            t.search("id-007")?;
            t.shows(&["Row 007"], &["Row 000"])?;
            t.view("F4", &["Ready tasks"], &["Row 007"])?;
            assert_eq!(t.settled("desktop-tmux"), 1);
            t.remove("hold-desktop-tmux");
            t.more("desktop-tmux", 1)
        },
    ),
    (
        "started alone, the panel and the chooser ask the server once",
        || {
            for args in [
                "--desktop-panel --root /private-root",
                "--client-chooser --root /private-root",
            ] {
                let t = Tui::new("")?;
                t.relay(&json!({"agents": rows(1)}));
                t.put("server-reply", &t.request().to_string());
                t.open((90, 16), args, None, false)?;
                if args.contains("panel") {
                    t.shows(&["F1 Agents", "Row 000"], &[])?;
                    t.keys(&["F4"])?;
                    t.until("the task list", |_| t.calls("mios-task") > 0)?;
                    assert_eq!(
                        t.read("mios-task.log"),
                        "ready --json --root /private-root\n"
                    );
                    // Outside a desktop nobody asks whether it is visible.
                    assert_eq!(t.calls("desktop-tmux"), 0);
                } else {
                    t.shows(&["three"], &["F1 Agents"])?;
                    assert_eq!(t.settled("relay"), 0);
                }
                assert_eq!(t.read("mios-mcp-server.log"), "--monitor-request\n");
            }
            Ok(())
        },
    ),
    (
        "the desktop panel keeps its place through keys and tiny sizes",
        || {
            let t = Tui::new("[terminal.desktop.views.agents.panel]\noverview_columns = 90\noverview_rows = 10\ncompact_columns = 78")?;
            t.relay(&json!({"agents": rows(300)}));
            t.open((80, 12), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Row 000"], &["MiOS Monitor", "Resource"])?;
            t.click("F4 Tasks")?;
            t.shows(&["Ready tasks"], &["Row 000"])?;
            let views = [
                ("F2", "Resource"),
                ("F3", ""),
                ("F4", "Ready tasks"),
                ("F5", "Input"),
                ("F1", "Row 000"),
            ];
            for (key, shown) in views {
                let others = views
                    .map(|v| v.1)
                    .into_iter()
                    .filter(|v| !["", "Input", shown].contains(v));
                t.view(key, &[shown], &others.collect::<Vec<_>>())?;
            }
            // Of two keys pressed at once the last one wins.
            for (last, shown, gone) in [
                ("F2", "Resource", "Ready tasks"),
                ("F1", "Row 000", "Resource"),
            ] {
                t.keys(&["F4", last])?;
                sleep(Duration::from_secs(1));
                t.shows(&[shown], &[gone, "Ready tasks"])?;
            }
            t.keys(&["Down", "Down"])?;
            for (w, h) in [(35, 8), (20, 4), (8, 2), (120, 18), (80, 12)] {
                t.size(w, h)?;
                let screen = t.until("one row of five tabs above the agents", |s| {
                    let lines: Vec<&str> = s.lines().collect();
                    let tabs: Vec<char> =
                        lines[0].chars().filter(|c| "ASLTI".contains(*c)).collect();
                    tabs == ['A', 'S', 'L', 'T', 'I'] && !lines[1..].concat().trim().is_empty()
                })?;
                assert!(
                    !screen.lines().skip(1).any(|l| l.contains("Tasks")),
                    "{w}x{h}: {screen}"
                );
            }
            t.selected(&["id-002"])?;
            // Neither key closes the panel.
            for key in ["q", "Escape"] {
                t.view("F3", &["F3 Logs"], &["Row 000"])?;
                t.view(key, &["Row 000"], &[])?;
            }
            t.is_open()?;

            // From these many columns and rows both halves show, whichever was chosen.
            for (w, h, both) in [(89, 18, false), (90, 9, false), (90, 10, true)] {
                t.size(w, h)?;
                t.shows(
                    if both {
                        &["Row 00", "Resource"]
                    } else {
                        &["Row 00"]
                    },
                    if both { &[] } else { &["Resource"] },
                )?;
            }
            t.size(60, 8)?;
            t.view("F2", &["Resource"], &["Row 00"])?;
            t.size(120, 18)?;
            t.until("the agents left of the system", |s| {
                s.lines()
                    .any(|l| l.contains("Row 0") && l.find("Row 0") < l.find("│  "))
            })?;
            t.size(60, 8)?;
            t.shows(&["Resource"], &["Row 00"])?;
            // The keyboard left the hidden agents.
            t.keys(&["Enter"])?;
            sleep(Duration::from_millis(500));
            t.shows(&["Resource"], &["Close (Esc)"]).map(drop)
        },
    ),
    (
        "showing both halves again keeps where each was scrolled",
        || {
            let ports: String = (0..60)
                .map(|i| format!("service{i:03} = {}\n", 1 + i))
                .collect();
            let t = Tui::new(&format!("[ports]\n{}[terminal.desktop.views.agents.panel]\noverview_columns = 90\noverview_rows = 10\npoll_s = 600",
            ports.replace("service", "Svc_")))?;
            t.relay(&json!({"agents": rows(300)}));
            t.open((120, 18), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Row 000", "Svc_000"], &[])?;
            t.keys(&["Down"; 60])?;
            t.shows(&["Row 060"], &[])?;
            t.wheel(false, 6, 10, 10)?;
            t.shows(&[], &["Row 060"])?;
            t.wheel(true, 5, 100, 10)?;
            t.shows(&[], &["Svc_000"])?;
            sleep(Duration::from_millis(500));
            let service = |s: &str| {
                regex::Regex::new(r"Svc_\d+")
                    .unwrap()
                    .find(s)
                    .map(|m| m.as_str().to_owned())
            };
            let place = |s: &str| (top(s, "Row"), service(s));
            let before = place(&t.screen()?);
            t.size(60, 8)?;
            t.view("F2", &["Svc_"], &["Row "])?;
            t.size(120, 18)?;
            t.until(&format!("{before:?}"), |s| place(s) == before)?;
            t.keys(&["F1"])?;
            t.selected(&["id-060"])?;
            // The last service is reachable.
            t.wheel(true, 60, 100, 10)?;
            t.shows(&["Svc_059", "podman-machine"], &[]).map(drop)
        },
    ),
    (
        "the desktop task list keeps every row, its place and one request per period",
        || {
            let t = Tui::new("terminal.desktop.views.agents.panel.poll_s = 3")?;
            let task = |i: usize| json!({"id": format!("task-{i}"), "number": i, "priority": "P1", "title": format!("Work {i:03}"), "owner": "Owner"});
            let mut tasks: Vec<Value> = (0..300).map(task).collect();
            t.put("tasks", &json!(tasks).to_string());
            t.open((80, 12), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Sources: "], &[])?;
            t.view("F4", &["Ready tasks: 300", "P1 · Work 000 · Owner"], &[])?;
            t.keys(&["Down"; 40])?;
            sleep(Duration::from_millis(500));
            // The selection is the last row in view.
            let cursor = t
                .screen()?
                .lines()
                .rev()
                .map(|l| top(l, "Work"))
                .find(|w| !w.is_empty());
            let cursor = cursor.unwrap();
            assert!(*cursor > *"Work 030", "{cursor}");
            t.wheel(false, 5, 10, 8)?;
            t.shows(&[], &[&cursor])?;
            sleep(Duration::from_millis(300));
            let place = top(&t.screen()?, "Work");
            assert_ne!(place, "Work 000");
            let last = tasks.remove(290);
            tasks.insert(0, last);
            t.put("tasks", &json!(tasks).to_string());
            t.more("mios-task", 2)?;
            assert_eq!(top(&t.screen()?, "Work"), place);
            t.size(35, 7)?;
            t.more("mios-task", 2)?;
            assert_eq!(top(&t.screen()?, "Work"), place);
            t.put("tasks", "broken");
            t.shows(&["Unavailable", &place], &[])?;
            t.size(80, 12)?;
            t.selected(&[&cursor])?;
            t.keys(&["C-Home"])?;
            t.shows(&["Work 290"], &[]).map(drop)
        },
    ),
    (
        "switching views and resizing never collect again early",
        || {
            let port = free_port();
            let t = Tui::new(&format!("ports.probe = {port}\n[terminal.desktop.views.agents.panel]\noverview_columns = 90\noverview_rows = 10\npoll_s = 600"))?;
            t.open((60, 8), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Sources: "], &[])?;
            sleep(Duration::from_millis(500));
            for _ in 0..3 {
                t.size(120, 18)?;
                t.shows(&["Service"], &["probe"])?;
                t.size(60, 8)?;
            }
            t.size(120, 18)?;
            t.keys(&["F2"])?;
            let down = |s: &str| s.lines().any(|l| l.contains("probe") && l.contains("Down"));
            t.until("a closed port", down)?;
            let _open = TcpListener::bind(("127.0.0.1", port))?;
            for _ in 0..4 {
                for (key, shown) in [
                    ("F4", "Ready tasks"),
                    ("F1", "Search name"),
                    ("F2", "Resource"),
                ] {
                    t.view(key, &[shown], &[])?;
                }
                t.size(60, 12)?;
                t.size(120, 18)?;
            }
            t.until("the first sample", down)?;
            assert_eq!(t.settled("mios-task"), 1);
            Ok(())
        },
    ),
    (
        "lost input status keeps the devices but not their state",
        || {
            let t = Tui::new("terminal.desktop.views.agents.panel.poll_s = 0.3")?;
            let me = std::process::id();
            let stat = fs::read_to_string("/proc/self/stat")?;
            let start: u64 = stat
                .rsplit(')')
                .next()
                .unwrap()
                .split_whitespace()
                .nth(19)
                .unwrap()
                .parse()?;
            let epoch = std::time::SystemTime::UNIX_EPOCH.elapsed()?.as_millis() as u64;
            let status = json!({"controller_return_protocol_version": 1, "bridge_pid": me, "bridge_start": start,
            "controller_scan_ms": 60000, "timestamp_ms": epoch, "raw_consumers": [],
            "devices": [{"path": "one", "name": "Pad", "rearmed": true}]});
            t.put("run/mios-inputd-active.json", &status.to_string());
            fs::set_permissions(
                t.d.join("run/mios-inputd-active.json"),
                fs::Permissions::from_mode(0o600),
            )?;
            t.open((60, 12), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Sources: "], &[])?;
            t.keys(&["F5"])?;
            let is = |s: &str, rows: &[(&str, &str)]| {
                rows.iter()
                    .all(|(row, state)| s.lines().any(|l| l.contains(row) && l.contains(state)))
            };
            t.until("a rearmed pad", |s| {
                is(
                    s,
                    &[
                        ("Input daemon", "Online"),
                        ("Desktop target", "Unavailable"),
                        ("Pad", "Rearmed"),
                    ],
                )
            })?;
            t.keys(&["Down"; 9])?;
            t.remove("run/mios-inputd-active.json");
            t.until("unknown states", |s| {
                s.contains("last snapshot")
                    && is(
                        s,
                        &[
                            ("Input daemon", "Unknown"),
                            ("Desktop target", "Unavailable"),
                            ("Pad", "Unknown"),
                        ],
                    )
            })?;
            t.selected(&["Pad"])
        },
    ),
    (
        "the desktop journal is bounded, arrives in batches and leaves the reader alone",
        || {
            let t = Tui::new("terminal.scrollback_rows = 100\nlogging.pipeline.batch_size = 20\nlogging.pipeline.flush_interval_s = 5\nterminal.desktop.views.agents.panel.poll_s = 1")?;
            t.put(
                "journal",
                &(0..200)
                    .map(|i| format!("Line {i:03}\n"))
                    .collect::<String>(),
            );
            t.open((60, 10), "--desktop-panel", Some(t.request()), false)?;
            t.shows(&["Sources: "], &[])?;
            t.keys(&["F3"])?;
            // The oldest lines went before anything was drawn; the first batch is the first 20 of the rest.
            t.shows(&["Line 119"], &["Line 120"])?;
            t.wheel(false, 9, 10, 6)?;
            let reader = t.shows(&["Line 100"], &["Line 099", "Line 119"])?;
            // The next batch comes meanwhile.
            sleep(Duration::from_secs(6));
            // Only the scrollbar moves.
            let lines = |s: &str| s.matches("] Line 1").count();
            let now = t.shows(&["Line 100", "Line 101"], &["Line 099"])?;
            assert_eq!(lines(&now), lines(&reader));
            t.wheel(true, 90, 10, 6)?;
            t.until("the last line", |s| {
                t.wheel(true, 9, 10, 6).unwrap();
                s.contains("Line 199")
            })?;
            Ok(())
        },
    ),
];

#[test]
fn agent_tui() {
    table(CASES);
}
