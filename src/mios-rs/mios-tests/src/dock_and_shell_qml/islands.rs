// AI-hint: The top islands: system monitor, notifications and model tile, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/islands.js, src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/islands.toml
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    os::unix::{fs::symlink, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const CASES: &[Case] = &[
    ("the island settings follow their rules", settings_rules),
    ("the island and notification files are wired up", sources),
    ("the island keeps clear of window tabs, or hides", clearance),
    (
        "the island moves for a new tab, waits for a closing one",
        || node("motion", &repo().join(QML))?.ok().map(drop),
    ),
    ("a VM's graphics card is not in the monitor's scan", || {
        node("scan", &repo().join(QML))?.ok().map(drop)
    }),
    ("the narrow terminal line shows whole items", terminal_line),
    ("only Steam's toast windows become notifications", steam),
    ("the notification files pass the QML checker", lint),
    ("the monitor reads all but the VM's card", every_source),
    ("the monitor publishes its line for a terminal", published),
    ("socket power is not shown as graphics watts", socket_power),
    ("the root sampler's watts come first", root_sampler),
    ("the monitor is blank without sources", no_sources),
    ("the monitor leaves out unreadable sources", unreadable),
    ("a disabled monitor samples nothing", disabled),
    ("the monitor costs under one percent of a core", cost),
    ("the model tile follows a run, then hides", tile_run),
    ("the model tile ignores an old finished run", tile_stale),
];

type Try<T> = Result<T, Box<dyn std::error::Error>>;
const QML: &str = "usr/share/mios/quickshell";

/// What the rows check, and the made-up machine.
fn data(table: &str) -> toml::Table {
    let file = text("src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/islands.toml");
    let all: toml::Table = file.parse().unwrap();
    all[table].as_table().unwrap().clone()
}
/// A list in a data table; empty when it is not there.
fn list<'a>(table: &'a toml::Value, key: &str) -> &'a [toml::Value] {
    let list = table.get(key).and_then(|list| list.as_array());
    list.map_or(&[], Vec::as_slice)
}
fn pair(value: &toml::Value) -> [&str; 2] {
    [0, 1].map(|i| value[i].as_str().unwrap())
}

/// Whether a setting keeps a rule: a kind, for some with a value.
fn holds(rule: &str, value: Option<&toml::Value>) -> bool {
    let (kind, rest) = rule.split_once(' ').unwrap_or((rule, ""));
    let Some(value) = value else {
        return kind == "any-or";
    };
    let number = value.as_float().or(value.as_integer().map(|i| i as f64));
    let number = number.unwrap_or(0.0);
    let text = value.as_str().unwrap_or_default();
    let words = value.as_array().map_or(vec![value], |l| l.iter().collect());
    let words: Vec<&str> = words.iter().map(|v| v.as_str().unwrap_or("")).collect();
    let real = value.is_array() && !words.contains(&"");
    let alone = |(i, word): (usize, &&str)| !words[..i].contains(word);
    let animations = setting(&["desktop", "hyprland", "animations"]);
    let mut leaves = animations.as_array().unwrap().iter().map(|a| &a["leaf"]);
    let mut animation = |word: &&str| leaves.any(|leaf| leaf.as_str() == Some(word));
    match kind {
        "bool" => value.is_bool(),
        "true" => value.as_bool() == Some(true),
        "is" => text == rest,
        "text" => !text.is_empty() && text.contains(rest),
        "without" => value.is_str() && text.split(',').all(|part| part.trim() != rest),
        "int" => value.as_integer() >= rest.parse().ok(),
        "positive" => number > 0.0,
        "between" => {
            let (least, most) = rest.split_once(' ').unwrap();
            let bound = |text: &str| text.parse::<f64>().unwrap();
            let number = value.as_float().or(value.as_integer().map(|i| i as f64));
            number.is_some_and(|n| (bound(least)..=bound(most)).contains(&n))
        }
        "table" => value.is_table(),
        // The name of a sound or of a sound theme.
        "sound" => {
            let usual = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            text.len() <= 64
                && text.starts_with(|c: char| c.is_ascii_alphanumeric())
                && text.chars().all(usual)
        }
        "share" => number > 0.0 && number <= 1.0,
        "list" => real && (rest.is_empty() || words.contains(&rest)),
        "any-or" => words.is_empty() || words.contains(&rest),
        "items" => {
            let known = words.iter().all(|w| rest.split(' ').any(|k| k == *w));
            real && known && words.iter().enumerate().all(alone)
        }
        "animation" => animation(&text),
        "animations" => real && !words.is_empty() && words.iter().all(animation),
        _ => panic!("no such rule: {rule}"),
    }
}

