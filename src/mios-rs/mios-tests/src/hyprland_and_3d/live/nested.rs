// AI-hint: Live tests of nested sessions: launch targets, private devices and files, scaling, and the global keys over a captured app.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-gen/src/nested_session.rs, tools/native/mios-gen/src/nested_devices.rs, tools/native/mios-gen/src/session_scale.rs, tools/native/mios-gen/src/global_bindings.rs, usr/share/mios/mios.toml
use super::*;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::{collections::BTreeSet, ffi::c_ulong, io::Write, os::fd::AsRawFd};

const TRIGGER: u16 = 0x120;
const CONTROLLER: &str = "keybindings.global.controller";
/// Each modifier's name, key and bit.
const MODS: [(&str, &str, u64); 3] = [
    ("SUPER", "Super_L", 64),
    ("CTRL", "Control_L", 4),
    ("SHIFT", "Shift_L", 1),
];

/// Repeats a check until it passes, at most this long; then its last failure counts.
fn within(seconds: f64, check: impl Fn() -> Check) -> Check {
    let mut last = Ok(());
    wait(seconds, || {
        last = check();
        last.is_ok().then_some(())
    });
    last
}
/// Fails unless these keys ("a b/c") have these values.
fn same(whole: &Value, keys: &str, wanted: Value) -> Check {
    let of = |key| whole.pointer(&format!("/{key}")).cloned();
    let found = keys
        .split(' ')
        .map(|key| of(key).unwrap_or(json!("missing")));
    let found: Value = found.collect();
    ensure(found == wanted, &format!("{keys} are {wanted}"), &found)
}
fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}
/// Width, height and scale of an output.
fn size(output: &Value) -> [f64; 3] {
    ["width", "height", "scale"].map(|key| number(&output[key]))
}
fn names(folder: &Path) -> Vec<String> {
    let all = fs::read_dir(folder).into_iter().flatten().flatten();
    let all = all.map(|one| one.file_name().to_string_lossy().into());
    all.collect()
}

// Judgements on data, proven in the first row.

/// The scale that shows the whole nested desktop on an output: the nearest one the compositor accepts.
fn fit(width: f64, height: f64) -> f64 {
    let nested = |key| number(&json!(setting(&["desktop", "nested", key])));
    let wanted = (width / nested("width")).min(height / nested("height"));
    let near = (wanted * 120.0).round();
    let all = nested("scale_min") * 120.0..=nested("scale_max") * 120.0;
    let whole = |k: &f64| width * 120.0 % k == 0.0 && height * 120.0 % k == 0.0;
    let steps = (1..999).map(f64::from);
    let good = steps.filter(|k| all.contains(k) && whole(k));
    let best = good.min_by(|a, b| (a - near).abs().total_cmp(&(b - near).abs()));
    best.map_or(1.0, |k| k / 120.0)
}
/// Whether an output has that scale, and a whole logical size.
fn fits(output: &Value) -> bool {
    let [w, h, scale] = size(output);
    let whole = |size: f64| (size / scale - (size / scale).round()).abs() < 1e-3;
    (scale - fit(w, h)).abs() < 1e-3 && whole(w) && whole(h)
}
pub(super) fn shell_layers(layers: &Value) -> Vec<&Value> {
    match layers {
        Value::Object(one) if one.contains_key("namespace") => vec![layers],
        Value::Object(all) => all.values().flat_map(shell_layers).collect(),
        Value::Array(all) => all.iter().flat_map(shell_layers).collect(),
        _ => Vec::new(),
    }
}
/// The shell shrinks with the session: no layer is larger on screen than the output, and wide ones are thin bars.
fn shell_shrinks(layers: &Value, output: &Value) -> Check {
    let ([width, height, scale], all) = (size(output), shell_layers(layers));
    ensure(all.len() >= 2, "there are two shell layers", &all)?;
    for one in all {
        let [w, h] = ["w", "h"].map(|key| (number(&one[key]) * scale).round());
        let bar = w < width * 0.5 || h <= height * 0.2;
        let fine = w <= width + 1.0 && h <= height + 1.0 && bar;
        let what = format!("{} fits on {width}x{height}", one["namespace"]);
        ensure(fine || w * h == 0.0, &what, (w, h))?;
    }
    Ok(())
}
/// How often a key is bound with exactly these modifiers.
fn bound(binds: &Value, mods: &str, key: &str) -> usize {
    let bits = MODS.iter().filter(|(name, ..)| mods.contains(name));
    let bits: u64 = bits.map(|(.., bit)| bit).sum();
    let same = |one: &&Value| {
        let name = one["key"].as_str().unwrap_or_default();
        one["modmask"] == bits && name.eq_ignore_ascii_case(key)
    };
    let all = binds.as_array().into_iter().flatten();
    all.filter(same).count()
}
/// Fails unless each of these keys ("a b") is bound with exactly these modifiers.
fn all_bound(binds: &Value, mods: &str, keys: &str) -> Check {
    for key in keys.split(' ') {
        let times = bound(binds, mods, key);
        ensure(times > 0, &format!("{mods} {key} is bound"), times)?;
    }
    Ok(())
}
/// How many colours a picture has when it is shrunk to 64x64; an empty output has one or a few.
fn colours(picture: &Picture) -> usize {
    let (w, h) = (picture.width / 64, picture.height / 64);
    let blocks = (0..64 * 64).map(|n| picture.part(n % 64 * w, n / 64 * h, w, h));
    let colours = blocks.map(|b| b.mean().map(|c| c.round() as u8));
    colours.collect::<BTreeSet<_>>().len()
}
/// Whether the session with this runtime folder is taking a screenshot.
fn shooting(runtime: &Path) -> bool {
    let mine = format!("XDG_RUNTIME_DIR={}\0", runtime.display());
    let has = |pid: &str, file: &str, text: &str| {
        let whole = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
        String::from_utf8_lossy(&whole).contains(text)
    };
    let mut pids = names(Path::new("/proc")).into_iter();
    pids.any(|pid| {
        let program = pid.parse::<u32>().is_ok() && has(&pid, "cmdline", "mios-shot");
        program && has(&pid, "environ", &mine)
    })
}

