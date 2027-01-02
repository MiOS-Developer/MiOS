// AI-hint: Live tests of the controller bridge in a private session: which window gets a private pad's buttons as keys or raw, how capture and release work, and that the room and the app never share a stick. Also the pad, bridge and byte probe for other controller tests.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/nested.rs, tools/native/mios-inputd/src/linux.rs, tools/native/mios-inputd/src/nav.rs, tools/native/mios-inputd/src/runtime.rs, docs/design/mios-global-bindings-tests.md
//! The pad is a uinput device of our own, which writes only while one reader holds it alone. No real device is opened.
//! `MIOS_INPUTD_OLD_BIN` and `MIOS_INPUTD_OLD_SSOT` name an earlier mios-inputd and its mios.toml, for the controls.
use super::*;

pub mod console;
pub mod pad;
pub mod vpad;
pub(super) use pad::*;

/// A session, the pad and the bridge between them.
struct Lab {
    bridge: Bridge,
    pad: Pad,
    inputd: Inputd,
    session: Session,
}
impl Lab {
    fn open(layout: &str, inputd: Inputd) -> Fallible<Lab> {
        Host::here()?;
        needs(&["alacritty"])?;
        nested::uinput()?;
        let session = Session::open()?;
        let pad = Pad::new(layout)?;
        let name = format!("mios-input-fixture-{layout}");
        ensure(pad.name == name, "the pad is a private one", &pad.name)?;
        let bridge = inputd.bridge(&session, &pad);
        let bridge = Bridge::start(bridge, &session.out.join("bridge"))?;
        let held = grab(&pad.node)?.is_none();
        ensure(held, "only the bridge reads the pad", &pad.node)?;
        Ok(Lab {
            bridge,
            pad,
            inputd,
            session,
        })
    }
    fn focus(&self, window: &str, settle: f64) -> Check {
        self.session.focus(window)?;
        pause(settle);
        Ok(())
    }
    fn context(&self) -> Value {
        self.inputd.context(&self.session)
    }
    fn close(self) -> Check {
        let Lab { bridge, pad, .. } = self;
        bridge.stop()?;
        remove(pad)?;
        self.session.close()
    }
}
/// Removes a pad, after which none of a test may be left.
fn remove(pad: Pad) -> Check {
    drop(pad);
    let left = || devices("mios-input-fixture-*");
    until(3.0, "no private pad is left", || left().is_empty())
}

/// Guide and Select: half capture in a captured app, cursor mode elsewhere; again takes it back.
fn half_capture(pad: &mut Pad) -> Check {
    for (code, value) in [(GUIDE, 1), (SELECT, 1), (SELECT, 0), (GUIDE, 0)] {
        pad.send(&[(KEY, code, value)])?;
    }
    pause(0.2);
    Ok(())
}

// Navigation: what an uncaptured window gets.

fn active(session: &Session) -> String {
    let window = session.json("activewindow");
    window["address"].as_str().unwrap_or_default().into()
}
/// An earlier build gives an uncaptured window no keys: the control for `navigates`.
fn did_not_navigate() -> Check {
    let what = "a mios-inputd with bridge --live-context but no [controller.nav]";
    let old = Inputd::old(what)?;
    let knows = old.ask(&["map"], "")?;
    if knows.pointer("/global/controller/nav").is_some() || !old.follows()? {
        return skip(format!("needs MIOS_INPUTD_OLD_BIN: {what}"));
    }
    let mut lab = Lab::open("dualsense", old)?;
    let probe = Probe::open(&mut lab.session, "mios-i2-probe")?;
    lab.focus(&probe.window, 0.6)?;
    let got = probe.during(|| lab.pad.tap(SOUTH).and_then(|()| lab.pad.tap(WEST)))?;
    ensure(got.is_empty(), "the earlier bridge sends no keys", got)?;
    let typed = probe.during(|| {
        lab.session.tap("", "k");
        Ok(())
    })?;
    ensure(typed == "k", "the window does get keys", typed)?;
    lab.close()
}

