// AI-hint: Live tests of desktop controls and the dock lamp in a private session: the key-binding editor, the magic lamp and wobble, the wallpaper of a new screen; also the file dialogs of the running desktop and the built title-bar plugin.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-controls/src/tui.rs, usr/share/mios/hyprland/plugins/mios-wobbly/lamp.cpp, usr/share/mios/quickshell/DockLamp.qml, tools/native/mios-wallpaperd/src/main.rs
use super::*;
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

const SECOND: &str = "HEADLESS-LAMP";
const MAIN: &str = "WAYLAND-1";

/// Runs a case in its own session and checks that it left the person's desktop, settings and mounts alone.
fn inside(plan: Plan, test: impl FnOnce(&mut Session) -> Check) -> Check {
    let host = Host::here()?;
    let mine = PathBuf::from(&host.env["HOME"]).join(".config/mios/mios.toml");
    let around = || -> Fallible<_> {
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let mounts = mounts.matches("fuse.portal").count();
        let pid = compositor(&host).ok_or("no pid of the person's compositor")?;
        Ok((pid, fs::read(&mine).ok(), mounts))
    };
    let before = around()?;
    let mut session = plan.open()?;
    let runtime = session.runtime.clone();
    test(&mut session)?;
    session.close()?;
    until(15.0, "the session's folder is gone", || !runtime.exists())?;
    let same = around()? == before;
    ensure(same, "the person's desktop, settings and mounts", mine)
}
fn compositor(host: &Host) -> Option<u64> {
    let all = host.json("instances");
    let ours = |one: &&Value| one["instance"] == host.env["HYPRLAND_INSTANCE_SIGNATURE"].as_str();
    all.as_array()?.iter().find(ours)?["pid"].as_u64()
}
/// Fails with what was expected and what was seen.
fn ensure(holds: bool, expected: &str, seen: impl std::fmt::Debug) -> Check {
    match holds {
        true => Ok(()),
        false => Err(format!("not so: {expected}; seen: {seen:?}").into()),
    }
}
/// Waits at most this long until it holds.
fn until(seconds: f64, expected: &str, mut holds: impl FnMut() -> bool) -> Check {
    let held = wait(seconds, || holds().then_some(()));
    ensure(held.is_some(), expected, format!("not in {seconds} s"))
}
/// The caller's build of a compositor plugin, or the installed one.
fn plugin(variable: &str, name: &str) -> Fallible<String> {
    let installed = setting(&["desktop", "hyprland", name, "path"]).as_str();
    let path = std::env::var(variable).unwrap_or(installed.unwrap().into());
    needs_path(&path)?;
    Ok(path)
}

