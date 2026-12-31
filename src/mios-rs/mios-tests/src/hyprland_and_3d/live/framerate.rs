// AI-hint: Live tests of the frame rate policy: the power state's rates at the screen, glass, wallpaper and 3D view, and screen modes with their way back. The daemon's part also runs everywhere, against a stand-in compositor.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, src/mios-rs/miosd/src/framerate.rs, usr/share/mios/hyprland/plugins/mios-pacing, tests/fixtures/framerate/power-services.py
use super::*;
use regex::Regex;
use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::Arc,
};

/// Power state, its rate here and the divisor of its glass rate; the wallpaper has half the rate. A nested window gets
/// at most the rate of the desktop around it (60 when saving power), so these are below the shipped rates.
const TIERS: [(&str, u32, u32); 5] = [
    ("power-saver", 18, 3),
    ("balanced", 18, 3),
    ("battery", 24, 3),
    ("performance", 30, 3),
    ("gaming", 36, 2),
];
const FASTEST: f64 = 36.0;
const CAP: &str = "plugin:mios_pacing:max_fps";
const WALLPAPER: &str = "plugin:mios_pacing:wallpaper_fps";
const GLASS: [&str; 2] = [
    "plugin:hyprglass:layers:live_resample_fps",
    "plugin:hyprglass:windows:live_resample_fps",
];
const DESK: &str = "HEADLESS-DESK";
const NO_WAIT: &str = "[desktop.framerate]\nmodeset_hold_ms = 0\nmodeset_min_interval_s = 0\n";
const QML: &str = "/usr/lib64/qt6/bin/qml";
const FIXTURES: &str = "tests/fixtures/framerate";

/// A program of this checkout, else the installed one.
fn program(name: &str) -> Fallible<PathBuf> {
    let ours = std::env::var_os("MIOS_NATIVE_BIN_DIR").map(|dir| PathBuf::from(dir).join(name));
    let path = ours.filter(|path| path.is_file());
    let path = path.unwrap_or_else(|| Path::new("/usr/bin").join(name));
    needs_path(&path)?;
    Ok(path)
}
/// A Python with the D-Bus bindings, for the stand-in services.
fn python() -> Fallible<&'static str> {
    needs(&["dbus-daemon"])?;
    let works = |python: &&str| {
        let mut import = Command::new(python);
        let done = import.args(["-Ic", "import gi.repository.Gio"]).output();
        done.is_ok_and(|done| done.status.success())
    };
    let known = ["python3", "/usr/bin/python3", "/usr/bin/python3.12"];
    let lost = || skip("needs Python with gi (python3-gobject)").unwrap_err();
    known.into_iter().find(works).ok_or_else(lost)
}
/// The entry of a list whose `key` is `name`.
fn named(list: &Value, key: &str, name: &str) -> Value {
    let mut list = list.as_array().into_iter().flatten();
    let one = list.find(|one| one[key] == name);
    one.cloned().unwrap_or(Value::Null)
}
fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(Value::Null)
}
/// A program that runs in this desktop until it is ended; what it says is added to the file.
fn begin(command: &mut Command, log: &Path) -> Fallible<Child> {
    let log = fs::File::options().create(true).append(true).open(log)?;
    Ok(command.stdout(log.try_clone()?).stderr(log).spawn()?)
}

