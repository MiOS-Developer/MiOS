// AI-hint: The dock's real shell without a screen, and a stand-in web service for it: the rows of the dock table that need Quickshell.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs, src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/dock_shell.qml
use super::{find, need, Res, FIXTURES, QML};
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

// ---- A stand-in web service ----------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Asked {
    /// "GET /path"
    pub what: String,
    signed: String,
    body: String,
}
pub struct Reply(pub u16, pub String, pub Vec<u8>);
pub fn reply(status: u16, value: Value) -> Reply {
    Reply(
        status,
        "Content-Type: application/json".into(),
        value.to_string().into(),
    )
}
/// Answers requests on a free local port until it is dropped.
pub struct Service {
    pub port: u16,
    stop: Arc<AtomicBool>,
}
impl Service {
    pub fn start(answer: impl Fn(&Asked) -> Reply + Send + Sync + 'static) -> Service {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let service = Service {
            port: listener.local_addr().unwrap().port(),
            stop: Arc::default(),
        };
        let (stop, answer) = (service.stop.clone(), Arc::new(answer));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let answer = answer.clone();
                thread::spawn(move || Self::serve(stream, &*answer).ok());
            }
        });
        service
    }
    fn serve(mut stream: TcpStream, answer: &dyn Fn(&Asked) -> Reply) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut from = BufReader::new(stream.try_clone()?);
        let (mut asked, mut line, mut length) = (Asked::default(), String::new(), 0);
        from.read_line(&mut line)?;
        asked.what = line.rsplit_once(' ').unwrap_or_default().0.into();
        while line.trim() != "" {
            line.clear();
            from.read_line(&mut line)?;
            match line.trim().split_once(": ") {
                Some((k, v)) if k.eq_ignore_ascii_case("content-length") => {
                    length = v.parse().unwrap_or(0)
                }
                Some((k, v)) if k.eq_ignore_ascii_case("authorization") => asked.signed = v.into(),
                _ => {}
            }
        }
        from.take(length).read_to_string(&mut asked.body)?;
        let Reply(status, header, body) = answer(&asked);
        let length = body.len();
        write!(stream, "HTTP/1.1 {status} X\r\n{header}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")?;
        stream.write_all(&body)
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        TcpStream::connect(("127.0.0.1", self.port)).ok();
    }
}

// ---- One machine's dock: the real shell without a screen -----------------------------------------------------------