const QUIT: &str = "q -> EXITED:0";
/// The key-binding editor in a private tmux; `press` sends it one key, by its tmux name.
struct Editor<'a> {
    folder: tempfile::TempDir,
    press: Box<dyn Fn(&str) -> Check + 'a>,
}
impl Drop for Editor<'_> {
    fn drop(&mut self) {
        self.tmux("kill-server").ok();
    }
}
impl<'a> Editor<'a> {
    fn start() -> Fallible<Editor<'a>> {
        needs(&["tmux"])?;
        native("mios-controls").args(["--help"]).ok()?;
        let mut editor = Editor {
            folder: tempfile::tempdir()?,
            press: Box::new(|_| Ok(())),
        };
        let (dir, top) = (editor.folder.path(), repo().canonicalize()?);
        // A root of its own, since saving also writes the settings' history below the root.
        for tier in ["usr", "etc"] {
            std::os::unix::fs::symlink(top.join(tier), dir.join(tier))?;
        }
        let (at, top) = (dir.display(), top.display());
        let tool = format!("bash '{top}/tools/lib/native.sh'");
        let maker = format!("#!/bin/sh\nexec {tool} mios-gen \"$@\"\n");
        let maker = stand_in(dir, "mios-gen", &maker);
        let settings = format!("MIOS_USER_TOML='{at}/mios.toml' MIOS_USER_TOML_D='{at}/none'");
        let command = format!("MIOS_GEN='{}' {settings} TERM=xterm-256color {tool} mios-controls --root '{at}'; echo EXITED:$?; sleep 600", maker.display());
        // Older tmux reads Escape and a key sent soon after it as one chord.
        let new =
            "-f /dev/null start-server ; set -s escape-time 10 ; new-session -d -s c -x 150 -y 42"
                .split(' ');
        let socket = editor.socket();
        tmux(&socket, &new.chain([&*command]).collect::<Vec<_>>())?;
        editor.press = Box::new(move |key| tmux(&socket, &["send-keys", "-t", "c", key]).map(drop));
        Ok(editor)
    }
    fn socket(&self) -> PathBuf {
        self.folder.path().join("tmux")
    }
    /// The scratch settings the editor writes.
    fn saved(&self) -> PathBuf {
        self.folder.path().join("mios.toml")
    }
    fn tmux(&self, args: &str) -> Fallible<String> {
        tmux(&self.socket(), &args.split(' ').collect::<Vec<_>>())
    }
    /// Plays lines of "what to do -> what the screen then shows". `=text` replaces the text of the open prompt and
    /// enters it, anything else is keys.
    fn play(&self, script: &str) -> Check {
        for line in script.trim().lines().map(str::trim) {
            let (act, shown) = line.split_once(" -> ").unwrap();
            let keys = match act.strip_prefix('=') {
                Some(text) => {
                    self.tmux("send-keys -t c C-u")?;
                    self.tmux(&format!("send-keys -t c -l {text}"))?;
                    "Enter"
                }
                None => act,
            };
            for key in keys.split(' ').filter(|key| *key != "wait") {
                (self.press)(key)?;
                pause(0.08);
            }
            let texts: Vec<&str> = shown.split(" | ").collect();
            // Every change of the draft is checked, which takes a while.
            let slow = shown.contains("finding(s)");
            let seconds = if slow { 60.0 } else { 15.0 };
            let mut screen = String::new();
            let seen = wait(seconds, || {
                screen = self.tmux("capture-pane -p -t c").ok()?;
                has(&screen, &texts).ok()
            });
            seen.ok_or_else(|| format!("{line}: never shown:\n{screen}"))?;
        }
        Ok(())
    }
    /// Every editing step: views, a controller button, a clashing and a free chord, and saving.
    fn edits(&self) -> Check {
        self.play(
            "wait -> MiOS Controls | saved | valid: 0 finding(s)
            ] -> [desktop-2d]
            3 -> ┌ Controller: | (BTN_SOUTH) | Hold L3+R3
            Right -> (BTN_EAST)
            / -> (Enter/Esc)
            =BTN_NORTH -> tap: the aimed window takes
            Escape / -> (Enter/Esc)
            =BTN_MODE -> hold: the Guide layer
            Escape / -> (Enter/Esc)
            =BTN_WEST -> Guide + BTN_WEST
            Enter -> (BTN_WEST)
            n Up Enter -> action <namespace>:<verb>
            =exec:foot -> Guide + BTN_WEST = exec:foot | DRAFT | valid: |  0 finding(s)
            4 Home Down c -> (Enter/Esc)
            =SUPER+c -> new finding(s) | chord = SUPER+c | !
            w -> apply blocked",
        )?;
        ensure(!self.saved().exists(), "a refused draft is not saved", "")?;
        self.play(
            "c -> (Enter/Esc)
            =SUPER+F8 -> chord = SUPER+F8 | valid: |  0 finding(s)
            w -> Write the draft to
            y -> applied to | saved | valid: |  0 finding(s)",
        )?;
        let saved = fs::read_to_string(self.saved())?;
        has(&saved, &["SUPER+F8", "exec:foot"])?;
        let mode = fs::metadata(self.saved())?.permissions().mode() & 0o777;
        ensure(mode == 0o600, "the saved file is private", mode)
    }
    /// Reads the help, then takes every change back.
    fn restores(&self) -> Check {
        self.play(
            "? -> MOVING AROUND
            Escape R -> vendor/host defaults? (y/n)
            y -> vendor/host defaults (apply | valid: |  0 finding(s)
            w -> Write the draft to
            y -> applied to",
        )?;
        let saved = fs::read_to_string(self.saved()).unwrap_or_default();
        lacks(&saved, &["keybindings"])?;
        self.play("] -> [desktop-3d]")
    }
}
fn tmux(socket: &Path, args: &[&str]) -> Fallible<String> {
    let socket = socket.display().to_string();
    let told = run("tmux").args(["-S", &socket]).args(args);
    Ok(told.limit(10).ok()?.trim_end().into())
}

/// Runs a dispatcher on one window: `how` is what the call says besides the window.
fn on(s: &Session, window: &str, call: &str, how: &str) -> Fallible<String> {
    s.dispatch(&format!("{call}({{{how}window='address:{window}'}})"))
}
/// A coloured window in the lamp session: its fill colour, and for "W" a grey ramp over colour bars.
fn paint(s: &mut Session, name: &str, [r, g, b]: [u8; 3]) -> Fallible<String> {
    let class = format!("lampt.{name}");
    let file = s.out.join(format!("{name}.toml"));
    write(&file, &format!("[colors.primary]\nbackground = \"#{r:02x}{g:02x}{b:02x}\"\nforeground = \"#ffffff\"\n[window]\nopacity = 1.0\npadding = {{ x = 0, y = 0 }}\n[font]\nsize = 10.0\n"));
    let bars = r"for r in 1 2 3 4 5 6; do for i in $(seq 0 63); do v=$((i*4)); printf '\033[48;2;%d;%d;%dm ' $v $v $v; done; printf '\033[0m\n'; done
for r in 1 2 3 4 5 6 7 8; do printf '\033[48;2;128;128;128m%20s\033[48;2;220;120;30m%20s\033[48;2;230;230;230m%20s\033[0m\n' '' '' ''; done";
    let bars = if name == "W" { bars } else { "" };
    let script = format!("printf '\\033[?25l'\n{bars}\nexec sleep 3600");
    let mut command = s.command("alacritty");
    command.arg("--config-file").arg(&file);
    command.args(["--class", &class, "-T", &class, "-e", "bash", "-c", &script]);
    let window = s.opened(&class, &mut command)?;
    // The shipped opacity would mix the background into the colours.
    let opaque = "prop='opacity', value='1 override 1 override', ";
    on(s, &window, "window.set_prop", opaque)?;
    pause(0.8);
    Ok(window)
}
/// Minimizes or restores a window through the lamp.
fn lamp(s: &Session, call: &str, window: &str) -> Fallible<String> {
    let call = format!("hl.plugin.mios_lamp.{call}({{window='address:{window}'}})");
    s.eval(&format!("hl.dispatch({call})"))
}
/// A file the dock or the lamp publishes in the session; null while there is none.
fn published(s: &Session, name: &str) -> Value {
    let text = fs::read_to_string(s.runtime.join(name)).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}