fn navigates(layout: &str) -> Check {
    needs(&["tmux"])?;
    let xpad = layout == "xpad";
    let terminals = r#"["Alacritty", "mios-i2-tmux"]"#;
    let plan = quiet().set("keybindings.global.contexts", "terminal", terminals);
    let mut lab = Lab::open(layout, Inputd::new(&plan.settings)?)?;
    let binds = [("h", "L"), ("j", "D"), ("k", "U"), ("l", "R")];
    let binds = binds.map(|(key, side)| format!("bind {key} select-pane -{side}\n"));
    let conf = format!("set -g prefix C-b\n{}", binds.concat());
    let tmux = Tmux::start(&mut lab.session, &conf)?;
    tmux.ask("new-session -d -s t -x 120 -y 40")?;
    tmux.ask("new-window -t t:")?;
    let plain = Probe::open(&mut lab.session, "mios-i2-probe")?;
    let game = Probe::open(&mut lab.session, "steam_app_570")?;
    let terminal = Probe::open(&mut lab.session, "Alacritty")?;
    let class = "mios-i2-tmux";
    let client = lab.session.terminal(class, class, &tmux.attach("t"))?;
    let attached = || tmux.ask("list-clients").is_ok_and(|all| !all.is_empty());
    until(10.0, "the tmux client is attached", attached)?;
    // Picture-in-picture gravity shows one window at a time, and the flick needs a neighbour.
    let space = lab.session.json("activeworkspace")["id"].clone();
    for (probe, x) in [(&plain, 40), (&game, 520)] {
        let calls = format!("tag({{W,tag='+mios-pip-disabled'}}); move({{workspace='{space}',W,follow=false}}); float({{W,action='enable'}}); resize({{W,x=420,y=300,exact=true}}); move({{W,x={x},y=120}})");
        lab.session.act(&probe.window, &calls)?;
    }
    pause(0.8);

    // Enter, Shift+Tab, Up, Escape, Ctrl+T, and with triggers that are only axes Ctrl+Tab.
    let wanted = r"\r\x1b[Z\x1b[A\x1b\x14".to_owned() + if xpad { r"\t" } else { "" };
    for (kind, probe) in [("plain", &plain), ("game", &game)] {
        lab.focus(&probe.window, 0.6)?;
        let pad = &mut lab.pad;
        let got = probe.during(|| {
            pad.tap(SOUTH)?;
            pad.hold(&[WEST], 0.65)?;
            pad.flick(17, -1, 0.35)?;
            pad.tap(EAST)?;
            pad.tap(L3)?;
            if xpad {
                pad.flick(5, 200, 0.35)?;
            }
            Ok(())
        })?;
        let what = format!("a {kind} window gets {wanted}");
        ensure(got == wanted, &what, got)?;
    }
    lab.focus(&plain.window, 0.5)?;
    let mut keys = [START, SOUTH, START].into_iter();
    let got = plain.during(|| keys.try_for_each(|key| lab.pad.tap(key)))?;
    ensure(got == r"\r", "South is Enter in cursor mode too", got)?;
    flicks_focus(&mut lab, &plain.window)?;
    drives_terminals(&mut lab, &terminal, &client, &tmux)?;

    // One notice for a capture and one for a release.
    lab.focus(&plain.window, 0.6)?;
    let before = lab.bridge.records("osd").len();
    lab.pad.tap(NORTH)?;
    pause(0.6);
    for value in [1, 0] {
        lab.pad.send(&[(KEY, L3, value), (KEY, R3, value)])?;
        pause(0.8);
    }
    let notices = lab.bridge.records("osd").split_off(before);
    let notices: Vec<&Value> = notices.iter().map(|one| &one["osd"]).collect();
    let wanted = [
        "Controller -> mios-i2-probe. Hold L3+R3 to release.",
        "Controller -> MiOS. mios-i2-probe released.",
    ];
    ensure(notices == wanted, &format!("notices {wanted:?}"), &notices)?;
    lab.focus(&game.window, 0.8)?;
    let after = lab.bridge.records("osd").len() - before;
    ensure(after == 2, "a change of focus shows no notice", after)?;
    lab.close()
}
/// A flick of the right stick moves the focus as the compositor itself would.
fn flicks_focus(lab: &mut Lab, window: &str) -> Check {
    let ways = [
        ("right", 3, 30000),
        ("left", 3, -30000),
        ("down", 4, 30000),
        ("up", 4, -30000),
    ];
    for (way, axis, value) in ways {
        lab.focus(window, 0.3)?;
        // Towards nothing this may be an error.
        let go = format!("hl.dispatch(hl.dsp.focus({{direction='{way}'}}))");
        lab.session.ctl(&["eval", &go]);
        let neighbour = || Some(active(&lab.session)).filter(|a| !a.is_empty() && a != window);
        let Some(neighbour) = wait(1.5, neighbour) else {
            continue;
        };
        lab.focus(window, 0.5)?;
        lab.pad.flick(axis, value, 0.12)?;
        pause(0.25);
        let now = active(&lab.session);
        let seen = (&now, lab.bridge.records("projected"));
        let what = format!("a flick {way} moves the focus to {neighbour}");
        return ensure(now == neighbour, &what, seen);
    }
    Err("the layout has no neighbour for the probe".into())
}
/// A plain terminal gets Ctrl+C and never tmux; with a tmux client the pad drives that.
fn drives_terminals(lab: &mut Lab, plain: &Probe, client: &str, tmux: &Tmux) -> Check {
    let xpad = lab.pad.xpad;
    let trigger = |pad: &mut Pad| match xpad {
        true => pad.flick(2, 200, 0.35),
        false => pad.tap(LT),
    };
    lab.focus(&plain.window, 0.6)?;
    let before = lab.bridge.records("tmux").len();
    let pad = &mut lab.pad;
    let got = plain.during(|| pad.hold(&[EAST], 0.65).and_then(|()| trigger(pad)))?;
    ensure(got == r"\x03", "held East is Ctrl+C in a terminal", got)?;
    let ran = lab.bridge.records("tmux").split_off(before);
    ensure(ran.is_empty(), "a terminal without tmux runs no tmux", ran)?;

    lab.focus(client, 1.4)?;
    let shown = |what: &str| tmux.ask(&format!("display -p -t t #{{{what}}}"));
    let before = shown("window_index")?;
    trigger(&mut lab.pad)?;
    pause(0.3);
    let (after, ran) = (shown("window_index")?, lab.bridge.records("tmux"));
    let told = ran.iter().any(|r| r["tmux"] == "key p" && r["ok"] == true);
    let what = "LT shows the previous tmux window";
    ensure(after != before && told, what, (before, after, ran))?;

    // Two panes side by side, the right one active.
    for step in [
        "select-window -t t:0",
        "split-window -h -t t:0",
        "select-layout -t t:0 even-horizontal",
        "select-pane -t t:0.1",
    ] {
        tmux.ask(step)?;
    }
    pause(0.3);
    let before = (shown("pane_index")?, active(&lab.session));
    lab.pad.flick(3, -30000, 0.12)?;
    pause(0.25);
    let after = (shown("pane_index")?, active(&lab.session));
    let panes = tmux.ask("list-panes -s -t t -F #{window_index}.#{pane_index}:#{pane_left}")?;
    let seen = (&before, &after, panes, lab.bridge.records("tmux"));
    let what = "a flick inside tmux selects the pane and leaves the window";
    ensure(before.0 != after.0 && before.1 == after.1, what, seen)
}