/// The frame rate daemon of a compositor, on a private bus with stand-in power services and private settings.
struct Rates {
    host: Host,
    dir: PathBuf,
    /// The largest rate of the screen.
    max: u32,
    bus: Child,
    services: Option<Child>,
    daemon: Option<Child>,
}
impl Rates {
    fn new(mut host: Host, out: &Path, max: u32) -> Fallible<Rates> {
        let (python, dir) = (python()?, out.join("rates"));
        fs::create_dir_all(dir.join("user.d"))?;
        let at = |name: &str| dir.join(name).display().to_string();
        let address = format!("unix:path={}", at("bus"));
        for (name, value) in [
            ("MIOS_ROOT", repo().display().to_string()),
            ("MIOS_HOST_TOML", at("absent")),
            ("MIOS_HOST_TOML_D", at("absent")),
            ("MIOS_USER_TOML", at("absent")),
            ("MIOS_USER_TOML_D", at("user.d")),
            ("XDG_STATE_HOME", at("state")),
            ("DBUS_SYSTEM_BUS_ADDRESS", address.clone()),
            ("DBUS_SESSION_BUS_ADDRESS", address.clone()),
        ] {
            host.env.insert(name.into(), value);
        }
        let (mut bus, mut services) = (host.command("dbus-daemon"), host.command(python));
        let fixtures = repo().join(FIXTURES);
        bus.arg("--nofork").arg("--address").arg(&address);
        bus.arg("--config-file").arg(fixtures.join("bus.conf"));
        let bus = begin(&mut bus, &dir.join("bus.log"))?;
        #[rustfmt::skip]
        let mut rates = Rates { host, dir, max, bus, services: None, daemon: None };
        let there = || rates.dir.join("bus").exists().then_some(());
        wait(10.0, there).ok_or("the bus did not start")?;
        services.arg("-I").arg(fixtures.join("power-services.py"));
        services.arg(&address).stdin(Stdio::piped());
        let log = rates.dir.join("services.log");
        rates.services = Some(begin(&mut services, &log)?);
        let told = || fs::read_to_string(&log).unwrap_or_default();
        let ready = || told().contains("ready").then_some(());
        wait(10.0, ready).ok_or("the power services did not start")?;
        Ok(rates)
    }
    /// Tells the stand-in services: "profile balanced", "battery true", "games 1", "tuned mios-host".
    fn power(&mut self, line: &str) -> Check {
        let services = self.services.as_mut().ok_or("no services")?;
        Ok(writeln!(services.stdin.as_mut().unwrap(), "{line}")?)
    }
    fn start(&mut self, env: &[(&str, &str)]) -> Check {
        let mut daemon = self.host.command(program("miosd")?);
        daemon
            .args(["framerate", "serve"])
            .envs(env.iter().copied());
        let daemon = begin(&mut daemon, &self.dir.join("daemon.log"))?;
        let pid = daemon.id();
        self.daemon = Some(daemon);
        wait(15.0, || (self.state()["pid"] == pid).then_some(()))
            .ok_or_else(|| format!("the daemon did not start: {}", self.log(0)))?;
        Ok(())
    }
    fn signal(&self, name: &str) {
        signal(self.daemon.as_ref().unwrap().id(), name);
    }
    fn stop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            signal(daemon.id(), "CONT");
            end(&mut daemon, 15.0);
        }
    }
    fn left_nothing(&self) {
        assert!(self.state().is_null(), "a stopped daemon left its state");
        assert_eq!(self.option(WALLPAPER), Some(0));
    }
    /// What the daemon wrote after the first `from` bytes.
    fn log(&self, from: usize) -> String {
        let log = fs::read_to_string(self.dir.join("daemon.log")).unwrap_or_default();
        log.get(from..).unwrap_or_default().into()
    }
    /// Waits until the daemon has logged this pattern.
    fn logged(&self, from: usize, pattern: &str) -> Fallible<Vec<String>> {
        let pattern = Regex::new(pattern)?;
        let found = wait(15.0, || {
            let log = self.log(from);
            let found = pattern.captures(&log)?;
            let text = |group: Option<regex::Match>| group.map_or("", |m| m.as_str()).to_string();
            Some(found.iter().map(text).collect())
        });
        found.ok_or_else(|| format!("no {pattern} in: {}", self.log(from)).into())
    }
    fn state(&self) -> Value {
        read_json(&self.runtime().join("state.json"))
    }
    fn runtime(&self) -> PathBuf {
        Path::new(&self.host.env["XDG_RUNTIME_DIR"]).join("mios/framerate")
    }
    /// The switch that waits for an answer.
    fn pending(&self) -> Option<Value> {
        let file = read_json(&self.runtime().join("revert.json"));
        file["deadline_unix"].is_number().then_some(file)
    }
    fn answers(&self) -> Value {
        read_json(&self.dir.join("state/mios/framerate/mode-confirm.json"))
    }
    /// `miosd framerate ARGS` with the daemon's settings.
    fn cli(&self, args: &[&str]) -> Fallible<Run> {
        let env = self.host.env.iter();
        let start = run(program("miosd")?).args(["framerate"]).args(args);
        Ok(env.fold(start, |run, (name, value)| run.env(name, value)))
    }
    fn settings(&self, text: &str) {
        write(&self.dir.join("user.d/70-case.toml"), text);
    }
    fn option(&self, name: &str) -> Option<i64> {
        self.host.json(&format!("getoption {name}"))["int"].as_i64()
    }
    fn screen(&self, name: &str) -> Value {
        named(&self.host.json("monitors"), "name", name)
    }
    fn shows(&self, name: &str, hz: f64, seconds: f64) -> Check {
        let now = || self.screen(name)["refreshRate"].as_f64().unwrap_or(0.0);
        let there = wait(seconds, || ((now() - hz).abs() < 0.5).then_some(()));
        Ok(there.ok_or_else(|| format!("{name} shows {} Hz, not {hz}: {}", now(), self.log(0)))?)
    }
    /// Rate, cap, glass rate and wallpaper rate of a tier.
    fn wanted(&self, tier: &str) -> [u32; 4] {
        match TIERS.iter().find(|one| one.0 == tier) {
            Some((_, hz, glass)) => [*hz, *hz, hz / glass, hz / 2],
            None => [self.max, 0, self.max / 2, self.max],
        }
    }
    /// Waits for the tier; the daemon, the pacing plugin and the glass must then have its rates.
    fn reaches(&self, tier: &str) -> Fallible<[u32; 4]> {
        let reached = || Some(self.state()).filter(|state| state["tier"] == tier);
        let state = wait(15.0, reached)
            .ok_or_else(|| format!("{tier} not reached: {}{}", self.state(), self.log(0)))?;
        let want = self.wanted(tier);
        let keys = ["desktop_hz", "cap_hz", "glass_fps", "wallpaper_fps"];
        let told = json!([keys.map(|key| &state[key]), state["wallpaper_paced"]]);
        assert_eq!(told, json!([want, true]), "{tier}: {state}");
        let [_, cap, glass, wallpaper] = want.map(i64::from);
        let options = [CAP, WALLPAPER, GLASS[0], GLASS[1]].map(|name| self.option(name));
        let wanted = [cap, wallpaper, glass, glass].map(Some);
        assert_eq!(options, wanted, "{tier}: cap, wallpaper, glass");
        Ok(want)
    }
    /// The opt-in to no cap, without telling the desktop's own daemon.
    fn unlocked(&self, on: &str) -> Check {
        self.cli(&["set-unlocked", on, "--no-reload"])?.ok()?;
        self.signal("HUP");
        Ok(())
    }
}
impl Drop for Rates {
    fn drop(&mut self) {
        self.stop();
        for child in self.services.iter_mut().chain([&mut self.bus]) {
            end(child, 3.0);
        }
    }
}