/// A chord as a keyboard makes it: each modifier held as its own key.
pub(super) fn chord(session: &Session, mods: &str, key: &str) {
    let (mut held, mut before) = (String::new(), Vec::new());
    for (name, modifier, _) in MODS.iter().filter(|(name, ..)| mods.contains(name)) {
        session.key(&held, modifier, "down");
        before.push((held.clone(), modifier));
        held = format!("{held} {name}").trim().into();
    }
    session.key(&held, key, "down");
    session.key(&held, key, "up");
    for (held, modifier) in before.iter().rev() {
        session.key(held, modifier, "up");
    }
    pause(0.25);
}
fn scale(session: &Session) -> f64 {
    number(&session.monitor()["scale"])
}
/// Fails if the session's own log has this text.
fn log_lacks(session: &Session, text: &str) -> Check {
    let log = fs::read(session.runtime.join("desktop.log"))?;
    lacks(&String::from_utf8_lossy(&log), &[text])
}
/// The window a session has in the desktop around it, or null.
fn window_of(session: &Session) -> Value {
    let address = session.about["parent_window"].as_str().unwrap_or_default();
    named(&session.parent.json("clients"), "address", address)
}
fn fits_soon(session: &Session, seconds: f64) -> Check {
    within(seconds, || {
        let output = session.monitor();
        ensure(fits(&output), "the session's output fits", output)
    })
}
/// Everything a launch inside `parent` leaves there while it runs: its folder, its seat and its window.
fn launched(parent: &Session) -> Vec<String> {
    // The shell keeps its own .json files beside the sessions' folders.
    let mut all = names(&parent.runtime.join("mios/nested-sessions"));
    all.retain(|name| name.ends_with(".json"));
    let folders = names(&parent.runtime).into_iter();
    all.extend(folders.filter(|name| name.starts_with("mios-nested-desktop-")));
    let windows = parent.windows().into_iter();
    let windows = windows.filter(|one| one["class"] == "aquamarine");
    all.extend(windows.map(|one| one["address"].to_string()));
    all.sort();
    all
}
/// The shipped settings with these launcher arguments; `_` in one is a space.
fn launch(args: &str) -> Plan {
    let args: Vec<String> = args.split(' ').map(|arg| arg.replace('_', " ")).collect();
    Plan::default().args(&args.iter().map(String::as_str).collect::<Vec<_>>())
}
/// A launch in `parent` that must be refused for this reason and leave nothing.
fn refused(parent: &Session, plan: Plan, why: &str) -> Check {
    let now = || launched(parent);
    let (args, before) = (plan.args.join(" "), now());
    let (code, told) = plan.refused_in(parent)?;
    let what = format!("{args} is refused: {why}");
    ensure(code == 1 && told.contains(why), &what, (code, told))?;
    let what = format!("{args} leaves nothing");
    within(5.0, || ensure(now() == before, &what, now()))
}
/// Where the desktop around a session finds it.
fn link(session: &Session) -> PathBuf {
    let around = Path::new(&session.parent.env["XDG_RUNTIME_DIR"]);
    around.join(format!("mios-nested-desktop-{}", session.launcher.id()))
}
/// Ends a session; its link and seat entry must go with it.
pub(super) fn finish(session: Session) -> Check {
    let mut all = vec![link(&session)];
    all.extend(session.about["registry"].as_str().map(PathBuf::from));
    session.close()?;
    let gone = || all.iter().all(|path| path.symlink_metadata().is_err());
    until(2.0, &format!("{all:?} are gone"), gone)
}
/// A seat's entry in the registry of the desktop around it.
fn seat(parent: &Session, name: &str) -> Fallible<Value> {
    let file = format!("mios/nested-sessions/{name}.json");
    let entry = fs::read(parent.runtime.join(file))?;
    Ok(serde_json::from_slice(&entry)?)
}
/// The parent that other sessions open in. Its seat has a private /tmp, so nothing in it reaches the host's files.
const LAB: &str = "--layout pip --seat lab";