// Capture and release, the same for every window.

const CAPTURED: &str = "mios-input-captured";
const RELEASED: &str = "mios-input-released";
const FULLSCREEN: &str = "mios-input-fullscreen";
const SHADERGLASS: &str = "mios:shaderglass toggle";
/// A window class and its context. The first is the plain window the others are compared with.
const KINDS: [(&str, &str); 8] = [
    ("org.gnome.Nautilus", "desktop-2d"),
    ("app.zen_browser.zen", "desktop-2d"),
    ("steam_app_570", "game"),
    ("looking-glass-client", "vm-passthrough"),
    ("xfreerdp", "vm-passthrough"),
    ("mios-nested-desktop", "desktop-2d"),
    ("mios-pip-player", "desktop-2d"),
    ("Alacritty", "terminal"),
];

fn release(pad: &mut Pad) -> Check {
    pad.hold(&[L3, R3], 0.8)
}
/// The bridge's tags on a window, sorted, and its fullscreen state.
fn marks(session: &Session, window: &str) -> Value {
    let one = session.window(window).unwrap_or_default();
    let tags = one["tags"].as_array().into_iter().flatten();
    let tags = tags.filter_map(|tag| Some(tag.as_str()?.trim_end_matches('*')));
    let ours = [CAPTURED, RELEASED, FULLSCREEN];
    let mut tags: Vec<&str> = tags.filter(|tag| ours.contains(tag)).collect();
    tags.sort_unstable();
    json!({"tags": tags, "fullscreen": one["fullscreen"]})
}
/// The first key whose value is not the wanted one.
fn differs<'a>(seen: &Value, wanted: &'a Value) -> Option<&'a str> {
    let mut wanted = wanted.as_object().unwrap().iter();
    wanted.find_map(|(key, value)| (seen[key] != *value).then_some(key.as_str()))
}
impl Lab {
    /// Does this with the pad, waits until the window is as wanted, and gives the bridge's actions and transactions.
    fn step(
        &mut self,
        window: &str,
        what: &str,
        act: impl FnOnce(&mut Pad) -> Check,
        app: Option<&mut fs::File>,
        wanted: Value,
    ) -> Fallible<Value> {
        let transactions = |bridge: &Bridge| bridge.records("ownership");
        let (actions, owned) = (self.bridge.actions(), transactions(&self.bridge));
        let (mut device, mut read) = (app, Vec::new());
        device.as_mut().map(|device| drain(device));
        act(&mut self.pad)?;
        let mut seen = Value::Null;
        let mut look = || {
            let context = self.context();
            read.extend(device.as_mut().map(|d| drain(d)).unwrap_or_default());
            seen = marks(&self.session, window);
            seen["here"] = json!(context["address"] == window);
            for key in ["context", "controller_owner", "released"] {
                seen[key] = context[key].clone();
            }
            seen["app got RB"] = read.contains(&(KEY, RB, 1)).into();
            seen["actions"] = json!(&self.bridge.actions()[actions.len()..]);
            let owned = transactions(&self.bridge).split_off(owned.len());
            let owned = owned.iter().map(|o| json!([o["ownership"], o["ok"]]));
            seen["ownership"] = owned.collect();
            differs(&seen, &wanted)
        };
        wait(5.0, || look().is_none().then_some(()));
        // Something unwanted may still follow.
        pause(0.1);
        match look() {
            Some(key) => {
                let what = format!("{what}: {key} is {}", wanted[key]);
                Err(format!("not so: {what}; seen: {seen}").into())
            }
            None => Ok(json!([seen["actions"], seen["ownership"]])),
        }
    }
}

