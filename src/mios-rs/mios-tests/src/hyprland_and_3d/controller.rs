// AI-hint: Tests of the retired Python pad daemon of the 3D room: the thumbstick chord, sticks, triggers, buttons, settings and which devices are gamepads.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-gamepad-hypr3d, tests/fixtures/gamepad-hypr3d.py
//! Nothing starts this daemon any more: mios-inputd took its place, and its tests are in tools/native/mios-inputd.
use super::live::{ensure, needs, Fallible};
use crate::support::*;
use serde_json::{json, Value};

const DAEMON: &str = "usr/libexec/mios/mios-gamepad-hypr3d";

/// What a daemon in the room (or "room": false) does with pad input, step by step: seconds and input, the commands
/// it sends (in alphabetical order), and what it holds afterwards.
type Play = (&'static str, &'static str, &'static [[&'static str; 3]]);

/// The answers of the module's `function` to these cases.
fn ask(function: &str, cases: &Value) -> Fallible<Vec<Value>> {
    needs(&["python3"])?;
    let driver = run("python3").args(["tests/fixtures/gamepad-hypr3d.py", DAEMON, function]);
    Ok(serde_json::from_str(
        &driver.input(&cases.to_string()).ok()?,
    )?)
}
/// The callback that is told about a command, besides the compositor.
fn callback(command: &str) -> Option<String> {
    let (verb, what) = command.split_once(' ').unwrap_or((command, ""));
    match verb.trim_start_matches("hypr3d:") {
        _ if what == "stop" => None,
        "sendshortcut" => Some("move".into()),
        "movecursor" => Some("camera".into()),
        "crt" => Some(format!("shaderglass_{what}")),
        verb => Some(verb.into()),
    }
}
fn played(plays: &[Play]) -> Check {
    let case = |(_, setup, steps): &Play| -> Fallible<Value> {
        let mut case: Value = serde_json::from_str(setup)?;
        case["steps"] = steps.iter().map(|step| step[0]).collect();
        Ok(case)
    };
    let cases = plays.iter().map(case).collect::<Fallible<Value>>()?;
    let answers = ask("play", &cases)?;
    assert_eq!(answers.len(), plays.len());
    for ((name, _, steps), answers) in plays.iter().zip(answers) {
        assert_eq!(answers.as_array().map(Vec::len), Some(steps.len()));
        for (at, [input, sends, holds]) in steps.iter().enumerate() {
            let sent: Vec<&str> = sends.split("; ").filter(|sent| !sent.is_empty()).collect();
            let mut told: Vec<String> = sent.iter().filter_map(|sent| callback(sent)).collect();
            told.sort();
            told.dedup();
            let wanted = json!({"sent": sent, "told": told, "holds": holds});
            let what = format!("{name}: {input} gives {wanted}");
            ensure(answers[at] == wanted, &what, &answers[at])?;
        }
    }
    Ok(())
}

#[rustfmt::skip]
const CHORD: &[Play] = &[
    ("both sticks pressed switch the room, and again after a release", r#"{"room": false}"#, &[
        ["300 THUMBL=1", "", ""],
        ["300.02 THUMBR=1", "", "room toggled=1"],
        ["300.3 THUMBL=0 300.35 THUMBR=0", "", "room toggled=1"],
        ["300.7 THUMBL=1", "", "room toggled=1"],
        ["300.72 THUMBR=1", "", "toggled=2"],
    ]),
    ("the right stick may come first", r#"{"room": false}"#, &[
        ["200 THUMBR=1", "", ""],
        ["200.03 THUMBL=1", "", "room toggled=1"],
    ]),
    ("one stick or other buttons switch nothing", r#"{"room": false}"#, &[
        ["10 THUMBL=1 10.5 THUMBL=0", "", ""],
        ["20 THUMBR=1 20.5 THUMBR=0", "", ""],
        ["30 SOUTH=1 EAST=1 START=1", "", "south-held"],
    ]),
    ("a held chord switches once", r#"{"room": false}"#, &[
        ["50 THUMBL=1 50.01 THUMBR=1", "", "room toggled=1"],
        ["50.05 THUMBL=1 THUMBR=1 50.1 THUMBL=1 THUMBR=1 50.2 THUMBL=1 THUMBR=1", "", "room toggled=1"],
        ["50.3 THUMBL=1 THUMBR=1 50.5 THUMBL=1 THUMBR=1", "", "room toggled=1"],
        ["51 THUMBL=1 THUMBR=1 52 THUMBL=1 THUMBR=1", "", "room toggled=1"],
    ]),
    ("0.4 s apart is no chord", r#"{"room": false}"#, &[["60 THUMBL=1 60.4 THUMBR=1", "", ""]]),
    ("an unplugged pad leaves no button pressed", r#"{"room": false}"#, &[
        ["3 THUMBL=1 3.1 LOST THUMBR=1", "", ""],
        ["3.2 THUMBL=1", "", "room toggled=1"],
        ["4 LOST THUMBR=1", "", "room toggled=1"],
        ["4.1 THUMBL=1", "", "toggled=2"],
    ]),
];