/// Lists the input devices, the seat, what opening another device gave, /tmp, the 3D room's status file and input events.
const LOOK: &str = r#"export LC_ALL=C; exec > "$1.part" 2>&1
echo $(ls /dev/input); echo "$MIOS_NESTED_SEAT"
echo $( (: < "$2") 2>&1 && echo opened)
stat -c '%i %d' /tmp; echo $(stat -c '%i %d' /tmp/hypr3d-status.txt 2>/dev/null)
[ -z "$3" ] || echo $(timeout 15 dd if="$3" bs=24 count=4 status=none | od -An -v -w24 -tu2)
mv "$1.part" "$1"
"#;
/// Runs that as a child of the session's compositor. With pads, it opens the last and reads the first while they are pressed.
fn look(s: &Session, pads: &[Pad]) -> Fallible<Value> {
    let device = pads.first().map_or("", |pad| &pad.node);
    let other = pads.last().map_or("/dev/input/event0", |pad| &pad.node);
    // The runtime folder, unlike /tmp, is the same inside and outside.
    let (script, seen) = (s.runtime.join("look.sh"), s.runtime.join("look"));
    write(&script, LOOK);
    fs::remove_file(&seen).ok();
    let (at, to) = (script.display(), seen.display());
    let run = format!("hl.exec_cmd(\"sh '{at}' '{to}' '{other}' '{device}'\")");
    let told = s.eval(&run)?;
    ensure(told == "ok", &format!("{run} starts"), told)?;
    let told = wait(20.0, || {
        pads.iter().for_each(Pad::press);
        pause(0.25);
        fs::read_to_string(&seen).ok()
    });
    let told = told.ok_or("nothing came back from inside the session")?;
    let names = ["devices", "seat", "other", "tmp", "status", "events"];
    let seen = names.map(String::from).into_iter();
    Ok(seen.zip(told.lines().map(Value::from)).collect())
}
/// A file's identity, as `look` reports it.
fn identity(path: impl AsRef<Path>) -> String {
    let file = fs::metadata(path);
    file.map_or("absent".into(), |f| format!("{} {}", f.ino(), f.dev()))
}

/// An input device of our own, whose events every reader gets. Dropping it removes the device.
pub(super) struct Pad {
    device: fs::File,
    pub(super) node: String,
}
extern "C" {
    pub(super) fn ioctl(fd: i32, request: c_ulong, ...) -> i32;
}
pub(super) fn uinput() -> Fallible<fs::File> {
    let device = fs::OpenOptions::new().write(true).open("/dev/uinput");
    device.map_err(|e| skip(format!("needs /dev/uinput: {e}")).unwrap_err())
}
impl Pad {
    /// A joystick. It has no south button, so the desktop does not take it for a gamepad and never acts on it.
    fn new(name: &str) -> Fallible<Pad> {
        let axes = [0, 1].map(|axis| (axis, [255, 0, 0, 0]));
        Pad::with(name, [6, 0x1234, 0x5678], &[TRIGGER, 0x121], &axes)
    }
    /// A device with this bus, vendor and product, these keys, and axes: code, then greatest, least, fuzz and flat.
    pub(super) fn with(
        name: &str,
        [bus, vendor, product]: [u16; 3],
        keys: &[u16],
        axes: &[(u16, [i32; 4])],
    ) -> Fallible<Pad> {
        let mut device = uinput()?;
        let ask = |device: &fs::File, request: c_ulong, value: u16| {
            // SAFETY: these uinput requests take one integer.
            let done = unsafe { ioctl(device.as_raw_fd(), request, c_ulong::from(value)) };
            let why = std::io::Error::last_os_error();
            (done >= 0).then_some(()).ok_or(why)
        };
        let (kind, key, axis) = (0x4004_5564, 0x4004_5565, 0x4004_5567);
        for (request, value) in [(kind, 1), (kind, 3)] {
            ask(&device, request, value)?;
        }
        for code in keys {
            ask(&device, key, *code)?;
        }
        for (code, _) in axes {
            ask(&device, axis, *code)?;
        }
        device.write_all(&user_dev(name, [bus, vendor, product, 1], axes))?;
        ask(&device, 0x5501, 0)?;
        let all = Path::new("/sys/class/input");
        let named = |event: &String| {
            let own = fs::read_to_string(all.join(event).join("device/name"));
            event.starts_with("event") && own.is_ok_and(|own| own.trim() == name)
        };
        let node = wait(5.0, || names(all).into_iter().find(named));
        let node = format!("/dev/input/{}", node.ok_or("the device did not appear")?);
        let readable = || fs::File::open(&node).is_ok();
        until(5.0, &format!("{node} is readable"), readable)?;
        Ok(Pad { device, node })
    }
    /// Changes one key (kind 1) or axis (kind 3).
    pub(super) fn send(&self, kind: u16, code: u16, value: i32) -> Check {
        // struct input_event: an ignored time, then type, code and value; an empty one ends the report.
        let [low, high] = [value as u16, (value >> 16) as u16];
        for (kind, code, low, high) in [(kind, code, low, high), (0, 0, 0, 0)] {
            let event = [0, 0, 0, 0, 0, 0, 0, 0, kind, code, low, high].map(u16::to_ne_bytes);
            (&self.device).write_all(&event.concat())?;
        }
        Ok(())
    }
    fn press(&self) {
        for value in [1, 0] {
            self.send(1, TRIGGER, value).ok();
        }
    }
}
/// struct uinput_user_dev: the name, the ids, then 64 axes each of greatest, least, fuzz and flat.
fn user_dev(name: &str, ids: [u16; 4], axes: &[(u16, [i32; 4])]) -> Vec<u8> {
    let mut limits = [[0; 64]; 4];
    for (axis, values) in axes {
        for (limit, value) in limits.iter_mut().zip(values) {
            limit[usize::from(*axis)] = *value;
        }
    }
    let mut about = name.as_bytes().to_vec();
    about.resize(80, 0);
    about.extend(ids.map(u16::to_ne_bytes).concat());
    about.extend([0; 4]);
    about.extend(limits.as_flattened().iter().flat_map(|n| n.to_ne_bytes()));
    about
}