fn docks(s: &Session) -> Value {
    published(s, "mios-dock-icons.json")["outputs"].clone()
}
/// What a list of windows says about each address.
fn told(list: &Value, key: &str) -> BTreeMap<String, String> {
    let of = |one: &Value, key: &str| one[key].as_str().unwrap_or_default().to_string();
    let all = list.as_array().into_iter().flatten();
    all.map(|one| (of(one, "address"), of(one, key))).collect()
}
fn origins(s: &Session) -> BTreeMap<String, String> {
    let file = published(s, "mios-lamp-minimized.json");
    told(&file["minimized"], "monitor")
}
/// This checkout's shell for private sessions.
fn shell() -> String {
    let path = repo().join("usr/share/mios/quickshell/Nested.qml");
    path.canonicalize().unwrap().display().to_string()
}
/// Where the session's shell believes each minimized window came from.
fn believed(s: &Session) -> BTreeMap<String, String> {
    let ask = ["ipc", "--path", &shell(), "--any-display", "call"];
    let ask = s.run("quickshell").args(ask).args(["docklamp", "state"]);
    let answer = ask.limit(15).ok().unwrap_or_default();
    let state: Value = serde_json::from_str(&answer).unwrap_or_default();
    told(&state["minimized_windows"], "monitorName")
}
/// Starts the session's shell again as its launcher did, so that it only knows what the lamp published.
const RESTART: &str = r#"
for old in /proc/[0-9]*; do
    mapfile -d '' args < $old/cmdline && [[ ${args[0]} == *quickshell ]] &&
        mapfile -d '' env < $old/environ && [[ " ${env[*]} " == *" XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR "* ]] && break
    old=
