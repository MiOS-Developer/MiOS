// AI-hint: What each controller gesture does on the shipped mios.toml, one row per gesture, played through `mios-inputd replay`.
// AI-related: tools/native/mios-inputd/src/router.rs, tools/native/mios-inputd/src/nav.rs, usr/share/doc/mios/keybinds.md
use crate::{Host, LEGACY};
use serde_json::{json, Map, Value};

/// Where the pad is, what is done with it, what must follow.
///
/// WHERE is a context with options: `legacy` (global chords off), `tmux` (a tmux client is in front), `analog` (triggers
/// without buttons), `native` (actions as the console runs them), `app=mon` (that app is in front).
/// GESTURE: `EAST` taps for 50 ms and `EAST:700` for 700, `+EAST` presses, `-EAST` releases, `~EAST` is a key repeat,
/// `300ms` waits, `DOUBLE` and `HOLD` wait past those settings, `LX=-32768` moves an axis, `@game` moves the focus.
/// RESULT: the actions, then optionally `| what the app received | cursor`.
type Row = (&'static str, &'static str, &'static str);

const KEYS: [(&str, u16); 13] = [
    ("SOUTH", 0x130),
    ("EAST", 0x131),
    ("NORTH", 0x133),
    ("WEST", 0x134),
    ("LB", 0x136),
    ("RB", 0x137),
    ("LT", 0x138),
    ("RT", 0x139),
    ("SELECT", 0x13a),
    ("START", 0x13b),
    ("GUIDE", 0x13c),
    ("L3", 0x13d),
    ("R3", 0x13e),
];
const AXES: [(&str, u16, i32, i32); 8] = [
    ("LX", 0, -32768, 32767),
    ("LY", 1, -32768, 32767),
    ("LZ", 2, 0, 255),
    ("RX", 3, -32768, 32767),
    ("RY", 4, -32768, 32767),
    ("RZ", 5, 0, 255),
    ("HX", 16, -1, 1),
    ("HY", 17, -1, 1),
];

fn script(gesture: &str, controller: &Value) -> Vec<Value> {
    let key = |name: &str, value: i32| {
        let found = KEYS.iter().find(|k| k.0 == name);
        let code = found.unwrap_or_else(|| panic!("no button {name}")).1;
        json!({"kind": 1, "code": code, "value": value})
    };
    let setting = |name: &str| controller[name].as_u64().unwrap();
    let mut steps = Vec::new();
    for word in gesture.split_whitespace() {
        let number = word.strip_suffix("ms").and_then(|n| n.parse::<u64>().ok());
        if let Some(ms) = number {
            steps.push(json!({ "tick_ms": ms }));
        } else if word == "DOUBLE" {
            steps.push(json!({"tick_ms": setting("guide_double_press_ms") + 50}));
        } else if word == "HOLD" {
            steps.push(json!({"tick_ms": setting("capture_hold_ms") + 100}));
        } else if let Some(context) = word.strip_prefix('@') {
            steps.push(json!({ "context": context }));
        } else if let Some(app) = word.strip_prefix("app=") {
            steps.push(json!({ "app": (!app.is_empty()).then_some(app) }));
        } else if let Some((axis, value)) = word.split_once('=') {
            let code = AXES.iter().find(|a| a.0 == axis).unwrap().1;
            steps.push(json!({"kind": 3, "code": code, "value": value.parse::<i32>().unwrap()}));
            steps.push(json!({"kind": 0, "code": 0, "value": 0}));
        } else if let Some(name) = word.strip_prefix('+') {
            steps.push(key(name, 1));
        } else if let Some(name) = word.strip_prefix('-') {
            steps.push(key(name, 0));
        } else if let Some(name) = word.strip_prefix('~') {
            steps.push(key(name, 2));
        } else {
            let (name, ms) = word.split_once(':').unwrap_or((word, "50"));
            steps.push(key(name, 1));
            steps.push(json!({"tick_ms": ms.parse::<u64>().unwrap()}));
            steps.push(key(name, 0));
        }
    }
    steps
}

pub struct Pad {
    vendor: Host,
    legacy: Host,
    controller: Value,
}
impl Pad {
    fn new(layer: &str) -> Pad {
        let vendor = Host::with(layer);
        Pad {
            controller: vendor.controller(),
            vendor,
            legacy: Host::with(LEGACY),
        }
    }
    fn play(&self, place: &str, gesture: &str) -> Value {
        let axes: Map<String, Value> = AXES
            .iter()
            .map(|(_, code, min, max)| {
                let range = json!({"min": min, "max": max, "value": 0});
                (code.to_string(), range)
            })
            .collect();
        let mut input = json!({"axes": axes, "script": script(gesture, &self.controller)});
        let mut host = &self.vendor;
        for word in place.split_whitespace() {
            match word {
                "legacy" => host = &self.legacy,
                "tmux" => input["tmux_client"] = "/dev/pts/7".into(),
                "analog" => input["analog_triggers"] = true.into(),
                "native" => {}
                _ => match word.strip_prefix("app=") {
                    Some(app) => input["app"] = app.into(),
                    None => input["context"] = word.into(),
                },
            }
        }
        let played: Value =
            serde_json::from_str(&host.ok(&["replay"], &input.to_string())).unwrap();
        assert_eq!(played["executed"], false);
        played
    }
    /// What the console runs for a shared action; an action without a console form is dropped there.
    fn native(&self, action: &str) -> String {
        if ["input:", "key:", "tmux:", "pointer:"]
            .iter()
            .any(|own| action.starts_with(own))
        {
            return action.into();
        }
        let rows = self.controller["nav"]["console_actions"]
            .as_object()
            .unwrap();
        let row = rows.values().find(|row| row["action"] == action);
        row.map_or("none", |row| row["native"].as_str().unwrap())
            .into()
    }
    fn result(&self, place: &str, played: &Value, parts: usize) -> String {
        let mut actions = list(&played["output"]["actions"]);
        if place.contains("native") {
            actions = actions.iter().map(|a| self.native(a)).collect();
        }
        let cursor = if played["cursor"] == true {
            "cursor"
        } else {
            ""
        };
        [
            actions.join(", "),
            received(&played["output"]["app"]),
            cursor.into(),
        ][..parts]
            .join("|")
    }
    fn rows(&self, rows: &[Row]) {
        let mut wrong = Vec::new();
        for (place, gesture, wanted) in rows {
            let wanted: Vec<&str> = wanted.split('|').map(str::trim).collect();
            let got = self.result(place, &self.play(place, gesture), wanted.len());
            if got != wanted.join("|") {
                wrong.push(format!(
                    "{place}: {gesture}\n  wanted {}\n  got    {got}",
                    wanted.join("|")
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}
pub fn list(value: &Value) -> Vec<String> {
    let strings = value.as_array().unwrap().iter();
    strings.map(|v| v.as_str().unwrap().into()).collect()
}
/// The buttons and moved axes in a stream of events; axes going to rest are left out.
fn received(events: &Value) -> String {
    let mut seen = Vec::new();
    for event in events.as_array().unwrap() {
        let (code, value) = (event["code"].as_u64().unwrap() as u16, &event["value"]);
        if event["kind"] == 1 {
            let name = KEYS.iter().find(|k| k.1 == code).map_or("?", |k| k.0);
            seen.push(format!("{}{name}", if *value == 0 { '-' } else { '+' }));
        } else if event["kind"] == 3 && *value != 0 {
            let name = AXES.iter().find(|a| a.1 == code).unwrap().0;
            seen.push(format!("{name}={value}"));
        }
    }
    seen.join(" ")
}
/// The sum of one relative axis of the pointer: 0 is X, 6 and 8 are the wheels.
fn moved(played: &Value, code: u64) -> i64 {
    let events = played["output"]["pointer"].as_array().unwrap().iter();
    let axis = events.filter(|e| e["kind"] == 2 && e["code"] == code);
    axis.map(|e| e["value"].as_i64().unwrap()).sum()
}

#[rustfmt::skip]
const DESKTOP: &[Row] = &[
    // Tap, hold and repeat.
    ("desktop-2d", "SOUTH:100", "key:ENTER"),
    ("desktop-2d", "SOUTH:600", "key:SHIFT+ENTER"),
    ("desktop-2d", "SOUTH:2000", "key:SHIFT+ENTER"),
    ("desktop-2d", "WEST:600", "key:SHIFT+TAB"),
    ("desktop-2d", "EAST:600", "key:ALT+LEFT"),
    ("desktop-2d", "HX=-1", "key:LEFT"),
    ("desktop-2d", "HX=1 300ms HX=0 1000ms", "key:RIGHT"),
    ("desktop-2d", "HY=-1 1000ms",
     "key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP, key:UP"),
    ("desktop-2d", "@desktop-2d HY=1 500ms @game 1000ms HY=0", "key:DOWN, key:DOWN, key:DOWN"),
    ("desktop-2d", "+SOUTH 200ms @app-capture 600ms -SOUTH", ""),
    // Every window that has not captured the pad navigates alike, and North captures.
    ("desktop-2d", "SOUTH RB NORTH", "key:ENTER, mios:shaderglass toggle, input:window on"),
    ("game", "SOUTH RB NORTH", "key:ENTER, mios:shaderglass toggle, input:window on"),
    ("vm-passthrough", "SOUTH RB NORTH", "key:ENTER, mios:shaderglass toggle, input:window on"),
    ("terminal", "SOUTH RB NORTH", "key:ENTER, mios:shaderglass toggle, input:window on"),
    ("game", "LB", "mios:shaderglass cycle"),
    // Stick clicks count when released; together they are the global chord only.
    ("desktop-2d", "L3", "key:CTRL+t"),
    ("desktop-2d", "R3", "key:CTRL+0"),
    ("desktop-2d", "+L3 +R3 -L3 -R3", ""),
    ("legacy desktop-2d", "+L3 +R3 -L3 -R3", "mios:hyprland-3d-toggle"),
    ("desktop-2d", "+L3 400ms +R3 -R3 -L3", ""),
    ("legacy desktop-2d", "+L3 400ms +R3 -R3 -L3", ""),
    ("desktop-2d", "LX=30000 L3", ""),
    ("desktop-2d", "+GUIDE +L3 +R3 -L3 -R3 -GUIDE", ""),
    ("desktop-2d", "+GUIDE +L3 -L3 -GUIDE", "quickshell:lock"),
    // A held chord swallows other buttons until both sticks are up, and never fires twice.
    ("desktop-2d", "+L3 +R3 EAST EAST EAST EAST", " | "),
    ("desktop-2d", "+L3 +R3 EAST EAST -L3 -R3 EAST", "key:ESC"),
    ("legacy desktop-2d", "+L3 +R3 EAST EAST", "mios:hyprland-3d-toggle, key:ESC, key:ESC"),
    // One Guide tap opens the dock; two, or a hold alone, turn 3D mode on or off.
    ("desktop-2d", "GUIDE:100", ""),
    ("desktop-2d", "GUIDE:100 40ms GUIDE:100", "mios:hyprland-3d-toggle"),
    ("desktop-2d", "GUIDE:100 400ms GUIDE:100", "quickshell:drawer-toggle"),
    ("desktop-2d", "GUIDE:600", "mios:hyprland-3d-toggle"),
    ("desktop-2d", "+GUIDE LB -GUIDE", "hypr:workspace e-1"),
    ("desktop-2d", "+GUIDE 20ms HX=-1 800ms HX=0 -GUIDE", "hypr:movefocus left | "),
    ("desktop-2d", "+GUIDE 20ms LY=-32767 800ms LY=-31000 LY=0 LY=-32767 -GUIDE", "mios:volume up, mios:volume up | "),
    ("desktop-2d", "+GUIDE 20ms LX=-32767 LX=0 LX=32767 -GUIDE", "mios:media previous, mios:media next | "),
    ("desktop-2d", "+GUIDE 20ms RX=32767 -GUIDE", "hypr:movewindow right | "),
    ("desktop-2d analog", "+GUIDE 20ms LZ=255 LZ=0 -GUIDE", "hypr:movetoworkspace e-1 | "),
    ("desktop-2d", "+GUIDE 20ms +START -START -GUIDE", "mios:system-monitor | "),
    // One focus move per flick of the right stick. A trigger's axis counts only where it has no button.
    ("desktop-2d", "100ms RX=32000 40ms RX=0 1500ms RX=32000 40ms RX=0", "hypr:movefocus right, hypr:movefocus right"),
    ("desktop-2d analog", "RZ=200 RZ=0", "key:CTRL+TAB"),
    ("desktop-2d", "RZ=200 RZ=0", ""),
    // Start and Guide+Select turn cursor mode on and off.
    ("desktop-2d", "+GUIDE +SELECT -SELECT -GUIDE", "input:cursor on | | cursor"),
    ("terminal", "+GUIDE +SELECT -SELECT -GUIDE", "input:cursor on | | cursor"),
    ("desktop-2d", "+START -START", "input:cursor on | | cursor"),
    ("desktop-2d", "START START", "input:cursor on, input:cursor off | | "),
    ("legacy desktop-2d", "+START", "input:cursor on | | cursor"),
    ("legacy terminal", "+START", "input:cursor on | | cursor"),
    ("desktop-2d", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on, mios:shaderglass toggle"),
    ("terminal", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on, mios:shaderglass toggle"),
    ("game", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on, mios:shaderglass toggle"),
    ("vm-passthrough", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on, mios:shaderglass toggle"),
    // Terminals.
    ("terminal tmux", "LT SELECT RX=-32000 40ms RX=0", "tmux:key p, tmux:key w, tmux:focus left"),
    ("terminal", "LT L3", "key:SHIFT+PAGEUP, exec:mios-terminal"),
    ("terminal tmux", "+GUIDE LB -GUIDE", "hypr:workspace e-1"),
];

#[rustfmt::skip]
const CAPTURED: &[Row] = &[
    // North captures every kind of window; from then on the app owns the buttons.
    ("desktop-2d", "NORTH:0 RB:0", "input:window on | +RB -RB"),
    ("terminal", "NORTH:0 RB:0", "input:window on | +RB -RB"),
    ("game", "NORTH:0 RB:0", "input:window on | +RB -RB"),
    ("vm-passthrough", "NORTH:0 RB:0", "input:window on | +RB -RB"),
    ("app-capture", "NORTH:0 RB:0", " | +NORTH -NORTH +RB -RB"),
    ("app-capture", "+LB -LB", " | +LB -LB"),
    ("app-capture", "+GUIDE +LB -LB -GUIDE", " | +GUIDE +LB -LB -GUIDE"),
    ("app-capture", "GUIDE:100", ""),
    // Guide waits until it is no chord; the hat does not wait with it.
    ("app-capture", "HX=-1 +GUIDE HX=1 -GUIDE", " | HX=-1 HX=1 +GUIDE -GUIDE"),
    // Guide+Select gives the pointer back and the buttons stay with the app; the chord itself never reaches it.
    ("app-capture", "+GUIDE +SELECT", "input:cursor on | | cursor"),
    ("app-capture", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on | +RB -RB"),
    ("legacy app-capture", "+GUIDE +SELECT -SELECT -GUIDE RB", "input:cursor on | +RB -RB"),
    ("app-capture", "+GUIDE +SELECT -SELECT -GUIDE +GUIDE +EAST -EAST -GUIDE NORTH START +GUIDE +SELECT -SELECT -GUIDE",
     "input:cursor on, input:cursor off | +GUIDE +EAST -EAST -GUIDE +NORTH -NORTH +START -START"),
    ("legacy app-capture", "+GUIDE +SELECT -SELECT -GUIDE +GUIDE +EAST -EAST -GUIDE NORTH START",
     "input:cursor on, input:cursor off | +GUIDE +EAST -EAST -GUIDE +NORTH -NORTH"),
    // The global chord takes back what the app holds. Without a verified window it releases nothing.
    ("app-capture", "+EAST +L3 +R3 600ms ~L3", " | +EAST -EAST"),
    ("app-capture", "+EAST +L3 +R3 600ms ~L3 -L3", " | +EAST -EAST"),
    ("app-capture", "+EAST +L3 +R3 600ms ~L3 -L3 -R3", " | +EAST -EAST"),
    ("app-capture", "+EAST +L3 +R3 600ms ~R3 -R3", " | +EAST -EAST"),
    ("app-capture", "+EAST +R3 +L3 600ms ~R3 -R3 -L3", " | +EAST -EAST"),
    // The older chord returns the pad once both sticks are up, after the app's buttons are let go.
    ("legacy app-capture", "+EAST +L3 +R3 600ms", " | +EAST +L3 +R3 -EAST -L3 -R3"),
    ("legacy app-capture", "+EAST +L3 +R3 600ms -L3", " | +EAST +L3 +R3 -EAST -L3 -R3"),
    ("legacy app-capture", "+EAST +L3 +R3 600ms -R3", " | +EAST +L3 +R3 -EAST -L3 -R3"),
    ("legacy app-capture", "+EAST +L3 +R3 600ms -L3 -R3", "input:window off | +EAST +L3 +R3 -EAST -L3 -R3"),
    ("legacy app-capture", "+EAST +R3 +L3 600ms -R3 -L3", "input:window off | +EAST +R3 +L3 -EAST -L3 -R3"),
];

#[rustfmt::skip]
const CONSOLE: &[Row] = &[
    // A VT with tmux.
    ("console tmux", "SOUTH:700", "key:ENTER"),
    ("console tmux", "WEST", "key:TAB"),
    ("console tmux", "WEST:700", "key:SHIFT+TAB"),
    ("console tmux", "NORTH", "input:window on"),
    ("console tmux", "NORTH:700", "input:window on, input:window fullscreen"),
    ("console tmux native", "LB", "none"),
    ("console tmux", "RT", "tmux:key n"),
    ("console tmux", "GUIDE", ""),
    ("console tmux", "GUIDE DOUBLE", "tmux:menu"),
    ("console tmux", "SELECT:700", "tmux:keymap"),
    ("console tmux", "LY=-30000 800ms", "tmux:page-up, tmux:page-up, tmux:page-up"),
    ("console tmux", "+L3 +R3 800ms -L3 -R3", ""),
    // The desktop's Guide layer, run as the console's own verbs.
    ("console tmux", "+GUIDE LB -GUIDE", "hypr:workspace e-1"),
    ("console tmux native", "+GUIDE LB -GUIDE", "tmux:session-prev"),
    ("console tmux native", "+GUIDE EAST -GUIDE", "tmux:desktop close"),
    ("console tmux native", "+GUIDE NORTH -GUIDE", "none"),
    // A bare VT gets only keys a VT has.
    ("console", "SOUTH", "key:ENTER"),
    ("console", "EAST:700", "key:CTRL+c"),
    ("console", "WEST:700", "key:SHIFT+TAB"),
    ("console native", "LB", "none"),
    ("console native", "RB", "none"),
    ("console", "LT", "key:PAGEUP"),
    ("console", "RT", "key:PAGEDOWN"),
    ("console", "LY=-30000 800ms", "key:UP, key:UP, key:UP"),
    ("console", "LX=30000 100ms", "key:RIGHT"),
    ("console", "START", "input:cursor on"),
    ("console", "NORTH", "input:window on"),
    ("console", "GUIDE DOUBLE", ""),
    ("console", "L3 DOUBLE", ""),
    ("console", "SELECT DOUBLE", ""),
];

#[rustfmt::skip]
const ROOM: &[Row] = &[
    ("desktop-3d", "+EAST -EAST", "hypr:hypr3d:cancel | "),
    ("desktop-2d", "+EAST -EAST", "key:ESC"),
    ("terminal", "+EAST -EAST", "key:ESC"),
    ("app-capture", "+EAST -EAST", " | +EAST -EAST"),
    ("game", "+EAST -EAST", "key:ESC"),
    ("vm-passthrough", "+EAST -EAST", "key:ESC"),
    ("desktop-3d", "+L3 -L3", "hypr:hypr3d:sprint"),
    ("desktop-3d", "+R3 -R3", "hypr:hypr3d:recenter"),
    ("desktop-3d", "+L3 +R3 -L3 -R3", ""),
    ("legacy desktop-3d", "+L3 +R3 -L3 -R3", "mios:hyprland-3d-toggle"),
    // Turning the camera blocks its recenter click; walking does not block sprint.
    ("desktop-3d", "RX=30000 +R3 -R3", ""),
    ("desktop-3d", "LY=-30000 +L3 -L3", "hypr:hypr3d:sprint"),
    ("desktop-3d", "+GUIDE -GUIDE", ""),
    ("desktop-3d", "+GUIDE -GUIDE DOUBLE", "quickshell:drawer-toggle"),
    ("desktop-3d", "+GUIDE -GUIDE +GUIDE -GUIDE", "mios:hyprland-3d-toggle"),
    ("desktop-3d", "+GUIDE +SOUTH -SOUTH -GUIDE DOUBLE", "hypr:togglefloating"),
    ("desktop-3d", "+SELECT HOLD", ""),
    ("desktop-3d", "+SELECT HOLD -SELECT", "quickshell:keymap-toggle"),
    ("legacy desktop-3d", "+SELECT HOLD", "quickshell:keymap-toggle"),
];

#[rustfmt::skip]
const MON: &[Row] = &[
    ("terminal app=mon", "SOUTH EAST", "key:ENTER, key:ESC"),
    ("terminal tmux app=mon", "SOUTH EAST", "key:ENTER, key:ESC"),
    ("console app=mon", "SOUTH EAST", "key:ENTER, key:ESC"),
    ("console tmux app=mon", "SOUTH EAST", "key:ENTER, key:ESC"),
    // Sticks and triggers move the camera, never the pet.
    ("terminal app=mon", "LX=-32768 LX=0 RX=32767 RX=0 LT RT L3 R3",
     "key:ALT+4, key:ALT+9, key:ALT+MINUS, key:ALT+EQUAL, key:ALT+z, key:ALT+5"),
    ("console app=mon", "LX=-32768 LX=0 RX=32767 RX=0 LT RT L3 R3",
     "key:ALT+4, key:ALT+9, key:ALT+MINUS, key:ALT+EQUAL, key:ALT+z, key:ALT+5"),
    // A stick held while the app loses the focus stops, and counts again only after it was let go.
    ("terminal app=mon", "LX=-32768 200ms app= 1000ms LX=0 app=mon LX=-32768", "key:ALT+4, key:ALT+4, key:ALT+4"),
    ("terminal app=mon", "-SOUTH -EAST -L3 -R3 -LT -RT ~SOUTH ~EAST", ""),
];

#[test]
fn every_gesture_does_what_the_shipped_settings_say() {
    let pad = Pad::new("");
    pad.rows(&[DESKTOP, CAPTURED, CONSOLE, ROOM, MON].concat());
}

#[test]
fn a_wrong_row_is_noticed() {
    let pad = Pad::new("");
    let wrong: [Row; 3] = [
        ("desktop-2d", "SOUTH", "key:ESC"),
        ("app-capture", "+LB -LB", " | +LB"),
        ("desktop-2d", "SOUTH", "key:ENTER | | cursor"),
    ];
    for row in wrong {
        let run = std::panic::AssertUnwindSafe(|| pad.rows(&[row]));
        assert!(std::panic::catch_unwind(run).is_err(), "{row:?}");
    }
}

#[test]
fn the_cursor_moves_scrolls_and_clicks() {
    let pad = Pad::new("");
    assert_eq!(
        pad.controller["mode_override_chord"],
        json!(["BTN_MODE", "BTN_SELECT"])
    );
    let on = "+GUIDE +SELECT -SELECT -GUIDE";
    for (value, sign) in [(32767, 1), (-32768, -1)] {
        let held = pad.play("desktop-2d", &format!("{on} RX={value} 100ms"));
        assert!(moved(&held, 0) * sign > 0, "the stick moves the pointer");
        let centred = pad.play("desktop-2d", &format!("{on} RX={value} 100ms RX=0 100ms"));
        assert_eq!(
            moved(&centred, 0),
            moved(&held, 0),
            "a centred stick stops it"
        );
    }
    for (place, on) in [("desktop-2d", on), ("legacy desktop-2d", "START:10")] {
        let played = pad.play(
            place,
            &format!("{on} SOUTH +RT 700ms -RT LX=32767 LY=-32767 100ms"),
        );
        assert_eq!(
            list(&played["output"]["actions"]),
            ["input:cursor on", "key:ENTER"]
        );
        let click = json!({"kind": 1, "code": 0x110, "value": 1});
        let pointer = played["output"]["pointer"].as_array().unwrap();
        assert!(pointer.contains(&click), "RT is a click in cursor mode");
        assert!(moved(&played, 6) > 0, "the left stick scrolls sideways");
        assert!(moved(&played, 8) > 0, "and up");
    }
    let scrolled = pad.play("desktop-2d", "LY=-32767 200ms");
    assert!(moved(&scrolled, 8) > 0 && list(&scrolled["output"]["actions"]).is_empty());
    for (place, flick) in [
        ("desktop-2d", "LY=-32767 800ms"),
        ("desktop-2d", "LX=32767"),
        ("desktop-2d", "RX=32767"),
        ("desktop-2d", "HX=-1 800ms"),
        ("desktop-2d", "+START -START"),
        ("desktop-2d analog", "LZ=255"),
    ] {
        let played = pad.play(place, &format!("+GUIDE 20ms {flick} -GUIDE"));
        let still = [0, 1, 6, 8].iter().all(|axis| moved(&played, *axis) == 0);
        assert!(still, "{flick} under Guide moves no pointer");
    }
}

#[test]
fn each_place_has_its_own_profile() {
    let pad = Pad::new("");
    let shape = |place: &str| {
        let played = pad.play(place, "");
        let profile = played["profile"].as_str().unwrap_or("none").to_owned();
        (profile, played["camera"] == true)
    };
    for (place, profile, camera) in [
        ("terminal", "terminal_plain", false),
        ("terminal tmux", "terminal_tmux", false),
        ("terminal app=mon", "mon_plain", true),
        ("terminal tmux app=mon", "mon_tmux", true),
        ("console app=mon", "mon_console_plain", true),
        ("console tmux app=mon", "mon_console_tmux", true),
    ] {
        assert_eq!(shape(place), (profile.into(), camera), "{place}");
    }
    for place in ["desktop-2d", "game", "vm-passthrough", "shell"] {
        let (profile, camera) = shape(&format!("{place} app=mon"));
        assert!(!camera && !profile.starts_with("mon"), "{place}: {profile}");
    }
    let back = pad.play(
        "terminal app=mon",
        "LX=-32768 200ms app= 1000ms LX=0 app=mon",
    );
    assert_eq!(back["profile"], "mon_plain");
}

#[test]
fn room_buttons_reach_the_room_as_counters() {
    let pad = Pad::new("");
    let counters = |place: &str, gesture: &str| {
        let played = pad.play(place, gesture);
        let counters = played["pad"]["sequences"].as_array().unwrap().iter();
        counters.map(|n| n.as_u64().unwrap()).collect::<Vec<_>>()
    };
    // Order: view, cursor, jump, fly, crouch, window, RB, LB.
    assert_eq!(counters("desktop-3d", "+SELECT -SELECT")[0], 1);
    assert!(list(&pad.play("desktop-3d", "+SELECT -SELECT")["output"]["actions"]).is_empty());
    assert_eq!(
        counters("desktop-3d", "+SELECT HOLD -SELECT")[0],
        0,
        "a hold is no view change"
    );
    assert_eq!(counters("legacy desktop-3d", "+SELECT HOLD -SELECT")[0], 0);
    let all = "SELECT:10 START:10 RB:10 LB:10 SOUTH:10 WEST:10";
    assert_eq!(counters("legacy desktop-3d", all), [1, 1, 1, 0, 1, 0, 1, 1]);
}

#[test]
fn a_host_layer_changes_only_what_it_names() {
    let nav = |table: &str, line: &str| {
        Pad::new(&format!(
            "[keybindings.global.controller.nav.{table}]\n{line}\n"
        ))
    };
    nav("desktop", r#"BTN_SOUTH = """#).rows(&[("desktop-2d", "SOUTH", "key:ENTER")]);
    nav("desktop", r#"BTN_SOUTH = ["key:SPACE", "none"]"#).rows(&[
        ("desktop-2d", "SOUTH:700", ""),
        ("desktop-2d", "SOUTH", "key:SPACE"),
        ("desktop-2d", "EAST", "key:ESC"),
    ]);
    nav("contexts", r#"desktop-2d = "vpad""#).rows(&[
        ("desktop-2d", "SOUTH", " | +SOUTH -SOUTH"),
        ("terminal", "SOUTH", "key:ENTER"),
    ]);
    // With the layer on in a capture, its input is not also given to the app; the stick is once Guide is up.
    Pad::new("[keybindings.global.controller]\ncaptured_system_layer = true\n").rows(&[
        (
            "app-capture",
            "+GUIDE 20ms HX=-1 HX=0 RX=32767 50ms",
            "hypr:movefocus left, hypr:movewindow right | ",
        ),
        (
            "app-capture",
            "+GUIDE 20ms HX=-1 HX=0 RX=32767 50ms -GUIDE",
            "hypr:movefocus left, hypr:movewindow right | RX=32767",
        ),
    ]);
}

#[test]
fn replay_reads_plain_events_and_shows_what_each_action_runs() {
    let host = Host::shipped();
    let play = |input: Value| -> Value {
        serde_json::from_str(&host.ok(&["replay"], &input.to_string())).unwrap()
    };
    let press = |code: u16| json!({"kind": 1, "code": code, "value": 1});
    let held = play(json!({"context": "terminal", "events": [press(0x130)], "tick_ms": 1000}));
    assert_eq!(held["output"]["actions"], json!(["key:SHIFT+ENTER"]));
    let unknown = json!({"context": "invented", "events": []}).to_string();
    assert!(!host.run(&["replay"], &unknown).status.success());

    let pad = Pad::new("");
    let tmux = pad.play("terminal tmux", "LT 100ms RX=-32000 40ms RX=0");
    let argv = list(&tmux["resolved"][0]["projection"]);
    assert_eq!(
        argv[3..],
        ["send-keys", "-c", "/dev/pts/7", "-K", "C-b", "p"]
    );
    assert_eq!(
        tmux["resolved"][1]["projection"]["at_edge"],
        "hypr:movefocus left"
    );
    let plain = pad.play("terminal", "LT");
    let keys = plain["resolved"][0]["projection"]["events"]
        .as_array()
        .unwrap();
    assert!(!keys.is_empty() && !keys.contains(&json!({"kind": 1, "code": 48, "value": 1})));
    let window = pad.play("desktop-2d", "+GUIDE RX=32767");
    assert!(window["resolved"]
        .to_string()
        .contains("hl.dsp.window.move"));
}