/// Fullscreen counts as captured, and `escape` is what reaches the desktop from there.
fn capturing(escape: &str) -> Plan {
    let plan = Plan::default().set(CONTROLLER, "capture_fullscreen", "true");
    plan.set("keybindings.global", "bypass_mod", &format!("\"{escape}\""))
}
/// Opens a session with a terminal that is fullscreen, and so captured; gives its address.
fn captured(escape: &str) -> Fallible<(Session, String)> {
    let mut session = capturing(escape).open()?;
    let window = session.terminal("mios-keys-test", "keys", "sleep 300")?;
    session.focus(&window)?;
    fullscreen(&session, &window, "SUPER", 2)?;
    let context = session.ask("MIOS_INPUT_POLICY.context()");
    ensure(context == "app-capture", "F11 captures the app", context)?;
    Ok((session, window))
}
/// F11 with these modifiers gives the window this fullscreen state.
fn fullscreen(session: &Session, window: &str, mods: &str, state: u64) -> Check {
    chord(session, mods, "F11");
    let now = || session.window(window).unwrap_or_default();
    within(5.0, || same(&now(), "fullscreen", json!([state])))
}

/// The MiOS menu opens on one tmux client and acts, by real keys and by the controller's route.
fn tmux_menu(session: &mut Session) -> Check {
    let folder = tempfile::tempdir()?;
    let socket = folder.path().join("s").display().to_string();
    let conf = repo().join("usr/share/mios/tmux/mios-keys.tmux.conf");
    // The server stays in the foreground, so that it ends with the session.
    let mut server = session.command("tmux");
    server.args(["-D", "-S", &socket, "-f"]).arg(conf);
    session.start("tmux", server.env("MIOS_SKIP_MOTD", "1"))?;
    let start = format!("until [ -S {socket} ]; do sleep .1; done; tmux -S {socket} new -s u1");
    let window = session.terminal("mios-tmux-test", "tmux", &start)?;
    let ask = |args: &[&str]| {
        let run = session.run("tmux").args(["-S", &socket]).args(args).ok();
        run.map(|told| told.trim().to_owned())
    };
    let zoomed = || {
        let flag = ask(&["display", "-p", "-t", "u1", "#{window_zoomed_flag}"]);
        flag.is_ok_and(|flag| flag == "1")
    };
    let client = || ask(&["list-clients", "-F", "#{client_name}"]).ok();
    let client = wait(10.0, || client().filter(|name| !name.is_empty()));
    let client = client.ok_or("no tmux client")?;
    session.focus(&window)?;
    ask(&["split-window", "-t", "u1"])?;
    let route = ask(&["show", "-sv", "@mios-menu-keys"])?;
    ensure(route == "C-b Space", "the menu publishes its route", route)?;
    let mouse = ask(&["show", "-s", "terminal-features"])?;
    has(&mouse, &["linux:mouse"])?;
    // The menu is a popup of miosd on that client.
    let popup = format!("^[^ ]*miosd launcher pick .*--client {client} ");
    let open = || {
        let found = run("pgrep").args(["-f", "--", &popup]).done();
        found.is_ok_and(|done| done.code == 0)
    };
    let send = |keys: &[&str]| ask(&[&["send-keys", "-c", &client, "-K"], keys].concat());
    for way in ["real keys", "the controller's route"] {
        let real = way == "real keys";
        ensure(!zoomed(), "no pane is zoomed before the menu", way)?;
        if real {
            chord(session, "CTRL", "b");
            chord(session, "", "space");
        } else {
            send(&["C-b", "Space"])?;
        }
        until(5.0, &format!("the tmux menu opens by {way}"), open)?;
        if real {
            chord(session, "SHIFT", "p");
            chord(session, "", "z");
        } else {
            send(&["P"])?;
            pause(0.4);
            send(&["z"])?;
        }
        until(4.0, &format!("Zoom in the tmux menu acts by {way}"), zoomed)?;
        until(5.0, &format!("the tmux menu closes by {way}"), || !open())?;
        ask(&["resize-pane", "-Z", "-t", "u1"])?;
    }
    Ok(())
}