/// RB and North in half capture, then back to full capture.
fn in_half_capture(pad: &mut Pad) -> Check {
    half_capture(pad)?;
    pad.tap(RB)?;
    pad.tap(NORTH)?;
    half_capture(pad)
}
const HALF: &str = "half capture";
type Press = fn(&mut Pad) -> Check;
/// Everything the pad does to a window from its first press to its second release.
fn passes(lab: &mut Lab, app: &mut fs::File, class: &str, context: &str) -> Fallible<Vec<Value>> {
    let window = lab.session.window(class).ok_or("the window is gone")?;
    let window = window["address"].as_str().unwrap_or_default().to_owned();
    lab.focus(&window, 0.3)?;
    // A captured terminal keeps the bridge's navigation and never gets raw buttons.
    let terminal = context == "terminal";
    let cursor = ["input:cursor on", "input:cursor off"];
    let half = match terminal {
        true => json!({"actions": [cursor[0], "input:window on", cursor[0]]}),
        false => json!({"actions": cursor, "ownership": []}),
    };
    let start = json!({"here": true, "context": context, "controller_owner": "mios"});
    let toggle = json!({"actions": [SHADERGLASS]});
    let taken = json!({"tags": [CAPTURED], "fullscreen": 0, "controller_owner": "app"});
    let raw = json!({"actions": [], "app got RB": !terminal});
    let mut freed = json!({"tags": [RELEASED], "fullscreen": 0, "controller_owner": "mios"});
    freed["released"] = true.into();
    let full = json!({"tags": [CAPTURED, FULLSCREEN], "fullscreen": 2});
    let steps: [(&str, Press, Value); 8] = [
        ("at first", |_| Ok(()), start),
        ("free RB", |pad| pad.tap(RB), toggle),
        ("North", |pad| pad.tap(NORTH), taken),
        ("captured RB", |pad| pad.tap(RB), raw),
        (HALF, in_half_capture, half),
        ("L3+R3", release, freed.clone()),
        ("held North", |pad| pad.hold(&[NORTH], 0.8), full),
        ("L3+R3 in fullscreen", release, freed),
    ];
    let mut all = Vec::new();
    for (name, press, wanted) in steps {
        let what = format!("{class}: {name}");
        let did = lab.step(&window, &what, press, Some(app), wanted)?;
        // Only there a terminal differs.
        if name != HALF {
            all.push(json!([name, did]));
        }
    }
    Ok(all)
}
/// The clone of the pad that a captured app reads.
fn app_side(pad: &Pad) -> Fallible<fs::File> {
    let event = pad.node.file_name().unwrap().to_string_lossy();
    let name = format!("mios-vctl-{event}");
    // Its rights come a moment after the device.
    let open = || {
        devices(&name)
            .iter()
            .find_map(|node| open_device(node).ok())
    };
    Ok(wait(5.0, open).ok_or(format!("{name} is not readable"))?)
}
fn captures(layout: &str) -> Check {
    let mut lab = Lab::open(layout, Inputd::new(&quiet().settings)?)?;
    let kinds = if layout == "xpad" {
        &KINDS[..]
    } else {
        &KINDS[..3]
    };
    for (class, _) in kinds {
        lab.session.terminal(class, class, "exec sleep 600")?;
    }
    let mut app = app_side(&lab.pad)?;
    let mut first = None;
    for (class, context) in kinds {
        let did = passes(&mut lab, &mut app, class, context)?;
        let plain = first.get_or_insert_with(|| did.clone());
        let what = format!("{class} is captured and released like a plain window: {plain:?}");
        ensure(did == *plain, &what, &did)?;
    }
    if layout == "xpad" {
        // The host's own keys work again once a window is released.
        let class = "mios-pip-player";
        let window = lab.session.window(class).ok_or("the player is gone")?;
        lab.focus(window["address"].as_str().unwrap_or_default(), 0.3)?;
        nested::chord(&lab.session, "SUPER", "c");
        let closed = || lab.session.window(class).is_none();
        until(4.0, "Super+C closes a released window", closed)?;
    } else {
        keeps_fullscreen(&mut lab)?;
    }
    lab.close()
}
/// A release does not undo a fullscreen that the person chose.
fn keeps_fullscreen(lab: &mut Lab) -> Check {
    let window = lab.session.window("steam_app_570").ok_or("no game")?;
    let window = window["address"].as_str().unwrap_or_default().to_owned();
    lab.focus(&window, 0.3)?;
    let set = "window.fullscreen({mode='fullscreen',action='set'})";
    lab.session.dispatch(set)?;
    let full = || marks(&lab.session, &window)["fullscreen"] == 2;
    until(3.0, "the person's fullscreen", full)?;
    let captured = json!({"tags": [CAPTURED]});
    let north = |pad: &mut Pad| pad.tap(NORTH);
    lab.step(&window, "a person's fullscreen", north, None, captured)?;
    let kept = json!({"tags": [RELEASED], "fullscreen": 2, "controller_owner": "mios"});
    lab.step(&window, "its release", release, None, kept)?;
    Ok(())
}
/// In the room the left stick moves either the camera or the app, never both.
fn one_sink_per_stick() -> Check {
    plugin("hypr3d")?;
    let mut lab = Lab::open("dualsense", Inputd::new(&quiet().settings)?)?;
    let class = "steam_app_570";
    let window = lab.session.terminal(class, class, "exec sleep 600")?;
    lab.focus(&window, 0.3)?;
    let mut app = app_side(&lab.pad)?;
    lab.session.toggle_room()?;
    let here = |lab: &Lab| lab.context()["context"] == "desktop-3d";
    until(5.0, "the bridge knows the room", || here(&lab))?;
    pause(0.5);
    let steps: [(&str, Press, Value, bool, bool); 4] = [
        ("free", |_| Ok(()), json!([]), true, false),
        (
            "captured",
            |p| p.tap(NORTH),
            json!([["on", true]]),
            false,
            true,
        ),
        // A release leaves cursor mode on, which has the stick for itself.
        ("released", release, json!([["off", true]]), false, false),
        ("without cursor mode", half_capture, json!([]), true, false),
    ];
    for (name, press, owned, camera, to_app) in steps {
        let owner = if to_app { "app" } else { "mios" };
        let wanted = json!({"ownership": owned, "controller_owner": owner});
        lab.step(&window, &format!("room, {name}"), press, None, wanted)?;
        ensure(lab.session.in_room(), "the room stays open", name)?;
        if !to_app {
            until(3.0, "the room has the controller", || here(&lab))?;
        }
        drain(&mut app);
        lab.pad.send(&[(AXIS, 0, 30000)])?;
        pause(0.3);
        let x = camera_x(&fs::read(lab.inputd.packet())?);
        let mut moved = drain(&mut app);
        moved.retain(|event| event.0 == AXIS && event.1 == 0);
        let camera_is = if camera {
            x > Some(0.5)
        } else {
            x == Some(0.0)
        };
        let what = format!("room, {name}: the stick moves camera {camera}, app {to_app}");
        ensure(camera_is && moved.is_empty() != to_app, &what, (x, moved))?;
        lab.pad.send(&[(AXIS, 0, 0)])?;
        pause(0.2);
    }
    lab.session.toggle_room()?;
    lab.close()
}

