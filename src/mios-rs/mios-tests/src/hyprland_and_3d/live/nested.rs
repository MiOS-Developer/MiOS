// AI-hint: Live tests of nested sessions: launch targets, private devices and files, scaling, and the global keys over a captured app.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-gen/src/nested_session.rs, tools/native/mios-gen/src/nested_devices.rs, tools/native/mios-gen/src/session_scale.rs, tools/native/mios-gen/src/global_bindings.rs, usr/share/mios/mios.toml
use super::*;
use std::{
    collections::BTreeSet, ffi::c_ulong, io::Write, os::fd::AsRawFd, os::unix::fs::MetadataExt,
};

const TRIGGER: u16 = 0x120;
const CONTROLLER: &str = "keybindings.global.controller";
/// Each modifier's name, key and bit.
const MODS: [(&str, &str, u64); 3] = [
    ("SUPER", "Super_L", 64),
    ("CTRL", "Control_L", 4),
    ("SHIFT", "Shift_L", 1),
];

/// Fails the case unless this holds, saying what broke.
macro_rules! must {
    ($holds:expr => $($why:tt)+) => {
        let holds: bool = $holds;
        if !holds {
            return Err(format!($($why)+).into());
        }
    };
}
/// The same, once it holds within this many seconds.
macro_rules! soon {
    ($seconds:expr, $holds:expr => $($why:tt)+) => {
        must!(wait($seconds, || $holds.then_some(())).is_some() => $($why)+)
    };
}
/// Presses a chord, then waits like `soon!`.
macro_rules! press {
    ($session:expr, $mods:expr, $key:expr; $($then:tt)+) => {
        chord(&$session, $mods, $key);
        soon!($($then)+)
    };
}
/// Fails unless these keys ("a b/c") have these values.
fn same(whole: &Value, keys: &str, wanted: Value) -> Check {
    let of = |key| whole.pointer(&format!("/{key}")).cloned();
    let found = keys
        .split(' ')
        .map(|key| of(key).unwrap_or(json!("missing")));
    let found = Value::Array(found.collect());
    must!(found == wanted => "{found}, not {wanted}");
    Ok(())
}
/// The entry of a list whose `key` has this value, or null.
fn member(list: &Value, key: &str, value: &Value) -> Value {
    let mut all = list.as_array().into_iter().flatten();
    let found = all.rfind(|one| one[key] == *value);
    found.cloned().unwrap_or_default()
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
    let nested = |key| {
        let value = setting(&["desktop", "nested", key]);
        let whole = value.as_integer().map(|n| n as f64);
        value.as_float().or(whole).unwrap()
    };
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
fn shell_layers(layers: &Value) -> Vec<&Value> {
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
    must!(all.len() >= 2 => "too few shell layers: {all:?}");
    for one in all {
        let [w, h] = ["w", "h"].map(|key| (number(&one[key]) * scale).round());
        let bar = w < width * 0.5 || h <= height * 0.2;
        let fine = w <= width + 1.0 && h <= height + 1.0 && bar;
        must!(fine || w * h == 0.0 => "{} is {w}x{h} on {width}x{height}", one["namespace"]);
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
/// How many colours a picture has when it is shrunk to 64x64; an empty output has one or a few.
fn colours(picture: &Picture) -> usize {
    let (w, h) = (picture.width / 64, picture.height / 64);
    let blocks = (0..64 * 64).map(|n| picture.part(n % 64 * w, n / 64 * h, w, h));
    let colours = blocks.map(|b| b.mean().map(|c| c.round() as u8));
    colours.collect::<BTreeSet<_>>().len()
}
/// Programs called `name` that belong to the session with this runtime folder.
fn programs(runtime: &Path, name: &str) -> Vec<u32> {
    let mine = format!("XDG_RUNTIME_DIR={}\0", runtime.display());
    let of = |pid: &u32| {
        let whole = |file| fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
        let has = |file, text: &str| String::from_utf8_lossy(&whole(file)).contains(text);
        has("cmdline", name) && has("environ", &mine)
    };
    let pids = names(Path::new("/proc")).into_iter();
    pids.filter_map(|pid| pid.parse().ok()).filter(of).collect()
}

/// A chord as a keyboard makes it: each modifier held as its own key.
fn chord(session: &Session, mods: &str, key: &str) {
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
fn focus(session: &Session, address: &str) -> Check {
    session.dispatch(&format!("focus({{window='address:{address}'}})"))?;
    soon!(4.0, (session.json("activewindow")["address"] == address) => "{address} got no focus");
    Ok(())
}
fn runtime_text(session: &Session, name: &str) -> String {
    let bytes = fs::read(session.runtime.join(name)).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into()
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
/// Opens a session inside another one; `args` start with the target, and `_` in them is a space.
fn inside(parent: &Session, plan: Plan, args: &str) -> Fallible<Session> {
    target(plan, args).open_in(parent)
}
fn target(plan: Plan, args: &str) -> Plan {
    let args = format!("--target {args}");
    let args: Vec<String> = args.split(' ').map(|arg| arg.replace('_', " ")).collect();
    plan.args(&args.iter().map(String::as_str).collect::<Vec<_>>())
}
/// A launch in `parent` that must be refused for this reason and leave nothing.
fn refused(parent: &Session, plan: Plan, args: &str, why: &str) -> Check {
    let before = launched(parent);
    let (code, told) = target(plan, args).refused_in(parent)?;
    must!(code == 1 && told.contains(why) => "{args}: exit {code}, not {why}: {told}");
    soon!(5.0, (launched(parent) == before) => "{args} left {:?}", launched(parent));
    Ok(())
}
/// Where the desktop around a session finds it.
fn link(session: &Session) -> PathBuf {
    let around = Path::new(&session.parent.env["XDG_RUNTIME_DIR"]);
    around.join(format!("mios-nested-desktop-{}", session.launcher.id()))
}
/// Ends a session; its folder, link and seat entry must go with it.
fn finish(session: Session) -> Check {
    let mut all = vec![session.runtime.clone(), link(&session)];
    all.extend(session.about["registry"].as_str().map(PathBuf::from));
    session.close()?;
    let left = || all.iter().find(|path| path.symlink_metadata().is_ok());
    soon!(2.0, left().is_none() => "the session left {:?}", left());
    Ok(())
}
/// A seat's entry in the registry of the desktop around it.
fn seat(parent: &Session, name: &str) -> Fallible<Value> {
    let file = format!("mios/nested-sessions/{name}.json");
    Ok(serde_json::from_str(&runtime_text(parent, &file))?)
}
/// The parent that other sessions open in. Its seat has a private /tmp, so nothing in it reaches the host's files.
fn lab(plan: Plan) -> Fallible<Session> {
    plan.args(&["--layout", "pip", "--seat", "lab"]).open()
}

/// Lists the input devices, the seat, what opening another device gave, /tmp, the 3D room's status file and input events.
const LOOK: &str = r#"export LC_ALL=C; exec > "$1.part" 2>&1
echo $(ls /dev/input); echo "$MIOS_NESTED_SEAT"
echo $( (: < "$2") 2>&1 && echo opened)
stat -c '%i %d' /tmp; echo $(stat -c '%i %d' /tmp/hypr3d-status.txt 2>/dev/null)
[ -z "$3" ] || echo $(timeout 15 dd if="$3" bs=24 count=4 status=none | od -An -v -w24 -tu2)
mv "$1.part" "$1"
"#;
/// Runs that as a child of the session's compositor; it also reads events from `device` while the pads are pressed.
fn look(s: &Session, other: &str, device: &str, pads: &[Pad]) -> Fallible<[String; 6]> {
    // The runtime folder, unlike /tmp, is the same inside and outside.
    let (script, seen) = (s.runtime.join("look.sh"), s.runtime.join("look"));
    write(&script, LOOK);
    fs::remove_file(&seen).ok();
    let (at, to) = (script.display(), seen.display());
    let run = format!("hl.exec_cmd(\"sh '{at}' '{to}' '{other}' '{device}'\")");
    must!(s.eval(&run)? == "ok" => "not started: {run}");
    let told = wait(20.0, || {
        pads.iter().for_each(Pad::press);
        pause(0.25);
        fs::read_to_string(&seen).ok()
    });
    let told = told.ok_or("nothing came back from inside the session")?;
    let mut lines = told.lines().map(String::from);
    Ok([(); 6].map(|()| lines.next().unwrap_or_default()))
}
/// A file's identity, as `look` reports it.
fn identity(path: impl AsRef<Path>) -> String {
    let file = fs::metadata(path);
    file.map_or("absent".into(), |f| format!("{} {}", f.ino(), f.dev()))
}

/// A joystick of our own. It has no south button, so the desktop does not take it for a gamepad and never acts on it.
struct Pad {
    device: fs::File,
    node: String,
}
extern "C" {
    fn ioctl(fd: i32, request: c_ulong, ...) -> i32;
}
fn uinput() -> Fallible<fs::File> {
    let device = fs::OpenOptions::new().write(true).open("/dev/uinput");
    device.map_err(|e| skip(format!("needs /dev/uinput: {e}")).unwrap_err())
}
impl Pad {
    fn new(name: &str) -> Fallible<Pad> {
        let mut device = uinput()?;
        let ask = |device: &fs::File, request: c_ulong, value: c_ulong| {
            // SAFETY: these uinput requests take one integer.
            let done = unsafe { ioctl(device.as_raw_fd(), request, value) };
            let why = std::io::Error::last_os_error();
            (done >= 0).then_some(()).ok_or(why)
        };
        // Keys and axes: two buttons, x and y.
        let (kind, key, axis) = (0x4004_5564, 0x4004_5565, 0x4004_5567);
        for (request, value) in [(kind, 1), (kind, 3), (axis, 0), (axis, 1)] {
            ask(&device, request, value)?;
        }
        ask(&device, key, TRIGGER.into())?;
        ask(&device, key, 0x121)?;
        // struct uinput_user_dev: the name, the ids, then 64 axes each of greatest, least, fuzz and flat.
        let mut about = name.as_bytes().to_vec();
        about.resize(80, 0);
        about.extend([6, 0x1234, 0x5678, 1, 0, 0].map(u16::to_ne_bytes).concat());
        about.extend([255, 255].map(i32::to_ne_bytes).concat());
        about.resize(80 + 12 + 4 * 64 * 4, 0);
        device.write_all(&about)?;
        ask(&device, 0x5501, 0)?;
        let all = Path::new("/sys/class/input");
        let named = |event: &String| {
            let own = fs::read_to_string(all.join(event).join("device/name"));
            event.starts_with("event") && own.is_ok_and(|own| own.trim() == name)
        };
        let node = wait(5.0, || names(all).into_iter().find(named));
        let node = format!("/dev/input/{}", node.ok_or("no joystick appeared")?);
        soon!(5.0, fs::File::open(&node).is_ok() => "{node} is not readable");
        Ok(Pad { device, node })
    }
    fn press(&self) {
        // struct input_event: an ignored time, then type, code and value.
        for (kind, code, value) in [(1, TRIGGER, 1), (0, 0, 0), (1, TRIGGER, 0), (0, 0, 0)] {
            let event = [0, 0, 0, 0, 0, 0, 0, 0, kind, code, value, 0].map(u16::to_ne_bytes);
            (&self.device).write_all(&event.concat()).ok();
        }
    }
}

/// Fullscreen counts as captured, and `escape` is what reaches the desktop from there.
fn capturing(escape: &str) -> Plan {
    let plan = Plan::default().set(CONTROLLER, "capture_fullscreen", "true");
    plan.set("keybindings.global", "bypass_mod", &format!("\"{escape}\""))
}
/// Opens a session with a terminal that is fullscreen, and so captured; gives its address.
fn captured(plan: Plan) -> Fallible<(Session, String)> {
    let mut session = plan.open()?;
    let window = session.terminal("mios-keys-test", "keys", "sleep 300")?;
    focus(&session, &window)?;
    fullscreen(&session, &window, "SUPER", 2)?;
    let context = session.ask("MIOS_INPUT_POLICY.context()");
    must!(context == "app-capture" => "a fullscreen app has the context {context}");
    Ok((session, window))
}
/// F11 with these modifiers gives the window this fullscreen state.
fn fullscreen(session: &Session, window: &str, mods: &str, state: u64) -> Check {
    chord(session, mods, "F11");
    let now = || session.window(window).unwrap_or_default()["fullscreen"].clone();
    soon!(5.0, (now() == state) => "{mods} F11 gave fullscreen {}, not {state}", now());
    Ok(())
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
    focus(session, &window)?;
    ask(&["split-window", "-t", "u1"])?;
    let route = ask(&["show", "-sv", "@mios-menu-keys"])?;
    must!(route == "C-b Space" => "the menu's published route is {route}");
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
        must!(!zoomed() => "a pane is zoomed before the menu");
        if way == "real keys" {
            chord(session, "CTRL", "b");
            chord(session, "", "space");
        } else {
            send(&["C-b", "Space"])?;
        }
        soon!(5.0, open() => "the tmux menu does not open by {way}");
        if way == "real keys" {
            chord(session, "SHIFT", "p");
            chord(session, "", "z");
        } else {
            send(&["P"])?;
            pause(0.4);
            send(&["z"])?;
        }
        soon!(4.0, zoomed() => "Zoom in the tmux menu does nothing by {way}");
        soon!(5.0, !open() => "the tmux menu stays open by {way}");
        ask(&["resize-pane", "-Z", "-t", "u1"])?;
    }
    Ok(())
}

/// The person's own settings file and document portals, which a case must not change.
fn personal() -> (Option<Vec<u8>>, usize) {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    // Nested sessions mount theirs in their own folders.
    let own = |line: &&str| line.contains("fuse.portal") && !line.contains("mios-nested-desktop-");
    let settings = fs::read(home.join(".config/mios/mios.toml")).ok();
    (settings, mounts.lines().filter(own).count())
}

fn fits_and_zooms() -> Check {
    needs_path("/usr/libexec/mios/mios-inputd")?;
    let launcher = Host::here()?.launcher.display().to_string();
    let before = personal();
    let mut plan = plain();
    let verb = |program: &str| format!("[\"{program}\", \"session-scale\", ");
    let (shipped, ours) = (verb("/usr/bin/mios-gen"), verb(&launcher));
    plan.settings = plan.settings.replace(&shipped, &ours);
    let session = plan.open()?;
    soon!(8.0, fits(&session.monitor()) => "the output does not fit: {}", session.monitor());
    let output = session.monitor();
    must!(scale(&session) < 1.0 => "a PiP does not scale the desktop down: {output}");
    lacks(&runtime_text(&session, "desktop.log"), &["nvalid scale"])?;
    let shell = |one: &&Value| {
        let name = one["namespace"].to_string();
        name.contains("mios") || name.contains("quickshell")
    };
    let shown = || session.json("layers");
    let count = || shell_layers(&shown()).into_iter().filter(shell).count();
    soon!(20.0, (count() >= 2) => "the session's shell did not appear: {}", shown());
    pause(1.0);
    shell_shrinks(&shown(), &output)?;
    let binds = session.json("binds");
    for key in ["equal", "minus", "0", "mouse_up", "mouse_down"] {
        must!(bound(&binds, "SUPER CTRL", key) > 0 => "SUPER+CTRL+{key} is not bound");
    }

    let base = scale(&session);
    let larger = || scale(&session) > base + 1e-6;
    let is_base = || (scale(&session) - base).abs() < 1e-6;
    press!(session, "SUPER CTRL", "equal"; 8.0, larger() => "SUPER+CTRL+= does not zoom in");
    chord(&session, "SUPER CTRL", "minus");
    press!(session, "SUPER CTRL", "minus"; 8.0, (scale(&session) < base - 1e-6) => "SUPER+CTRL+- twice does not zoom out");
    press!(session, "SUPER CTRL", "0"; 8.0, is_base() => "SUPER+CTRL+0 does not reset the zoom");
    must!(personal() == before => "zooming a nested session wrote the user's settings");

    // From here the session stands in for a desktop around another session, then for one with none.
    let desktop = tempfile::tempdir()?;
    let at = |name: &str| desktop.path().join(name);
    let (sockets, settings) = (at("hypr"), at("mine.toml"));
    std::os::unix::fs::symlink(session.runtime.join("hypr"), sockets)?;
    let verb = |way: &str| {
        let run = session.run(&launcher).args(["session-scale", way]);
        let run = run.env("XDG_RUNTIME_DIR", desktop.path());
        run.env("MIOS_USER_TOML", &settings).ok()
    };
    let window = || session.json("activewindow")["address"].clone();
    soon!(20.0, window().is_string() => "the session has no focused window");
    let inner = at("mios-nested-desktop-route/session.json");
    let mut about = session.about.clone();
    about["parent_window"] = window();
    write(&inner, &about.to_string());
    has(&verb("up")?, &["nested session zoom"])?;
    soon!(8.0, larger() => "the focused nested session does not zoom");
    verb("reset")?;
    soon!(8.0, is_base() => "the focused nested session does not reset");

    fs::remove_file(&inner)?;
    let kept = "[identity]\nkeep = \"this\"\n";
    write(&settings, kept);
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    fs::set_permissions(&settings, private)?;
    verb("up")?;
    soon!(8.0, larger() => "the output's scale does not step");
    let (output, saved) = (session.monitor(), fs::read_to_string(&settings)?);
    let name = output["name"].as_str().ok_or("the output has no name")?;
    let table: toml::Table = saved.parse()?;
    let step = &table["desktop"]["hyprland"]["monitors"][name]["scale"];
    let off = step.as_float().unwrap_or_default() - scale(&session);
    must!(off.abs() < 1e-6 => "the saved scale {step} is not the live one: {output}");
    must!(saved.starts_with(kept) => "other settings changed: {saved}");
    let mode = fs::metadata(&settings)?.mode() & 0o777;
    must!(mode == 0o600 => "the settings are no longer private: {mode:o}");
    let mark = session.ask(&format!("type((MIOS_SCALE_EXPLICIT or {{}})['{name}'])"));
    must!(mark == "number" => "the scale is not marked as chosen: {mark}");
    verb("reset")?;
    let left = fs::read_to_string(&settings)?;
    must!(left.starts_with("[identity]") && !left.contains("monitors") => "reset left {left}");
    finish(session)?;
    must!(personal() == before => "the case changed the user's settings or portals");
    Ok(())
}

fn keys_over_an_app() -> Check {
    needs(&["alacritty", "tmux", "pgrep"])?;
    needs_path("/usr/bin/mios-shot")?;
    needs_path("/usr/bin/miosd")?;
    // Control: a key that is no escape does nothing over the app, and works again beside it.
    let (session, window) = captured(capturing("SUPER+ALT"))?;
    let base = scale(&session);
    let larger = || (scale(&session) > base + 1e-6).then_some(());
    chord(&session, "SUPER CTRL", "equal");
    must!(wait(5.0, larger).is_none() => "a key that is no escape acts over a captured app");
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    chord(&session, "SUPER CTRL", "equal");
    must!(wait(5.0, larger).is_some() => "SUPER+CTRL+= does not zoom beside the app");
    finish(session)?;

    let (mut session, window) = captured(capturing("SUPER+CTRL"))?;
    let errors = session.ctl(&["configerrors"]).to_lowercase();
    must!(errors.is_empty() || errors.contains("no errors") => "configuration: {errors}");
    lacks(&runtime_text(&session, "desktop.log"), &["section failed"])?;
    let binds = session.json("binds");
    must!(bound(&binds, "", "Print") == 1 => "Print is not bound exactly once");
    let mut keys = vec![("SUPER", "F11".into())];
    keys.extend(["Print", "F11", "Escape"].map(|key| ("SUPER CTRL", key.into())));
    keys.extend((0..10).map(|n| ("SUPER", n.to_string())));
    keys.extend((0..10).map(|n| ("SUPER SHIFT", n.to_string())));
    for (mods, key) in keys {
        must!(bound(&binds, mods, &key) > 0 => "{mods} {key} is not bound");
    }
    let taken = session.ask("tostring(MIOS_INPUT_POLICY.captured(hl.get_active_window()))");
    must!(taken == "true" => "captured() of a fullscreen app: {taken}");

    let base = scale(&session);
    press!(session, "SUPER CTRL", "equal"; 5.0, (scale(&session) > base + 1e-6) => "SUPER+CTRL+= does not zoom over the app");
    session.eval("mios_nested_zoom('reset')")?;
    soon!(4.0, ((scale(&session) - base).abs() < 1e-6) => "the zoom does not reset");
    chord(&session, "SUPER", "c");
    pause(1.1);
    must!(session.window(&window).is_some() => "SUPER+C closed the captured app");
    let shots = || programs(&session.runtime, "mios-shot");
    chord(&session, "", "Print");
    pause(1.5);
    must!(shots().is_empty() => "Print took a picture over the captured app");
    press!(session, "SUPER CTRL", "Print"; 4.0, !shots().is_empty() => "SUPER+CTRL+Print starts no screenshot");
    // Escape ends the selection, as for a person, so that it lets go of the keyboard.
    press!(session, "", "Escape"; 4.0, shots().is_empty() => "Escape does not cancel the screenshot");

    focus(&session, &window)?;
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    let context = session.ask("MIOS_INPUT_POLICY.context()");
    must!(context != "app-capture" => "the app is still captured beside fullscreen");
    fullscreen(&session, &window, "SUPER CTRL", 2)?;
    fullscreen(&session, &window, "SUPER CTRL", 0)?;
    for id in [2, 1] {
        chord(&session, "SUPER", &id.to_string());
        let now = || session.json("activeworkspace")["id"].clone();
        soon!(4.0, (now() == id) => "SUPER+{id} shows workspace {}", now());
    }
    focus(&session, &window)?;
    press!(session, "SUPER", "c"; 5.0, session.window(&window).is_none() => "SUPER+C does not close a free app");
    tmux_menu(&mut session)?;
    finish(session)
}

/// The shipped settings.
fn plain() -> Plan {
    Plan::default()
}

fn launch_targets() -> Check {
    needs(&["grim"])?;
    let lab = lab(plain())?;
    let (about, tmp) = (&lab.about, lab.runtime.join("tmp"));
    let pad = tmp.join("mios-hypr3d-pad.bin");
    let keys = "target seat devices physical_controllers_assigned tmp pad_state";
    same(about, keys, json!(["pip", "lab", [], false, tmp, pad]))?;
    let around = || lab.parent.json("clients");
    let own = || member(&around(), "address", &about["parent_window"]);
    soon!(3.0, (own()["pinned"] == true) => "the session is no pinned PiP: {}", own());
    let [devices, _, other, tmp_inside, ..] = look(&lab, "/dev/input/event0", "", &[])?;
    must!(devices.is_empty() => "devices nobody assigned are listed: {devices}");
    has(&other, &["No such file"])?;
    must!(tmp_inside == identity(&tmp) => "/tmp is not the session's own");
    let masks = names(&lab.runtime.join("private"));
    must!(masks.is_empty() => "a private /tmp still has masked files: {masks:?}");

    // A whole output.
    refused(&lab, plain(), "output --output NOPE-9", "is not attached")?;
    let args = "output --output WAYLAND-1 --seat out1 --user Second_User";
    let session = inside(&lab, plain(), args)?;
    let output = |name: &str| member(&lab.json("monitors"), "name", &json!(name));
    let window = |of: &Session| lab.window(of.about["parent_window"].as_str()?);
    let covers = |of: &Session, name: &str| {
        let place = |w: Value| number(&w["fullscreen"]) > 0.0 && w["monitor"] == output(name)["id"];
        window(of).is_some_and(place)
    };
    soon!(2.0, covers(&session, "WAYLAND-1") => "the session is not fullscreen on the output");
    must!(window(&session).unwrap()["pinned"] == false => "a session on an output is pinned");
    let wanted = json!(["output", "WAYLAND-1", "out1", "Second User", "native"]);
    same(&session.about, "target output seat user scale_mode", wanted)?;
    let tmux = session.about["tmux_socket"].as_str().unwrap_or_default();
    must!(tmux.ends_with("/mios-nested-out1") => "the seat has no tmux of its own: {tmux}");
    let (width, height) = lab.size();
    let whole = |[w, h, scale]: [f64; 3]| {
        let off = (w - width.round()).abs() + (h - height.round()).abs();
        scale == 1.0 && off <= 4.0
    };
    soon!(2.0, whole(size(&session.monitor())) => "the session does not cover the output pixel by pixel");
    let wanted = json!(["running", "Second User", "output", "WAYLAND-1", session.pid]);
    let entry = seat(&lab, "out1")?;
    same(&entry, "state user target output compositor_pid", wanted)?;
    refused(&lab, plain(), "window --seat out1", "already in use")?;
    finish(session)?;

    // The remote display, which may attach late.
    let late = || {
        let table = "desktop.nested.targets.remote";
        let plan = plain().set(table, "outputs", "[\"WAYLAND-2\"]");
        plan.set(table, "wait_ms", "8000")
    };
    let none = "no remote display output is attached";
    refused(&lab, late(), "remote", none)?;
    let display = setting(&["remote", "rdp", "virtual_output"]);
    let display = display.as_str().unwrap();
    lab.ctl(&["output", "create", "headless", display]);
    let headless = || member(&lab.json("monitors all"), "name", &json!(display));
    let drawable = || number(&headless()["width"]) > 0.0;
    let usable = wait(2.0, || drawable().then_some(())).is_some();
    // Some graphics drivers cannot draw a headless output in a nested compositor: it stays empty and unused.
    if headless()["width"] == 0 {
        refused(&lab, late(), "remote", none)?;
    }
    lab.ctl(&["output", "remove", display]);
    let (kind, name) = [("wayland", "WAYLAND-2"), ("headless", display)][usize::from(usable)];
    let before = launched(&lab);
    let (session, waited) = thread::scope(|scope| {
        let attach = scope.spawn(|| {
            pause(1.0);
            let waited = launched(&lab) == before;
            lab.ctl(&["output", "create", kind, name]);
            waited
        });
        let session = inside(&lab, late(), "remote --seat rem1");
        (session, attach.join().unwrap())
    });
    let mut session = session?;
    must!(waited => "the session started before its display attached");
    let (own, about) = (session.monitor(), &session.about);
    let instance = &about["instance"];
    let wanted = json!({"mode": "mirror", "runtime": session.runtime, "output": own["name"],
            "hypr_instance": instance["instance"], "wayland_display": instance["wl_socket"]});
    let wanted = json!(["remote", name, name, wanted]);
    same(about, "target remote/output output serve", wanted)?;
    soon!(2.0, covers(&session, name) => "the session is not fullscreen on {name}");
    must!(own["scale"] == 1.0 => "the remote session is scaled: {own}");
    let [w, h, _] = size(&output(name));
    let drawn = || {
        let mut grim = lab.command("grim");
        let shot = grim.args(["-t", "ppm", "-o", name, "-"]).output().ok()?;
        let shot = Picture::read(&shot.stdout).ok()?;
        let shape = shot.width as f64 / shot.height as f64;
        ((shape - w / h).abs() < 0.005 && colours(&shot) > 8).then_some(())
    };
    wait(2.5, drawn).ok_or("the remote output does not show the session")?;
    // Its display came after the launch.
    session.before = session.parent.as_it_is()?;
    finish(session)?;
    lab.ctl(&["output", "remove", name]);

    // Without a seat: the host's /tmp, with the plugins' files masked.
    let session = inside(&lab, plain(), "window")?;
    let wanted = json!(["", "shared", null]);
    same(&session.about, "seat tmp pad_state", wanted)?;
    let [.., tmp_inside, status, _] = look(&session, "/dev/input/event0", "", &[])?;
    must!(tmp_inside == identity("/tmp") => "a session without a seat does not share /tmp");
    let files = setting(&["desktop", "nested", "private_files"]);
    let folder = session.runtime.join("private");
    let masks = names(&folder);
    must!(masks.len() == files.as_array().unwrap().len() => "masked files: {masks:?}");
    let mask = |name: &String| {
        name.ends_with("hypr3d-status.txt") && status == identity(folder.join(name))
    };
    must!(masks.iter().any(mask) => "the 3D room's status file is not masked");
    finish(session)?;
    finish(lab)
}

fn assigned_devices() -> Check {
    uinput()?;
    let lab = lab(plain())?;
    let name = |which: &str| format!("MiOS Nested Live Pad {which} {}", std::process::id());
    let pads = [Pad::new(&name("A"))?, Pad::new(&name("B"))?];
    let [a, b] = pads.each_ref().map(|pad| pad.node.as_str());
    let args = format!(
        "window --seat dev1 --device name:{}",
        name("A").replace(' ', "_")
    );
    let session = inside(&lab, plain(), &args)?;
    let link = link(&session).canonicalize()?;
    must!(link == session.runtime.canonicalize()? => "the parent's link leads to {link:?}");
    must!(!link.starts_with(&lab.runtime) => "the session lives inside its parent's folder");
    let socket = &session.host.env["HYPRLAND_INSTANCE_SIGNATURE"];
    let socket = session.runtime.join(format!("hypr/{socket}/.socket2.sock"));
    must!(socket.exists() && socket.as_os_str().len() <= 107 => "event socket: {socket:?}");
    let about = &session.about;
    same(about, "physical_controllers_assigned", json!([true]))?;
    let devices = about["devices"].as_array().ok_or("no devices")?;
    let known = seat(&lab, "dev1")?["devices"].clone();
    must!(devices.len() == 1 && known == json!(devices) => "devices {devices:?}, registered {known}");
    let wanted = json!([a, "controller", true]);
    same(&devices[0], "path kind virtual", wanted)?;
    let args = |seat: &str, node: &str| format!("window --seat {seat} --device {node}");
    refused(&lab, plain(), &args("dev2", a), "exclusive refuses")?;
    refused(&lab, plain(), &args("dev1", b), "already in use")?;

    let [listed, seat, other, .., events] = look(&session, b, a, &pads)?;
    let siblings = devices[0]["siblings"].as_array().into_iter().flatten();
    let nodes = siblings.filter_map(Value::as_str).chain([a]);
    let nodes: BTreeSet<_> = nodes.map(|node| &node["/dev/input/".len()..]).collect();
    let seen: BTreeSet<_> = listed.split(' ').collect();
    must!(seen == nodes => "the session lists {listed}, not {nodes:?}");
    // Type 1 (a key), its code, and 1 for pressed.
    let pressed = format!(" 1 {TRIGGER} 1 0");
    must!(events.contains(&pressed) => "no button press reached the session: {events}");
    has(&other, &["No such file"])?;
    must!(seat == "dev1" => "the session does not know its seat: {seat}");
    finish(session)?;
    // The device is free again.
    finish(inside(&lab, plain(), &args("dev2", a))?)?;
    finish(lab)
}

fn room_window() -> Check {
    let shipped = setting(&["desktop", "hyprland", "hypr3d", "path"]).as_str();
    let plugin = std::env::var("MIOS_HYPR3D_SO").unwrap_or(shipped.unwrap().into());
    needs_path(&plugin)?;
    let path = format!("{plugin:?}");
    let plan = || plain().set("desktop.hyprland.hypr3d", "path", &path);
    let lab = lab(plan())?;
    let closed = plan().set("desktop.nested.targets.hypr3d", "open_room", "false");
    refused(&lab, closed, "hypr3d", "room is not open")?;
    let status = lab.runtime.join("tmp/hypr3d-status.txt");
    let written = || fs::metadata(&status).map_or(0, |file| file.len());
    let before = written();
    // The launcher loads the plugin into the parent and opens the room, as the desktop's own key does.
    let session = inside(&lab, plan(), "hypr3d --seat room1")?;
    let active = || lab.ask("tostring(hl.plugin.hypr3d.active())") == "true";
    must!(active() => "the room did not open");
    same(&session.about, "room_window", json!([true]))?;
    let own = &session.about["parent_window"];
    let room = lab.room().ok_or("the room does not describe itself")?;
    let entity = member(&room["windows"], "id", own);
    must!(number(&entity["scale"]) > 0.0 => "the session is no window of the room: {room}");
    let window = member(&lab.json("clients"), "address", own);
    must!(window["pinned"] == false => "a session in the room is pinned: {window}");
    soon!(3.0, fits(&session.monitor()) => "the session does not fit: {}", session.monitor());
    finish(session)?;
    lab.eval("hl.plugin.hypr3d.close()")?;
    // The room's closing animation must be over before its plugin goes.
    pause(1.5);
    lab.ctl(&["plugin", "unload", &plugin]);
    must!(written() > before => "the room wrote no status file in the session's own /tmp");
    let [.., inside, _] = look(&lab, "/dev/input/event0", "", &[])?;
    must!(inside == identity(&status) => "the room's status file is not the session's own");
    finish(lab)
}

pub const CASES: &[Case] = &[
    ("nested sessions are judged by proven rules", || {
        let output = |w: u32, h: u32, scale: f64| json!({"width": w, "height": h, "scale": scale});
        assert_eq!((fit(1280.0, 800.0), fit(640.0, 400.0)), (1.0, 0.5));
        assert_eq!((fit(64.0, 40.0), fit(12800.0, 8000.0)), (0.25, 2.0));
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
            (json!({}), 0.5, "too few"),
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
            let found = regex::Regex::new(pattern)?.find_iter(&lua).count();
            must!(found == count => "{pattern}: {found} times, not {count}");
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