fn settings_rules() -> Check {
    for (name, checks) in data("settings") {
        let shipped = setting(&name.split('.').collect::<Vec<_>>());
        let rules = checks["rules"].as_table().unwrap();
        let closed = checks.get("no_other_keys").is_some();
        let broken = |table: &toml::Table| -> Vec<String> {
            let rules_broken = rules.iter().filter(|(key, rule)| {
                let rule = rule.as_str().unwrap();
                !holds(rule, table.get(*key))
            });
            let unknown = table.iter().filter(|e| closed && !rules.contains_key(e.0));
            rules_broken.chain(unknown).map(|e| e.0.clone()).collect()
        };
        let shipped = shipped.as_table().unwrap();
        assert_eq!(broken(shipped), Vec::<String>::new(), "{name}");
        for bad in list(&checks, "bad") {
            let ([key, value], mut table) = (pair(bad), shipped.clone());
            table.remove(key);
            if !value.is_empty() {
                table.extend(format!("{key} = {value}").parse::<toml::Table>()?);
            }
            assert_eq!(broken(&table), [key], "{name}: {key} = {value}");
        }
    }
    Ok(())
}

fn sources() -> Check {
    for (file, checks) in data("sources") {
        let problems = |whole: &str| -> Vec<String> {
            let code = whole.lines().filter(|l| !l.trim_start().starts_with("//"));
            let code: Vec<&str> = code.map(|l| l.split(" // ").next().unwrap()).collect();
            let code = code.join("\n");
            let wanted = list(&checks, "has").iter().map(|w| w.as_str().unwrap());
            let missing = wanted.filter(|w| !code.contains(w));
            let unwanted = list(&checks, "lacks").iter().map(|u| u.as_str().unwrap());
            let found = unwanted.filter(|u| Regex::new(u).unwrap().is_match(&code));
            missing.chain(found).map(String::from).collect()
        };
        let shipped = text(&file);
        assert_eq!(problems(shipped), Vec::<String>::new(), "{file}");
        for edit in list(&checks, "edits") {
            let [from, to] = pair(edit);
            assert!(shipped.contains(from), "{file} no longer has {from}");
            let edited = shipped.replace(from, to);
            assert!(!problems(&edited).is_empty(), "{file}: {to} passed");
        }
    }
    let bridge = repo().join("usr/libexec/mios/mios-steam-notify-bridge");
    assert_eq!(fs::read_link(bridge)?, Path::new("../../bin/miosd"));
    Ok(())
}

/// Runs the QML files' own functions; see islands.js.
fn node(mode: &str, qml: &Path) -> Try<Run> {
    need("node")?;
    let script = "src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/islands.js";
    let run = run("node").args([script, mode]).args([qml]);
    Ok(run.input(&serde_json::to_string(settings())?))
}