/// Every power signal moves the tier, and the rates follow; `seen` looks at each tier while it lasts.
fn follow_the_power(rates: &mut Rates, seen: &dyn Fn(&Rates, &str, [u32; 4]) -> Check) -> Check {
    for (line, tier) in [
        ("profile balanced", "balanced"),
        ("profile performance", "performance"),
        ("games 1", "gaming"),
        ("games 0", "performance"),
        ("battery true", "battery"),
        ("unlocked on", "unlocked"),
        ("unlocked off", "battery"),
        ("battery false", "performance"),
        ("profile power-saver", "power-saver"),
        // Without the power profile service, TuneD's own profile decides.
        ("tuned mios-host-performance", "performance"),
        ("tuned mios-host", "balanced"),
        ("tuned mios-host-powersave", "power-saver"),
        ("profile balanced", "balanced"),
        ("profile power-saver", "power-saver"),
    ] {
        let from = rates.log(0).len();
        match line.split_once(' ') {
            Some(("unlocked", on)) => rates.unlocked(on)?,
            _ => rates.power(line)?,
        }
        if line == "games 0" {
            pause(1.0);
            assert_eq!(rates.state()["tier"], "gaming", "it holds for 3 s");
        }
        let want = rates.reaches(tier).map_err(|e| format!("{line}: {e}"))?;
        if let Some(("tuned", name)) = line.split_once(' ') {
            // An unknown profile would also give the balanced tier.
            let read = format!(r#"profile Some\("{tier}"\) via com\.redhat\.tuned \({name}\)"#);
            rates.logged(from, &read)?;
        } else if line != "battery false" {
            seen(rates, tier, want).map_err(|e| format!("{line}: {tier}: {e}"))?;
        }
    }
    Ok(())
}

/// A new mode goes back unless it is confirmed, a confirmed one stays, and a stopped daemon leaves nothing behind.
fn new_modes_need_an_answer(rates: &mut Rates, seconds: u32) -> Check {
    let limit = f64::from(seconds);
    rates.shows(DESK, 144.0, 10.0)?;
    rates.settings(&format!(
        r#"{NO_WAIT}mechanism = "mode"
exclude_prefixes = ["WAYLAND-"]
mode_confirm_s = {seconds}
tiers.power-saver.desktop_hz = 60
tiers.performance.desktop_hz = 90
"#
    ));
    let modes = format!("{DESK}=1920x1080@60,1920x1080@100,1920x1080@144");
    rates.start(&[("MIOS_FRAMERATE_TEST_MODES", &modes)])?;
    let asks = |rates: &Rates, asks: bool| {
        let settled = || (rates.pending().is_some() == asks).then_some(());
        let told = || format!("waits for an answer: {}: {}", !asks, rates.log(0));
        wait(4.0, settled).ok_or_else(told)
    };
    let says = |rates: &Rates, args: &[&str], text: &str| has(&rates.cli(args)?.ok()?, &[text]);

    rates.shows(DESK, 60.0, 12.0)?;
    let switched = Instant::now();
    asks(rates, true)?;
    let waiting = format!("waiting for confirmation: {DESK} 1920x1080@60");
    says(rates, &["status"], &waiting)?;
    rates.shows(DESK, 144.0, limit + 7.0)?;
    let waited = switched.elapsed().as_secs_f64() - limit;
    assert!((-1.0..=2.5).contains(&waited), "{waited} s late");
    asks(rates, false)?;
    let declined = rates.answers()["declined"].clone();
    assert!(declined.get(0).is_some(), "{declined}");
    has(&rates.log(0), &["not confirmed within the deadline"])?;
    pause(8.0);
    rates.shows(DESK, 144.0, 0.0)?;
    let how = &rates.state()["outputs"][DESK]["mechanism"];
    assert_eq!(how, "uncapped");
    says(rates, &["status"], "no automatic modesets (not confirmed)")?;

    says(rates, &["confirm-mode", "--reset"], "forgot the confirmed")?;
    rates.shows(DESK, 60.0, 12.0)?;
    asks(rates, true)?;
    says(rates, &["confirm-mode"], "keeping 1920x1080@60")?;
    pause(limit + 2.0);
    rates.shows(DESK, 60.0, 0.0)?;
    asks(rates, false)?;
    let confirmed = rates.answers()["confirmed"].to_string();
    has(&confirmed, &["\"1920x1080@60"])?;
    rates.power("profile performance")?;
    rates.shows(DESK, 100.0, 15.0)?;
    asks(rates, true)?;
    says(rates, &["confirm-mode"], "keeping 1920x1080@100")?;
    asks(rates, false)?;
    // It was confirmed before, so nothing is asked and there is nothing to answer.
    rates.power("profile power-saver")?;
    rates.shows(DESK, 60.0, 15.0)?;
    pause(1.0);
    let nothing = "no display mode is waiting for confirmation";
    rates.cli(&["confirm-mode"])?.refused(nothing)?;
    let from = rates.log(0).len();
    rates.stop();
    rates.shows(DESK, 144.0, 6.0)?;
    rates.left_nothing();
    let back = "restoring the mode it had before the frame-rate policy";
    has(&rates.log(from), &[back])
}

/// The data a screen gives about itself: one timing at this size and 60 Hz, and a range of 20 to 60 Hz.
fn screen_data(width: u64, height: u64) -> Vec<u8> {
    let clock = (60 * (width + 160) * (height + 40) + 5000) / 10000;
    let [clock, x, y] = [clock, width, height].map(u64::to_le_bytes);
    let mut data = vec![0; 128];
    data[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    data[18..20].copy_from_slice(&[1, 4]);
    data[54..58].copy_from_slice(&[clock[0], clock[1], x[0], 160]);
    data[58..62].copy_from_slice(&[x[1] << 4, y[0], 40, y[1] << 4]);
    data[62..65].copy_from_slice(&[48, 32, 0x35]);
    data[71] = 0x1e;
    let range = *b"\0\0\0\xfd\0\x14\x3c\x1e\xa0\x14\x01\n      ";
    data[72..90].copy_from_slice(&range);
    (data[93], data[111]) = (0x10, 0x10);
    data[127] = data.iter().fold(0u8, |sum, byte| sum.wrapping_sub(*byte));
    data
}

/// A slower timing made from the screen's own data is tried once and undone, and the way back is a mode the screen has.
fn slower_timings_are_undone(rates: &mut Rates, name: &str) -> Check {
    let screen = rates.screen(name);
    let [width, height] = ["width", "height"].map(|key| screen[key].as_u64().unwrap());
    let base = screen["refreshRate"].as_f64().unwrap();
    let size = format!("{width}x{height}");
    let file = rates.dir.join("screen.edid").display().to_string();
    fs::write(&file, screen_data(width, height))?;
    let data = format!("{name}={file}");
    let data = ("MIOS_FRAMERATE_TEST_EDID", data.as_str());
    let hz = rates.wanted("performance")[0];
    let modes = |kind: &str| format!("{NO_WAIT}mode_outputs = [\"{name}\"]\nmodes = \"{kind}\"\n");
    let judged = r"(verified after|not verified within) \d+ ms";
    rates.power("profile performance")?;

    // Asked for the screen's own modes only, the daemon makes no timing.
    rates.settings(&modes("advertised"));
    rates.start(&[data])?;
    rates.reaches("performance")?;
    pause(4.0);
    lacks(&(rates.log(0) + &rates.state().to_string()), &["modeline"])?;

    let args = format!("modeline {name} --size {size} --hz {hz} --json --edid");
    let args: Vec<&str> = args.split(' ').chain([file.as_str()]).collect();
    let line: Value = serde_json::from_str(&rates.cli(&args)?.ok()?)?;
    let line = line["modeline"].as_str().ok_or("no modeline")?;
    let from = rates.log(0).len();
    rates.settings(&modes("extended-vblank"));
    rates.cli(&["confirm-mode", "--reset"])?.ok()?;
    rates.signal("HUP");
    let verdict = rates.logged(from, judged)?;
    let switch = format!("-> {line}");
    has(&switch, &["-> modeline "])?;
    has(&rates.log(from), &[&format!("{switch} (a modeset")])?;
    if verdict[1].starts_with("not") {
        // Only a real screen takes such a timing.
        rates.shows(name, base, 6.0)?;
        rates.logged(from, &format!("blocklisting {}", regex::escape(line)))?;
        let from = rates.log(0).len();
        rates.signal("HUP");
        rates.logged(from, "SSOT reloaded")?;
        pause(5.0);
        lacks(&rates.log(from), &[&switch])?;
    } else {
        rates.shows(name, f64::from(hz), 0.0)?;
    }
    rates.stop();
    rates.shows(name, base, 8.0)?;

    // First the screen shows a mode it does not have, as after a timing set by hand. Then it lists no modes at all.
    let shown = format!("{size}@{base:.2}");
    let own = [50, 30].map(|hz| format!("{size}@{hz}.00"));
    let list = format!("{name}={}", own.join(","));
    for lists in [true, false] {
        fs::remove_dir_all(rates.dir.join("state"))?;
        let from = rates.log(0).len();
        let list = ("MIOS_FRAMERATE_TEST_MODES", list.as_str());
        rates.start(&[data, list][..1 + usize::from(lists)])?;
        let back = rates.logged(from, r"baseline (\S+)(.*)")?;
        assert_eq!(back[1] == shown, !lists, "{back:?}");
        assert_eq!(back[2].contains("does not advertise"), lists, "{back:?}");
        rates.logged(from, judged)?;
        if lists {
            let rule = r"mode (\S+) \(the configured rule's mode: it shows (\S+), .* -> ";
            let switch = rates.logged(from, rule)?;
            let known = own.contains(&back[1]) && own.contains(&switch[1]);
            assert!(known && switch[2] == shown, "{back:?} {switch:?}");
        }
        rates.stop();
    }
    rates.shows(name, base, 8.0)
}

/// A compositor that only answers: it keeps the rates it is sent, and a headless screen takes any plain mode.
fn stand_in_desktop(dir: &Path) -> Fallible<Host> {
    let (answers, sockets) = (dir.join("answers"), dir.join("hypr/stand-in"));
    fs::create_dir_all(&sockets)?;
    let mut screens = json!([
        {"name": "WAYLAND-1", "width": 1280, "height": 800, "refreshRate": 60.0, "vrr": true},
        {"name": DESK, "width": 1920, "height": 1080, "refreshRate": 144.0, "vrr": true, "make": "x"},
    ]);
    let folder = answers.clone();
    let answer = move |what: &str, value: Value| {
        write(&folder.join("next"), &value.to_string());
        fs::rename(folder.join("next"), folder.join(what)).unwrap();
    };
    let plugins = json!([{"name": "mios-pacing"}, {"name": "hyprglass"}]);
    answer("monitors", screens.clone());
    answer("plugin list", plugins);
    answer("mios-pacing status", json!({"wallpaper_hooked": true}));
    let options = [CAP, WALLPAPER, GLASS[0], GLASS[1]];
    for name in options {
        answer(&format!("getoption {name}"), json!({"int": 0}));
    }
    let events = UnixListener::bind(sockets.join(".socket2.sock"))?;
    let calls = UnixListener::bind(sockets.join(".socket.sock"))?;
    let listeners = Arc::new(Mutex::new(Vec::new()));
    let open = listeners.clone();
    thread::spawn(move || {
        let listens = |call| open.lock().unwrap().push(call);
        events.incoming().for_each(listens);
    });
    let sent = Regex::new(r"(max_fps|wallpaper_fps|live_resample_fps) = (\d+)")?;
    let mode = Regex::new(r"output = 'HEADLESS-[^']+', mode = '\d+x\d+@([\d.]+)'")?;
    let mut serve = move |text: &str| {
        if text == "hang up" {
            listeners.lock().unwrap().clear();
        }
        if let Some(what) = text.strip_prefix("j/") {
            let file = answers.join(what.trim_end_matches(" all"));
            return fs::read_to_string(file).unwrap_or("{}".into());
        }
        for new in sent.captures_iter(text) {
            let own = |name: &&&str| name.rsplit(':').next() == Some(&new[1]);
            let value = json!({"int": new[2].parse::<u32>().unwrap()});
            for name in options.iter().filter(own) {
                answer(&format!("getoption {name}"), value.clone());
            }
        }
        if let Some(new) = mode.captures(text) {
            screens[1]["refreshRate"] = json!(new[1].parse::<f64>().unwrap());
            answer("monitors", screens.clone());
        }
        "ok".into()
    };
    thread::spawn(move || {
        for mut call in calls.incoming().flatten() {
            let mut text = vec![0; 65536];
            let length = call.read(&mut text).unwrap_or(0);
            let reply = serve(&String::from_utf8_lossy(&text[..length]));
            call.write_all(reply.as_bytes()).ok();
        }
    });
    let bin = dir.join("bin");
    let home = dir.display().to_string();
    let hyprctl = "#!/bin/sh\nshift\ncat \"$HOME/answers/$*\"\n";
    let systemctl = "#!/bin/sh\necho \"$*\" >> \"$HOME/told\"\nexit 3\n";
    stand_in(&bin, "hyprctl", hyprctl);
    stand_in(&bin, "systemctl", systemctl);
    let settings = dir.join("mios.toml");
    write(&settings, &small_rates().settings);
    let env = [
        ("PATH", format!("{home}/bin:{}", std::env::var("PATH")?)),
        ("XDG_RUNTIME_DIR", home.clone()),
        ("HOME", home),
        ("HYPRLAND_INSTANCE_SIGNATURE", "stand-in".into()),
        ("MIOS_VENDOR_TOML", settings.display().to_string()),
    ];
    let env = env.map(|(name, value)| (name.into(), value)).into();
    Ok(Host {
        env,
        launcher: PathBuf::new(),
    })
}

/// What the pacing plugin says about a screen at one moment. The rates are over its last second.
#[derive(Clone, Debug)]
struct Reading {
    fps: f64,
    /// Frames put off for the cap, a second, since the reading before.
    put_off: f64,
    wallpaper: Option<f64>,
    /// Frame callbacks of the wallpaper held back since the reading before.
    held: f64,
}
fn readings(rates: &Rates, screen: &str, seconds: f64) -> Fallible<Vec<Reading>> {
    let look = || {
        let all = rates.host.json("mios-pacing status");
        let of = |list: &str, key: &str| named(&all[list], key, screen);
        let of = (of("outputs", "name"), of("wallpapers", "output"));
        (Instant::now(), of.0, of.1)
    };
    let (mut old, mut found) = (look(), Vec::new());
    for _ in 0..(seconds * 2.0) as u32 {
        pause(0.5);
        let new = look();
        let grown = |new: &Value, old: &Value| new.as_f64().zip(old.as_f64()).map(|n| n.0 - n.1);
        let put_off = grown(&new.1["deferred"], &old.1["deferred"]).unwrap_or(0.0);
        let fps = new.1["rendered_fps"].as_f64();
        found.push(Reading {
            fps: fps.ok_or("the pacing plugin does not know the screen")?,
            put_off: put_off / (new.0 - old.0).as_secs_f64(),
            wallpaper: new.2["callbacks_fps"].as_f64(),
            held: grown(&new.2["held"], &old.2["held"]).unwrap_or(0.0),
        });
        old = new;
    }
    Ok(found)
}
fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut values: Vec<f64> = values.collect();
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}
fn wallpaper(seen: &[Reading]) -> Option<f64> {
    median(seen.iter().filter_map(|one| one.wallpaper))
}
fn near(what: &str, got: f64, want: f64, room: f64) -> Check {
    match (got - want).abs() <= room {
        true => Ok(()),
        false => Err(format!("{what} at {got:.1} a second, not {want}").into()),
    }
}
/// The cap holds: never above it, and at it whenever the windows ask for more. A window that stalls is not the cap's
/// fault, so only readings with at least half of the possible put-off frames count for "at it".
fn cap_holds(cap: u32, max: u32, seen: &[Reading]) -> Check {
    let cap = f64::from(cap);
    if let Some(over) = seen.iter().find(|one| one.fps > cap * 1.03 + 1.0) {
        return Err(format!("{over:?} is above the cap {cap}").into());
    }
    let middle = median(seen.iter().map(|one| one.fps)).ok_or("no readings")?;
    if !(cap * 0.8..=cap * 1.03 + 0.5).contains(&middle) {
        return Err(format!("the screen runs at {middle}, not at the cap {cap}").into());
    }
    let least = ((f64::from(max) - cap) * 0.5).max(5.0);
    let limited = seen.iter().filter(|one| one.put_off >= least);
    let held = median(limited.map(|one| one.fps)).ok_or("the cap never held a frame back")?;
    near("the screen", held, cap, (cap * 0.05).max(1.0))
}
fn wallpaper_at(rate: u32, seen: &[Reading]) -> Check {
    let want = f64::from(rate);
    let got = wallpaper(seen).ok_or("no wallpaper")?;
    let room = (want * 0.12).max(1.5).min(want * 0.1 + 1.0);
    near("the wallpaper", got, want, room)
}

/// The 3D view's status file as one table of numbers for each report.
type Report = HashMap<String, f64>;
fn reports(text: &str) -> Vec<Report> {
    let number = Regex::new(r"([\w/]+)=([\d.e+-]+)").unwrap();
    let kept = Regex::new("^(--- frame|render:|pacing:|active=)").unwrap();
    let mut all: Vec<Report> = Vec::new();
    for line in text.lines().filter(|line| kept.is_match(line)) {
        if line.starts_with("---") {
            all.push(HashMap::new());
        }
        let pairs = number.captures_iter(line);
        let pairs = pairs.filter_map(|pair| Some((pair[1].into(), pair[2].parse().ok()?)));
        if let Some(last) = all.last_mut() {
            last.extend(pairs);
        }
    }
    let whole = |one: &Report| {
        ["t", "fps", "glassDue"]
            .iter()
            .all(|key| one.contains_key(*key))
    };
    all.retain(|one| whole(one) && one.get("active") != Some(&0.0));
    all
}
/// Frames, glass refreshes and wallpaper captures of the 3D view a second. Its own fps is a smoothed 1/dt, which
/// reads too high for uneven frames.
fn view_rates(all: &[Report]) -> Fallible<[f64; 3]> {
    if all.len() < 5 {
        return Err(format!("the 3D view wrote only {} reports", all.len()).into());
    }
    let grown = |key: &str| all[all.len() - 1][key] - all[0][key];
    let (time, glass) = (grown("t"), grown("glassDue"));
    let captured = |two: &[Report]| two[1]["domeCapture/s"] * (two[1]["t"] - two[0]["t"]);
    let captured: f64 = all.windows(2).map(captured).sum();
    let frames = glass + grown("glassKept");
    Ok([frames / time, glass / time, captured / time])
}
/// The 3D view shows frames, refreshes its glass and captures the wallpaper at these rates.
fn view_at(got: [f64; 3], want: [u32; 3]) -> Check {
    let [hz, glass, wallpaper] = want.map(f64::from);
    near("the view", got[0], hz, hz * 0.05 + 1.0)?;
    near("its glass", got[1], glass, glass * 0.08 + 1.0)?;
    near("its wallpaper", got[2], wallpaper, wallpaper * 0.1 + 1.0)
}

/// The shipped settings with the rates above, a cap that also holds on a screen without variable refresh, and a
/// daemon that looks for changed rates every 10 s.
fn small_rates() -> Plan {
    let mut plan = Plan::default().set("desktop.framerate", "self_check_s", "10");
    let strict = "\nrequire_vrr = true ";
    assert_eq!(plan.settings.matches(strict).count(), 1);
    plan.settings = plan.settings.replace(strict, "\nrequire_vrr = false ");
    for (tier, hz, _) in TIERS {
        let table = format!("desktop.framerate.tiers.{tier}");
        plan = plan.set(&table, "desktop_hz", &hz.to_string());
    }
    plan
}
fn session() -> Fallible<Session> {
    needs(&["flock", "alacritty", "bwrap", "quickshell"])?;
    python()?;
    needs_path(QML)?;
    needs_path("/usr/share/mios/wallpaper/Host.qml")?;
    needs_path("/usr/lib64/mios/hyprglass.so")?;
    program("miosd")?;
    program("mios-wallpaperd")?;
    let mut plan = small_rates().env("MIOS_USER_TOML_D", "/nonexistent");
    for (name, plugin) in [("PACING", "mios-pacing"), ("HYPR3D", "hypr3d")] {
        let own = std::env::var(format!("MIOS_{name}_SO"));
        let path = own.unwrap_or(format!("/usr/lib64/mios/{plugin}.so"));
        needs_path(&path)?;
        let table = format!("desktop.hyprland.{plugin}");
        plan = plan.set(&table, "path", &format!("{path:?}"));
    }
    plan.open()
}
fn session_rates(session: &Session) -> Fallible<(Rates, String)> {
    let screen = session.monitor();
    let max = screen["refreshRate"].as_f64().ok_or("no refresh rate")?;
    let rates = Rates::new(session.host.clone(), &session.out, max.round() as u32)?;
    Ok((rates, screen["name"].as_str().ok_or("no name")?.into()))
}
/// A window and the wallpaper, which ask for every frame.
fn keep_busy(session: &mut Session, rates: &Rates) -> Fallible<[u32; 2]> {
    let mut wallpaper = rates.host.command(program("mios-wallpaperd")?);
    let mut spinner = rates.host.command(QML);
    spinner.arg(repo().join(FIXTURES).join("spinner.qml"));
    spinner.env("QT_QPA_PLATFORM", "wayland");
    spinner.env("QT_NO_XDG_DESKTOP_PORTAL", "1");
    let started = [
        session.start("spinner", &mut spinner)?,
        session.start("wallpaper", wallpaper.arg("host"))?,
    ];
    let mapped = || {
        let papers = &session.json("mios-pacing status")["wallpapers"];
        papers.get(0).and(session.window("mios-fr-anim"))
    };
    wait(20.0, mapped).ok_or("the window or the wallpaper did not appear")?;
    Ok(started)
}

/// The meters agree with the tier the desktop is in.
fn meters_agree(rates: &Rates, screen: &str, tier: &str, rate: [u32; 4]) -> Check {
    pause(2.0);
    let seen = readings(rates, screen, 6.0)?;
    wallpaper_at(rate[3], &seen)?;
    if tier != "unlocked" {
        let held: f64 = seen.iter().map(|one| one.held).sum();
        assert!(held > 0.0, "nothing holds the wallpaper back");
        return cap_holds(rate[1], rates.max, &seen);
    }
    let fps = median(seen.iter().map(|one| one.fps)).unwrap_or(0.0);
    assert!(fps > FASTEST * 1.1, "{fps} without a cap");
    let paper = wallpaper(&seen).unwrap_or(0.0);
    assert!(paper > FASTEST / 2.0 * 1.5, "the wallpaper: {paper}");
    let all = rates.host.json("mios-pacing status");
    assert_eq!(named(&all["outputs"], "name", screen)["uncapped"], "no cap");
    Ok(())
}
fn desktop_rates() -> Check {
    let mut session = self::session()?;
    let (mut rates, screen) = session_rates(&session)?;
    rates.start(&[])?;
    keep_busy(&mut session, &rates)?;
    has(&session.ctl(&["plugin", "list"]), &["mios-pacing"])?;
    let steps = Regex::new(r"step rate \S+ -> (\d+)")?;
    follow_the_power(&mut rates, &|rates, tier, rate| {
        meters_agree(rates, &screen, tier, rate)?;
        // It logs only a change, and to no cap is always one.
        let log = session.log("wallpaper");
        let step = steps.captures_iter(&log).last();
        let right = step.map_or(tier != "unlocked", |step| step[1] == rate[3].to_string());
        assert!(right, "{log}");
        Ok(())
    })?;
    has(&session.log("wallpaper"), &["compositor pacing on"])?;

    rates.power("profile performance")?;
    rates.reaches("performance")?;
    session.ctl(&["reload"]);
    pause(2.0);
    let after = rates.reaches("performance");
    after.map_err(|e| format!("after a reload: {e}"))?;
    rates.power("profile power-saver")?;
    let [.., glass, rate] = rates.reaches("power-saver")?;

    let repaired = |name: &str, value: u32| {
        let there = || (rates.option(name) == Some(value.into())).then_some(());
        wait(15.0, there).ok_or_else(|| format!("{name} was not repaired"))
    };
    session.eval("hl.plugin.hyprglass.config({layers = {live_resample_fps = 7}})")?;
    assert_eq!(rates.option(GLASS[0]), Some(7), "no new rate at run time");
    repaired(GLASS[0], glass)?;

    // Without the hold the wallpaper asks for about the screen's rate. The daemon sleeps, or it would repair that.
    rates.signal("STOP");
    session.eval("hl.config({plugin = {mios_pacing = {wallpaper_fps = 0}}})")?;
    pause(1.5);
    let free = wallpaper(&readings(&rates, &screen, 3.0)?).unwrap_or(0.0);
    rates.signal("CONT");
    assert!(free > f64::from(rate) * 1.6, "{free} without a hold");
    repaired(WALLPAPER, rate)?;
    // The wallpaper tries again 20 s after it saw no hold.
    let back = || wallpaper_at(rate, &readings(&rates, &screen, 3.0).ok()?).ok();
    wait(35.0, back).ok_or("the wallpaper did not come back to its rate")?;

    rates.stop();
    rates.left_nothing();
    let off = || {
        session
            .log("wallpaper")
            .contains("compositor pacing off")
            .then_some(())
    };
    wait(5.0, off).ok_or("the wallpaper did not go back to its own timer")?;
    drop(rates);
    session.close()
}

/// The 3D view's rates over 6 s once it has these settings, and all the screen's rates meanwhile.
fn measure(rates: &Rates, screen: &str, want: [u32; 3]) -> Fallible<([f64; 3], Vec<f64>)> {
    let private = Path::new(&rates.host.env["XDG_RUNTIME_DIR"]).join("private");
    let mut private = fs::read_dir(private)?.flatten().map(|file| file.path());
    let status = private.find(|path| path.to_string_lossy().ends_with("-hypr3d-status.txt"));
    let status = status.ok_or("the session has no status file of its own")?;
    let told = || {
        reports(&String::from_utf8_lossy(
            &fs::read(&status).unwrap_or_default(),
        ))
    };
    let keys = ["max_fps", "glass_fps", "live_fps"];
    let sent = || told().last().map(|one| keys.map(|key| one[key]));
    let there = || (sent()? == want.map(f64::from)).then_some(());
    wait(15.0, there).ok_or_else(|| format!("the view has {:?}, not {want:?}", sent()))?;
    pause(2.0);
    fs::write(&status, "")?;
    let seen = readings(rates, screen, 6.0)?;
    let all = told();
    let own = all.last().map_or(0.0, |one| one["fps"]);
    let most = f64::from(want[0]) * 1.1 + 1.0;
    assert!(want[0] == 0 || own <= most, "{own} for {want:?}");
    Ok((view_rates(&all)?, seen.iter().map(|one| one.fps).collect()))
}
fn view_rates_follow() -> Check {
    let mut session = self::session()?;
    let (mut rates, screen) = session_rates(&session)?;
    rates.start(&[])?;
    let busy = keep_busy(&mut session, &rates)?;
    let set = |table: &str| format!("hl.plugin.hypr3d.config({{{table}}})");
    session.toggle_room()?;
    session.eval(&set("world = {grid = false}, player = {flying = true}"))?;
    session.eval(&set("render = {scale = 1, msaa = 0, fxaa = false, sharpen = 0, texture_supersample = false, anisotropy = 1}"))?;
    rates.signal("HUP");
    for (line, tier) in [
        ("profile power-saver", "power-saver"),
        ("profile performance", "performance"),
        ("games 1", "gaming"),
        ("battery true", "gaming"),
        ("games 0", "battery"),
        ("battery false", "performance"),
        ("profile power-saver", "power-saver"),
    ] {
        rates.power(line)?;
        let [hz, _, glass, wallpaper] = rates.reaches(tier)?;
        let want = [hz, glass, wallpaper];
        let (view, seen) = measure(&rates, &screen, want)?;
        view_at(view, want).map_err(|e| format!("{line}: {e}"))?;
        let most = f64::from(hz) * 1.03 + 1.0;
        assert!(seen.iter().all(|fps| *fps <= most), "{line}: {seen:?}");
    }
    rates.unlocked("on")?;
    let [_, _, glass, wallpaper] = rates.reaches("unlocked")?;
    let (view, _) = measure(&rates, &screen, [0, glass, wallpaper])?;
    assert!(view[0] > FASTEST * 1.1, "{view:?} without a cap");
    let every = view[0].round() as u32;
    view_at(view, [every, glass, every])?;

    for (table, key, bad) in [
        ("render", "max_fps", "'x'"),
        ("render", "glass_fps", "{}"),
        ("render", "glass_cache_mib", "'x'"),
        ("world", "live_fps", "'y'"),
    ] {
        let told = session.ctl(&["eval", &set(&format!("{table} = {{{key} = {bad}}}"))]);
        has(&told, &[&format!("{table}.{key} must be a number")])?;
    }

    // The view holds its own rates when nothing else asks for frames.
    rates.stop();
    busy.into_iter().for_each(|pid| session.stop(pid));
    session.terminal("mios-fr-still", "still", "sleep 600")?;
    session.eval("hl.config({plugin = {mios_pacing = {max_fps = 0, wallpaper_fps = 0}}})")?;
    session.eval(&set(
        "render = {glass_cache_mib = 128}, world = {live_fps = 45}",
    ))?;
    for (hz, glass) in [(18, 6), (30, 10), (36, 18), (0, 0)] {
        session.eval(&set(&format!(
            "render = {{max_fps = {hz}, glass_fps = {glass}}}"
        )))?;
        let ([view, refreshed, _], seen) = measure(&rates, &screen, [hz, glass, 45])?;
        if hz == 0 {
            // It then asks every 8 ms, which the screen may not reach.
            near("the free view", view, f64::from(rates.max.min(125)), 12.0)?;
            near("the free glass", refreshed, view, 2.0)?;
            continue;
        }
        view_at([view, refreshed, 0.0], [hz, glass, 0])?;
        let screen = median(seen.into_iter()).unwrap_or(0.0);
        near(
            "the screen",
            screen,
            f64::from(hz),
            f64::from(hz) * 0.05 + 1.0,
        )?;
    }
    session.toggle_room()?;
    drop(rates);
    session.close()
}
fn session_modes() -> Check {
    let session = self::session()?;
    let (mut rates, name) = session_rates(&session)?;
    slower_timings_are_undone(&mut rates, &name)?;
    session.ctl(&["output", "create", "headless", DESK]);
    session.eval(&format!(
        "hl.monitor({{output = '{DESK}', mode = '1920x1080@144', position = 'auto', scale = 1}})"
    ))?;
    rates.power("profile power-saver")?;
    fs::remove_dir_all(rates.dir.join("state"))?;
    new_modes_need_an_answer(&mut rates, 15)?;
    drop(rates);
    session.close()
}

fn patches_apply() -> Check {
    needs(&["git"])?;
    let view = setting(&["desktop", "hyprland", "hypr3d"]);
    let online = std::env::var("MIOS_TEST_ONLINE").as_deref() == Ok("1");
    let source = match std::env::var("MIOS_FR_UPSTREAM") {
        Ok(checkout) if !checkout.is_empty() => checkout,
        _ if online => view["source_repository"].as_str().unwrap().into(),
        _ => return skip("needs MIOS_FR_UPSTREAM (a Hypr3D checkout) or MIOS_TEST_ONLINE=1"),
    };
    let held = view.get("compatibility");
    let held = held.map(|held| held["revision"].as_str().unwrap());
    let dir = tempfile::tempdir()?;
    let git = |args: &[&str]| {
        let mut git = run("git").args(args).dir(dir.path()).limit(300);
        for name in ["HTTPS_PROXY", "GIT_SSL_CAINFO", "SSL_CERT_FILE"] {
            if let Ok(value) = std::env::var(name) {
                git = git.env(name, value);
            }
        }
        git
    };
    git(&["init", "-q"]).ok()?;
    let revision = held.unwrap_or("HEAD");
    git(&["fetch", "-q", "--depth=1", &source, revision]).ok()?;
    git(&["checkout", "-q", "FETCH_HEAD"]).ok()?;
    let head = git(&["rev-parse", "HEAD"]).ok()?;
    assert!(held.is_none_or(|held| held == head.trim()), "{head}");
    let patches = view["patches"].as_array().unwrap().iter();
    let patches = patches.map(|path| repo().join(path.as_str().unwrap()).display().to_string());
    let patches: Vec<String> = patches.collect();
    // The frame rate patch builds on the ones before it.
    let rate = patches
        .iter()
        .find(|path| path.ends_with("/hypr3d-mios-frame-rate.patch"));
    let rate = rate.ok_or("no frame rate patch")?;
    git(&["apply", "--check", rate]).refused("does not apply")?;
    for patch in &patches {
        let done = git(&["apply", patch]).ok();
        done.map_err(|e| format!("{patch} on {head}: {e}"))?;
    }
    let main = fs::read_to_string(dir.path().join("src/main.cpp"))?;
    let keys = ["max_fps", "glass_fps", "glass_cache_mib", "live_fps"];
    let keys = keys.map(|key| format!("SET_NUM(idx, \"{key}\""));
    has(&main, &keys.each_ref().map(String::as_str))
}

fn meters_are_judged() -> Check {
    let at = |fps, put_off, paper: f64| Reading {
        fps,
        put_off,
        wallpaper: (paper > 0.0).then_some(paper),
        held: 1.0,
    };
    // A window that stalled for a moment does not count.
    let mut good = vec![at(18.1, 40.0, 9.3); 5];
    good[0] = at(9.0, 2.0, 0.0);
    cap_holds(18, 60, &good)?;
    wallpaper_at(9, &good)?;
    good[0].fps = 24.0;
    for (seen, why) in [
        (good, "above the cap"),
        (vec![at(12.0, 40.0, 0.0); 5], "not at the cap"),
        (vec![at(18.0, 2.0, 0.0); 5], "never held"),
        (vec![at(16.0, 40.0, 0.0); 5], "the screen at"),
        (vec![], "no readings"),
    ] {
        has(&cap_holds(18, 60, &seen).unwrap_err().to_string(), &[why])?;
    }
    assert!(wallpaper_at(9, &[at(18.0, 40.0, 18.0)]).is_err());
    assert!(wallpaper_at(9, &[at(18.0, 40.0, 0.0)]).is_err());

    let mut text = "active=0\n".to_string();
    for t in 1..7 {
        text += &format!("--- frame {t} t={t}s\nactive=1 frames=3\nrender: scene=2x2 fps=31.5\npacing: max_fps=30 domeCapture/s=15 glassDue={} glassKept={}\n  fps=9\n", t * 10, t * 20);
    }
    let mut all =
        reports(&(text + "--- frame 9 t=9s\nactive=0\nrender: fps=1\npacing: glassDue=1\n"));
    assert_eq!((all.len(), all[0]["fps"]), (6, 31.5));
    let view = view_rates(&all)?;
    assert_eq!(view, [30.0, 10.0, 15.0]);
    view_at(view, [30, 10, 15])?;
    for bad in [[36, 10, 15], [30, 18, 15], [30, 10, 30]] {
        assert!(view_at(view, bad).is_err(), "{bad:?}");
    }
    all.truncate(4);
    assert!(view_rates(&all).is_err());
    Ok(())
}
fn daemon_follows() -> Check {
    let dir = tempfile::tempdir()?;
    let mut rates = Rates::new(stand_in_desktop(dir.path())?, dir.path(), 144)?;
    // The stand-in's headless screen counts here.
    rates.settings("[desktop.framerate]\nexclude_prefixes = []\n");
    rates.start(&[])?;
    follow_the_power(&mut rates, &|_, _, _| Ok(()))?;
    // The desktop's own daemon hears of the opt-in only when asked to.
    let told = dir.path().join("told");
    assert!(!told.exists());
    rates.cli(&["set-unlocked", "off"])?.ok()?;
    let service = "is-active --quiet mios-framerate.service";
    has(&fs::read_to_string(told)?, &[service])?;
    rates.stop();
    rates.left_nothing();
    Ok(())
}

pub const CASES: &[Case] = &[
    ("rates are judged from the meters", meters_are_judged),
    ("the daemon follows every power signal", daemon_follows),
    ("the daemon takes back an unanswered screen mode", || {
        let dir = tempfile::tempdir()?;
        let mut rates = Rates::new(stand_in_desktop(dir.path())?, dir.path(), 144)?;
        new_modes_need_an_answer(&mut rates, 3)
    }),
    ("the daemon restores modes after the events end", || {
        let dir = tempfile::tempdir()?;
        let mut rates = Rates::new(stand_in_desktop(dir.path())?, dir.path(), 144)?;
        // It connects again 5 s after the events ended; until then it must still know the compositor.
        rates.settings(&format!("{NO_WAIT}mechanism = \"mode\"\ndebounce_ms = 5000\nexclude_prefixes = [\"WAYLAND-\"]\ntiers.power-saver.desktop_hz = 60\n"));
        let modes = format!("{DESK}=1920x1080@60,1920x1080@144");
        rates.start(&[("MIOS_FRAMERATE_TEST_MODES", &modes)])?;
        rates.shows(DESK, 60.0, 12.0)?;
        rates.logged(0, "waits for confirmation")?;
        let calls = dir.path().join("hypr/stand-in/.socket.sock");
        UnixStream::connect(calls)?.write_all(b"hang up")?;
        pause(0.5);
        rates.stop();
        rates.shows(DESK, 144.0, 0.0)?;
        rates.left_nothing();
        Ok(())
    }),
    ("the daemon undoes a timing the screen refuses", || {
        let dir = tempfile::tempdir()?;
        let mut rates = Rates::new(stand_in_desktop(dir.path())?, dir.path(), 60)?;
        slower_timings_are_undone(&mut rates, "WAYLAND-1")
    }),
    ("the desktop runs at each power state's rate", desktop_rates),
    (
        "the 3D view runs at each power state's rate",
        view_rates_follow,
    ),
    ("a session's screen modes come back", session_modes),
    ("the 3D view's patches apply in order", patches_apply),
];