done 2>/dev/null
[[ $old ]] || exit 1
kill ${old#/proc/}
while [[ $(tr -d '\0' < $old/cmdline) ]]; do sleep .1; done 2>/dev/null
echo ended
exec env -i "${env[@]}" bwrap --die-with-parent --bind / / --dev-bind /dev /dev --ro-bind /dev/null /tmp/mios-hypr3d-pad.bin --ro-bind "$XDG_RUNTIME_DIR/input" /dev/input -- "${args[@]}"
"#;
/// Pictures and the lamp's own account of one window, for this long after an action.
fn film(s: &Session, window: &str, seconds: f64) -> Fallible<(Vec<Value>, Vec<Picture>)> {
    let (mut account, mut frames) = (Vec::new(), Vec::new());
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < end {
        let status = s.ctl(&["mios-lamp", "status"]);
        let status: Value = serde_json::from_str(&status).unwrap_or_default();
        let all = status["animating"].as_array().cloned().unwrap_or_default();
        account.extend(all.into_iter().filter(|one| one["address"] == window));
        frames.push(s.picture("frame")?);
    }
    Ok((account, frames))
}

/// How many pixels have this colour, and the box around them: left, top, right, bottom.
fn spot(picture: &Picture, colour: [u8; 3], near: u8) -> (usize, Option<[usize; 4]>) {
    let (mut count, mut around) = (0, None);
    for (at, pixel) in picture.pixels().enumerate() {
        if (0..3).all(|c| pixel[c].abs_diff(colour[c]) <= near) {
            let (x, y) = (at % picture.width, at / picture.width);
            let [l, t, r, b] = around.unwrap_or([x, y, x + 1, y + 1]);
            around = Some([l.min(x), t.min(y), r.max(x + 1), b.max(y + 1)]);
            count += 1;
        }
    }
    (count, around)
}
/// The window shrinks down into the dock over several frames and is then gone.
fn funnels(spots: &[(usize, Option<[usize; 4]>)]) -> bool {
    let Some((first, Some([.., rest]))) = spots.first().copied() else {
        return false;
    };
    let share = |area: usize| area as f64 / first as f64;
    let partly = |spot: &&(usize, _)| share(spot.0) > 0.05 && share(spot.0) < 0.9;
    let partly = spots.iter().filter(partly);
    let bottoms: Vec<usize> = partly.filter_map(|spot| Some(spot.1?[3])).collect();
    let gone = share(spots.last().unwrap().0) < 0.05;
    bottoms.len() >= 2 && gone && bottoms.iter().max() >= Some(&rest)
}
/// The lamp says it ran a minimize from start to end, aimed into the dock.
fn flew(account: &[Value], dock_top: f64) -> bool {
    let all: Vec<_> = account.iter().filter(|a| a["kind"] == "minimize").collect();
    let (Some(first), Some(last)) = (all.first(), all.last()) else {
        return false;
    };
    let of = |value: &Value| value.as_f64().unwrap_or(f64::NAN);
    of(&last["t"]) >= 0.9 && of(&first["t"]) <= 0.5 && of(&first["target"][1]) >= dock_top - 2.0
}
/// The largest difference between two sets of window places.
fn moved(before: &[[f64; 4]], after: &[[f64; 4]]) -> f64 {
    let pairs = before.iter().flatten().zip(after.iter().flatten());
    pairs.map(|(a, b)| (a - b).abs()).fold(0.0, f64::max)
}

/// Shades of grey with at least 12 pixels: a smooth ramp has many, a banded one few.
fn shades(picture: &Picture) -> usize {
    let mut count = [0; 256];
    for [r, g, b] in picture.pixels().map(|p| p.map(u32::from)) {
        count[((r * 19595 + g * 38470 + b * 7471 + 0x8000) >> 16) as usize] += 1;
    }
    count.iter().filter(|many| **many >= 12).count()
}
/// The banding a fade to 0.05 in an 8-bit buffer causes.
fn banded(picture: &Picture) -> Picture {
    let band = |v: &u8| ((f64::from(*v) * 0.05).round_ties_even() * 20.0).min(255.0) as u8;
    Picture {
        rgb: picture.rgb.iter().map(band).collect(),
        ..picture.clone()
    }
}
/// Pixels where the background is a little lighter: the glass pane showing beside the bent window.
fn ghost(picture: &Picture, background: [u8; 3]) -> i64 {
    let tinted = |pixel: &[u8; 3]| {
        let more = [0, 1, 2].map(|c| i32::from(pixel[c]) - i32::from(background[c]));
        more.iter().all(|c| *c >= 0) && (2..=20).contains(&more.iter().sum::<i32>())
    };
    picture.pixels().filter(tinted).count() as i64
}
/// How much of the box around the orange bar is orange: all of it while the window is a rectangle.
fn fill(picture: &Picture) -> f64 {
    match spot(picture, [220, 120, 30], 30) {
        (count, Some([l, t, r, b])) => count as f64 / ((r - l) * (b - t)) as f64,
        _ => 1.0,
    }
}
#[derive(Debug)]
struct Wobble {
    rest: f64,        // the fill at rest
    bent: usize,      // how many frames were bent
    kept: f64,        // the share of the shades at rest that every bent frame keeps
    kept_banded: f64, // and if those frames were banded
    ghost: i64,       // glass beside a bent window, more than at rest
    settled: i64,     // and after settling
}
/// Judges a move from pictures of the same part of the screen, with only background in the top right corner.
fn wobble(rest: &Picture, frames: &[Picture], settled: &Picture) -> Wobble {
    let background = rest.at(rest.width - 4, 4);
    let bent: Vec<&Picture> = frames.iter().filter(|one| fill(one) < 0.98).collect();
    let all = shades(rest).max(1) as f64;
    let share = |least: Option<usize>, none: f64| least.map_or(none, |n| n as f64 / all);
    let before = ghost(rest, background);
    let glass = bent.iter().map(|one| ghost(one, background)).max();
    Wobble {
        rest: fill(rest),
        bent: bent.len(),
        kept: share(bent.iter().map(|one| shades(one)).min(), 0.0),
        kept_banded: share(bent.iter().map(|one| shades(&banded(one))).min(), 1.0),
        ghost: glass.unwrap_or(0) - before,
        settled: ghost(settled, background) - before,
    }
}

/// Opens a session with the lamp's plugin and this checkout's shell. Phone mode is off: in so small a window nothing
/// would tile.
fn with_lamp(test: impl FnOnce(&mut Session) -> Check) -> Check {
    Host::here()?;
    needs(&["alacritty", "grim", "quickshell", "bwrap", "bash"])?;
    let path = plugin("MIOS_LAMP_PLUGIN", "mios-wobbly")?;
    let quoted = |path: &str| toml::Value::from(path).to_string();
    let plan = Plan::default()
        .set("desktop.hyprland.mios-wobbly", "path", &quoted(&path))
        .set("desktop.nested", "shell_entry", &quoted(&shell()))
        .set("desktop.mobile", "enabled", "false");
    inside(plan, |s| {
        let maps = |pid: u64| fs::read_to_string(format!("/proc/{pid}/maps"));
        let loaded = maps(s.pid.into())?.contains(&path);
        ensure(loaded, "the plugin is loaded", &path)?;
        if !text("usr/share/mios/mios.toml").contains(&quoted(&path)) {
            let pid = compositor(&s.parent).ok_or("no pid of the person's compositor")?;
            ensure(!maps(pid)?.contains(&path), "loaded only inside", &path)?;
        }
        until(30.0, "a dock", || docks(s)[MAIN].is_object())?;
        let list = published(s, "mios-lamp-minimized.json");
        ensure(list["minimized"] == json!([]), "an empty list", list)?;
        test(s)?;
        ensure(s.alive(), "the compositor answers", s.log("launcher"))
    })
}

fn lamp_and_tiles(s: &mut Session) -> Check {
    s.dispatch("focus({workspace='3'})")?;
    // New tiles go right or below wherever the pointer is.
    s.eval("hl.config({dwindle={force_split=2}})")?;
    pause(0.5);
    let green = [30, 200, 30];
    let a = paint(s, "A", [230, 30, 30])?;
    let b = paint(s, "B", green)?;
    on(s, &a, "focus", "")?;
    s.dispatch("layout('splitratio 0.6 exact')")?;
    on(s, &b, "focus", "")?;
    let c = paint(s, "C", [30, 30, 230])?;
    on(s, &c, "focus", "")?;
    s.dispatch("layout('splitratio 1.4 exact')")?;
    pause(0.8);
    let tiles = |s: &Session| -> Fallible<Vec<[f64; 4]>> {
        let each = [&a, &b, &c].into_iter().map(|window| s.place(window));
        Ok(each.collect::<Option<_>>().ok_or("a tile is gone")?)
    };
    let before = tiles(s)?;
    let wide = [before[0][2], before[1][2], before[2][2]];
    let uneven = wide[0] < wide[1] + wide[2] - 50.0 && wide[1] > wide[2] + 20.0;
    ensure(uneven, "three uneven tiles", &before)?;
    for tree in [true, false] {
        s.eval(&format!(
            "hl.config({{plugin={{mios_lamp={{restore_tree={tree}}}}}}})"
        ))?;
        let dock = docks(s)[MAIN]["dock_rect"][1].as_f64().ok_or("no dock")?;
        lamp(s, "minimize", &b)?;
        let (account, frames) = film(s, &b, 1.1)?;
        ensure(flew(&account, dock), "a flight into the dock", &account)?;
        let spots: Vec<_> = frames.iter().map(|one| spot(one, green, 40)).collect();
        ensure(funnels(&spots), "a window sliding into the dock", &spots)?;
        ensure(parked(s, &b), "B is minimized", s.window(&b))?;
        lamp(s, "restore", &b)?;
        let (account, _) = film(s, &b, 1.0)?;
        let first = account.iter().find(|one| one["kind"] == "restore");
        let start = first.and_then(|one| one["t"].as_f64());
        ensure(start >= Some(0.5), "a flight out of the dock", &account)?;
        pause(0.6);
        let after = tiles(s)?;
        let off = moved(&before, &after);
        // Without the recorded tree the custom ratios are lost, which shows that the check can fail.
        let expected = if tree { off <= 2.0 } else { off > 8.0 };
        let what = "exact tiles only with restore_tree";
        ensure(expected, what, (tree, off, after))?;
    }
    Ok(())
}
fn parked(s: &Session, window: &str) -> bool {
    let window = s.window(window).unwrap_or_default();
    window["workspace"]["name"] == "special:minimized"
}

fn two_outputs(s: &mut Session) -> Check {
    let second = second_output(s, SECOND)?;
    until(6.0, "a second dock", || docks(s).get(SECOND).is_some())?;
    let d = paint(s, "D", [230, 200, 30])?;
    let workspace = second["activeWorkspace"]["name"].as_str();
    let there = format!("workspace='{}', follow=false, ", workspace.unwrap_or("2"));
    on(s, &d, "window.move", &there)?;
    pause(0.6);
    let of = |s: &Session, window: &str| s.window(window).unwrap_or_default()["monitor"].clone();
    ensure(of(s, &d) == second["id"], "D on the second output", &second)?;
    s.dispatch("focus({workspace='4'})")?;
    let e = paint(s, "E", [30, 200, 200])?;
    for window in [&d, &e] {
        lamp(s, "minimize", window)?;
        until(3.0, "a minimized window", || parked(s, window))?;
    }
    pause(0.8);
    // The compositor has one monitor for both; only the lamp knows better.
    ensure(of(s, &d) == of(s, &e), "one monitor for both", s.windows())?;
    let from = |out: &str| BTreeMap::from([(d.clone(), out.to_string()), (e.clone(), MAIN.into())]);
    let (apart, home) = (from(SECOND), from(MAIN));
    ensure(origins(s) == apart, "each window's origin", origins(s))?;
    until(4.0, "the shell knows the origins", || believed(s) == apart)?;
    let tile = |out: &str, window: &str| {
        let tiles = told(&docks(s)[out]["minimized"], "address");
        tiles.keys().any(|one| one.eq_ignore_ascii_case(window))
    };
    let tiles = || tile(SECOND, &d) && tile(MAIN, &e);
    until(4.0, "each dock shows its own window", tiles)?;

    let mut restart = s.command("bash");
    s.start("shell", restart.args(["-c", RESTART]))?;
    until(5.0, "the old shell ended", || {
        s.log("shell").contains("ended")
    })?;
    until(20.0, "a new shell", || believed(s).len() >= 2)?;
    pause(1.0);
    let after = believed(s);
    ensure(after == apart, "the new shell knows the origins", &after)?;

    s.ctl(&["output", "remove", SECOND]);
    pause(1.2);
    ensure(s.alive(), "the compositor survives the unplugging", "")?;
    // Read before any `mios-lamp status`, which would move D itself.
    ensure(origins(s) == home, "D has a new home", origins(s))?;
    let dropped = || {
        docks(s)
            .as_object()
            .is_some_and(|all| !all.contains_key(SECOND))
    };
    until(4.0, "the dock drops the unplugged output", dropped)?;
    let status: Value = serde_json::from_str(&s.ctl(&["mios-lamp", "status"]))?;
    let agrees = told(&status["minimized"], "monitor") == home;
    ensure(agrees, "the lamp agrees", &status)?;
    lamp(s, "restore", &d)?;
    pause(1.4);
    let back = s.window(&d).ok_or("D is gone")?;
    let place = back["workspace"]["name"].as_str().unwrap_or("special");
    let visible = !place.starts_with("special") && back["monitor"] == s.monitor()["id"];
    ensure(visible, "D is back on the output that is left", &back)?;
    on(s, &e, "window.close", "")?;
    until(4.0, "E closed", || s.window(&e).is_none())?;
    let list = published(s, "mios-lamp-minimized.json");
    let left = list["minimized"].is_array() && !origins(s).contains_key(&e);
    ensure(left, "a closed window leaves the list", list)
}
/// Adds a 1920x1080 output that nobody sees.
fn second_output(s: &Session, name: &str) -> Fallible<Value> {
    s.ctl(&["output", "create", "headless", name]);
    s.eval(&format!(
        "hl.monitor({{output='{name}', mode='1920x1080', position='4000x0', scale=1}})"
    ))?;
    let find = || {
        let all = s.json("monitors");
        let mut all = all.as_array()?.iter();
        all.find(|one| one["name"] == name).cloned()
    };
    Ok(wait(5.0, find).ok_or(format!("no output {name}"))?)
}

fn wobbles(s: &mut Session) -> Check {
    s.dispatch("focus({workspace='5'})")?;
    let w = paint(s, "W", [106, 90, 205])?;
    let (start, there) = ("x=200, y=200, ", "x=560, y=330, ");
    on(s, &w, "window.float", "action='toggle', ")?;
    on(s, &w, "window.resize", "x=760, y=420, ")?;
    on(s, &w, "window.move", start)?;
    pause(1.2);
    let [_, _, width, height] = s.place(&w).ok_or("no window")?;
    let scale = s.monitor()["scale"].as_f64().ok_or("no scale")?;
    let pixel = |logical: f64| (logical * scale).round() as usize;
    let (x, y) = (pixel(180.0), pixel(180.0));
    let (right, bottom) = (pixel(580.0 + width), pixel(350.0 + height));
    let part =
        || -> Fallible<Picture> { Ok(s.picture("frame")?.part(x, y, right - x, bottom - y)) };
    let film = |to| -> Fallible<Wobble> {
        let rest = part()?;
        on(s, &w, "window.move", to)?;
        let (end, mut frames) = (Instant::now() + Duration::from_millis(1400), Vec::new());
        while Instant::now() < end {
            frames.push(part()?);
        }
        pause(1.0);
        Ok(wobble(&rest, &frames, &part()?))
    };
    let set = |what: &str| s.eval(&format!("hl.config({{plugin={{mios_wobbly={{{what}}}}}}})"));
    set("enabled=false")?;
    let still = film(there)?;
    on(s, &w, "window.move", start)?;
    set("enabled=true")?;
    pause(1.2);
    let full = film(there)?;
    set("pane_fade=0.4")?;
    let faded = film(start)?;
    for (holds, what) in [
        (still.bent == 0, "no wobble while it is off"),
        (full.rest >= 0.95, "a rectangle at rest"),
        (full.bent >= 2, "the moved window bends"),
        (full.kept >= 0.8, "no banding at pane_fade 1"),
        (full.kept_banded < 0.6, "banding would be noticed"),
        (full.ghost > 1000, "the glass pane shows at pane_fade 1"),
        (faded.bent >= 2, "the window bends at pane_fade 0.4"),
        (faded.ghost * 4 < full.ghost, "pane_fade 0.4 hides the pane"),
        (faded.kept >= 0.8, "no banding at pane_fade 0.4"),
        (faded.settled <= 50, "full glass again after settling"),
    ] {
        ensure(holds, what, (&still, &full, &faded))?;
    }
    Ok(())
}

/// How many wallpapers each output has, from `hyprctl -j layers`.
fn wallpapers(layers: &Value) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for (output, about) in layers.as_object().into_iter().flatten() {
        let levels = about["levels"].as_object().into_iter().flatten();
        let all = levels.flat_map(|(_, level)| level.as_array().into_iter().flatten());
        for _ in all.filter(|one| one["namespace"] == "mios-wallpaper") {
            *found.entry(output.clone()).or_default() += 1;
        }
    }
    found
}