struct Shell {
    dir: tempfile::TempDir,
    env: Vec<(&'static str, String)>,
    child: Option<Child>,
}
impl Shell {
    /// A private copy of the shell with this fixture as its main file; not started yet.
    fn new(fixture: &str) -> Res<Shell> {
        need("quickshell")?;
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        run("cp")
            .args(["-r", &repo().join(QML).display().to_string(), &at("qs")])
            .ok()?;
        fs::copy(repo().join(FIXTURES).join(fixture), at("qs/shell.qml"))?;
        fs::create_dir(at("run"))?;
        fs::set_permissions(at("run"), fs::Permissions::from_mode(0o700))?;
        let env = vec![
            ("HOME", at("")),
            ("XDG_RUNTIME_DIR", at("run")),
            ("XDG_CONFIG_HOME", at("config")),
            ("QT_QPA_PLATFORM", "offscreen".into()),
            ("QT_QUICK_BACKEND", "software".into()),
            ("MIOS_DOCK_PREFS_JSON", at("prefs.json")),
            ("MIOS_LAMP_LAUNCH_JSON", at("launch.json")),
            ("MIOS_DOCK_ICONS_JSON", at("places.json")),
            ("MIOS_DOCK_FIXTURE_JSON", at("windows.json")),
            ("MIOS_AGENT_APPS_CATALOG", at("sidecar.json")),
            ("MIOS_DOCK_INVENTORY", "/nonexistent".into()),
            ("MIOS_DOCK_ICON_ASSETS", "/nonexistent".into()),
            ("MIOS_DOCK_BACKEND", "/usr/bin/false".into()),
            ("MIOS_TOML_GET", "/usr/bin/false".into()),
        ];
        let child = None;
        Ok(Shell { dir, env, child })
    }
    /// With these preferences and minimized windows (and 0x9999, a normal one), started and answering.
    fn started(prefs: &str, minimized: &[&str]) -> Res<Shell> {
        let mut shell = Shell::new("dock_shell.qml")?;
        shell.save("prefs.json", prefs);
        let client = |a: &&str| {
            let place = ["special:minimized", "1"][usize::from(*a == "0x9999")];
            json!({"address": a, "class": "test", "workspace": {"name": place}})
        };
        let clients: Vec<_> = minimized.iter().chain(&["0x9999"]).map(client).collect();
        shell.save("windows.json", &json!({ "clients": clients }).to_string());
        shell.start()?;
        Ok(shell)
    }
    /// With this service and these [desktop.dock] settings, started and answering.
    fn online(port: u16, dock: Value, prefs: &str) -> Res<Shell> {
        let mut shell = Shell::new("dock_shell.qml")?;
        shell.save("prefs.json", prefs);
        shell.save("dock.json", &dock.to_string());
        let answer = format!(
            "#!/bin/sh\n[ \"$2\" = desktop.dock ] && cat {}\n",
            shell.path("dock.json").display()
        );
        let get = stand_in(shell.dir.path(), "toml-get", &answer);
        shell.set("MIOS_TOML_GET", get.display());
        shell.set("MIOS_PORTS_AGENT_PIPE", port);
        shell.start()?;
        Ok(shell)
    }
    fn set(&mut self, name: &'static str, value: impl ToString) {
        self.env.retain(|(n, _)| *n != name);
        self.env.push((name, value.to_string()));
    }
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }
    /// An empty text writes nothing.
    fn save(&self, name: &str, content: &str) {
        if !content.is_empty() {
            write(&self.path(name), content);
        }
    }
    fn json(&self, name: &str) -> Res<Value> {
        Ok(serde_json::from_str(&fs::read_to_string(self.path(name))?)?)
    }
    fn start(&mut self) -> Check {
        let log = fs::File::create(self.path("log"))?;
        let mut command = Command::new("quickshell");
        command
            .args(["--no-color", "--path"])
            .arg(self.path("qs/shell.qml"))
            .env_clear()
            .envs(self.env.iter().cloned());
        command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
        self.child = Some(
            command
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()?,
        );
        self.wait("the dock answers", |s| s["write_count"].as_u64() >= Some(1))?;
        Ok(())
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().ok();
            child.wait().ok();
        }
    }
    fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }
    fn call(&self, args: &[&str]) -> Res<String> {
        let mut ipc = run("quickshell")
            .args(["ipc", "--path"])
            .args([self.path("qs/shell.qml")])
            .args(["call"])
            .args(args)
            .limit(20);
        for (name, value) in &self.env {
            ipc = ipc.env(name, value);
        }
        Ok(ipc.ok()?.trim().into())
    }
    /// The JSON a call answers with; an empty answer is an error in the shell's log.
    fn answer(&self, args: &[&str]) -> Res<Value> {
        let said = self.call(args)?;
        serde_json::from_str(&said)
            .map_err(|e| format!("{args:?}: {e}\n{said}\n{}", self.log()).into())
    }
    fn dock(&self, args: &[&str]) -> Res<String> {
        self.call(&[&["docklamp"], args].concat())
    }
    fn state(&self) -> Res<Value> {
        self.answer(&["docklamp", "state"])
    }
    fn ask(&self, function: &str) -> Res<Value> {
        self.answer(&["fixture", function])
    }
    fn wait(&self, what: &str, done: impl Fn(&Value) -> bool) -> Res<Value> {
        self.wait_for(what, || self.state(), done)
    }
    fn wait_for(
        &self,
        what: &str,
        get: impl Fn() -> Res<Value>,
        done: impl Fn(&Value) -> bool,
    ) -> Res<Value> {
        let (end, mut last) = (Instant::now() + Duration::from_secs(30), String::new());
        while Instant::now() < end {
            match get() {
                Ok(value) if done(&value) => return Ok(value),
                Ok(value) => last = value.to_string(),
                Err(e) => last = e.to_string(),
            }
            thread::sleep(Duration::from_millis(50));
        }
        Err(format!("never: {what}\n{last}\n{}", self.log()).into())
    }
    fn shows_pins(&self, pins: Value, what: &str) -> Res<Value> {
        self.wait(what, |s| {
            s["custom_pinned"] == pins && s["pins_sync"]["unsent"] == false
        })
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn many_questions() -> Check {
    let shell = Shell::started("", &[])?;
    let status = format!("/proc/{}/status", shell.child.as_ref().unwrap().id());
    let memory = || {
        let seen = find(r"VmRSS:\s*(\d+)", &fs::read_to_string(&status).unwrap());
        seen[0].parse::<i64>().unwrap()
    };
    let before = memory();
    let good = |s: Value| s["version"] == 1 && s["outputs"].is_object();
    thread::scope(|scope| {
        let ask = || (0..10).all(|_| shell.state().is_ok_and(good));
        let asking: Vec<_> = (0..5).map(|_| scope.spawn(ask)).collect();
        let answered = asking.into_iter().all(|a| a.join().unwrap());
        assert!(answered, "an answer was missing");
    });
    let grown = memory() - before;
    assert!(grown < 100 * 1024, "{before} kB grew by {grown} kB");
    Ok(())
}

/// (call, the list it changes, that list afterwards)
#[rustfmt::skip]
const PINNING: &[(&str, &str, &str)] = &[
    (r#"["pin", "terminal"]"#, "custom_pinned", "terminal"),
    (r#"["pin", "terminal.desktop"]"#, "custom_pinned", "terminal"),
    (r#"["pin", "editor"]"#, "custom_pinned", "terminal editor"),
    (r#"["pin", "browser"]"#, "custom_pinned", "terminal editor browser"),
    (r#"["movePin", "terminal", 1000]"#, "custom_pinned", "editor browser terminal"),
    (r#"["movePin", "terminal", -1000]"#, "custom_pinned", "terminal editor browser"),
    (r#"["movePin", "terminal", 0]"#, "custom_pinned", "terminal editor browser"),
    (r#"["movePin", "unknown", 1]"#, "custom_pinned", "terminal editor browser"),
    (r#"["pin", ""]"#, "custom_pinned", "terminal editor browser"),
    (r#"["togglePin", ""]"#, "custom_pinned", "terminal editor browser"),
    (r#"["star", "calc"]"#, "starred_apps", "calc"),
    (r#"["star", "calc.desktop"]"#, "starred_apps", "calc"),
    (r#"["star", "music"]"#, "starred_apps", "calc music"),
    (r#"["moveStar", "music", -1]"#, "starred_apps", "music calc"),
];
pub fn pins_and_stars() -> Check {
    let shell = Shell::started("", &["0x1"])?;
    let many = |calls: Vec<Value>| -> Res<Vec<String>> {
        let answers = shell.answer(&["fixture", "many", &json!({ "all": calls }).to_string()])?;
        Ok(serde_json::from_value(answers)?)
    };
    let calls = PINNING.iter().map(|p| serde_json::from_str(p.0).unwrap());
    let states = many(calls.collect())?;
    for ((call, list, expected), state) in PINNING.iter().zip(states) {
        let state: Value = serde_json::from_str(&state)?;
        let expected: Vec<_> = expected.split(' ').collect();
        assert_eq!(state[*list], json!(expected), "{call}");
    }
    let bad = "0x|not_hex|0xGHIJK|0x12; rm -rf /|   |0x 1234|null|undefined".split('|');
    let calls = bad.flat_map(|b| [json!(["minimize", b]), json!(["restore", b, "icon"])]);
    for answer in many(calls.collect())? {
        assert_eq!(answer, "error: invalid address");
    }
    shell.dock(&["restore", "", "icon"])?;
    let state = shell.state()?;
    assert_eq!(state["restoring_windows"], json!({}));
    let listed = state["minimized_windows"].as_array().unwrap().len();
    assert_eq!(listed, 1, "a normal or invalid window is listed: {state}");
    let said = shell.dock(&["restore", "0x1", "icon"])?;
    has(&said, &["\"address:0x1\"", "source = \"icon\""])?;
    assert!(shell.state()?["restoring_windows"]["0x1"].is_object());
    Ok(())
}

pub fn broken_prefs() -> Check {
    let shell = Shell::started(
        r#"{"version": 1, "pinned": ["app-a", "app-b", "app-a.desktop"], "starred": ["app-s1"]}"#,
        &[],
    )?;
    let state = shell.state()?;
    assert_eq!(
        (&state["custom_pinned"], &state["starred_apps"]),
        (&json!(["app-a", "app-b"]), &json!(["app-s1"]))
    );
    shell.save("prefs.json", "{pinned: [incomplete unclosed json...");
    shell.dock(&["togglePin", "app-c"])?;
    shell.wait("the file is written again", |s| s["prefs_write_count"] == 1)?;
    let saved = shell.json("prefs.json")?;
    assert_eq!(
        (&saved["version"], &saved["pinned"]),
        (&json!(1), &json!(["app-a", "app-b", "app-c"]))
    );

    let shell = Shell::started(
        r#"{"version": 1, "pinned": 12345, "starred": true, "extra": {"nested": "value"}}"#,
        &[],
    )?;
    let state = shell.state()?;
    assert_eq!(
        (&state["custom_pinned"], &state["starred_apps"]),
        (&Value::Null, &json!([]))
    );
    Ok(())
}

pub fn pending_launches() -> Check {
    let shell = Shell::started("", &[])?;
    let launch = |app: &str| -> Res<Value> {
        shell.dock(&["launch", app, "HDMI-A-1"])?;
        // No waiting: the file is written before the call returns.
        let saved = shell.json("launch.json")?["pending"].clone();
        assert_eq!(shell.state()?["pending"], saved);
        Ok(saved
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["app_id"].clone())
            .collect())
    };
    assert_eq!(launch("test-app1")?, json!(["test-app1"]));
    shell.call(&["fixture", "agePending", "10001"])?;
    assert_eq!(
        launch("test-app2")?,
        json!(["test-app2"]),
        "an old launch is forgotten"
    );
    shell.call(&["fixture", "agePending", "5000"])?;
    assert_eq!(launch("test-app3")?, json!(["test-app2", "test-app3"]));
    Ok(())
}

pub fn publish_rate() -> Check {
    let shell = Shell::started("", &[])?;
    let count = |on: &str| -> Res<[f64; 3]> {
        let seen: Value = shell.answer(&["fixture", "setChurn", on])?;
        Ok(["ms", "n", "writes"].map(|k| seen[k].as_f64().unwrap()))
    };
    let before = count("true")?;
    shell.wait("enough moves", |s| {
        s["write_count"].as_f64().unwrap() > before[2] + 20.0
    })?;
    let after = count("false")?;
    let [seconds, moves, writes] = [
        (after[0] - before[0]) / 1000.0,
        after[1],
        after[2] - before[2],
    ];
    assert!(
        moves > 2.0 * writes,
        "{moves} moves, {writes} writes: too few to tell"
    );
    assert!(
        writes <= 30.0 * seconds + 1.0,
        "{writes} writes in {seconds} s"
    );
    // The last move is written too: the icon's distance from the output's edge moved with it.
    let x = |v: &Value| v["outputs"]["HDMI-A-1"].clone();
    shell.wait_for(
        "the last place is on disk",
        || shell.json("places.json"),
        |v| shell.state().is_ok_and(|s| x(v) == x(&s)),
    )?;
    Ok(())
}

pub fn restoring() -> Check {
    let shell = Shell::started("", &["0x55aa", "0x1111", "0x2222"])?;
    shell.wait("the windows are read", |s| {
        s["minimized_windows"]
            .as_array()
            .is_some_and(|w| w.len() == 3)
    })?;
    let restore = |address: &str, spellings: &str| -> Check {
        let said = shell.answer(&["fixture", "restore", address, spellings])?;
        for said in said.as_array().unwrap() {
            has(said.as_str().unwrap(), &[&format!("\"address:{address}\"")])?;
        }
        Ok(())
    };
    restore("0x55aa", "0x55aa,0x55aa,0x55AA,55aa")?;
    restore("0x1111", "0x1111")?;
    thread::sleep(Duration::from_millis(300));
    restore("0x2222", "0x2222")?;
    shell.wait("all are gone", |s| s["minimized_windows"] == json!([]))?;
    let log = shell.ask("timeline")?;
    let log = log.as_array().unwrap();
    let listed = |entry: &Value, address: &str| {
        entry["windows"]
            .as_array()
            .map_or(0, |w| w.iter().filter(|a| *a == address).count())
    };
    let mut gone = Vec::new();
    for address in ["0x55aa", "0x1111", "0x2222"] {
        assert!(
            log.iter().all(|e| listed(e, address) <= 1),
            "{address} is listed twice: {log:?}"
        );
        let start = log.iter().position(|e| e["restored"] == address).unwrap();
        let end = log[start..]
            .iter()
            .find(|e| e["windows"].is_array() && listed(e, address) == 0)
            .unwrap();
        let kept = end["ms"].as_u64().unwrap() - log[start]["ms"].as_u64().unwrap();
        assert!((800..5000).contains(&kept), "{address} stayed {kept} ms");
        gone.push(end["ms"].as_u64().unwrap());
    }
    assert!(gone[1] < gone[2], "each window has its own time");
    Ok(())
}

// ---- One list of pins for every machine ----------------------------------------------------------------------------

/// The login database's side: one list and its version.
#[derive(Default)]
struct Pins {
    revision: u64,
    pins: Value,
    down: bool,
    gets: u32,
    puts: u32,
}
type Shared = Arc<Mutex<Pins>>;
fn pins_service(revision: u64, pins: Value) -> (Shared, Service) {
    let shared = Shared::new(Mutex::new(Pins {
        revision,
        pins,
        ..Pins::default()
    }));
    let store = shared.clone();
    let service = Service::start(move |asked| {
        let mut s = store.lock().unwrap();
        let known = asked.what.ends_with(" /portal/dock-pins");
        let mut status = if s.down {
            503
        } else if known {
            200
        } else {
            404
        };
        if known && asked.what.starts_with("GET") {
            s.gets += 1;
        } else if status == 200 {
            s.puts += 1;
            let sent: Value = serde_json::from_str(&asked.body).unwrap();
            if sent["revision"] == s.revision {
                (s.revision, s.pins) = (s.revision + 1, sent["pins"].clone());
            } else {
                status = 409;
            }
        }
        reply(status, json!({"revision": s.revision, "pins": s.pins}))
    });
    (shared, service)
}
fn pins_dock(service: &Service, prefs: Value) -> Res<Shell> {
    let prefs = if prefs.is_null() {
        String::new()
    } else {
        prefs.to_string()
    };
    Shell::online(service.port, json!({"pins_sync_ms": 1000}), &prefs)
}

pub fn pins_shared() -> Check {
    let (_, service) = pins_service(0, Value::Null);
    let a = pins_dock(
        &service,
        json!({"pinned": ["z", "a", "m"], "starred": ["s"]}),
    )?;
    a.shows_pins(json!(["z", "a", "m"]), "the first list is shared")?;
    let b = pins_dock(&service, Value::Null)?;
    b.shows_pins(json!(["z", "a", "m"]), "a machine without a list takes it")?;
    b.dock(&["movePin", "m", "-1"])?;
    a.shows_pins(json!(["z", "m", "a"]), "a move on the other machine")?;
    a.dock(&["unpin", "z"])?;
    b.shows_pins(json!(["m", "a"]), "an unpin on the first")?;
    assert_eq!(a.state()?["starred_apps"], json!(["s"]));
    assert_eq!(
        b.state()?["starred_apps"],
        json!([]),
        "favourites stay on their machine"
    );
    Ok(())
}
pub fn pins_first_time() -> Check {
    let (shared, service) = pins_service(4, json!(["shared"]));
    let a = pins_dock(&service, json!({"pinned": ["mine"]}))?;
    assert_eq!(
        a.shows_pins(json!(["shared"]), "the shared list")?["pins_sync"]["before"],
        json!(["mine"])
    );
    assert_eq!(shared.lock().unwrap().puts, 0);
    let saved = a.wait_for(
        "the old list is kept",
        || a.json("prefs.json"),
        |p| p["before_sync"] == json!(["mine"]),
    )?;
    assert_eq!(saved["pinned"], json!(["shared"]));
    Ok(())
}
pub fn pins_offline() -> Check {
    let (shared, service) = pins_service(0, Value::Null);
    let mut a = pins_dock(&service, json!({"pinned": ["a"]}))?;
    a.shows_pins(json!(["a"]), "shared")?;
    shared.lock().unwrap().down = true;
    a.dock(&["pin", "b"])?;
    let both = json!(["a", "b"]);
    a.wait("the dock keeps working", |s| {
        s["custom_pinned"] == both && s["pins_sync"]["status"] == 503
    })?;
    a.wait_for(
        "the edit is on disk",
        || a.json("prefs.json"),
        |p| p["pinned"] == both,
    )?;
    a.stop();
    a.start()?;
    a.wait("the edit is still there", |s| {
        s["custom_pinned"] == both && s["pins_sync"]["unsent"] == true
    })?;
    shared.lock().unwrap().down = false;
    a.shows_pins(both.clone(), "sent")?;
    assert_eq!(shared.lock().unwrap().pins, both);
    Ok(())
}
pub fn pins_conflict() -> Check {
    let (shared, service) = pins_service(0, Value::Null);
    let a = pins_dock(&service, json!({"pinned": ["a"]}))?;
    a.shows_pins(json!(["a"]), "shared")?;
    shared.lock().unwrap().down = true;
    a.dock(&["pin", "stale"])?;
    a.wait("offline", |s| s["pins_sync"]["status"] == 503)?;
    *shared.lock().unwrap() = Pins {
        revision: 2,
        pins: json!(["newer"]),
        ..Pins::default()
    };
    a.shows_pins(json!(["newer"]), "the newer list is shown")?;
    assert_eq!(shared.lock().unwrap().pins, json!(["newer"]));
    Ok(())
}
pub fn pins_empty() -> Check {
    let (shared, service) = pins_service(0, Value::Null);
    let a = pins_dock(&service, json!({"pinned": [], "starred": ["s"]}))?;
    a.wait("asked", |s| {
        s["pins_sync"]["revision"] == 0 && s["pins_sync"]["unsent"] == false
    })?;
    let gets = shared.lock().unwrap().gets;
    a.wait("asked twice more", |_| {
        shared.lock().unwrap().gets >= gets + 2
    })?;
    assert_eq!(shared.lock().unwrap().puts, 0);
    Ok(())
}
pub fn pins_off() -> Check {
    let (shared, service) = pins_service(1, json!(["shared"]));
    let dock = |every| {
        Shell::online(
            service.port,
            json!({"pins_sync_ms": every}),
            r#"{"pinned": ["mine"]}"#,
        )
    };
    let off = dock(0)?;
    // By the time a second dock has asked twice, the first would have asked as well.
    let on = dock(1000)?;
    on.shows_pins(json!(["shared"]), "the switched-on dock")?;
    drop(on);
    shared.lock().unwrap().gets = 0;
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(shared.lock().unwrap().gets, 0);
    assert_eq!(off.state()?["custom_pinned"], json!(["mine"]));
    Ok(())
}

// ---- Services, folders, keys and sign-in ---------------------------------------------------------------------------

pub fn catalog() -> Check {
    let online = json!({"id": "mios-svc-code-server", "service": "code-server", "name": "MiOS Code", "icon": "text-editor-symbolic", "state": "online",
        "local_port": 8900, "href": "https://code-server.tail-test.ts.net/"});
    let now = Arc::new(Mutex::new((200, online.clone())));
    let answers = now.clone();
    let service = Service::start(move |asked| match asked.what.as_str() {
        "GET /portal/dock-catalog" => {
            let (status, row) = answers.lock().unwrap().clone();
            reply(status, json!({"services": [row]}))
        }
        _ => reply(
            200,
            json!({"revision": 1, "pins": ["mios-svc-code-server"]}),
        ),
    });
    let shell = Shell::online(service.port, json!({}), "")?;
    let seen = |ready: bool, state: &str| {
        let rows = if ready {
            json!([{"id": "mios-svc-code-server", "state": state}])
        } else {
            json!([])
        };
        shell.wait_for(
            state,
            || shell.ask("catalog"),
            |s| s["ipc"] == json!({"ready": ready, "rows": rows}),
        )
    };
    let first = seen(true, "online")?;
    assert_eq!(
        (&first["valid"], &first["spoof"]),
        (&json!(true), &json!(false)),
        "a service only opens its own address"
    );
    let ids: Vec<_> = first["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["local.desktop", "mios-svc-code-server.desktop"],
        "the cluster's entry replaces the local one"
    );
    let mut offline = online.clone();
    (offline["state"], offline["href"]) = (json!("offline"), json!(""));
    for (state, status, row) in [
        ("online", 200, &online),
        ("offline", 200, &offline),
        ("unknown", 503, &offline),
    ] {
        *now.lock().unwrap() = (status, row.clone());
        let s = seen(true, state)?;
        assert_eq!(
            (&s["entries"][1]["meshState"], &s["rows"][0]["state"]),
            (&json!(state), &json!(state))
        );
        assert_eq!(s["rows"][0]["id"], "mios-svc-code-server");
    }
    *now.lock().unwrap() = (403, online);
    let s = seen(false, "refused")?;
    assert!(
        s["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["meshService"].is_null()),
        "{s}"
    );
    Ok(())
}

pub fn folders() -> Check {
    let mut dock = serde_json::to_value(setting(&["desktop", "dock"]))?;
    dock["pins_sync_ms"] = json!(0);
    let shell = Shell::online(9, dock, "")?;
    let wait = |what: &str, done: &dyn Fn(&Value) -> bool| {
        shell.wait_for(what, || shell.ask("folders"), done)
    };
    let ids = |v: &Value| -> Vec<String> {
        v["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i.as_str().unwrap().into())
            .collect()
    };
    let listed = |v: &Value, id: &str| ids(v).iter().any(|i| i == id);
    wait("the settings are read", &|v| v["loaded"] == true)?;
    shell.call(&["fixture", "inventory"])?;
    let network = "mios-folder-network";
    let all = wait("folders", &|v| listed(v, network))?;
    assert!(
        ids(&all)[0].starts_with("mios-folder-"),
        "folders come first: {all}"
    );
    for id in [
        "mios-terminal.desktop",
        "mios-folder-system",
        "mios-folder-mesh-services",
        "org.gnome.Nautilus.desktop",
        "mios-agent-apps-helper.desktop",
    ] {
        assert!(listed(&all, id), "{id} is missing: {all}");
    }
    assert!(
        !listed(&all, "mios-portal.desktop"),
        "an app in a folder is not beside it"
    );
    assert_eq!(all["search"], json!(["mios-terminal.desktop"]));
    assert_eq!(
        all["all"],
        json!(["mios-svc-code-server.desktop"]),
        "a search finds a service once"
    );
    let act = |id: &str| shell.call(&["fixture", "activate", id]);
    act(network)?;
    let open = wait("the folder opens", &|v| v["folder"] == "network")?;
    assert_eq!(
        (ids(&open), &open["launched"]),
        (
            vec!["mios-folder-back".into(), "mios-portal.desktop".into()],
            &json!("")
        )
    );
    act("mios-portal.desktop")?;
    wait("the app starts", &|v| {
        v["launched"] == "mios-portal.desktop"
    })?;
    shell.call(&["fixture", "back"])?;
    wait("back to all apps", &|v| {
        v["folder"] == "" && listed(v, network)
    })?;
    act(network)?;
    wait("open again", &|v| v["folder"] == "network")?;
    shell.call(&["fixture", "remove", "mios-portal.desktop"])?;
    wait("an emptied folder closes and goes", &|v| {
        v["folder"] == "" && !listed(v, network)
    })?;

    let app = |id: &str, present: bool, aliases: Value| {
        json!({"id": id, "desktop_id": format!("mios-agent-apps.{id}.desktop"), "title": id, "icon": "applications-internet",
        "payload_present": present, "launch_admitted": false, "reason": "Preview only", "native_aliases": aliases})
    };
    let digest = |c: &str| format!("sha256:{}", c.repeat(64));
    let receipt = json!({"schema_version": 1, "image_id": digest("a"), "image_digest": digest("b"),
        "apps": [app("helper", true, json!(["mios-agent-apps-helper.desktop"])), app("bot", true, json!([])), app("missing", false, json!([]))]});
    shell.call(&["fixture", "sidecar", &receipt.to_string()])?;
    let s = wait("the container apps", &|v| {
        listed(v, "mios-agent-apps.bot.desktop")
    })?;
    assert!(
        listed(&s, "mios-agent-apps-helper.desktop")
            && !listed(&s, "mios-agent-apps.helper.desktop"),
        "the installed app wins: {s}"
    );
    assert!(!listed(&s, "mios-agent-apps.missing.desktop"));
    act("mios-agent-apps.bot.desktop")?;
    assert_eq!(
        shell.ask("folders")?["launched"],
        "mios-portal.desktop",
        "an app that is not admitted does not start"
    );
    Ok(())
}

pub fn keys_and_login() -> Check {
    let service = Service::start(|asked| match (asked.what.as_str(), asked.signed.as_str()) {
        ("POST /portal/login", _) if asked.body == "password=pw-dock-keys" => {
            reply(200, json!({"token": "tok-dock-keys"}))
        }
        ("POST /portal/login", _) => reply(401, json!({"error": "Invalid portal credentials"})),
        ("GET /portal/stats", "Bearer tok-dock-keys") => reply(
            200,
            json!({"services": [{"name": "mios-agent-pipe", "state": "active"}]}),
        ),
        ("GET /portal/swarm", "Bearer tok-dock-keys") => reply(200, json!({"nodes": []})),
        _ => reply(401, json!({"error": "unauthorized"})),
    });
    let shell = Shell::new("dock_keys.qml")?;
    let prompt = shell.path("qs/SecretPrompt.qml");
    // The sign-in prompt is a layer surface, which only a Wayland compositor can show.
    let layer =
        regex::Regex::new(r"(?m)^    (WlrLayershell\.|exclusionMode|anchors \{ top).*\n").unwrap();
    let plain = layer
        .replace_all(&fs::read_to_string(&prompt)?, "")
        .replacen("PanelWindow {", "FloatingWindow {", 1);
    fs::write(&prompt, plain)?;
    let mut quickshell = run("quickshell")
        .args(["--no-color", "--path"])
        .args([shell.path("qs/shell.qml")])
        .limit(60);
    for (name, value) in &shell.env {
        quickshell = quickshell.env(name, value);
    }
    let done = quickshell
        .env("MIOS_PORTS_AGENT_PIPE", service.port.to_string())
        .done()?;
    let out = done.out + &done.err;
    let said = |line: &str| {
        if out.contains(line) {
            Ok(())
        } else {
            Err(format!("not seen: {line}\n{out}"))
        }
    };
    for line in [
        "Tab section=4 chip=0 pane=apps closes=0",
        "Return section=4 chip=1 pane=services closes=0",
        "Space section=4 chip=0 pane=apps closes=0",
        "Escape section=4 chip=0 pane=apps closes=1",
        "Down section=3 chip=-1 pane=apps closes=1",
        "Tab again section=0 chip=-1",
        "Backtab section=3 chip=-1",
        "same portal=true rows=0+0",
        "wrong password: signed in=false rows=0+0",
        "right password: signed in=true rows=1+1",
        "asked again=false,true,false",
        "capsule 160x70 corner clear=true top filled=true side filled=true",
    ] {
        said(line)?;
    }
    let grep = run("grep")
        .args(["-rlE", "--exclude-dir=qs", "pw-dock-keys|tok-dock-keys"])
        .args([shell.dir.path()])
        .done()?;
    assert_eq!(
        (grep.code, grep.out.as_str()),
        (1, ""),
        "the password or token is on disk"
    );
    Ok(())
}