#[rustfmt::skip]
const STICKS: &[Play] = &[
    ("the left stick walks and the right one looks, one command per packet", "{}", &[
        ["40 X=20000", "", "room"],
        ["40 Y=-20000", "", "room"],
        ["40 SYN", "hypr3d:move 0.593 -0.593", "room moving"],
        ["41 X=0 Y=0 RX=25000 RY=25000 SYN", "hypr3d:camera 0.707 0.707; hypr3d:move stop", "room"],
    ]),
    ("a pad without a right stick looks with Z and RZ", r#"{"axes": "X Y Z RZ", "range": [-32768, 32767]}"#, &[
        ["1 Z=22000 RZ=-22000 SYN", "hypr3d:camera 0.665 -0.665", "room"],
    ]),
    ("the direction pad walks", "{}", &[["1 HAT0X=1 SYN", "hypr3d:move 1.000 0.000", "room moving"]]),
    ("a DualSense counts from 0 to 255 and rests at 128", r#"{"axes": "X Y RX RY Z RZ", "range": [0, 255]}"#, &[
        ["1 X=128 Y=128 SYN", "", "room"],
        ["2 X=255 Y=0 SYN", "hypr3d:move 0.707 -0.707", "room moving"],
    ]),
    ("wasd mode presses keys, and none to let go", r#"{"config": {"left_stick_mode": "wasd"}}"#, &[
        ["10 Y=-25000 SYN", "sendshortcut ,W,", "room w"],
        ["10.1 X=25000 SYN", "sendshortcut ,D,; sendshortcut ,W,", "room d w"],
        ["10.2 X=0 Y=0 SYN", "", "room"],
        ["10.3 X=25000 Y=-25000 SYN", "sendshortcut ,D,; sendshortcut ,W,", "room d w"],
        ["10.4 LOST", "", "room"],
    ]),
    ("a centred stick stops the walk once", "{}", &[
        ["10 Y=-25000 SYN", "hypr3d:move 0.000 -0.721", "room moving"],
        ["10.1 Y=0 SYN", "hypr3d:move stop", "room"],
        ["10.2 Y=0 SYN", "", "room"],
        ["10.3 X=25000 SYN", "hypr3d:move 0.721 0.000", "room moving"],
        ["10.4 X=1000 SYN", "hypr3d:move stop", "room"],
    ]),
    ("it stops at once, however short ago the last command was", r#"{"config": {"poll_ms": 50}}"#, &[
        ["200 X=25000 SYN", "hypr3d:move 0.721 0.000", "room moving"],
        ["200.002 X=0 SYN", "hypr3d:move stop", "room"],
    ]),
    ("without the room's move it presses keys", r#"{"refuses": ["hypr3d:move"]}"#, &[
        ["20 Y=-25000 SYN", "hypr3d:move 0.000 -0.721; sendshortcut ,W,", "room w no-move"],
        ["20.1 Y=-25000 SYN", "sendshortcut ,W,", "room w no-move"],
    ]),
    ("without the room's camera it moves the pointer", r#"{"refuses": ["hypr3d:camera"]}"#, &[
        ["30 RX=20000 SYN", "hypr3d:camera 0.542 0.000; movecursor 10 0", "room no-camera"],
        ["30.1 RX=20000 SYN", "movecursor 10 0", "room no-camera"],
    ]),
    ("no more commands than one per poll_ms", r#"{"config": {"poll_ms": 50, "left_stick_mode": "wasd"}}"#, &[
        ["50 X=20000 SYN", "sendshortcut ,D,", "room d"],
        ["50.0005 X=20100 SYN 50.001 X=20200 SYN 50.002 X=20400 SYN 50.0045 X=20900 SYN", "", "room d"],
        ["50.06 X=25000 SYN", "sendshortcut ,D,", "room d"],
    ]),
    ("a held stick keeps walking", "{}", &[
        ["60 X=25000 SYN", "hypr3d:move 0.721 0.000", "room moving"],
        ["60.02 HELD", "hypr3d:move 0.721 0.000", "room moving"],
    ]),
    ("a small push is no push", "{}", &[["1 X=1500 Y=1500 RX=2000 RY=2000 SYN", "", "room"]]),
    ("a dead zone of 1 takes everything", r#"{"config": {"deadzone": 1.0}}"#, &[["1 X=32767 Y=32767 SYN", "", "room"]]),
    ("outside the room the sticks do nothing", r#"{"room": false}"#, &[
        ["1 X=28000 Y=-28000 RX=28000 RY=28000 SYN", "", ""],
    ]),
];