/// Asks the desktop's own portal for a file dialog, and closes the request at TERM or after 30 seconds. The portal
/// closes a dialog whose caller leaves, so a one-shot D-Bus command cannot do this.
const DIALOG: &str = r#"
import signal, sys
from gi.repository import Gio, GLib
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
token, title, folder = sys.argv[1:]
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
def call(path, interface, method, args, answer=None):
    return bus.call_sync("org.freedesktop.portal.Desktop", path, "org.freedesktop.portal." + interface, method, args, answer, Gio.DBusCallFlags.NONE, 5000, None)
options = {"handle_token": GLib.Variant("s", token), "directory": GLib.Variant("b", folder == "folder")}
path, = call("/org/freedesktop/portal/desktop", "FileChooser", "OpenFile", GLib.Variant("(ssa{sv})", ("", title, options)), GLib.VariantType.new("(o)")).unpack()
signal.sigtimedwait({signal.SIGTERM}, 30)
call(path, "Request", "Close", None)
"#;
/// A program that is asked to end with the case.
struct Kept(Child);
impl Drop for Kept {
    fn drop(&mut self) {
        end(&mut self.0, 10.0);
    }
}

fn room_and_resize() -> Check {
    Host::here()?;
    needs(&["alacritty"])?;
    let path = toml::Value::from(plugin("MIOS_HYPR3D_SO", "hypr3d")?).to_string();
    let plan = Plan::default().set("desktop.hyprland.hypr3d", "path", &path);
    let mut editor = Editor::start()?;
    inside(plan, move |s| {
        let class = "mios-controls-live";
        let mut terminal = s.command("alacritty");
        terminal.args(["--class", class, "-o", "font.size=9", "-e", "tmux", "-S"]);
        terminal.arg(editor.socket()).args(["attach", "-t", "c"]);
        let window = s.opened(class, &mut terminal)?;
        on(s, &window, "focus", "")?;
        let (host, target) = (s.host.clone(), format!("window='address:{window}'"));
        editor.press = Box::new(move |key| {
            let (mods, key) = match key {
                "?" => ("SHIFT", "slash"),
                "R" => ("SHIFT", "r"),
                "/" => ("", "slash"),
                "]" => ("", "bracketright"),
                "Enter" => ("", "Return"),
                key => ("", key),
            };
            let answers = ["down", "up"].map(|state| {
                let key = format!("mods='{mods}',key='{key}',state='{state}',{target}");
                let send = format!("hl.dispatch(hl.dsp.send_key_state({{{key}}}))");
                host.ctl(&["eval", &send])
            });
            ensure(answers == ["ok", "ok"], "a key is sent", &answers)
        });
        editor.edits()?;
        let open = || s.ask("tostring(hl.plugin.hypr3d.active())");
        s.toggle_room()?;
        ensure(open().contains("true"), "the room is open", open())?;
        pause(1.5);
        let active = s.json("activewindow")["address"].clone();
        ensure(active == *window, "the editor keeps the focus", active)?;
        editor.restores()?;
        s.terminal("mios-controls-live-2", "second", "sleep 120")?;
        pause(1.0);
        on(s, &window, "focus", "")?;
        editor.play("] -> [terminal]")?;
        s.toggle_room()?;
        let open = s.ask("tostring(hl.plugin.hypr3d.active())");
        ensure(open.contains("false"), "the room is closed", open)?;
        pause(1.0);
        on(s, &window, "focus", "")?;
        let size = || editor.tmux("display-message -p -t c #{window_width}x#{window_height}");
        let whole = "window.fullscreen({mode='fullscreen',action='toggle'})";
        let tiled = size()?;
        s.dispatch(whole)?;
        let grown = || size().is_ok_and(|now| now != tiled);
        until(5.0, "fullscreen resizes the editor", grown)?;
        editor.play("Tab -> MiOS Controls")?;
        s.dispatch(whole)?;
        pause(0.8);
        editor.play(QUIT)
    })
}