/// RB in an uncaptured game, played to mios-inputd without a device: the actions it takes.
fn rb_in_a_game(inputd: &Inputd) -> Fallible<Value> {
    let press = |value| json!({"kind": KEY, "code": RB, "value": value});
    let game = json!({"context": "game", "events": [press(1), press(0)]});
    let told = inputd.ask(&["replay"], &game.to_string())?;
    Ok(told["output"]["actions"].clone())
}
/// An earlier build left a released window captured and gave a game the pad: the control for `captures`.
fn did_not_release() -> Check {
    let what = "a mios-inputd without bridge --live-context";
    let old = Inputd::old(what)?;
    if old.follows()? {
        return skip(format!("needs MIOS_INPUTD_OLD_BIN: {what}"));
    }
    let actions = rb_in_a_game(&old)?;
    let what = "the earlier build gives an uncaptured game the pad";
    ensure(actions == json!([]), what, actions)?;
    let mut session = Session::open()?;
    let class = "looking-glass-client";
    let window = session.terminal(class, class, "exec sleep 600")?;
    session.focus(&window)?;
    let set = |mode: &str| -> Fallible<String> {
        let action = format!("input:window {mode}");
        let lua = old.ask(&["resolve-action", &action], "")?["argv"][2].clone();
        Ok(session.ctl(&["eval", lua.as_str().ok_or("no Lua")?]))
    };
    set("fullscreen")?;
    let full = || marks(&session, &window)["fullscreen"] == 2;
    until(3.0, "the earlier build makes it fullscreen", full)?;
    // The change can leave the desktop without a focused window for a moment. Another focus call would restart it.
    let focused = || active(&session) == window;
    until(5.0, "the window has the focus again", focused)?;
    let mut told = String::new();
    for _ in 0..5 {
        told = set("off")?;
        if told != "error: no focused window" {
            break;
        }
        pause(0.4);
    }
    let context = || Some(old.context(&session)).filter(|c| c["address"] == window);
    let context = wait(5.0, context).unwrap_or_default();
    let now = marks(&session, &window);
    let tags = now["tags"].to_string();
    let kept = now["fullscreen"] == 2 && !tags.contains(RELEASED);
    let holds = told == "ok" && kept && context["context"] == "app-capture";
    let what = "the earlier release leaves the window fullscreen and captured";
    ensure(holds, what, (told, now, context))?;
    session.close()
}