#[rustfmt::skip]
const BUTTONS: &[Play] = &[
    ("a trigger grabs or resizes once, though it is a button and an axis", "{}", &[
        ["100 RZ=255 TR2=1 SYN", "hypr3d:grab down", "room grab"],
        ["100.5 RZ=0 TR2=0 SYN", "hypr3d:grab up", "room"],
        ["110 Z=255 TL2=1 SYN", "hypr3d:resize down", "room resize"],
        ["110.5 Z=0 TL2=0 SYN", "hypr3d:resize up", "room"],
    ]),
    ("select and start act once per press", "{}", &[
        ["301 SELECT=1 301.05 SELECT=1 301.1 SELECT=0", "hypr3d:view cycle", "room select=1"],
        ["302 START=1 302.05 START=1 302.1 START=0", "hypr3d:mode toggle", "room select=1 start=1"],
    ]),
    ("south jumps, twice within 350 ms flies, west crouches", r#"{"config": {"double_press_ms": 350}}"#, &[
        ["401 SOUTH=1", "hypr3d:jump", "room south-held south=1"],
        ["401.08 SOUTH=0", "", "room south=1"],
        ["401.6 SOUTH=1 401.65 SOUTH=0", "hypr3d:jump", "room south=2"],
        ["402.5 SOUTH=1 402.55 SOUTH=0", "hypr3d:jump", "room south=3"],
        ["402.62 SOUTH=1 402.67 SOUTH=0", "hypr3d:fly toggle", "room south=3 fly=1"],
        ["403 WEST=1", "hypr3d:posture cycle", "room west-held south=3 fly=1 west=1"],
        ["403.05 WEST=0", "", "room south=3 fly=1 west=1"],
    ]),
    ("north fills the screen, the bumpers set ShaderGlass, a grab does not stop the walk", "{}", &[
        ["500 NORTH=1 500.05 NORTH=0", "hypr3d:fullscreen", "room north=1"],
        ["501 TR=1 501.05 TR=0", "hypr3d:crt toggle", "room north=1 rb=1"],
        ["502 TL=1 502.05 TL=0", "hypr3d:crt cycle", "room north=1 rb=1 lb=1"],
        ["503 TR2=1", "hypr3d:grab down", "room grab north=1 rb=1 lb=1"],
        ["503.1 Y=-25000 SYN", "hypr3d:move 0.000 -0.721", "room grab moving north=1 rb=1 lb=1"],
    ]),
    ("outside the room the buttons do nothing", r#"{"room": false}"#, &[
        ["120 RZ=255 TR2=1 Z=255 TL2=1 SYN", "", ""],
        ["300 SELECT=1 300.1 SELECT=0 300.2 START=1 300.3 START=0", "", ""],
        ["400 SOUTH=1 400.05 SOUTH=0 400.1 WEST=1 400.15 WEST=0", "", ""],
    ]),
];