fn added_output() -> Check {
    Host::here()?;
    needs(&["flock"])?;
    for key in ["linux_runner", "linux_host"] {
        needs_path(setting(&["theme", "wallpaper", key]).as_str().unwrap())?;
    }
    inside(Plan::default(), |s| {
        let mut host = s.command("bash");
        host.arg(repo().join("tools/lib/native.sh"));
        s.start("wallpaper", host.args(["mios-wallpaperd", "host"]))?;
        let settled = |outputs: &[&str]| {
            let wanted = outputs.iter().map(|name| (name.to_string(), 1)).collect();
            let count = || wallpapers(&s.json("layers"));
            wait(10.0, || (count() == wanted).then_some(()));
            // A second layer would come late.
            pause(1.0);
            let seen = (count(), s.log("wallpaper"));
            ensure(seen.0 == wanted, "one wallpaper on each output", seen)
        };
        settled(&[MAIN])?;
        let added = "MIOS-WPTEST";
        second_output(s, added)?;
        let sized = || {
            let all = s.json("monitors");
            let mut all = all.as_array()?.iter().filter(|one| one["name"] == added);
            all.any(|one| one["width"] != 0).then_some(())
        };
        if wait(5.0, sized).is_none() {
            return skip("needs a graphics device that can draw an output without a screen");
        }
        settled(&[MAIN, added])?;
        s.ctl(&["output", "remove", added]);
        settled(&[MAIN])
    })
}