fn fits_and_zooms() -> Check {
    Host::here()?;
    needs_path("/usr/libexec/mios/mios-inputd")?;
    let launcher = Host::here()?.launcher.display().to_string();
    let mut plan = Plan::default();
    let verb = |program: &str| format!("[\"{program}\", \"session-scale\", ");
    let (shipped, ours) = (verb("/usr/bin/mios-gen"), verb(&launcher));
    plan.settings = plan.settings.replace(&shipped, &ours);
    let session = plan.open()?;
    fits_soon(&session, 8.0)?;
    let output = session.monitor();
    ensure(
        scale(&session) < 1.0,
        "a PiP scales the desktop down",
        &output,
    )?;
    log_lacks(&session, "nvalid scale")?;
    let shell = |one: &&Value| {
        let name = one["namespace"].to_string();
        name.contains("mios") || name.contains("quickshell")
    };
    within(20.0, || {
        let all = session.json("layers");
        let shown = shell_layers(&all).into_iter().filter(shell).count();
        ensure(shown >= 2, "the session's shell appears", all)
    })?;
    pause(1.0);
    shell_shrinks(&session.json("layers"), &output)?;
    let keys = "equal minus 0 mouse_up mouse_down";
    all_bound(&session.json("binds"), "SUPER CTRL", keys)?;

    let base = scale(&session);
    let larger = || scale(&session) > base + 1e-6;
    let smaller = || scale(&session) < base - 1e-6;
    let is_base = || (scale(&session) - base).abs() < 1e-6;
    chord(&session, "SUPER CTRL", "equal");
    until(8.0, "SUPER+CTRL+= zooms in", larger)?;
    chord(&session, "SUPER CTRL", "minus");
    chord(&session, "SUPER CTRL", "minus");
    until(8.0, "SUPER+CTRL+- twice zooms out", smaller)?;
    chord(&session, "SUPER CTRL", "0");
    until(8.0, "SUPER+CTRL+0 resets the zoom", is_base)?;

    // From here the session stands in for a desktop around another session, then for one with none.
    let desktop = tempfile::tempdir()?;
    let at = |name: &str| desktop.path().join(name);
    let settings = at("mine.toml");
    symlink(session.runtime.join("hypr"), at("hypr"))?;
    let verb = |way: &str| {
        let run = session.run(&launcher).args(["session-scale", way]);
        let run = run.env("XDG_RUNTIME_DIR", desktop.path());
        run.env("MIOS_USER_TOML", &settings).ok()
    };
    let window = || session.json("activewindow")["address"].clone();
    until(20.0, "a window has the focus", || window().is_string())?;
    let inner = at("mios-nested-desktop-route/session.json");
    let mut about = session.about.clone();
    about["parent_window"] = window();
    write(&inner, &about.to_string());
    has(&verb("up")?, &["nested session zoom"])?;
    until(8.0, "the focused nested session zooms", larger)?;
    verb("reset")?;
    until(8.0, "the focused nested session resets", is_base)?;

    fs::remove_file(&inner)?;
    let kept = "[identity]\nkeep = \"this\"\n";
    write(&settings, kept);
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600))?;
    verb("up")?;
    until(8.0, "the output's scale steps", larger)?;
    let (output, saved) = (session.monitor(), fs::read_to_string(&settings)?);
    let name = output["name"].as_str().ok_or("the output has no name")?;
    let table: toml::Table = saved.parse()?;
    let step = &table["desktop"]["hyprland"]["monitors"][name]["scale"];
    let off = step.as_float().unwrap_or_default() - scale(&session);
    // Hyprland tells a scale with two decimals.
    ensure(
        off.abs() < 0.006,
        "the saved scale is live",
        (step, &output),
    )?;
    ensure(saved.starts_with(kept), "other settings are kept", &saved)?;
    let mode = format!("{:o}", fs::metadata(&settings)?.mode() & 0o777);
    ensure(mode == "600", "the settings stay private", mode)?;
    let mark = session.ask(&format!("type((MIOS_SCALE_EXPLICIT or {{}})['{name}'])"));
    ensure(mark == "number", "the scale is marked as chosen", mark)?;
    verb("reset")?;
    let left = fs::read_to_string(&settings)?;
    let reset = left.starts_with("[identity]") && !left.contains("monitors");
    ensure(reset, "reset removes only the scale", left)?;
    // This also finds that a zoom wrote the person's own settings.
    finish(session)
}

fn keys_over_an_app() -> Check {
    Host::here()?;
    needs(&["alacritty", "tmux", "pgrep"])?;
    needs_path("/usr/bin/mios-shot")?;
    needs_path("/usr/bin/miosd")?;
    // Control: a key that is no escape does nothing over the app, and works again beside it.
    let (session, window) = captured("SUPER+ALT")?;
    let base = scale(&session);
    let larger = || scale(&session) > base + 1e-6;
    chord(&session, "SUPER CTRL", "equal");
    let still = until(5.0, "it zooms", larger).is_err();
    ensure(
        still,
        "a key that is no escape does nothing over the app",
        (),
    )?;
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    chord(&session, "SUPER CTRL", "equal");
    until(5.0, "SUPER+CTRL+= zooms beside the app", larger)?;
    finish(session)?;

    let (mut session, window) = captured("SUPER+CTRL")?;
    let errors = session.ctl(&["configerrors"]).to_lowercase();
    let none = errors.is_empty() || errors.contains("no errors");
    ensure(none, "the configuration has no errors", errors)?;
    log_lacks(&session, "section failed")?;
    let binds = session.json("binds");
    let prints = bound(&binds, "", "Print");
    ensure(prints == 1, "Print is bound exactly once", prints)?;
    let digits = "0 1 2 3 4 5 6 7 8 9";
    all_bound(&binds, "SUPER", &format!("F11 {digits}"))?;
    all_bound(&binds, "SUPER CTRL", "Print F11 Escape")?;
    all_bound(&binds, "SUPER SHIFT", digits)?;
    let taken = session.ask("tostring(MIOS_INPUT_POLICY.captured(hl.get_active_window()))");
    ensure(taken == "true", "a fullscreen app is captured()", taken)?;

    let base = scale(&session);
    chord(&session, "SUPER CTRL", "equal");
    let larger = || scale(&session) > base + 1e-6;
    until(5.0, "SUPER+CTRL+= zooms over the app", larger)?;
    session.eval("mios_nested_zoom('reset')")?;
    let is_base = || (scale(&session) - base).abs() < 1e-6;
    until(4.0, "the zoom resets", is_base)?;
    let shooting = || shooting(&session.runtime);
    chord(&session, "SUPER", "c");
    pause(1.1);
    let kept = session.window(&window).is_some();
    ensure(kept, "SUPER+C leaves the captured app open", ())?;
    chord(&session, "", "Print");
    pause(1.5);
    ensure(!shooting(), "Print does nothing over the captured app", ())?;
    chord(&session, "SUPER CTRL", "Print");
    until(4.0, "SUPER+CTRL+Print starts a screenshot", shooting)?;
    // Escape ends the selection, as for a person, so that it lets go of the keyboard.
    chord(&session, "", "Escape");
    until(4.0, "Escape cancels the screenshot", || !shooting())?;

    session.focus(&window)?;
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    let context = session.ask("MIOS_INPUT_POLICY.context()");
    ensure(context != "app-capture", "F11 frees the app", context)?;
    fullscreen(&session, &window, "SUPER CTRL", 2)?;
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    for id in [2, 1] {
        chord(&session, "SUPER", &id.to_string());
        let now = || session.json("activeworkspace");
        within(4.0, || same(&now(), "id", json!([id])))?;
    }
    session.focus(&window)?;
    chord(&session, "SUPER", "c");
    let closed = || session.window(&window).is_none();
    until(5.0, "SUPER+C closes a free app", closed)?;
    tmux_menu(&mut session)?;
    finish(session)
}