pub const CASES: &[Case] = &[
    ("the pad's thumbstick chord switches the room", || {
        played(CHORD)
    }),
    ("the pad's sticks walk and look in the room", || {
        played(STICKS)
    }),
    ("the pad's buttons and triggers act in the room", || {
        played(BUTTONS)
    }),
    (
        "only a device with buttons and two axes is a gamepad",
        || {
            let devices = [
                (
                    json!([
                        ["BTN_SOUTH", "BTN_EAST"],
                        ["ABS_X", "ABS_Y", "ABS_RX", "ABS_RY"]
                    ]),
                    true,
                ),
                (
                    json!([["BTN_THUMBL", "BTN_THUMBR"], ["ABS_X", "ABS_Y"]]),
                    true,
                ),
                // A mouse, a keyboard, a touchscreen and a pedal.
                (json!([[0x110], []]), false),
                (json!([[1, 2, 3, 28, 57], []]), false),
                (json!([[0x14a], ["ABS_X", "ABS_Y"]]), false),
                (json!([["BTN_SOUTH"], ["ABS_X"]]), false),
            ];
            let (devices, wanted): (Vec<_>, Vec<_>) = devices.into_iter().unzip();
            assert_eq!(json!(ask("fits", &json!(devices))?), json!(wanted));
            Ok(())
        },
    ),
    (
        "the pad's commands become the room plugin's Lua calls",
        || {
            let calls = [
                ("move stop", "move(0.0, 0.0)"),
                ("move 0.5000 -0.7500", "move(0.5, -0.75)"),
                ("camera 12.50 -4.25", "camera(12.500, -4.250)"),
                ("grab down", "grab('down')"),
                ("resize up", "resize('up')"),
                ("view cycle", "view('cycle')"),
                ("mode toggle", "mode('toggle')"),
            ];
            let commands = calls.map(|(command, _)| format!("hypr3d:{command}"));
            let wanted = calls.map(|(_, lua)| {
                json!([
                    "/usr/bin/hyprctl",
                    "eval",
                    format!("hl.plugin.hypr3d.{lua}")
                ])
            });
            assert_eq!(ask("translate", &json!(commands))?, wanted);
            Ok(())
        },
    ),
    (
        "the pad daemon has these defaults and refuses bad numbers",
        || {
            needs(&["python3"])?;
            let dir = tempfile::tempdir()?;
            let check = |settings: &str| {
                let file = dir.path().join("mios.toml");
                write(
                    &file,
                    &format!("[desktop.hyprland.hypr3d.controller]\n{settings}\n"),
                );
                run("python3")
                    .args([DAEMON, "--check-config", "--config"])
                    .args([file])
            };
            let defaults = "  enabled: True
  toggle_chord: ['BTN_THUMBL', 'BTN_THUMBR']
  debounce_ms: 250
  deadzone: 0.15
  sensitivity: 1.0
  left_stick_mode: continuous
  right_stick_mode: camera
  invert_y: False
  dpad_enabled: True
  fallback_axes: ['ABS_Z', 'ABS_RZ']";
            has(&check("").ok()?, &defaults.lines().collect::<Vec<_>>())?;
            for (setting, why) in [
                (
                    "deadzone = 1.5",
                    "deadzone must be between 0.0 and 1.0, got 1.5",
                ),
                (
                    "deadzone = -0.1",
                    "deadzone must be between 0.0 and 1.0, got -0.1",
                ),
                ("debounce_ms = 0", "debounce_ms must be positive, got 0"),
            ] {
                check(setting).refused(why)?;
            }
            Ok(())
        },
    ),
];