fn dialogs() -> Check {
    let host = Host::here()?;
    let why = "1 shows two dialogs on the desktop itself";
    needs_env("MIOS_LIVE_FILECHOOSER", why)?;
    needs(&["python3"])?;
    let library = run("python3").args(["-c", "from gi.repository import Gio"]);
    if library.done()?.code != 0 {
        return skip("needs python3-gobject");
    }
    for kind in ["file", "folder"] {
        let token = format!("mios_canary_{}_{kind}", std::process::id());
        let title = format!("MiOS disposable {kind} chooser {token}");
        let mut ask = host.command("python3");
        let _dialog = Kept(ask.args(["-c", DIALOG, &token, &title, kind]).spawn()?);
        until(10.0, &format!("a {kind} dialog"), || {
            let all = host.json("clients");
            let mut all = all.as_array().into_iter().flatten();
            all.any(|one| one["title"] == *title && one["class"] == "xdg-desktop-portal-gtk")
        })?;
    }
    Ok(())
}

/// The judgements above, on made-up data.
fn judgements() -> Check {
    let boxed = |l, t, r, b| ((r - l) * (b - t), Some([l, t, r, b]));
    let (rest, gone) = (boxed(0, 0, 40, 20), (0, None));
    let good = [rest, boxed(10, 5, 30, 25), boxed(18, 20, 22, 40), gone];
    assert!(funnels(&good));
    assert!(!funnels(&good[..3]) && !funnels(&[rest, gone]));
    let up = [rest, boxed(10, 0, 30, 15), boxed(18, 0, 22, 12), gone];
    assert!(!funnels(&up) && !funnels(&[gone]) && !funnels(&[]));
    for (kind, first, last, y, good) in [
        ("minimize", 0.1, 0.95, 90.0, true),
        ("restore", 0.1, 0.95, 90.0, false),
        ("minimize", 0.6, 0.95, 90.0, false),
        ("minimize", 0.1, 0.5, 90.0, false),
        ("minimize", 0.1, 0.95, 80.0, false),
    ] {
        let step = |t| json!({"kind": kind, "t": t, "target": [5.0, y, 9.0, 9.0]});
        assert_eq!(flew(&[step(first), step(last)], 91.0), good);
    }
    assert!(!flew(&[], 0.0));
    assert_eq!(
        moved(&[[1.0, 2.0, 3.0, 4.0]], &[[1.0, 0.0, 3.0, -5.0]]),
        9.0
    );

    // A window with 64 greys and an orange bar on a dark ground; `slant` bends it, `glass` shows beside it.
    let window = |slant: usize, glass: bool| {
        let (width, height) = (400, 120);
        let pixel = |at: usize| {
            let (x, y) = (at % width, at / width);
            match x.checked_sub(20 + y * slant / 10) {
                Some(x) if x < 256 && (20..60).contains(&y) => [(x / 4 * 4) as u8; 3],
                Some(x) if x < 256 && (60..100).contains(&y) => [220, 120, 30],
                _ if glass && x < 300 && (10..110).contains(&y) => [12, 13, 14],
                _ => [10, 10, 10],
            }
        };
        let rgb = (0..width * height).flat_map(pixel).collect();
        Picture { width, height, rgb }
    };
    let (still, bent, glassy) = (window(0, false), window(5, false), window(5, true));
    let seen = wobble(&still, &[still.clone(), bent.clone(), glassy], &still);
    assert_eq!((seen.rest, seen.bent, seen.settled), (1.0, 2, 0));
    let right = seen.kept >= 0.8 && seen.kept_banded < 0.6 && seen.ghost > 1000;
    assert!(right, "{seen:?}");
    let clean = wobble(&still, std::slice::from_ref(&bent), &window(0, true));
    assert!(clean.ghost == 0 && clean.settled > 50, "{clean:?}");
    assert!(wobble(&still, &[banded(&bent)], &still).kept < 0.6);
    let none = wobble(&still, std::slice::from_ref(&still), &still);
    assert_eq!((none.bent, none.kept), (0, 0.0));
    assert!(wobble(&bent, &[], &bent).rest < 0.95);

    let layers = r#"{"A": {"levels": {"0": [{"namespace": "mios-wallpaper"}, {"namespace": "bar"}]}}, "C": {"levels": {"2": [{"namespace": "bar"}]}},
        "B": {"levels": {"0": [{"namespace": "mios-wallpaper"}], "1": [{"namespace": "mios-wallpaper"}]}}}"#;
    let wanted = BTreeMap::from([("A".into(), 1), ("B".into(), 2)]);
    assert_eq!(wallpapers(&serde_json::from_str(layers)?), wanted);
    assert!(wallpapers(&Value::Null).is_empty());
    Ok(())
}

pub const CASES: &[Case] = &[
    ("pictures, flights and layers are judged right", judgements),
    ("the binding editor edits, saves and restores", || {
        let editor = Editor::start()?;
        editor.edits()?;
        editor.restores()?;
        editor.play(QUIT)
    }),
    ("the binding editor works in 2D and 3D", room_and_resize),
    ("the dock lamp and exact tiles", || {
        with_lamp(lamp_and_tiles)
    }),
    ("the dock lamp on two outputs", || with_lamp(two_outputs)),
    ("the wobble without colour bands", || with_lamp(wobbles)),
    ("an added output gets exactly one wallpaper", added_output),
    ("file and folder dialogs are portal windows", dialogs),
    ("the built title bar plugin has phone controls", || {
        let built = fs::read(plugin("MIOS_HYPRBARS_SO", "hyprbars")?)?;
        let built = String::from_utf8_lossy(&built);
        let option = "plugin:hyprbars:mobile";
        let options = ["touch_target", "menu_action"].map(|name| format!("{option}_{name}"));
        has(&built, &["hyprbars:mobile", &options[0], &options[1]])?;
        lacks(&built, &["hyprbars:phone"])
    }),
];