fn launch_targets() -> Check {
    Host::here()?;
    needs(&["grim"])?;
    let lab = launch(LAB).open()?;
    let (about, tmp) = (&lab.about, lab.runtime.join("tmp"));
    let pad = tmp.join("mios-hypr3d-pad.bin");
    let keys = "target seat devices physical_controllers_assigned tmp pad_state";
    same(about, keys, json!(["pip", "lab", [], false, tmp, pad]))?;
    within(3.0, || same(&window_of(&lab), "pinned", json!([true])))?;
    // No devices that nobody assigned, and a /tmp of its own.
    let seen = look(&lab, &[])?;
    same(&seen, "devices tmp", json!(["", identity(&tmp)]))?;
    has(&seen["other"].to_string(), &["No such file"])?;
    let masks = names(&lab.runtime.join("private"));
    ensure(masks.is_empty(), "a private /tmp masks no files", masks)?;

    // A whole output.
    let nowhere = launch("--target output --output NOPE-9");
    refused(&lab, nowhere, "is not attached")?;
    let args = "--target output --output WAYLAND-1 --seat out1 --user Second_User";
    let session = launch(args).open_in(&lab)?;
    let covers = |session: &Session, name: &str| {
        let what = format!("the session is fullscreen on {name}");
        within(2.0, || {
            let window = window_of(session);
            let there = window["monitor"] == lab.output(name)["id"];
            ensure(there && number(&window["fullscreen"]) > 0.0, &what, window)
        })
    };
    covers(&session, "WAYLAND-1")?;
    same(&window_of(&session), "pinned", json!([false]))?;
    let wanted = json!(["output", "WAYLAND-1", "out1", "Second User", "native"]);
    same(&session.about, "target output seat user scale_mode", wanted)?;
    let tmux = session.about["tmux_socket"].as_str().unwrap_or_default();
    let own = tmux.ends_with("/mios-nested-out1");
    ensure(own, "the seat has a tmux of its own", tmux)?;
    let (width, height) = lab.size();
    within(2.0, || {
        let output = session.monitor();
        let [w, h, scale] = size(&output);
        let off = (w - width.round()).abs() + (h - height.round()).abs();
        let whole = scale == 1.0 && off <= 4.0;
        ensure(whole, "it covers the output pixel by pixel", output)
    })?;
    let wanted = json!(["running", "Second User", "output", "WAYLAND-1", session.pid]);
    let entry = seat(&lab, "out1")?;
    same(&entry, "state user target output compositor_pid", wanted)?;
    let taken = launch("--target window --seat out1");
    refused(&lab, taken, "already in use")?;
    finish(session)?;

    // The remote display, which may attach late.
    let late = |args: &str| {
        let table = "desktop.nested.targets.remote";
        let plan = launch(args).set(table, "outputs", "[\"WAYLAND-2\"]");
        plan.set(table, "wait_ms", "8000")
    };
    let none = "no remote display output is attached";
    refused(&lab, late("--target remote"), none)?;
    let display = setting(&["remote", "rdp", "virtual_output"]);
    let display = display.as_str().unwrap();
    lab.ctl(&["output", "create", "headless", display]);
    let width = || named(&lab.json("monitors all"), "name", display)["width"].clone();
    let usable = wait(2.0, || (number(&width()) > 0.0).then_some(())).is_some();
    // Some graphics drivers cannot draw a headless output in a nested compositor: it stays empty and unused.
    if width() == 0 {
        refused(&lab, late("--target remote"), none)?;
    }
    lab.ctl(&["output", "remove", display]);
    let (kind, name) = match usable {
        true => ("headless", display),
        false => ("wayland", "WAYLAND-2"),
    };
    let before = launched(&lab);
    let (session, waited) = thread::scope(|scope| {
        let attach = scope.spawn(|| {
            pause(1.0);
            let waited = launched(&lab) == before;
            lab.ctl(&["output", "create", kind, name]);
            waited
        });
        let session = late("--target remote --seat rem1").open_in(&lab);
        (session, attach.join().unwrap())
    });
    let mut session = session?;
    ensure(waited, "the session waits for its display", ())?;
    let (own, about) = (session.monitor(), &session.about);
    let instance = &about["instance"];
    let wanted = json!({"mode": "mirror", "runtime": session.runtime, "output": own["name"],
            "hypr_instance": instance["instance"], "wayland_display": instance["wl_socket"]});
    let wanted = json!(["remote", name, name, wanted]);
    same(about, "target remote/output output serve", wanted)?;
    covers(&session, name)?;
    let unscaled = own["scale"] == 1.0;
    ensure(unscaled, "the remote session is not scaled", &own)?;
    let [w, h, _] = size(&lab.output(name));
    until(2.5, "the remote output shows the session", || {
        let mut grim = lab.command("grim");
        let shot = grim.args(["-t", "ppm", "-o", name, "-"]).output();
        shot.is_ok_and(|shot| {
            Picture::read(&shot.stdout).is_ok_and(|shot| {
                let shape = shot.width as f64 / shot.height as f64;
                (shape - w / h).abs() < 0.005 && colours(&shot) > 8
            })
        })
    })?;
    // Its display came after the launch.
    session.before = session.parent.as_it_is()?;
    finish(session)?;
    lab.ctl(&["output", "remove", name]);

    // Without a seat: the host's /tmp, with the plugins' files masked.
    let session = launch("--target window").open_in(&lab)?;
    let wanted = json!(["", "shared", null]);
    same(&session.about, "seat tmp pad_state", wanted)?;
    let status = identity(session.room_status()?);
    let wanted = json!([identity("/tmp"), status]);
    same(&look(&session, &[])?, "tmp status", wanted)?;
    let files = setting(&["desktop", "nested", "private_files"]);
    let masks = names(&session.runtime.join("private"));
    let all = masks.len() == files.as_array().unwrap().len();
    ensure(all, "each private file is masked", masks)?;
    finish(session)?;
    finish(lab)
}