fn clearance() -> Check {
    node("geometry", &repo().join(QML))?.ok()?;
    let [panel, glass] = ["PanelWindow", "Glass"].map(|name| text(&format!("{QML}/{name}.qml")));
    let centred = "return ({ x: c - islandHeight / 2, w: islandHeight })";
    for (from, to, why) in [
        ("return ({ x: c, w: 0 })", centred, "overlaps a tab"),
        ("r.w + islandMargin)", "r.w)", "too close to a tab"),
        (
            "= Number(o.at[0])",
            "= 1 + Number(o.at[0])",
            "deepStrictEqual",
        ),
        (
            "if (r.y >= bottom + islandMargin || r.y + r.h <= top - islandMargin) continue",
            "",
            "a tab clear of the row",
        ),
        (
            "r.y >= bottom + islandMargin || ",
            "",
            "a tab clear of the row",
        ),
        (
            " || r.y + r.h <= top - islandMargin",
            "",
            "a tab clear of the row",
        ),
        (
            "r.y >= bottom + islandMargin",
            "r.y >= bottom",
            "overlaps a tab",
        ),
        (
            "r.y + r.h <= top - islandMargin",
            "r.y + r.h <= top + islandHeight",
            "overlaps a tab",
        ),
    ] {
        assert!(panel.contains(from), "{from}");
        let dir = tempfile::tempdir()?;
        write(
            &dir.path().join("PanelWindow.qml"),
            &panel.replace(from, to),
        );
        write(&dir.path().join("Glass.qml"), glass);
        node("geometry", dir.path())?.refused(why)?;
    }
    Ok(())
}

fn terminal_line() -> Check {
    let full = "󰻠 12% 45W  󰍛 45%  󰢮 3% 18W  󰔏 52°  󰁅 14K 󰁝46K";
    let compact = "󰻠12% 󰍛45% 󰢮3% 󰔏52° 󰁅14K󰁝46K";
    let four = "󰻠12% 󰍛45% 󰢮3% 󰔏52°";
    let both = format!("{full}\t{compact}");
    let shown = |age: u64, fields: &str, args: &str| -> Try<String> {
        let dir = tempfile::tempdir()?;
        let line = format!("{}\t{fields}\n", now() - age);
        write(&dir.path().join("mios-sysmon.line"), &line);
        let script = run("bash").args(["usr/libexec/mios/mios-sysmon-line"]);
        let script = script.args(args.split_whitespace()).env("LC_ALL", "C");
        let out = script.env("XDG_RUNTIME_DIR", dir.path()).ok()?;
        Ok(out.trim_end_matches('\n').into())
    };
    for (fields, args, want) in [
        (&*both, "", full),
        (&both, "--compact 0", compact),
        (&both, "--compact 24", four),
        (&both, "--compact 24 --ascii", "CPU12% RAM45% GPU3% 52C"),
        // An older shell writes no compact field; an empty one means no items are wanted.
        (full, "--compact 24", four),
        (&format!("{full}\t"), "--compact 24", ""),
    ] {
        assert_eq!(shown(0, fields, args)?, want, "{args}");
    }
    let stale = shown(60, &both, "--compact 24")?;
    assert!(stale != four && stale.contains('󰍛'), "{stale}");
    assert!(!Regex::new(r"\d+W\b")?.is_match(&stale), "{stale}");
    Ok(())
}

fn steam() -> Check {
    for (window, taken) in [
        ("55a8e1b20,1,steam,notificationtoasts_48_desktop", true),
        ("123456,1,alacritty,Terminal", false),
        ("987654,1,steam,Steam Library", false),
    ] {
        let event = format!("openwindow>>{window}");
        let bridge = miosd("mios-steam-notify-bridge").args(["--dry-run", "--test-event"]);
        let done = bridge.args([event]).done()?;
        let said: Value = serde_json::from_str(&done.out).map_err(|e| format!("{e}: {done:?}"))?;
        assert_eq!(said["intercepted"], taken, "{window}");
        assert_eq!(done.code == 0, taken, "{window}");
        if taken {
            assert_eq!([&said["class"], &said["summary"]], ["steam", "Steam"]);
        }
    }
    Ok(())
}

fn lint() -> Check {
    // Fedora keeps it off PATH, or under a versioned name.
    let names = ["/usr/lib64/qt6/bin/qmllint", "qmllint", "qmllint-qt6"];
    let Some(qmllint) = names.into_iter().find(|name| installed(name)) else {
        return skip("qmllint is not installed");
    };
    let lint = |file: &Path| run(qmllint).args(["-I", "/usr/lib64/qt6/qml"]).args([file]);
    let names = "Keymap Config GlassSurface Notifications NotifModel NotificationCenter Theme";
    for name in names.split(' ') {
        lint(&repo().join(format!("{QML}/{name}.qml"))).ok()?;
    }
    let dir = tempfile::tempdir()?;
    let broken = dir.path().join("Keymap.qml");
    let whole = text("usr/share/mios/quickshell/Keymap.qml").trim_end();
    write(&broken, whole.trim_end_matches('}'));
    lint(&broken).refused("Expected token").map(drop)
}

