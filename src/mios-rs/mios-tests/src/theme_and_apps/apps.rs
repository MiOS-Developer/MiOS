// AI-hint: Tests of apps: finding and launching them (desktop entries, the operator's broker, Windows apps), the default app of each file type, app icons and glyphs.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/app-launch/stand-ins.txt, usr/libexec/mios/mios-launch, usr/libexec/mios/mios-windows, usr/libexec/mios/mios-find, tools/native/mios-gen/src/app_preflight.rs, tests/test-app-launch-health.py
use crate::support::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::{fs, thread, time::Duration};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// A temporary tree. In what it writes and sets, `@/` is its path and `REPO` this checkout.
struct Tree(tempfile::TempDir);
impl Tree {
    /// With these sets of stand-in programs.
    fn new(sets: &[&str]) -> Tree {
        let t = Tree(tempfile::tempdir().unwrap());
        let all = text("tests/fixtures/app-launch/stand-ins.txt");
        for script in all.split("\n== ").skip(1) {
            let (name, script) = script.split_once('\n').unwrap_or((script, ""));
            let (set, path) = name.split_once(' ').unwrap();
            if sets.contains(&set) {
                let script = t.fill(&format!("#!/bin/sh\n{script}\n"));
                stand_in(t.0.path(), path, &script);
            }
        }
        t
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn fill(&self, text: &str) -> String {
        let root = format!("{}/", self.0.path().display());
        let text = text.replace("@/", &root);
        text.replace("REPO", repo().to_str().unwrap())
    }
    fn put(&self, path: &str, text: &str) {
        write(&self.at(path), &self.fill(text));
    }
    /// A file's text, or nothing when it is absent.
    fn get(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }
    fn rm(&self, path: &str) {
        let _ = fs::remove_file(self.at(path));
    }
    fn link(&self, path: &str, to: &str) {
        fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
        symlink(self.fill(to), self.at(path)).unwrap();
    }
    /// A program of the tree, its arguments, and NAME=value words to set.
    fn run(&self, program: &str, args: &[&str], variables: &str) -> Run {
        let run = run(self.at(program)).args(args.iter().map(|arg| self.fill(arg)));
        self.with(run, variables).dir(self.0.path())
    }
    fn with(&self, run: Run, variables: &str) -> Run {
        let all = self.fill(variables);
        let pairs = all.split_whitespace().filter_map(|v| v.split_once('='));
        pairs.fold(run.path_first(&self.at("bin")), |run, (k, v)| run.env(k, v))
    }
    /// Gives `run` a compositor that answers, and returns its execution target.
    fn compositor(&self) -> Value {
        fs::create_dir_all(self.at("run/hypr/sig-1")).unwrap();
        fs::set_permissions(self.at("run"), fs::Permissions::from_mode(0o700)).unwrap();
        UnixListener::bind(self.at("run/wayland-1")).unwrap();
        let server = UnixListener::bind(self.at(CONTROL)).unwrap();
        thread::spawn(move || {
            for mut client in server.incoming().flatten() {
                let _ = client.read(&mut [0; 1024]);
                let _ = client.write_all(br#"{"version":"1"}"#);
            }
        });
        json!({"id": self.at(CONTROL), "platform": "linux", "session_id": "sig-1", "backend": "hyprland"})
    }
}
const CONTROL: &str = "run/hypr/sig-1/.socket.sock";

/// Fails unless the JSON text has these values; an absent key is null.
macro_rules! shows {
    ($found:expr, {$($wanted:tt)*}) => { compare(&$found, json!({$($wanted)*})) };
}
fn compare(found: &str, wanted: Value) -> Check {
    let all: Value = serde_json::from_str(found).map_err(|e| format!("{e}: {found}"))?;
    for (key, value) in wanted.as_object().unwrap() {
        assert_eq!(all[key], *value, "{key}: {found}");
    }
    Ok(())
}
/// Fails unless each line of `wanted` is a line of `whole`.
fn has_lines(whole: &str, wanted: &str) -> Check {
    let lines: Vec<&str> = whole.lines().collect();
    let lost = wanted.lines().find(|line| !lines.contains(line));
    lost.map_or(
        Ok(()),
        |line| Err(format!("no line {line}: {whole}").into()),
    )
}

const LAYERS: &str = "MIOS_VENDOR_TOML=@/mios.toml MIOS_HOST_TOML=/absent MIOS_USER_TOML=/absent";
const LIMITS: &str = "[desktop.launch]\noverall_timeout_ms = 20000\nprobe_timeout_ms = 5000\n";
const SESSION: &str = "XDG_CURRENT_DESKTOP=Hyprland\nHYPRLAND_INSTANCE_SIGNATURE=sig-1\nWAYLAND_DISPLAY=wayland-1\nLD_PRELOAD=/must-not-import\n";
const LAUNCH: &str = "usr/libexec/mios/mios-launch";
const WINDOWS: &str = "usr/libexec/mios/mios-windows";

/// The launch scripts in a tree of their own, where /mnt/c is @/c and nothing else is installed.
fn launch_tree(settings: &str, sets: &[&str]) -> Tree {
    let t = Tree::new(sets);
    for tool in [LAUNCH, WINDOWS] {
        let script = text(tool).replace("/mnt/c/", &t.fill("@/c/"));
        let script = script.replace("/usr/lib/mios/portal/", &t.fill("@/portal/"));
        stand_in(t.0.path(), tool, &script);
    }
    t.link("usr/lib/mios", "REPO/usr/lib/mios");
    t.put("mios.toml", settings);
    t
}
fn launch(t: &Tree, program: &str, args: &[&str]) -> Run {
    let own = "MIOS_GAMES_CACHE=@/games.cache MIOS_WIN_NATIVE_CACHE=@/native.cache MIOS_AGENT_ENV_DIR=@/ MIOS_LAUNCH_NO_PREFLIGHT=1 MIOS_LAUNCHER_SOCK=@/broker.sock";
    t.run(program, args, &format!("{LAYERS} {own}"))
}

fn desktop_launch() -> Check {
    let t = launch_tree(LIMITS, &["launch", "broker", "desktop"]);
    // Reached through links, as on an installed MiOS.
    for tool in ["mios-launch", "mios-computer-use"] {
        let link = format!("usr/local/bin/{tool}");
        t.link(&link, &format!("@/usr/libexec/mios/{tool}"));
    }
    let target = t.compositor();
    let account = ["-c", "me=$(id -un); echo \"$me $(eval echo \"~$me\")\""];
    let account = run("sh").args(account).ok()?;
    let (me, home) = account.trim().split_once(' ').unwrap();
    let file = t.fill("@/a ' quoted.desktop");
    let record = |user: &str| {
        let record = json!({"ok": true, "desktop_id": "org.example.Recorder", "desktop_file": file, "operator_user": user, "overall_timeout_ms": 20000});
        t.put("record.json", &record.to_string());
    };
    record(me);
    let sessions = json!({"ok": true, "registered_endpoints": [], "sessions": [{"execution_target": target, "runtime": t.at("run"), "available": true, "scope": "operator"}]});
    t.put("sessions.json", &sessions.to_string());
    t.put("manager", SESSION);
    let start = |broker: &str, argument: &str| {
        t.rm("starts");
        t.rm("preflight");
        let command = ["@/usr/local/bin/mios-launch", "Recorder", argument];
        launch(&t, broker, &command).env("MIOS_EXECUTION_SESSION", t.at(CONTROL))
    };
    let refused = |why: &str| start("with-broker", "").refused(why);
    // How often the app was checked and started.
    let counts = || ["preflight", "starts"].map(|log| t.get(log).lines().count());

    let literal = "a'; $(touch @/ran)\nsecond line";
    let receipt = start("with-broker", literal).ok()?;
    shows!(receipt, {"dispatched": true, "confirmed": false, "execution_target": target})?;
    assert!(!t.at("ran").exists());
    assert_eq!(t.get("argv"), format!("{file}\0{}\0", t.fill(literal)));
    let wanted = format!("HOME={home}\nXDG_CONFIG_HOME={home}/.config\nWAYLAND_DISPLAY=wayland-1\nHYPRLAND_INSTANCE_SIGNATURE=sig-1");
    has_lines(&t.get("env"), &wanted)?;
    lacks(&t.get("env"), &["must-not-import"])?;
    let checked = "app-preflight --desktop org.example.Recorder\n";
    assert_eq!(t.get("preflight"), checked);
    // A receipt for something else is an error, and the app is not started twice.
    for mode in ["target", "app", "no-pid"] {
        t.put("mode", mode);
        refused("receipt does not match")?;
        assert_eq!(counts(), [1, 1], "{mode}");
    }
    t.put("preflight-fails", "");
    refused("")?;
    assert_eq!(counts(), [1, 0]);
    for (lost, why) in [("sessions.json", ""), ("manager", "session manager")] {
        let text = t.get(lost);
        t.rm(lost);
        refused(why)?;
        assert_eq!(counts(), [0, 0], "{lost}");
        t.put(lost, &text);
    }
    let ambiguous = r#"{"status": "ambiguous", "error": "Two apps"}"#;
    t.put("record.json", ambiguous);
    assert_eq!(start("alone", "").done()?.code, 2);
    assert_eq!(counts(), [0, 0]);
    t.put("record.json", r#"{"status": "not_found"}"#);
    start("alone", "").refused("no resolution for 'Recorder'")?;
    assert_eq!(counts(), [0, 0]);
    // A broker that took the request and answered nonsense may have started the app.
    record(me);
    let garbled = UnixListener::bind(t.at("broker.sock"))?;
    thread::spawn(move || -> std::io::Result<()> {
        let mut client = garbled.accept()?.0;
        BufReader::new(&client).read_line(&mut String::new())?;
        client.write_all(b"{\"exit_code\":0,\"stdout\":\"malformed\"}\n")
    });
    start("alone", "").refused("outcome unavailable; refusing duplicate launch")?;
    assert_eq!(counts(), [0, 0]);
    // With no broker at all, only the operator may start it directly.
    t.rm("broker.sock");
    record("nobody");
    start("alone", "").refused("refusing privileged GUI fallback")?;
    assert_eq!(counts(), [0, 0]);
    Ok(())
}

const POLICY: &str = "scope_program = '@/bin/scope'\nsystemctl_program = '@/bin/manager'\nactivation_program = '/absent'\nactivation_fallback_program = '@/bin/gtk-launch'\napplication_dirs = ['@/apps']\noverall_timeout_ms = 2000\nprobe_timeout_ms = 1500";
const ENTRY: &str = "@/apps/org.example.Receipt.desktop";
const DISPATCH_SESSION: &str = "XDG_RUNTIME_DIR=@/run WAYLAND_DISPLAY=wayland-1 HYPRLAND_INSTANCE_SIGNATURE=sig-1 MIOS_SECRET_FIXTURE=must-not-reach-app MIOS_CUSTOM_AGENT=kept";

/// The pid of the app, which must still be running, and is ended here.
fn stop(t: &Tree) -> Outcome<u64> {
    for _ in 0..500 {
        if let Ok(pid) = t.get("pid").trim().parse::<u64>() {
            t.rm("pid");
            run("kill").args([pid.to_string()]).ok()?;
            return Ok(pid);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("the app did not start".into())
}

fn native_dispatch() -> Check {
    // mios-gen's own settings, a registry with one app, and a session.
    let t = Tree::new(&["broker", "dispatch"]);
    let settings = "root/usr/share/mios/mios.toml";
    let mut policy = setting(&["desktop", "launch"]).as_table().unwrap().clone();
    policy.extend(t.fill(POLICY).parse::<toml::Table>()?);
    let on = format!("[secret]\nfixture = 'must-not-reach-app'\n[desktop.launch]\n{policy}");
    t.put(settings, &on);
    t.put("root/usr/share/mios/referenced_names.txt", "");
    t.put("mios.toml", LIMITS);
    t.put("manager", SESSION);
    let entry = |line: &str| {
        let head = "[Desktop Entry]\nType=Application\nName=Receipt";
        t.put(&ENTRY[2..], &format!("{head}\n{line}\n"));
    };
    entry("Exec=@/bin/app \"literal $HOME\" %U");
    let target = t.compositor();
    let gen = |target: &Value, args: &[&str]| {
        let run = native("mios-gen").args(args.iter().map(|arg| t.fill(arg)));
        let run = t.with(run, DISPATCH_SESSION).limit(8);
        run.env("MIOS_DESKTOP_DISPATCH_TARGET", target.to_string())
    };
    let ask_for = |file| ["desktop-dispatch", "--root", "@/root", "--", file];
    let ask = || gen(&target, &ask_for(ENTRY));
    let files = ["file with spaces", "$(touch ran)"];
    let given = files.join("\n") + "\n";
    let receipt = ask().args(files).ok()?;
    shows!(receipt, {"pid": stop(&t)?, "execution_target": target, "confirmed": false, "desktop_file": t.fill(ENTRY)})?;
    assert_eq!(t.get("argv"), format!("literal $HOME\n{given}"));
    has_lines(&t.get("env"), "MIOS_CUSTOM_AGENT=kept")?;
    has_lines(&t.get("env"), "WAYLAND_DISPLAY=wayland-1")?;
    lacks(&t.get("env"), &["MIOS_SECRET_FIXTURE", "DISPATCH_TARGET"])?;
    has_lines(&t.get("scope"), "--scope\n--expand-environment=no")?;
    lacks(&t.get("scope"), &["must-not-reach-app"])?;
    // The broker answers while the app it started is still running.
    let command = "env -u MIOS_VENDOR_TOML -u MIOS_HOST_TOML -u MIOS_USER_TOML bash REPO/tools/lib/native.sh mios-gen ";
    let command = command.to_owned() + &ask_for(ENTRY).join(" ");
    let done = t.run("capture", &[&command], LAYERS).limit(20).ok()?;
    shows!(done, {"exit_code": 0, "operator_context": target})?;
    let done: Value = serde_json::from_str(&done)?;
    shows!(done["stdout"].as_str().unwrap(), {"pid": stop(&t)?, "execution_target": target})?;
    // Once the scope has the request the app may be running, so nothing starts it a second time.
    t.put("mode", "failed");
    ask().refused("scope failed")?;
    assert!(!t.at("pid").exists());
    for (mode, why) in [("corrupt", "valid exec receipt"), ("timeout", "duplicate")] {
        t.put("mode", mode);
        ask().refused(why)?;
        stop(&t)?;
    }
    t.rm("mode");
    // Refused before anything is asked to start.
    t.rm("scope");
    gen(&json!({"id": "/unrelated"}), &ask_for(ENTRY)).refused("target changed")?;
    fs::copy(t.fill(ENTRY), t.at("outside.desktop"))?;
    gen(&target, &ask_for("@/outside.desktop")).refused("installed registry")?;
    t.link("apps/org.example.Other.desktop", ENTRY);
    ask().refused("Ambiguous installed desktop")?;
    t.rm("apps/org.example.Other.desktop");
    fs::rename(t.at(CONTROL), t.at("control"))?;
    t.link(CONTROL, "@/run/wayland-1");
    ask().refused("Compositor socket path changed")?;
    fs::rename(t.at("control"), t.at(CONTROL))?;
    assert!(!t.at("scope").exists());
    entry("Exec=/absent/program");
    ask().refused("Cannot execute desktop application")?;
    // Entries for GIO: no process to name, and gtk-launch when gio is missing.
    for line in ["DBusActivatable=true", "Exec=/absent/handler %f"] {
        entry(line);
        shows!(ask().args(files).ok()?, {"method": "activation", "pid": null})?;
        assert_eq!(t.get("activated"), format!("org.example.Receipt\n{given}"));
    }
    assert!(!t.at("pid").exists());
    // The launch check restarts the document portal only when the settings let it.
    t.rm("managed");
    let check = |args: &[&str]| gen(&target, &["app-preflight", "--root", "@/root"]).args(args);
    check(&["--desktop", "../escape"]).refused("Invalid application ID")?;
    let off = on.replace("document_portal = true", "document_portal = false");
    let restart = "--user restart xdg-document-portal.service\n";
    for (text, restarts) in [(off, ""), (on, restart)] {
        t.put(settings, &text);
        check(&["--portal-only"]).refused("\"ok\":false")?;
        assert_eq!(t.get("managed"), restarts);
    }
    Ok(())
}

fn windows_executor() -> Check {
    let t = launch_tree("", &["launch"]);
    let path = r"C:\Fixture\steam.exe";
    let ask = |fails: &str, answer: &str, args: &[&str]| {
        t.rm("requests");
        let command = ["@/usr/libexec/mios/mios-windows", "launch"];
        let run = launch(&t, "with-executor", &command).args(args);
        run.env("FAILS", fails).env("ANSWER", answer).done()
    };
    // The paths asked for, and the last body.
    let requests = || {
        let requests = t.get("requests");
        let requests = requests.lines().filter_map(|line| line.split_once(' '));
        let (paths, bodies): (Vec<&str>, Vec<&str>) = requests.unzip();
        (paths.join(" "), bodies.concat())
    };
    let opened = r#"{"fired":true,"launched":true}"#;
    let sent = r#"{"fired":true,"launched":false}"#;
    for (fails, answer, code, status, calls) in [
        ("endpoint", opened, 69, "unknown", ""),
        ("health", opened, 69, "unknown", "health"),
        ("launch", opened, 69, "unknown", "health launch"),
        ("", sent, 69, "dispatched_unconfirmed", "health launch"),
        ("", opened, 0, "confirmed", "health launch"),
    ] {
        let done = ask(fails, answer, &[path, "--fixture"])?;
        assert_eq!(done.code, code, "{done:?}");
        // A lost answer is not "nothing was started".
        let started = fails.is_empty().then_some(true);
        shows!(done.out, {"status": status, "dispatched": started, "confirmed": code == 0})?;
        lacks(&(done.out + &done.err), &["private-reason"])?;
        let (paths, body) = requests();
        assert_eq!(paths, calls);
        if paths.ends_with("launch") {
            shows!(body, {"app": path, "args": "--fixture"})?;
        }
    }
    // A bare name is resolved here first: the executor gets the target, and a failure there is final.
    let steam = |code: i32, calls: &str, said: &str| -> Check {
        let done = ask("launch", opened, &["Steam"])?;
        assert_eq!(done.code, code, "{done:?}");
        assert_eq!(requests().0, calls);
        has(&done.err, &[said])
    };
    steam(1, "", "unknown app 'Steam'")?;
    let registry = "#!/bin/sh\necho '  (Default)  REG_SZ  C:\\Fixture\\steam.exe'\n";
    let registry = stand_in(&t.at("c/Windows/System32"), "reg.exe", registry);
    steam(69, "", "not found on disk")?;
    fs::remove_file(registry)?;
    t.put("native.cache", &format!("Steam|{path}\n"));
    steam(69, "health launch", "executor launch outcome unknown")?;
    shows!(requests().1, {"app": path})
}

/// Name, exit code of mios-windows and of mios-launch, calls, message. Only an alias' target is
/// offered to Windows, never the word typed, and Steam is not Steamworks.
const PRECEDENCE: &str = "steam;69;69;launch steam;refusing alternate application
steam;0;0;launch steam;
games;0;0;launch steam;
steam;1;1;launch steam;no resolution for 'steam'
Steamworks Common Redistributables;1;0;launch Steamworks Common Redistributables,launch steam://rungameid/228980;
browser;1;0;;";

fn windows_precedence() -> Check {
    let aliases = "mios-find.aliases = { games = 'steam', browser = 'mios-portal' }";
    let t = launch_tree(aliases, &["launch"]);
    t.put("c/Windows/System32/cmd.exe", "");
    t.put("c/Windows/steam.exe", "");
    t.put("portal/libxul.so", "");
    let game = "Steamworks Common Redistributables|steam://rungameid/228980\n";
    t.put("games.cache", game);
    for row in PRECEDENCE.lines() {
        let row: Vec<&str> = row.split(';').collect();
        t.rm("calls");
        t.put("code", row[1]);
        let done = launch(&t, LAUNCH, &[row[0]]).done()?;
        assert_eq!(done.code.to_string(), row[2], "{row:?} {done:?}");
        assert_eq!(t.get("calls").trim().replace('\n', ","), row[3]);
        has(&done.err, &[row[4]])?;
        assert_eq!(done.err.contains("228980"), row[3].contains("228980"));
        // A native app named by an alias runs here, whatever Windows has.
        assert_eq!(done.out.contains("native portal"), row[0] == "browser");
    }
    // An open window is not opened again. The receipt has the server's own word on where it is.
    t.put("code", "0");
    let ask = |name: &str, windows: &Value| {
        t.rm("calls");
        t.put("windows.json", &windows.to_string());
        let executor = "MIOS_LAUNCH_NO_PREFLIGHT= MIOS_OSCONTROL_EXECUTOR=http://executor.invalid";
        t.with(launch(&t, LAUNCH, &[name]), executor).ok()
    };
    let target =
        json!({"id": "w", "platform": "windows", "session_id": "s", "backend": "oscontrol"});
    let mut windows = json!({"ok": true, "windows": [{"title": "Alpha Pad"}]});
    let receipt = ask("Alpha Pad", &windows)?;
    shows!(receipt, {"already_running": true, "window": "Alpha Pad"})?;
    lacks(&receipt, &["execution_target"])?;
    windows["execution_target"] = target.clone();
    let receipt = ask("Alpha Pad", &windows)?;
    shows!(receipt, {"already_running": true, "execution_target": target})?;
    assert_eq!(t.get("calls"), "");
    // A name inside a word is another app.
    windows["windows"][0]["title"] = json!("Sample Retool");
    ask("tool", &windows)?;
    assert_eq!(t.get("calls"), "launch tool\n");
    Ok(())
}

/// A headless WSL desktop must not take the operator's session; a normal one must.
fn headless_wsl() -> Check {
    let unit = &setting(&["user_units", "mios-wsl-desktop.service"])["Service"];
    has(&unit.to_string(), &["MIOS_HEADLESS_REMOTE_SESSION=1"])?;
    let hook = &setting(&["desktop", "hyprland", "startup"])[0];
    let session = "WAYLAND_DISPLAY=wayland-9\nDISPLAY=:9\nHYPRLAND_INSTANCE_SIGNATURE=vkms";
    let start = |headless: &str| -> Outcome<Tree> {
        let t = Tree::new(&["broker", "startup"]);
        t.put("manager", "WAYLAND_DISPLAY=wayland-0\nDISPLAY=:0\n");
        let hook = run("sh").args(["-c", hook.as_str().unwrap()]);
        let hook = hook.env("MIOS_HEADLESS_REMOTE_SESSION", headless);
        t.with(hook, session).ok()?;
        Ok(t)
    };
    has_lines(&start("")?.get("manager"), session)?;
    let t = start("1")?;
    let remote =
        "MIOS_REMOTE_WAYLAND_DISPLAY=wayland-9\nMIOS_REMOTE_HYPRLAND_INSTANCE_SIGNATURE=vkms";
    has_lines(&t.get("manager"), remote)?;
    t.compositor();
    t.put("mios.toml", LIMITS);
    let seen = "echo $WAYLAND_DISPLAY $DISPLAY ${HYPRLAND_INSTANCE_SIGNATURE-none}";
    let seen = t.run("capture", &[seen], LAYERS).ok()?;
    shows!(seen, {"stdout": "wayland-0 :0 none\n", "operator_context": null})
}

/// Query, installed name=category pairs, settings, the best match. Every word has to match.
const RANKING: &str = "foo;foo=mios-shim,foo=windows-app;;foo=windows-app
foo;foo=mios-shim,foo=windows-app;mios-find.category_priority = { mios-shim = 0, windows-app = 9 };foo=mios-shim
foo;foobar=windows-app,a foo b=windows-app;;foobar=windows-app
foo;foobar=windows-app,a foo b=windows-app;mios-find.ranker.tiers = ['name_exact', 'name_word', 'name_prefix', 'name_substr', 'desc_word', 'desc_substr', 'fuzzy'];a foo b=windows-app
discrod;discord=windows-app;;discord=windows-app
discrod;discord=windows-app;mios-find.ranker.fuzzy_min_token_len = 10;
discrod;discord=windows-app;mios-find.ranker.fuzzy_max_edit_distance = 1;
foreg fake;mios-svc-forge=linux-flatpak;;
wallpapr engine;wallpaper engine=windows-app;;wallpaper engine=windows-app";

fn find_ranking() -> Check {
    let t = Tree::new(&["find"]);
    for row in RANKING.lines() {
        let row: Vec<&str> = row.split(';').collect();
        let apps = row[1].split(',').map(|app| {
            let (name, category) = app.split_once('=').unwrap();
            json!({"name": name, "category": category, "launch": app}).to_string()
        });
        t.put("apps", &apps.collect::<Vec<_>>().join("\n"));
        t.put("mios.toml", row[2]);
        let find = run("usr/libexec/mios/mios-find").args([row[0]]);
        let found = t.with(find, LAYERS).done()?;
        assert_eq!(found.out.trim(), row[3], "{row:?} {found:?}");
        assert_eq!(found.code != 0, row[3].is_empty(), "{found:?}");
        assert_eq!(found.err.contains("no match for"), row[3].is_empty());
    }
    Ok(())
}

fn portable_apps_menu() -> Check {
    let menu = "[DisplayOptions]\r\nWindows7TaskbarIcon=True\r\nTheme=Bl\u{e4}u\r\n[Other]\r\nWindows7TaskbarIcon=True\r\n";
    let fixed = menu.replacen("True", "False", 1);
    let added = "[DisplayOptions]\nWindows7TaskbarIcon=False\n";
    let latin = |text: &str| text.chars().map(|c| c as u8).collect::<Vec<u8>>();
    let utf8 = |text: &str| format!("\u{feff}{text}").into_bytes();
    let utf16 = |text: &str| {
        let text = format!("\u{feff}{text}");
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    };
    for (menu, wanted) in [
        (latin(menu), latin(&fixed)),
        (utf8(menu), utf8(&fixed)),
        (utf16(menu), utf16(&fixed)),
        (vec![], latin(&added.replace('\n', "\r\n"))),
        (latin("[Other]\n"), latin(&format!("{added}[Other]\n"))),
        (latin("[DisplayOptions]"), latin(added)),
    ] {
        let t = Tree::new(&["winapp"]);
        let winapp = |args: &[&str]| t.run("winapp", args, "XDG_DATA_HOME=@/data").ok();
        let folder = "usb/PortableApps/PortableApps.com";
        t.put(&format!("{folder}/PortableAppsPlatform.exe"), "MZ");
        t.put(&format!("{folder}/7z.exe"), "MZ");
        let data = t.at(folder).join("Data");
        let shared = data.join("PortableAppsMenu.ini");
        fs::create_dir(&data)?;
        fs::write(&shared, &menu)?;
        // The second run reads the private copy, and leaves it alone. The shared one never changes.
        for _ in 0..2 {
            let shown = winapp(&["--field", "@/usb"])?;
            let bound: Vec<&str> = shown.lines().collect();
            assert_eq!(bound[3], "--bind", "{shown}");
            assert_eq!(Path::new(bound[5]), data);
            let own = fs::read(Path::new(bound[4]).join("PortableAppsMenu.ini"))?;
            assert!(own == wanted && fs::read(&shared)? == menu, "{own:?}");
        }
        assert_eq!(winapp(&[&format!("@/{folder}/7z.exe")])?, "no wrapper\n");
    }
    Ok(())
}

fn strings(path: &[&str]) -> Vec<&'static str> {
    let list = setting(path).as_array().unwrap().iter();
    list.map(|item| item.as_str().unwrap()).collect()
}
/// The desktop file of the installed Flatpak whose id ends in the alias, as mios-apps names it.
fn flatpak(alias: &toml::Value) -> Outcome<String> {
    let ending = format!(".{}", alias.as_str().unwrap());
    let refs = strings(&["desktop", "flatpaks"]);
    let id = refs.iter().find(|id| id.to_lowercase().ends_with(&ending));
    let id = id.ok_or(format!("no installed Flatpak is called {alias}"))?;
    Ok(format!("{}.desktop", id.rsplit(':').next().unwrap()))
}

/// A [mios-find.aliases] role and the types its app has to open.
const ROLES: &str = "editor text/plain
photos image/png image/jpeg
documents application/pdf
video video/mp4 video/x-matroska
music audio/mpeg audio/flac";
const PROGRAMS: &str = "application/vnd.microsoft.portable-executable application/x-ms-dos-executable application/x-msdownload application/x-msi";

fn default_apps() -> Check {
    let list = text("usr/share/applications/hyprland-mimeapps.list");
    let mut want: Vec<(&str, String)> = Vec::new();
    for (role, types) in ROLES.lines().filter_map(|line| line.split_once(' ')) {
        let app = flatpak(setting(&["mios-find", "aliases", role]))?;
        want.extend(types.split(' ').map(|kind| (kind, app.clone())));
    }
    let winapp = "mios-winapp.desktop";
    want.extend(PROGRAMS.split(' ').map(|kind| (kind, winapp.into())));
    let named = list.lines().filter(|line| !line.starts_with(['#', '[']));
    let named: BTreeSet<_> = named.map(|line| line.split('=').nth(1).unwrap()).collect();
    assert_eq!(named, want.iter().map(|(_, app)| app.as_str()).collect());
    for entry in setting(&["desktop", "app_types"]).as_array().unwrap() {
        if ["editor", "media"].contains(&entry["type"].as_str().unwrap()) {
            flatpak(&entry["default"])?;
        }
    }
    if !installed("gio") || !Path::new("/usr/share/mime/mime.cache").exists() {
        return skip("needs gio and shared-mime-info");
    }
    // A browser that also claims every type and comes first; folders and archives have no role.
    let t = Tree::new(&["mime"]);
    let (browser, files) = ("app.zen_browser.zen.desktop", "org.example.Files.desktop");
    want.extend(["inode/directory", "application/zip"].map(|kind| (kind, files.into())));
    let mut cache = String::from("[MIME Cache]\n");
    for (kind, app) in &want {
        let first = if app == files { files } else { browser };
        cache += &format!("{kind}={first};{app};\n");
        for app in [first, app] {
            let entry = "[Desktop Entry]\nType=Application\nName=App\nExec=/usr/bin/true %u\n";
            t.put(&format!("applications/{app}"), entry);
        }
    }
    t.put("applications/mimeinfo.cache", &cache);
    t.link("mime", "/usr/share/mime");
    let kinds: Vec<&str> = want.iter().map(|(kind, _)| *kind).collect();
    let session = "XDG_CURRENT_DESKTOP=Hyprland XDG_CONFIG_DIRS=REPO/etc/xdg XDG_DATA_DIRS=@/";
    let opens = || t.run("opens", &kinds, session).ok();
    // The control: without the MiOS list the browser gets them all.
    assert_eq!(opens()?.matches(browser).count(), want.len() - 2);
    t.put("applications/hyprland-mimeapps.list", list);
    let apps: String = want.iter().map(|(_, app)| format!("{app}\n")).collect();
    assert_eq!(opens()?, apps);
    Ok(())
}

/// The section that brings what the media keys, the launcher, the fonts and the games need.
const PACKAGES: &str = "hyprland playerctl
gnome-core-apps htop mc ranger ncdu lazygit NetworkManager-tui
gnome google-noto-color-emoji-fonts google-noto-sans-cjk-vf-fonts
steam vkBasalt";

fn desktop_programs() -> Check {
    let packages = |section: &str| strings(&["packages", section, "pkgs"]);
    for (section, wanted) in PACKAGES.lines().filter_map(|line| line.split_once(' ')) {
        for name in wanted.split(' ') {
            assert!(packages(section).contains(&name), "{section} lacks {name}");
            // automation/05-repos.sh stops the build when a package of utils is missing.
            assert!(!packages("utils").contains(&name), "{name}");
        }
    }
    assert!(!packages("steam").contains(&"wine-staging"));
    let keys = setting(&["keybindings", "global", "action_argv"]).to_string();
    let tuis = setting(&["terminal", "tuis"]).to_string();
    has(&keys, &["playerctl\""])?;
    for program in ["htop", "mc", "ranger", "ncdu", "lazygit", "nmtui"] {
        has(&tuis, &[&format!("argv = [\"{program}\"")])?;
    }
    let pinned = strings(&["theme", "shell", "dock_pinned"]);
    for app in setting(&["desktop", "apps"]).as_array().unwrap() {
        if app.get("role") == Some(&"file-manager".into()) {
            assert!(pinned.contains(&app["id"].as_str().unwrap()), "{app}");
        }
    }
    let stage = "install_packages \"steam\"\ninstall_packages \"docgen\"\ninstall_packages \"nut\"";
    has_lines(text("automation/21-virt.sh"), stage)
}

const THEME: &str = "MIOS_THEME_OUT_DIR=@/theme MIOS_DOTFILES_RENDER=@/render MIOS_VENDOR_TOML=REPO/usr/share/mios/mios.toml MIOS_HOST_TOML=@/host.toml MIOS_USER_TOML=/absent MIOS_DB_AUTHORITATIVE=0 MIOS_THEME_JSON=@/theme/theme.json MIOS_ICON_DIR=@/icons";

fn accent_icons() -> Check {
    let t = Tree::new(&["icons"]);
    let icons = |host: &str| -> Outcome<BTreeMap<String, String>> {
        t.put("host.toml", host);
        let sync = ["usr/libexec/mios/mios-sync-theme", "--bridge-only"];
        t.with(run("bash").args(sync), THEME).ok()?;
        t.with(miosd("mios-generate-icons"), THEME).ok()?;
        let mut icons = BTreeMap::new();
        let folders = ["icons/apps/scalable", "icons/status/scalable"];
        for icon in folders
            .iter()
            .flat_map(|f| fs::read_dir(t.at(f)).unwrap().flatten())
        {
            let name = icon.file_name().into_string().unwrap();
            icons.insert(name, fs::read_to_string(icon.path())?);
        }
        Ok(icons)
    };
    let early = t.with(miosd("mios-generate-icons"), THEME);
    early.refused("cannot load resolved palette")?;
    assert!(!t.at("icons").exists());
    let default = icons("")?;
    let mut changed = icons("[colors]\naccent = \"#C248A6\"\n")?;
    let accent = setting(&["colors", "accent"]);
    has(&default["mios-auditor.svg"], &[&format!("stroke={accent}")])?;
    let dark = "fill=\"#612453\"";
    has(&changed["mios-auditor.svg"], &["stroke=\"#C248A6\"", dark])?;
    has(&changed["hwinfo.svg"], &[dark])?;
    changed.retain(|name, icon| default.get(name) != Some(icon));
    assert!(changed.keys().eq(["hwinfo.svg", "mios-auditor.svg"]));
    Ok(())
}

fn glyphs() -> Check {
    let catalog = "usr/share/mios/theme/application-glyphs.json";
    let icon = |name: &str| {
        format!("usr/share/icons/hicolor/scalable/actions/mios-app-{name}-symbolic.svg")
    };
    let glyphs = &serde_json::from_str::<Value>(text(catalog))?["glyphs"];
    let web = text("usr/lib/mios/ts/portal/application-glyphs-generated.ts");
    let web = web.split_once("const GLYPHS = ").unwrap().1;
    let web: Value = serde_json::from_str(web.split_once(";\n").unwrap().0)?;
    let view = "viewBox=\"0 0 24 24\"";
    let decorative = "stroke=\"currentColor\" aria-hidden=\"true\" focusable=\"false\"";
    let glyphs = glyphs.as_object().unwrap();
    for (name, paths) in glyphs {
        let paths = paths.as_array().unwrap().iter();
        let paths: String = paths.map(|path| format!("<path d={path}/>")).collect();
        let body = format!(">{paths}</svg>");
        has(text(&icon(name)), &[&body, view])?;
        has(web[name].as_str().unwrap(), &[&body, view, decorative])?;
    }
    let shapes: BTreeSet<_> = glyphs.values().map(Value::to_string).collect();
    assert_eq!(shapes.len(), glyphs.len());
    // Both renderers accept what is checked in. The Python one refuses an edit and keeps it.
    let native = native("mios-gen").args(["render-application-glyphs.py"]);
    native.args(["--check"]).ok()?;
    let render = || run("python3").args(["tools/render-application-glyphs.py"]);
    render().args(["--check"]).ok()?;
    let t = Tree(tree(&[catalog]));
    let render = || render().args(["--root", &t.fill("@/")]);
    render().ok()?;
    render().args(["--check"]).ok()?;
    t.put(&icon("mic"), "<svg/>");
    let edited = render().args(["--check"]);
    edited.refused("mios-app-mic-symbolic.svg")?;
    assert_eq!(t.get(&icon("mic")), "<svg/>");
    // It refuses markup and malformed paths, and a key given twice.
    for bad in [
        "M2 2\"/><script>",
        "M2 2Q3 4 5 6",
        "M2 2A3 3 0 2 1 4 4",
        "M2 2L4",
    ] {
        let mut broken: Value = serde_json::from_str(text(catalog))?;
        broken["glyphs"]["mic"] = json!([bad]);
        t.put(catalog, &broken.to_string());
        render().refused("invalid application glyph: mic")?;
    }
    t.put(catalog, r#"{"version":1,"version":2}"#);
    render().refused("duplicate key: version")?;
    Ok(())
}

pub const CASES: &[Case] = &[
    ("the broker starts a desktop app once", desktop_launch),
    ("mios-gen never starts an app twice", native_dispatch),
    ("the Windows executor's answer is kept", windows_executor),
    ("Windows never opens another app", windows_precedence),
    ("headless WSL keeps the visible session", headless_wsl),
    ("mios-find ranks by the settings", find_ranking),
    ("Flatpaks have the name people use", || {
        let t = Tree::new(&["flatpak"]);
        let apps = ["--category", "linux-flatpak", "--names"];
        let apps = run("usr/libexec/mios/mios-apps").args(apps);
        let apps = t.with(apps, "").ok()?;
        assert_eq!(apps.lines().count(), 2);
        has_lines(&apps, "calendar\nspotify")
    }),
    ("PortableApps gets a private menu", portable_apps_menu),
    ("Hyprland opens files with MiOS apps", default_apps),
    ("the desktop's programs are installed", desktop_programs),
    ("the accent reaches its icons only", accent_icons),
    ("web and desktop glyphs are the same", glyphs),
];