fn assigned_devices() -> Check {
    Host::here()?;
    uinput()?;
    let lab = launch(LAB).open()?;
    let name = |which: &str| format!("MiOS Nested Live Pad {which} {}", std::process::id());
    let pads = [Pad::new(&name("A"))?, Pad::new(&name("B"))?];
    let [a, b] = pads.each_ref().map(|pad| pad.node.as_str());
    let with = |seat: &str, device: &str| {
        launch(&format!("--target window --seat {seat} --device {device}"))
    };
    let by_name = format!("name:{}", name("A").replace(' ', "_"));
    let session = with("dev1", &by_name).open_in(&lab)?;
    let link = link(&session).canonicalize()?;
    let right = link == session.runtime.canonicalize()? && !link.starts_with(&lab.runtime);
    let what = "the parent's link leads to the session, outside the parent's folder";
    ensure(right, what, link)?;
    let socket = &session.host.env["HYPRLAND_INSTANCE_SIGNATURE"];
    let socket = session.runtime.join(format!("hypr/{socket}/.socket2.sock"));
    let usable = socket.exists() && socket.as_os_str().len() <= 107;
    ensure(usable, "the event socket has a short path", socket)?;
    let about = &session.about;
    same(about, "physical_controllers_assigned", json!([true]))?;
    let known = seat(&lab, "dev1")?["devices"].clone();
    let devices = &about["devices"];
    let one = devices.as_array().is_some_and(|all| all.len() == 1);
    let what = format!("one device is assigned, and registered: {known}");
    ensure(one && known == *devices, &what, devices)?;
    let wanted = json!([a, "controller", true]);
    same(&devices[0], "path kind virtual", wanted)?;
    refused(&lab, with("dev2", a), "exclusive refuses")?;
    refused(&lab, with("dev1", b), "already in use")?;

    let look = look(&session, &pads)?;
    let siblings = devices[0]["siblings"].as_array().into_iter().flatten();
    let nodes = siblings.filter_map(Value::as_str).chain([a]);
    let nodes: BTreeSet<_> = nodes.map(|node| &node["/dev/input/".len()..]).collect();
    let seen: BTreeSet<_> = look["devices"].as_str().unwrap().split(' ').collect();
    ensure(seen == nodes, &format!("only {nodes:?} are listed"), seen)?;
    // Type 1 (a key), its code, and 1 for pressed.
    has(&look["events"].to_string(), &[&format!(" 1 {TRIGGER} 1 0")])?;
    has(&look["other"].to_string(), &["No such file"])?;
    same(&look, "seat", json!(["dev1"]))?;
    finish(session)?;
    // The device is free again.
    finish(with("dev2", a).open_in(&lab)?)?;
    finish(lab)
}

fn room_window() -> Check {
    Host::here()?;
    let plugin = plugin("hypr3d")?;
    let path = format!("{plugin:?}");
    let plan = |args: &str| launch(args).set("desktop.hyprland.hypr3d", "path", &path);
    let lab = plan(LAB).open()?;
    let closed = plan("--target hypr3d").set("desktop.nested.targets.hypr3d", "open_room", "false");
    refused(&lab, closed, "room is not open")?;
    let status = lab.runtime.join("tmp/hypr3d-status.txt");
    let written = || fs::metadata(&status).map_or(0, |file| file.len());
    let before = written();
    // The launcher loads the plugin into the parent and opens the room, as the desktop's own key does.
    let session = plan("--target hypr3d --seat room1").open_in(&lab)?;
    ensure(lab.in_room(), "the room opened", ())?;
    same(&session.about, "room_window", json!([true]))?;
    let own = session.about["parent_window"].as_str().unwrap_or_default();
    let room = lab.room().ok_or("the room does not describe itself")?;
    let shown = number(&named(&room["windows"], "id", own)["scale"]) > 0.0;
    ensure(shown, "the session is a window of the room", room)?;
    same(&window_of(&session), "pinned", json!([false]))?;
    fits_soon(&session, 3.0)?;
    finish(session)?;
    lab.eval("hl.plugin.hypr3d.close()")?;
    // The room's closing animation must be over before its plugin goes.
    pause(1.5);
    lab.ctl(&["plugin", "unload", &plugin]);
    let what = "the room wrote its status file in the session's own /tmp";
    ensure(written() > before, what, (before, written()))?;
    // The room's status file is the session's own.
    same(&look(&lab, &[])?, "status", json!([identity(&status)]))?;
    finish(lab)
}