/// (files of the shell to copy, the settings section they read, the program that uses them)
type Program = (&'static [&'static str], &'static str, &'static str);
const MONITOR: Program = (
    &["Sysmon.qml", "Theme.qml"],
    "desktop.topbar.sysmon",
    "import QtQuick\nimport Quickshell\nShellRoot { property bool on: Sysmon.active }\n",
);
const TILE: Program = (
    &["ModelProvision.qml", "Theme.qml"],
    "desktop.dock.model_provision",
    r#"import QtQuick
import QtQuick.Window
import Quickshell
ShellRoot {
    Theme { id: th }
    Window { visible: true; width: 300; height: 100
        Row { ModelProvision { id: t; theme: th; progressPath: Quickshell.env("T_PROG"); sentinelPath: Quickshell.env("T_DONE")
            property string last: ""
            function report() { const s = "STATE visible=" + visible + " text=" + t.labelText; if (s !== last) { last = s; console.log(s) } } } } }
    Timer { interval: 50; running: true; repeat: true; onTriggered: t.report() }
}
"#,
);
/// Monitor settings: two samples a second.
const FAST: &str = r#"{"interval_ms": 500}"#;
/// Quickshell with every path inside the current folder. The monitor reads the machine in `root`, or this one without it.
const START: &str = r#"exec env -i PATH="$PATH" LC_ALL=C.UTF-8 QT_QPA_PLATFORM=offscreen HOME="$PWD" XDG_RUNTIME_DIR="$PWD/runtime" \
    MIOS_TOML_GET="$PWD/toml-get" MIOS_THEME_BRIDGE="$PWD/none" MIOS_SYSMON_LINE_FILE="$PWD/line" \
    MIOS_SYSMON_ROOT="$([ -d root ] && echo "$PWD/root")" T_PROG="$PWD/progress" T_DONE="$PWD/done" $AS quickshell "$@""#;
/// The machine's /proc/stat after 800 more ticks, 200 of them busy.
const BUSY: &str = "cpu  200 0 200 1400 0 0 0 0 0 0\ncpu0 1 1 1 1\ncpu1 1 1 1 1\n";
const OTHER_USER: &str = "setpriv --reuid=65534 --regid=65534 --clear-groups";

fn need(program: &str) -> Check {
    match installed(program) {
        true => Ok(()),
        false => skip(format!("{program} is not installed")),
    }
}
fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_secs()
}
fn near(value: &Value, least: f64, most: f64) -> bool {
    value.as_f64().is_some_and(|v| (least..=most).contains(&v))
}
/// Replaces a file by rename, so a reader never sees half of it.
fn put(path: &Path, content: &str) {
    let next = path.with_extension("next");
    write(&next, content);
    fs::rename(next, path).unwrap();
}
/// The first answer that is there, asked for up to 20 seconds.
fn until<T>(what: &str, mut ask: impl FnMut() -> Try<Result<T, String>>) -> Try<T> {
    let start = Instant::now();
    loop {
        match ask()? {
            Ok(answer) => return Ok(answer),
            Err(last) if start.elapsed() > Duration::from_secs(20) => {
                return Err(format!("never came: {what}\n{last}").into())
            }
            Err(_) => sleep(Duration::from_millis(100)),
        }
    }
}