// Rows that need no desktop.

fn private_settings() -> Check {
    let shipped = Inputd::new(&Plan::default().settings)?;
    let quiet = Inputd::new(&quiet().settings)?;
    let read = |inputd: &Inputd| -> Fallible<[Value; 2]> {
        let all = inputd.ask(&["map"], "")?;
        let of = |key: &str| all.pointer(&format!("/global/controller/{key}")).cloned();
        let keys = ["capture_osd_argv", "nav/tmux_sockets"];
        Ok(keys.map(|key| of(key).unwrap_or_default()))
    };
    let logger = json!(["/usr/bin/logger", "--no-act", "-s", "{message}"]);
    let ours = [logger, json!([Tmux::SOCKET])];
    let (before, after) = (read(&shipped)?, read(&quiet)?);
    ensure(after == ours, "the bridge gets its own settings", &after)?;
    let differ = before.iter().zip(&after).all(|(a, b)| a != b);
    ensure(differ, "the shipped ones differ", &before)?;
    ensure(quiet.follows()?, "the bridge can follow a session", ())?;
    let actions = rb_in_a_game(&quiet)?;
    let what = "RB in an uncaptured game belongs to MiOS";
    ensure(actions == json!([SHADERGLASS]), what, actions)
}

/// The window that asks how a game is to run hears each press of the gamepad once, whoever reads the pad.
fn steps_of_a_choice() -> Check {
    let mut pad = Pad::new("dualsense")?;
    let _held = grab(&pad.node)?.ok_or("the pad has another reader")?;
    let id = Path::new("/sys/class/input").join(pad.node.file_name().unwrap());
    let of = |name: &str| fs::read_to_string(id.join("device/id").join(name));
    let kind = format!("0x{}/0x{}", of("vendor")?.trim(), of("product")?.trim());
    let mut steps = Command::new("bash");
    steps.args([
        "tools/lib/miosd.sh",
        "mios-game-catalogue",
        "--gamepad-steps",
    ]);
    steps.env("SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT", kind);
    let mut steps = steps.current_dir(repo()).stdout(Stdio::piped()).spawn()?;
    pause(2.0);
    pad.tap(SOUTH)?;
    pad.tap(START)?;
    pad.flick(0x10, 1, 0.3)?;
    pad.tap(NORTH)?;
    pad.tap(EAST)?;
    end(&mut steps, 0.0);
    let heard = String::from_utf8(steps.wait_with_output()?.stdout)?;
    ensure(
        heard == "launch\nlaunch\nmove\ncancel\n",
        "each press counts once",
        heard,
    )
}

pub const CASES: &[Case] = &[
    ("the bridge reads private settings", private_settings),
    (
        "the choice of a game's runtime hears the gamepad",
        steps_of_a_choice,
    ),
    ("an xpad navigates every free window", || navigates("xpad")),
    ("a DualSense navigates every free window", || {
        navigates("dualsense")
    }),
    ("an earlier bridge navigates nothing", did_not_navigate),
    ("an xpad is captured alike in every window", || {
        captures("xpad")
    }),
    ("a DualSense is captured alike in every window", || {
        captures("dualsense")
    }),
    ("a stick moves the camera or the app", one_sink_per_stick),
    ("an earlier release frees nothing", did_not_release),
];