pub const CASES: &[Case] = &[
    ("nested sessions are judged by proven rules", || {
        let output = |w: u32, h: u32, scale: f64| json!({"width": w, "height": h, "scale": scale});
        assert_eq!((fit(1280.0, 800.0), fit(640.0, 400.0)), (1.0, 0.5));
        assert_eq!((fit(64.0, 40.0), fit(12800.0, 8000.0)), (0.25, 8.0));
        // 1.35 leaves half pixels; the nearest scale that does not is 4/3.
        assert_eq!(fit(2560.0, 1080.0), 160.0 / 120.0);
        assert!(fits(&output(640, 400, 0.5)) && !fits(&json!({})));
        assert!(!fits(&output(640, 400, 0.6)) && !fits(&output(640, 400, 1.0)));

        let layers = |bar: u32, dock: u32| {
            json!({"WAYLAND-1": {"levels": {"3": [], "2": [
                {"namespace": "mios-topbar", "w": 1280, "h": bar},
                {"namespace": "mios-dock", "w": dock, "h": 90},
                {"namespace": "mios-idle", "w": 9000, "h": 0}]}}})
        };
        let small = output(640, 400, 0.5);
        shell_shrinks(&layers(40, 500), &small)?;
        // A thick bar, a layer wider than the output, no shell, and a shell drawn at full size.
        for (bad, scale, why) in [
            (layers(200, 500), 0.5, "mios-topbar"),
            (layers(40, 1400), 0.5, "mios-dock"),
            (json!({}), 0.5, "two shell layers"),
            (layers(40, 500), 1.0, "mios-topbar"),
        ] {
            let told = shell_shrinks(&bad, &output(640, 400, scale)).unwrap_err();
            has(&told.to_string(), &[why])?;
        }

        let binds = json!([{"key": "Print", "modmask": 0}, {"key": "print", "modmask": 0},
            {"key": "Print", "modmask": 68}, {"key": "F11", "modmask": 64}]);
        assert_eq!(bound(&binds, "", "Print"), 2);
        assert_eq!(bound(&binds, "SUPER CTRL", "PRINT"), 1);
        assert_eq!(bound(&binds, "SUPER CTRL", "F11"), 0);

        for (paint, count) in [((|_| 9) as fn(usize) -> u8, 1), (|n| (n % 128) as u8, 64)] {
            let mut ppm = b"P6\n128 128\n255\n".to_vec();
            ppm.extend((0..128 * 128).flat_map(|n| [paint(n), 0, 0]));
            assert_eq!(colours(&Picture::read(&ppm)?), count);
        }

        // The kernel reads a new device's ids at 80 and its limits from 92 on, 64 axes for each kind of limit.
        let about = user_dev("pad", [3, 0x45e, 7, 1], &[(2, [1023, -5, 0, 128])]);
        assert_eq!((about.len(), &about[..4]), (1116, &b"pad\0"[..]));
        assert_eq!(about[80..92], [3, 0, 0x5e, 4, 7, 0, 1, 0, 0, 0, 0, 0]);
        let limit = |kind: usize| about[92 + (64 * kind + 2) * 4..].first_chunk().copied();
        let limits = [0, 1, 2, 3].map(|kind| limit(kind).map(i32::from_ne_bytes));
        assert_eq!(limits, [1023, -5, 0, 128].map(Some));
        let set = about[92..].iter().filter(|byte| **byte != 0).count();
        assert_eq!(set, 2 + 4 + 1, "every other limit is 0");
        Ok(())
    }),
    ("a nested session's settings decide its keys", || {
        let configuration = |plan: Plan| {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("mios.toml");
            write(&file, &plan.settings);
            let args = ["nested-session", "--layout", "pip", "--dry-run"];
            let run = native("mios-gen").args(args).env("MIOS_VENDOR_TOML", file);
            run.env("XDG_RUNTIME_DIR", dir.path()).ok()
        };
        let lua = configuration(capturing("SUPER+CTRL"))?;
        for (pattern, count) in [
            (r#"hl\.bind\("Print""#, 1),
            // Workspace keys are written out one by one, so a check can read them.
            (r#"(?m)^hl\.bind\("SUPER \+ (?:SHIFT \+ )?\d""#, 20),
            (r"\.\. key, hl\.dsp\.(?:focus|window\.move)", 0),
        ] {
            let found = Regex::new(pattern)?.find_iter(&lua).count();
            ensure(found == count, &format!("{pattern}: {count} times"), found)?;
        }
        let layout = "hl.device({name = \"mios-vctl-keyboard\", kb_layout = \"us\"})";
        let zoom = "key=\"SUPER+CTRL+equal\",dispatcher=d,escape=";
        let capture = "local capture_fullscreen=";
        let on = [format!("{zoom}true"), format!("{capture}true")];
        has(&lua, &[layout, &on[0], &on[1]])?;
        // Other settings give another desktop.
        let plan = capturing("SUPER+ALT").set(CONTROLLER, "capture_fullscreen", "false");
        let other = configuration(plan.set(CONTROLLER, "virtual_keyboard_layout", "\"\""))?;
        let off = on.map(|text| text.replace("true", "false"));
        has(&other, &[&off[0], &off[1]])?;
        lacks(&other, &["mios-vctl-keyboard\", kb_layout"])
    }),
    ("a nested session fits its window and zooms", fits_and_zooms),
    ("desktop keys reach past a captured app", keys_over_an_app),
    ("a nested session opens where it is told", launch_targets),
    ("a nested session gets only its devices", assigned_devices),
    ("a nested session opens as a 3D room window", room_window),
];