/// A Quickshell without a window system in its own folder; stopped when dropped.
struct Shell {
    child: Child,
    dir: tempfile::TempDir,
    user: &'static str,
}
impl Drop for Shell {
    fn drop(&mut self) {
        let group = format!("-{}", self.child.id());
        let kill = Command::new("kill").args(["-KILL", "--", &group]).status();
        kill.and_then(|_| self.child.wait()).ok();
    }
}
impl Shell {
    /// `settings` is what the settings reader answers for the program's section; it refuses any other.
    fn start(
        dir: tempfile::TempDir,
        program: Program,
        settings: &str,
        user: &'static str,
    ) -> Try<Shell> {
        let at = |name: &str| dir.path().join(name);
        for file in program.0 {
            write(&at("qs").join(file), text(&format!("{QML}/{file}")));
        }
        write(&at("qs/shell.qml"), program.2);
        let asked = format!("[ \"$*\" = '--section {}' ] || exit 1", program.1);
        let reader = format!("#!/bin/sh\n{asked}\ncat <<'EOF'\n{settings}\nEOF\n");
        stand_in(dir.path(), "toml-get", &reader);
        let owner = if user.is_empty() {
            "root"
        } else {
            "65534:65534"
        };
        let ready = format!("mkdir -m 700 runtime; [ $(id -u) != 0 ] || chown -R {owner} .");
        run("sh").args(["-c", &ready]).dir(dir.path()).ok()?;
        let (out, err) = (
            fs::File::create(at("log"))?,
            fs::File::options().append(true).open(at("log"))?,
        );
        let mut command = Command::new("sh");
        command.args([
            "-c",
            START,
            "sh",
            "--log-rules",
            "qml.debug=true",
            "--path",
            "qs/shell.qml",
        ]);
        command
            .current_dir(dir.path())
            .env("AS", user)
            .process_group(0);
        let child = command.stdout(out).stderr(err).spawn()?;
        Ok(Shell { child, dir, user })
    }
    fn monitor(dir: tempfile::TempDir, settings: &str) -> Try<Shell> {
        Shell::start(dir, MONITOR, settings, "")
    }
    fn log(&self) -> String {
        let log = fs::read(self.dir.path().join("log")).unwrap_or_default();
        let colours = Regex::new("\x1b\\[[0-9;]*m").unwrap();
        colours
            .replace_all(&String::from_utf8_lossy(&log), "")
            .into()
    }
    /// The monitor's answer over IPC; null while the shell starts.
    fn state(&self) -> Try<Value> {
        let ask = "ipc --path qs/shell.qml --any-display call sysmon state";
        let ask = run("sh").args(["-c", START, "sh"]).args(ask.split(' '));
        let done = ask.dir(self.dir.path()).env("AS", self.user).done()?;
        Ok(serde_json::from_str(&done.out).unwrap_or_default())
    }
    fn wait(&self, what: &str, mut good: impl FnMut(&Value) -> bool) -> Try<Value> {
        until(what, || match self.state()? {
            state if !state.is_null() && good(&state) => Ok(Ok(state)),
            state => Ok(Err(format!("{state}\n{}", self.log()))),
        })
    }
    fn stays(&self, good: impl Fn(&Value) -> bool) -> Check {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            let state = self.state()?;
            assert!(good(&state), "did not stay: {state}");
            sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    /// The monitor and QML itself had nothing to complain about.
    fn quiet(&self) -> Check {
        lacks(&self.log(), &["Sysmon", "TypeError", "ReferenceError"])
    }
    /// Every (visible, label) the model tile reported.
    fn seen(&self) -> Vec<(bool, String)> {
        let line = Regex::new(r"STATE visible=(\w+) text=(.*)").unwrap();
        let log = self.log();
        let seen = line.captures_iter(&log);
        seen.map(|c| (&c[1] == "true", c[2].trim().into()))
            .collect()
    }
    fn shows(&self, visible: bool, label: Option<&str>) -> Check {
        until(&format!("visible={visible} {label:?}"), || {
            let seen = self.seen();
            let right =
                |(v, l): &(bool, String)| *v == visible && label.is_none_or(|want| want == l);
            Ok(if seen.last().is_some_and(right) {
                Ok(())
            } else {
                Err(format!("{seen:?}\n{}", self.log()))
            })
        })
    }
}

/// A temporary folder with the made-up machine under `root`.
fn machine() -> Try<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("root");
    for (path, content) in data("machine") {
        let (path, content) = (root.join(path), content.as_str().unwrap());
        if let Some(target) = content.strip_prefix("-> ") {
            fs::create_dir_all(path.parent().unwrap())?;
            symlink(root.join(target), path)?;
        } else if content == "/" {
            fs::create_dir_all(path)?;
        } else {
            write(&path, content);
        }
    }
    Ok(dir)
}

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const std::ffi::c_char, mask: u32) -> i32;
}
/// Watches when these files are opened.
fn watch_opened(paths: &[PathBuf]) -> Try<fs::File> {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    const NONBLOCK: i32 = 0o4000;
    const OPENED: u32 = 0x20;
    // SAFETY: a plain system call.
    let fd = unsafe { inotify_init1(NONBLOCK) };
    assert!(fd >= 0, "inotify: {}", std::io::Error::last_os_error());
    for (i, path) in paths.iter().enumerate() {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the path is a valid C string for the whole call.
        let watch = unsafe { inotify_add_watch(fd, path.as_ptr(), OPENED) };
        assert_eq!(watch, i as i32 + 1, "{path:?}");
    }
    // SAFETY: the descriptor is new and has no other owner.
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

fn every_source() -> Check {
    need("quickshell")?;
    let (dir, want) = (machine()?, toml::Value::Table(data("shown")));
    let root = dir.path().join("root");
    let (opened, never) = (list(&want, "opened"), list(&want, "never"));
    let watched = opened
        .iter()
        .chain(never)
        .map(|file| root.join(file.as_str().unwrap()));
    let mut events = watch_opened(&watched.collect::<Vec<_>>())?;
    let shell = Shell::monitor(dir, FAST)?;
    let samples = |s: &Value| s["samples"].as_i64().unwrap();
    let first = samples(&shell.wait("a scan", |s| s["scanned"] == true && samples(s) >= 2)?);
    let stop = AtomicBool::new(false);
    let s = std::thread::scope(|scope| {
        // 1 MB/s in, 250 kB/s out, 45 W; the virtual interface moves three times that and must not count.
        scope.spawn(|| {
            let start = Instant::now();
            while !stop.load(Relaxed) {
                let n = start.elapsed().as_micros() as u64;
                let row = |name, n| format!("{name}: {n} 1 0 0 0 0 0 0 {} 1 0 0 0 0 0 0\n", n / 4);
                let rows = [row("lo", 9 * n), row("eth0", n), row("veth12", 3 * n)];
                put(&root.join("proc/net/dev"), &rows.concat());
                let energy = root.join("sys/class/powercap/intel-rapl:0/energy_uj");
                put(&energy, &(10_000_000 + 45 * n).to_string());
                sleep(Duration::from_millis(50));
            }
        });
        put(&root.join("proc/stat"), BUSY);
        let s = shell.wait("the rates", |s| {
            samples(s) >= first + 3
                && near(&s["cpu"], 24.99, 25.01)
                && near(&s["cpu_watts"], 25.0, 65.0)
                && near(&s["net_down"], 700e3, 1300e3)
                && near(&s["net_up"], 175e3, 325e3)
        });
        stop.store(true, Relaxed);
        s
    })?;
    for value in list(&want, "values") {
        let (path, want) = (value[0].as_str().unwrap(), serde_json::to_value(&value[1])?);
        assert_eq!(s.pointer(path), Some(&want), "{path}");
    }
    assert_eq!(
        [&s["gpus"][2], &s["temps"][3], &s["nets"][1]],
        [&Value::Null; 3]
    );
    assert_eq!(s["text"]["down"].as_str().unwrap().chars().count(), 4);
    has(s["status_line"].as_str().unwrap(), &["120W"])?;

    let (mut seen, mut bytes) = (vec![false; opened.len() + never.len()], [0; 4096]);
    while let Ok(size @ 1..) = events.read(&mut bytes) {
        // An event on a watched file is 16 bytes and starts with the watch's number, from 1.
        for event in bytes[..size].chunks(16) {
            seen[i32::from_ne_bytes(event[..4].try_into()?) as usize - 1] = true;
        }
    }
    assert!(seen[..opened.len()].iter().all(|seen| *seen), "{seen:?}");
    assert!(
        !seen[opened.len()..].contains(&true),
        "opened the VM's: {seen:?}"
    );
    shell.quiet()
}

fn published() -> Check {
    need("quickshell")?;
    let shell = Shell::monitor(machine()?, FAST)?;
    shell.wait("a sample", |s| s["samples"].as_i64() >= Some(1))?;
    put(&shell.dir.path().join("root/proc/stat"), BUSY);
    let mut line = String::new();
    shell.wait("the file has the shown lines", |s| {
        line = fs::read_to_string(shell.dir.path().join("line")).unwrap_or_default();
        let shown = [&s["status_line"], &s["compact_line"]].map(|l| l.as_str().unwrap());
        s["cpu"] == 25 && line.ends_with(&format!("\t{}\n", shown.join("\t")))
    })?;
    let field: Vec<&str> = line.trim_end().split('\t').collect();
    assert!(
        field.len() == 3 && now().abs_diff(field[0].parse()?) <= 5,
        "{line}"
    );
    assert!(field[1].contains('󰍛') && field[2].contains('󰍛'), "{line}");
    // The narrow line has no watts and no space after an icon.
    let wide = Regex::new(r"\d+W\b|[󰻠󰍛󰢮󰔏󰁅] ")?;
    assert!(
        wide.is_match(field[1]) && !wide.is_match(field[2]),
        "{line}"
    );
    Ok(())
}

fn socket_power() -> Check {
    need("quickshell")?;
    // Table revision 2 is a processor with graphics, 1 a separate card.
    let start = |revision: u8| {
        let dir = machine()?;
        let table = [&[0x60, 0, revision, 1][..], &[0; 92]].concat();
        fs::write(dir.path().join("root/sys/devices/card1/gpu_metrics"), table)?;
        Shell::monitor(dir, FAST)
    };
    let (shared, own) = (start(2)?, start(1)?);
    own.wait("a separate card's watts", |s| s["gpu_watts"] == 120)?;
    let s = shared.wait("samples", |s| {
        s["samples"].as_i64() >= Some(4) && s["gpu"] == 40
    })?;
    assert!(s["gpu_watts"].is_null(), "{s}");
    Ok(())
}

fn root_sampler() -> Check {
    need("quickshell")?;
    let dir = machine()?;
    let file = dir.path().join("root/run/mios/power/cpu_package_uw");
    put(&file, "37400000\n");
    let shell = Shell::monitor(dir, FAST)?;
    let s = shell.wait("37.4 W", |s| near(&s["cpu_watts"], 37.35, 37.45))?;
    assert_eq!(s["sources"]["cpu_power"], file.to_str().unwrap());
    // Under one watt: the reading is microwatts, never taken for milliwatts.
    put(&file, "400000\n");
    let s = shell.wait("0.4 W", |s| near(&s["cpu_watts"], 0.3, 0.5));
    s.map(drop)
}

fn no_sources() -> Check {
    need("quickshell")?;
    let dir = tempfile::tempdir()?;
    let memory = dir.path().join("root/proc/meminfo");
    fs::create_dir_all(memory.parent().unwrap())?;
    let shell = Shell::monitor(dir, FAST)?;
    let blank = |s: &Value| {
        let values = ["cpu", "gpu", "temp", "net_down", "net_up"];
        assert!(values.iter().all(|key| s[key].is_null()), "{s}");
        assert_eq!(
            json!([s["gpus"], s["temps"], s["nets"]]),
            json!([[], [], []])
        );
        assert_eq!(s["text"]["cpu"], " --%");
    };
    let s = shell.wait("a scan", |s| s["scanned"] == true)?;
    assert!(s["ram"].is_null(), "{s}");
    blank(&s);
    // A source that appears is read, so the monitor was asking all along.
    put(&memory, data("machine")["proc/meminfo"].as_str().unwrap());
    blank(&shell.wait("memory", |s| s["ram"] == 75)?);
    shell.quiet()
}

fn unreadable() -> Check {
    need("quickshell")?;
    need("setpriv")?;
    let dir = machine()?;
    put(&dir.path().join("root/proc/meminfo"), "garbage\n");
    let lock =
        "chmod 0 proc/stat sys/class/hwmon/hwmon0/temp3_input sys/devices/card1/gpu_busy_percent";
    run("sh")
        .args(["-c", lock])
        .dir(&dir.path().join("root"))
        .ok()?;
    // Root reads any file, so the shell runs as another user.
    let user = if run("id").args(["-u"]).ok()? == "0\n" {
        OTHER_USER
    } else {
        ""
    };
    let shell = Shell::start(dir, MONITOR, FAST, user)?;
    let right = |s: &Value| {
        let missing = s["cpu"].is_null() && s["ram"].is_null() && s["samples"] == 0;
        missing && s["temp"] == 61 && s["gpu"] == 10
    };
    shell.wait("the readable sensors", right)?;
    shell.stays(right)?;
    shell.quiet()
}

fn disabled() -> Check {
    need("quickshell")?;
    let settings = r#"{"enabled": false, "interval_ms": 10}"#;
    let shell = Shell::monitor(machine()?, settings)?;
    // 500 is the least interval.
    shell.wait("the settings", |s| s["interval_ms"] == 500)?;
    shell.stays(|s| json!([s["active"], s["samples"], s["items"]]) == json!([false, 0, []]))
}

fn cost() -> Check {
    need("quickshell")?;
    let shell = Shell::monitor(tempfile::tempdir()?, "{}")?;
    shell.wait("samples", |s| s["samples"].as_i64() >= Some(2))?;
    let used = || -> Try<f64> {
        let stat = fs::read_to_string(format!("/proc/{}/stat", shell.child.id()))?;
        has(&stat, &["(quickshell)"])?;
        let field: Vec<&str> = stat.split_whitespace().collect();
        Ok(field[13].parse::<f64>()? + field[14].parse::<f64>()?)
    };
    let per_second: f64 = run("getconf").args(["CLK_TCK"]).ok()?.trim().parse()?;
    let (start, before) = (Instant::now(), used()?);
    sleep(Duration::from_secs(10));
    let share = (used()? - before) / per_second / start.elapsed().as_secs_f64();
    assert!(share < 0.01, "{share:.4} of a core");
    Ok(())
}

/// The tile's shipped settings with a short wait before it hides, and its label for a key.
fn tile_words() -> (String, impl Fn(&str, &str) -> String) {
    let shipped = setting(&["desktop", "dock", "model_provision"]);
    let mut words = serde_json::to_value(shipped).unwrap();
    words["linger_ms"] = json!(600);
    (words.to_string(), |key, percent| {
        shipped[key].as_str().unwrap().replace("{pct}", percent)
    })
}

fn tile_run() -> Check {
    need("quickshell")?;
    let (dir, (words, label)) = (tempfile::tempdir()?, tile_words());
    let (progress, done) = (dir.path().join("progress"), dir.path().join("done"));
    let tile = Shell::start(dir, TILE, &words, "")?;
    tile.shows(false, None)?;
    for (body, percent) in [("1/4\na", "25"), ("2/4\nb", "50"), ("4/4\nd", "100")] {
        put(&progress, body);
        tile.shows(true, Some(&label("label_progress", percent)))?;
    }
    put(&progress, "Complete");
    put(&done, "");
    tile.shows(true, Some(&label("label_complete", "")))?;
    tile.shows(false, None)?;
    sleep(Duration::from_millis(500));
    assert!(!tile.seen().last().unwrap().0, "came back by itself");
    fs::remove_file(&done)?;
    put(&progress, "1/2\na");
    tile.shows(true, Some(&label("label_progress", "50")))?;
    put(&progress, "Incomplete: a");
    tile.shows(true, Some(&label("label_failed", "")))
}

fn tile_stale() -> Check {
    need("quickshell")?;
    let (dir, (words, label)) = (tempfile::tempdir()?, tile_words());
    put(&dir.path().join("progress"), "Complete");
    put(&dir.path().join("done"), "");
    let tile = Shell::start(dir, TILE, &words, "")?;
    tile.shows(false, Some(&label("label_complete", "")))?;
    sleep(Duration::from_secs(1));
    let seen = tile.seen();
    assert!(seen.iter().all(|(visible, _)| !visible), "{seen:?}");
    Ok(())
}
