// AI-hint: Tests of the browser, 3D and window tools agents drive, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-window, usr/libexec/mios/mios-hermes-browser, src/mios-rs/mios-runtime/src/port/mios_sync_toml.rs, tools/native/mios-gen/src/agent_interaction.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::Path,
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// A sleeping program whose window a case closes.
struct App(Child);
impl App {
    fn new() -> App {
        App(Command::new("sleep").arg("60").spawn().unwrap())
    }
    fn window(&self, title: &str, class: &str) -> Value {
        json!({"title": title, "class": class, "pid": self.0.id()})
    }
    fn killed(&mut self) -> bool {
        self.0.wait().unwrap().signal() == Some(9)
    }
    fn alive(&mut self) -> bool {
        thread::sleep(Duration::from_millis(300));
        self.0.try_wait().unwrap().is_none()
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// `mios-window close` where only the stand-ins in `bin` can answer: no executor, no desktop, no Windows helper.
fn close(bin: &Path, words: &str) -> Run {
    for name in ["curl", "hyprctl", "mios-pc-control", "flatpak", "id"] {
        if !bin.join(name).exists() {
            stand_in(bin, name, "#!/bin/sh\nexit 1\n");
        }
    }
    run("bash")
        .args(["usr/libexec/mios/mios-window", "close"])
        .args(words.split(' '))
        .path_first(bin)
}
fn hyprland(bin: &Path, windows: &[Value]) {
    let answer = format!("#!/bin/sh\ncat <<'EOF'\n{}\nEOF\n", json!(windows));
    stand_in(bin, "hyprctl", &answer);
}

/// `mios-hermes-browser VERB` on a host with these capabilities: its exit code and errors, and what it started.
fn browser(verb: &str, capabilities: &[&str]) -> (Done, Option<String>) {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    fs::create_dir(at("blade.d")).unwrap();
    for capability in capabilities {
        write(&at("blade.d").join(capability), "");
    }
    let bus = "#!/bin/sh\nshift\nprintf '%s\\n' \"$@\" >\"$RECORD\"\n";
    stand_in(&at("bin"), "dbus-run-session", bus);
    let done = run("bash")
        .args(["usr/libexec/mios/mios-hermes-browser", verb])
        .path_first(&at("bin"))
        .env("RECORD", at("argv"))
        .env("BLADE_D", at("blade.d"))
        .env("XDG_RUNTIME_DIR", "/fixture/run")
        .env("HERMES_BROWSER_PROFILE_DIR", at("profile"))
        .env("HERMES_BROWSER_LOG", at("launch.log"))
        .env("HERMES_BROWSER_HEADLESS", "1")
        .env("HERMES_BROWSER_APP_ID", "com.example.Browser")
        .env("HERMES_BROWSER_CDP_PORT", "9333")
        .done()
        .unwrap();
    let argv = fs::read_to_string(at("argv")).ok();
    let argv = argv.map(|a| a.replace(at("profile").to_str().unwrap(), "/fixture/profile"));
    (done, argv)
}

/// A folder with a `ps` of three processes and a `bash` that leaves `profile` behind when anything runs it.
fn processes() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let ps = "#!/bin/sh
[ -z \"$PS_FAILS\" ] || { echo \"$PS_FAILS\" >&2; exit 7; }
[ -z \"$PS_HANGS\" ] || exec sleep 60
[ -z \"$PS_TAKES\" ] || sleep \"$PS_TAKES\"
a='10 fixture 300 2 Worker /fixture/Worker'
b='20 fixture 100 8 worker /fixture/worker'
c='30 fixture 200 4 Other /fixture/Other'
case \"$*\" in
*--sort=-rss*) printf '%s\\n' \"$a\" \"$c\" \"$b\" ;;
*--sort=-pcpu*) printf '%s\\n' \"$b\" \"$c\" \"$a\" ;;
*--sort=-pid*) printf '%s\\n' \"$c\" \"$b\" \"$a\" ;;
esac
";
    let leave_mark = format!("echo ran >{}/profile\n", dir.path().display());
    stand_in(dir.path(), "ps", ps);
    stand_in(dir.path(), "bash", &format!("#!/bin/sh\n{leave_mark}"));
    write(&dir.path().join("startup"), &leave_mark);
    dir
}
/// The real bash runs the launcher; -p keeps it from reading BASH_ENV itself.
fn list(dir: &Path, filter: &str, sort: &str, limit: &str) -> Run {
    run("/bin/bash")
        .args(["-p", "tools/lib/miosd.sh", "mios-sysview", "proc"])
        .args([
            format!("--filter={filter}"),
            format!("--sort={sort}"),
            format!("--limit={limit}"),
        ])
        .path_first(dir)
        .env("BASH_ENV", dir.join("startup"))
}
fn pids(listing: &str) -> Vec<&str> {
    listing
        .lines()
        .filter_map(|line| line.split(' ').next())
        .collect()
}
/// Passes a filter on to the real grep unless it holds `word`: then it runs `script`.
fn grep_stand_in(dir: &Path, word: &str, script: &str) {
    let grep = format!(
        "#!/bin/sh\ncase \"$*\" in *{word}*) echo \"$*\" >\"{}/filter\"; {script};; esac\nPATH=${{PATH#*:}} exec grep \"$@\"\n",
        dir.display()
    );
    stand_in(dir, "grep", &grep);
}

fn project(home: Option<&Path>, check: bool) -> Run {
    let mut args = vec!["render-agent-interaction".into(), "--root".into()];
    args.push(repo().as_os_str().to_owned());
    if let Some(home) = home {
        args.extend(["--home".into(), home.into()]);
    }
    args.extend(check.then(|| "--check".into()));
    native("mios-gen").args(args)
}
/// Whether every declared value is in the data, tables compared key by key.
fn holds(data: &Value, declared: &Value) -> bool {
    match declared.as_object() {
        Some(table) => table
            .iter()
            .all(|(key, value)| data.get(key).is_some_and(|found| holds(found, value))),
        None => data == declared,
    }
}

const CASES: &[Case] = &[
    ("the shipped roles grant the agent browser", || {
        let of = |value: &toml::Value| -> BTreeSet<String> { value.clone().try_into().unwrap() };
        let roles = setting(&["blade", "archetypes"]).as_table().unwrap();
        let every: BTreeSet<String> = roles.values().flat_map(of).collect();
        let role = setting(&["blade", "type"]).as_str().unwrap();
        assert_eq!(of(&roles[role]), every, "{role} leaves a feature off");
        let granting = |(name, caps): (&'static String, &toml::Value)| {
            of(caps).contains("agent-browser").then_some(name.as_str())
        };
        let granting: BTreeSet<&str> = roles.iter().filter_map(granting).collect();
        assert_eq!(granting, BTreeSet::from(["desktop", "hybrid"]));

        let requires = setting(&["blade", "requires"]);
        assert!(of(&requires["mios-hermes-browser-worker"]).contains("agent-browser"));
        // The primary is the seat's browser: a capability a seat lacks cannot gate it, so it asks the launcher.
        assert!(requires.get("mios-hermes-browser").is_none());
        assert!(of(setting(&["blade", "seat_side"])).contains("mios-hermes-browser"));
        let gate = "/usr/libexec/mios/mios-hermes-browser allowed";
        let unit = "mios-hermes-browser.service";
        let declared = setting(&["units", unit, "Service", "ExecCondition"]);
        assert_eq!(declared.as_str(), Some(gate));
        let unit = text("usr/lib/systemd/system/mios-hermes-browser.service");
        assert_eq!(unit_values(unit, "Service", "ExecCondition"), [gate]);
        Ok(())
    }),
    (
        "the agent browser starts only where the host may run it",
        || {
            for (verb, capabilities, code, starts) in [
                ("start", &[][..], 0, true),
                ("start", &["service-plane", "agent-browser"], 0, true),
                ("start", &["service-plane"], 3, false),
                ("ensure", &["service-plane"], 3, false),
                // As the unit's condition: 0 runs the unit, 1 skips it.
                ("allowed", &[], 0, false),
                ("allowed", &["service-plane", "agent-browser"], 0, false),
                ("allowed", &["service-plane"], 1, false),
            ] {
                let (done, argv) = browser(verb, capabilities);
                let what = format!("{verb} with {capabilities:?}: {done:?}");
                assert_eq!((done.code, argv.is_some()), (code, starts), "{what}");
                if code == 3 {
                    let why = [
                        "agent browser disabled on this host",
                        "FEATURES=agent-browser",
                    ];
                    has(&done.err, &why)?;
                }
            }
            let argv = browser("start", &[]).1.unwrap();
            let (sandbox, browser) = argv.split_once("\ncom.example.Browser\n").unwrap();
            let sandbox: Vec<&str> = sandbox.lines().collect();
            assert_eq!(sandbox[0], "/usr/libexec/mios/mios-flatpak-run");
            for option in [
                "--no-documents-portal",
                "--filesystem=/fixture/profile",
                "--filesystem=/fixture/run",
            ] {
                assert!(sandbox.contains(&option), "{option}: {sandbox:?}");
            }
            for option in [
                "--headless=new",
                "--remote-debugging-port=9333",
                "--remote-debugging-address=127.0.0.1",
            ] {
                assert!(browser.lines().any(|o| o == option), "{option}: {browser}");
            }
            Ok(())
        },
    ),
    ("a page fetch gives up at once on a disabled host", || {
        let port = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", port.local_addr()?);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        thread::spawn(move || {
            for mut stream in port.incoming().flatten() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                heard.lock().unwrap().push(request);
                lines.find(|line| line.as_ref().map_or(true, String::is_empty));
                let no = b"HTTP/1.1 503 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                stream.write_all(no).ok();
            }
        });
        let dir = tempfile::tempdir()?;
        let started = dir.path().join("started");
        let launcher = format!(
            "#!/bin/sh\necho \"$@\" >>{}\necho 'agent browser disabled on this host' >&2\nexit 3\n",
            started.display()
        );
        stand_in(dir.path(), "mios-hermes-browser", &launcher);
        let done = miosd("mios-cdp-fetch")
            .args(["http://example.invalid/"])
            .path_first(dir.path())
            .env("MIOS_SERVICES_WEBTOOLS_CDP_URL", url)
            .done()?;
        assert_eq!((done.code, &*done.out), (1, ""), "{}", done.err);
        has(&done.err, &["agent browser disabled"])?;
        assert_eq!(fs::read_to_string(started)?, "ensure\n");
        assert_eq!(*asked.lock().unwrap(), ["GET /json/version HTTP/1.1"]);
        Ok(())
    }),
    ("every generator verb MiOS calls exists", || {
        let help = |verb: &str| native("mios-gen").args([verb, "--help"]).done();
        let missing = help("no-such-verb")?;
        if missing.code == 127 {
            return skip(missing.err);
        }
        assert_ne!(missing.code, 0, "an unknown verb passes");
        let steps = setting(&["generation", "sync", "steps"])
            .as_array()
            .unwrap();
        let calls = steps
            .iter()
            .filter_map(|s| s.get("calls")?.as_array())
            .flatten();
        let mut verbs: BTreeSet<&str> = calls
            .filter(|call| call.get("tool").and_then(|t| t.as_str()) == Some("mios-gen"))
            .filter_map(|call| call.get("args")?.get(0)?.as_str())
            .collect();
        assert!(verbs.contains("render-agent-interaction"));
        // The agent launcher calls these two; its own tests check the calls.
        verbs.extend(["render-agent-interaction", "ide-agents"]);
        for verb in verbs {
            assert_eq!(help(verb)?.code, 0, "{verb}");
        }
        Ok(())
    }),
    (
        "the shipped settings land in every agent's own file",
        || {
            let table = project(None, false).done()?;
            if table.code == 127 {
                return skip(table.err);
            }
            assert_eq!(table.code, 0, "{}", table.err);
            has(&table.out, &["table valid"])?;
            let clients = setting(&["agent_cli", "interaction", "clients"]);
            // A snapshot of a large launch folder at every step kept prompts from being sent for hours.
            assert_eq!(
                clients["opencode"]["values"]["snapshot"].as_bool(),
                Some(false)
            );
            let home = tempfile::tempdir()?;
            let home = home.path();
            let clients: Vec<_> = clients.as_table().unwrap().values().collect();
            let clients: Vec<_> = clients
                .iter()
                .map(|client| {
                    let path = home.join(client["path"].as_str().unwrap());
                    let values = serde_json::to_value(&client["values"]).unwrap();
                    (path, client["format"].as_str() == Some("json"), values)
                })
                .collect();
            let read = |path: &Path, json: bool| -> Value {
                let text = fs::read_to_string(path).unwrap();
                if json {
                    return serde_json::from_str(&text).unwrap();
                }
                serde_json::to_value(text.parse::<toml::Table>().unwrap()).unwrap()
            };

            project(Some(home), true).refused("client files differ")?;
            assert_eq!(fs::read_dir(home)?.count(), 0, "a check wrote something");
            project(Some(home), false).ok()?;
            for (path, json, values) in &clients {
                assert!(holds(&read(path, *json), values), "{path:?}");
                assert_eq!(fs::metadata(path)?.mode() & 0o777, 0o600, "{path:?}");
            }

            // The person's own keys stay, a value the settings declare does not.
            for (path, json, values) in &clients {
                let mut own = json!({"own": {"kept": [1]}});
                for (key, value) in values.as_object().unwrap() {
                    own[key] = if value.is_object() {
                        json!({"own": true})
                    } else {
                        json!("theirs")
                    };
                }
                let text = match json {
                    true => own.to_string(),
                    false => toml::Table::try_from(&own)?.to_string(),
                };
                write(path, &text);
            }
            project(Some(home), true).refused("client files differ")?;
            project(Some(home), false).ok()?;
            let written = || -> Vec<_> {
                let stamp = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
                clients.iter().map(|(path, ..)| stamp(path)).collect()
            };
            let first = written();
            for (path, json, values) in &clients {
                let data = read(path, *json);
                assert!(holds(&data, values), "{path:?}: {data}");
                assert_eq!(data["own"], json!({"kept": [1]}), "{path:?}");
                for (key, value) in values.as_object().unwrap() {
                    assert!(!value.is_object() || data[key]["own"] == true, "{path:?}");
                }
            }
            project(Some(home), true).ok()?;
            project(Some(home), false).ok()?;
            assert_eq!(written(), first, "a second run wrote again");

            // A broken file must not keep an agent from starting.
            for (path, ..) in &clients {
                write(path, "[tui\nbroken");
            }
            let done = project(Some(home), false).done()?;
            assert_eq!(done.code, 0, "{}", done.err);
            let left = done.err.matches("left untouched").count();
            assert_eq!(left, clients.len(), "{}", done.err);
            for (path, ..) in &clients {
                assert_eq!(fs::read_to_string(path)?, "[tui\nbroken");
            }
            Ok(())
        },
    ),
    ("the close verb passes its mode to mios-window", || {
        let render =
            "import sys; sys.path.insert(0, 'usr/lib/mios/agent-pipe'); import mios_template as t
args = {'title': 'Notes', 'mode': 'force'}
print(t.compile_template(sys.argv[1]).render('close_window', args))";
        let command = setting(&["verbs", "close_window", "cmd"]).as_str().unwrap();
        let port = setting(&["ports", "agent_pipe"]).to_string();
        let line = run("python3")
            .args(["-c", render, command])
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("MIOS_PORTS_AGENT_PIPE", port)
            .ok()?;
        assert_eq!(line, "mios-window close Notes --mode force\n");
        let told = setting(&["verbs", "close_window", "desc"])
            .as_str()
            .unwrap();
        lacks(&told.to_lowercase(), &["unsupported"])
    }),
    ("force kills the one program the title names", || {
        let bin = tempfile::tempdir()?;
        let bin = bin.path();
        let (mut notes, mut browser) = (App::new(), App::new());
        hyprland(
            bin,
            &[
                notes.window("Notes - Draft", "org.example.Notes"),
                notes.window("Notes - Ideas", "org.example.Notes"),
                browser.window("Release notes", "org.example.Browser"),
            ],
        );
        close(bin, "notes --mode force").refused("2 processes")?;
        // The window that would be lost too is named.
        close(bin, "Draft --mode force").refused("Notes - Ideas")?;
        close(bin, "absent --mode force").refused("no window title matches")?;
        assert!(notes.alive() && browser.alive(), "a refusal killed");
        let answer = close(bin, "org.example.Notes --mode force").ok()?;
        let answer: Value = serde_json::from_str(&answer)?;
        assert_eq!(answer["pid"], notes.0.id());
        assert!(notes.killed());
        assert!(browser.alive());

        hyprland(
            bin,
            &[
                notes.window("Other", "foot"),
                browser.window("Release notes", "org.example.Browser"),
            ],
        );
        close(bin, "Release --mode force").ok()?;
        assert!(browser.killed());
        Ok(())
    }),
    (
        "without a desktop the Windows helper closes, by force only when asked",
        || {
            let bin = tempfile::tempdir()?;
            let (bin, sent) = (bin.path(), bin.path().join("sent"));
            let mut app = App::new();
            let helper = format!(
                "#!/bin/sh\n[ \"$1\" != window-list ] || exec echo '7 {} 0 0 80 40 Notes'\necho \"$@\" >{}\n",
                app.0.id(),
                sent.display()
            );
            stand_in(bin, "mios-pc-control", &helper);
            close(bin, "Notes --mode force").ok()?;
            assert_eq!(fs::read_to_string(&sent)?, "window-close 7 --force\n");
            // Graceful, even on a desktop where force would kill.
            hyprland(bin, &[app.window("Notes", "")]);
            close(bin, "Notes").ok()?;
            assert_eq!(fs::read_to_string(&sent)?, "window-close 7\n");
            // Nor when the helper cannot answer.
            stand_in(bin, "mios-pc-control", "#!/bin/sh\nexit 1\n");
            close(bin, "Notes").refused("no window title matches")?;
            assert!(app.alive(), "graceful killed");
            Ok(())
        },
    ),
    ("a remote executor is told of force only when asked", || {
        let bin = tempfile::tempdir()?;
        let (bin, sent, killed) = (
            bin.path(),
            bin.path().join("sent"),
            bin.path().join("killed"),
        );
        let curl = format!(
            "#!/bin/sh\nwhile [ $# -gt 1 ]; do [ \"$1\" != --data ] || printf %s \"$2\" >{}; shift; done\necho '{{\"ok\": true}}'\n",
            sent.display()
        );
        stand_in(bin, "curl", &curl);
        let close = |words| close(bin, words).env("MIOS_OSCONTROL_EXECUTOR", "http://192.0.2.1:1");
        for (words, body) in [
            (
                "Notes Draft --mode force",
                json!({"title": "Notes Draft", "force": true}),
            ),
            ("Notes", json!({"title": "Notes"})),
        ] {
            close(words).ok()?;
            let told: Value = serde_json::from_str(&fs::read_to_string(&sent)?)?;
            assert_eq!(told, body, "{words}");
        }
        // Killing a Flatpak ends the app too, so graceful must not.
        let flatpak = format!(
            "#!/bin/sh\n[ \"$1\" != ps ] || exec echo org.example.Notes\necho \"$@\" >>{}\n",
            killed.display()
        );
        stand_in(bin, "flatpak", &flatpak);
        close("Notes").ok()?;
        assert!(!killed.exists());
        close("Notes --mode force").ok()?;
        assert_eq!(fs::read_to_string(&killed)?, "kill org.example.Notes\n");
        let failing = flatpak.replace("echo \"$@\"", "exit 1; echo");
        stand_in(bin, "flatpak", &failing);
        close("Notes --mode force").refused("flatpak kill org.example.Notes failed")?;
        // The executor itself runs on Windows only.
        has(
            text("usr/share/mios/windows/mios-oscontrol-server.ps1"),
            &[
                "$force = ($b.force -eq $true)",
                "force refused:",
                "Stop-Process -Id $procId -Force",
            ],
        )
    }),
    ("the process list is filtered, ordered and cut", || {
        let dir = processes();
        for (filter, sort, limit, expected) in [
            ("", "rss", "20", &["10", "30", "20"][..]),
            ("worker", "rss", "1", &["10"]),
            ("worker", "cpu", "1", &["20"]),
            ("worker", "pid", "1", &["20"]),
            (r"worker\|other", "rss", "20", &["10", "30", "20"]),
            ("  ", "unknown", "0", &["10"]),
            ("absent", "rss", "20", &[]),
        ] {
            let shown = list(dir.path(), filter, sort, limit).ok()?;
            assert_eq!(pids(&shown), expected, "{filter:?} {sort} {limit}");
        }
        let done = list(dir.path(), "[", "rss", "20").done()?;
        assert_eq!((done.code, &*done.out), (2, ""));
        assert!(!done.err.is_empty());

        let marker = dir.path().join("injected");
        let touch = format!("touch {}", marker.display());
        for filter in [
            "-n".into(),
            format!("; {touch}"),
            format!("$({touch})"),
            format!("`{touch}`"),
        ] {
            let done = list(dir.path(), &filter, "rss", "20").done()?;
            assert!(matches!(done.code, 0 | 2), "{filter}: {done:?}");
            assert!(!marker.exists(), "{filter} ran");
        }
        assert!(!dir.path().join("profile").exists(), "a shell ran");
        Ok(())
    }),
    ("a failing ps is reported and nothing filtered", || {
        let dir = processes();
        grep_stand_in(dir.path(), "worker", ":");
        let list = || list(dir.path(), "worker", "rss", "20");
        let done = list().env("PS_FAILS", "fixture ps failure").done()?;
        assert_eq!((done.code, &*done.out), (7, ""));
        has(&done.err, &["fixture ps failure"])?;
        assert!(!dir.path().join("filter").exists());
        assert_eq!(pids(&list().ok()?), ["10", "20"]);
        assert!(dir.path().join("filter").exists());
        Ok(())
    }),
    ("ps and the filter share one 30 second limit", || {
        let dir = processes();
        grep_stand_in(dir.path(), "fixture", "exec sleep 60");
        let started = Instant::now();
        let late = |run: Run| {
            let done = run.done().unwrap();
            assert_eq!((done.code, &*done.out), (1, ""), "{}", done.err);
            has(&done.err, &["TimeoutExpired"]).unwrap();
            let took = started.elapsed().as_secs();
            assert!((30..40).contains(&took), "took {took} s");
        };
        thread::scope(|scope| {
            scope.spawn(|| late(list(dir.path(), "", "rss", "20").env("PS_HANGS", "1")));
            // Its own 30 seconds would end the filter after 45.
            scope.spawn(|| late(list(dir.path(), "fixture", "rss", "20").env("PS_TAKES", "15")));
        });
        let filter = fs::read_to_string(dir.path().join("filter"))?;
        assert_eq!(filter, "-i -- fixture\n");
        Ok(())
    }),
];

#[test]
fn desktop() {
    table(CASES);
}
