// AI-hint: Which settings mios-inputd accepts and refuses, and the command each action name resolves to.
// AI-related: tools/native/mios-inputd/src/config.rs, tools/native/mios-inputd/src/nav.rs, usr/share/mios/mios.toml [keybindings.global]
use crate::{Host, SSOT};
use serde_json::json;

const PAD: &str = "keybindings.global.controller";
const ROOM3D: &str = "desktop.hyprland.hypr3d.controller";

/// Table, one line in it, and what the refusal says.
#[rustfmt::skip]
const REFUSED: &[(&str, &str, &str)] = &[
    ("nav.desktop", r#"BTN_SOUTH = ["", "none"]"#, r#""" is not a value"#),
    ("nav.desktop", r#"BTN_SOUTH = "app""#, "namespace"),
    ("nav.desktop", r#"BTN_SOUTH = "key:HYPER+a""#, "unknown modifier"),
    ("nav.desktop", r#"BTN_TL = "key:ENTER""#, "capture contract"),
    ("nav.desktop", r#"BTN_NORTH = "key:ENTER""#, "capture contract"),
    ("nav.desktop", r#"BTN_MODE = ["key:ENTER", "key:ESC"]"#, "Guide hold"),
    ("nav.desktop", r#"BTN_SOUTH = "pointer:wheel-up""#, "only LS_*/RS_*"),
    ("nav.desktop", r#"TOGGLE_CHORD = "mios:graphical-vt""#, "capture contract"),
    ("nav.terminal_tmux", r#"BTN_TL2 = "tmux:key r""#, "not a prefix-table key"),
    // A console may name only what a Linux VT can do.
    ("nav.console_plain", r#"BTN_SOUTH = "hypr:movefocus left""#, "cannot reach a VT"),
    ("nav.console_tmux", r#"BTN_MODE = "quickshell:drawer-toggle""#, "cannot reach a VT"),
    ("nav.console_plain", r#"RS_UP = "pointer:cursor""#, "only a button"),
    ("nav.console_plain", r#"TOGGLE_CHORD = ["none", "mios:graphical-vt"]"#, "toggle chord takes one action"),
    ("nav.console_plain", r#"BTN_NORTH = "key:ENTER""#, "shared capture contract"),
    ("nav.contexts", r#"console = "vpad""#, "no virtual-pad consumer"),
    ("console", r#"mouse = "always""#, "auto, gpm, evdev or off"),
    ("room", r#"BTN_EAST = "hypr:hypr3d:unknown""#, "unsupported room action"),
    ("room", r#"BTN_NORTH = "hypr:hypr3d:cancel""#, "ownership contract"),
    ("room", r#"BTN_MODE = ["quickshell:drawer-toggle", "quickshell:keymap-toggle"]"#, "Guide is a tap"),
    ("", "stick_deadzone = 2.0", "rate/deadzone/sensitivity"),
    ("", r#"recovery_argv = ["/usr/bin/echo"]"#, "recovery_argv is retired"),
    ("", r#"release_tag = "mios-input-captured""#, "must be distinct"),
    ("", r#"capture_fullscreen_tag = "bad tag""#, "capture/context timing policy"),
    ("", r#"release_tag = "x;y""#, "capture/context timing policy"),
    // A stick direction is a key of the Guide layer only.
    ("", r#"mode_override_chord = ["BTN_SELECT", "RS_UP"]"#, "stick direction"),
    (ROOM3D, r#"toggle_chord = ["LS_UP", "BTN_THUMBR"]"#, "toggle_chord"),
    (ROOM3D, r#"toggle_chord = ["LS_UP", "BTN_THUMBR"]"#, "stick direction"),
    (ROOM3D, r#"fullscreen_button = "RS_DOWN""#, "fullscreen_button"),
    (ROOM3D, r#"fullscreen_button = "RS_DOWN""#, "stick direction"),
    (ROOM3D, r#"grab_button = "LS_LEFT""#, "grab_button"),
    (ROOM3D, r#"grab_button = "LS_LEFT""#, "stick direction"),
    ("quirks.partial", "drivers = [\"hid-test\"]\nremap = { BTN_WEST = \"BTN_NORTH\" }", "a swap"),
    ("quirks.xpad", r#"remap = { BTN_NORTH = "BTN_WEST", BTN_SOUTH = "BTN_WEST" }"#, "one-to-one"),
    ("quirks.xpad", r#"remap = { "0x999" = "BTN_WEST" }"#, "outside the evdev button range"),
    ("quirks.xpad", r#"ids = ["45e:28e"]"#, "vvvv:pppp"),
    ("agent_pad", "rate_hz = 0", "rate_hz"),
    ("[keybindings.global.action_argv]", r#""quickshell:lock" = []"#, "quickshell:lock"),
];

fn layer(table: &str, line: &str) -> String {
    match table {
        "" => format!("[{PAD}]\n{line}\n"),
        ROOM3D => format!("[{ROOM3D}]\n{line}\n"),
        _ if table.starts_with('[') => format!("{table}\n{line}\n"),
        _ => format!("[{PAD}.{table}]\n{line}\n"),
    }
}

#[test]
fn the_shipped_settings_are_accepted_and_broken_ones_refused() {
    let shipped = Host::shipped().json(&["check"]);
    assert_eq!(shipped["valid"], true);
    assert_eq!(shipped["unresolved_actions"], json!([]));
    assert_eq!(shipped["nav_apps"], json!(["mon"]));
    let mut wrong = Vec::new();
    for (table, line, why) in REFUSED {
        let host = Host::with(&layer(table, line));
        let out = host.run(&["check"], "");
        let said = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || !said.contains(why) {
            wrong.push(format!("{table}: {line}\n  wanted {why}, got {said}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let up = layer("system_layer", r#"RS_UP = "hypr:movewindow up""#);
    Host::with(&up).json(&["check"]);
}

#[test]
fn a_broken_app_entry_drops_the_app_and_keeps_the_pad() {
    let mon = |line: &str| Host::with(&layer("nav.apps.mon", line));
    let exe = mon(r#"user_exe = ["/home/fixture/.local/bin/mios-mons-sample"]"#);
    assert_eq!(exe.json(&["check"])["nav_apps"], json!(["mon"]));
    for (line, why) in [
        (r#"user_exe = ["sample"]"#, "absolute path"),
        (r#"contexts = { terminal = "missing" }"#, "missing"),
        ("camera = false", "only a camera app"),
    ] {
        let host = mon(line);
        let checked = host.json(&["check"]);
        assert_eq!(checked["nav_apps"], json!([]), "{line}");
        assert!(checked["nav_app_error"].as_str().unwrap().contains(why));
        let press = json!({"context": "terminal", "app": "mon", "events": [
            {"kind": 1, "code": 0x130, "value": 1}, {"kind": 1, "code": 0x130, "value": 0}]});
        let played = host.ok(&["replay"], &press.to_string());
        let played: serde_json::Value = serde_json::from_str(&played).unwrap();
        assert_eq!(played["profile"], "terminal_plain");
        assert_eq!(played["camera"], false);
        assert_eq!(played["output"]["actions"], json!(["key:ENTER"]));
    }
}

#[test]
fn map_shows_the_settings_in_force() {
    let shipped = Host::shipped().controller();
    assert!(!shipped["system_layer"].as_object().unwrap().is_empty());
    assert!(shipped["exclusive_grab"].is_boolean());
    assert!(!SSOT.contains("recovery_argv") && shipped.get("recovery_argv").is_none());
    let faster = Host::with(&layer("", "pointer_hz = 125")).controller();
    assert_eq!(faster["pointer_hz"], 125);

    // Every action of the bare-VT profile is one a VT can take.
    let vt = "ENTER ESC CTRL+c TAB SHIFT+TAB UP DOWN LEFT RIGHT PAGEUP PAGEDOWN";
    for (input, value) in shipped["nav"]["console_plain"].as_object().unwrap() {
        let one = [value.clone()];
        for action in value.as_array().map_or(&one[..], |v| v) {
            let action = action.as_str().unwrap();
            let fits = match action.strip_prefix("key:") {
                Some(key) => vt.split(' ').any(|k| k == key),
                None => ["pointer:cursor", "mios:graphical-vt", "none"].contains(&action),
            };
            assert!(fits, "{input} = {action}");
        }
    }
    let text = Host::shipped().ok(&["map", "--text"], "");
    assert!(text.contains("console          console_tmux (tmux client) / console_plain"));
    assert!(text.contains("BTN_WEST        tap key:TAB  hold key:SHIFT+TAB"));
}

#[test]
fn each_action_resolves_to_its_command() {
    let host = Host::shipped();
    for (action, wanted) in [
        ("mios:volume up", "/usr/bin/wpctl"),
        ("mios:volume down", "/usr/bin/wpctl"),
        ("mios:media previous", "/usr/bin/playerctl"),
        ("mios:media next", "/usr/bin/playerctl"),
        ("mios:system-monitor", "alacritty"),
    ] {
        assert_eq!(host.argv(action)[0], wanted, "{action}");
    }
    let monitor = host.argv("mios:system-monitor");
    let monitor = monitor.as_array().unwrap();
    assert_eq!(monitor[monitor.len() - 2..], ["--action", "system"]);
    let right = r#"hl.dispatch(hl.dsp.window.move({direction="right"}))"#;
    assert_eq!(host.argv("hypr:movewindow right")[2], right);
    for verb in ["cancel", "sprint", "recenter"] {
        let argv = host.argv(&format!("hypr:hypr3d:{verb}"));
        let call = json!(format!("hl.plugin.hypr3d.{verb}()"));
        assert!(argv.as_array().unwrap().contains(&call), "{argv}");
    }
    assert!(host
        .argv("mios:graphical-vt")
        .to_string()
        .contains("CTRL+ALT+F"));

    let tmux = |action: &str| {
        let client = [
            "--tmux-client",
            "/dev/pts/7",
            "--tmux-socket",
            "/tmp/t.sock",
        ];
        let args = [&["resolve-action", action][..], &client].concat();
        host.json(&args)["argv"].as_array().unwrap().clone()
    };
    let menu = ["send-keys", "-c", "/dev/pts/7", "-K", "C-b", "Space"];
    assert_eq!(tmux("tmux:menu")[3..], menu);
    let popup = tmux("tmux:keymap");
    let wanted = [
        "/usr/bin/tmux",
        "-S",
        "/tmp/t.sock",
        "display-popup",
        "-c",
        "/dev/pts/7",
    ];
    assert_eq!(popup[..6], wanted);
    // The popup's command is an argument list, so no shell runs it.
    assert_eq!(
        popup[popup.len() - 3..popup.len() - 1],
        ["/usr/bin/less", "-R"]
    );

    let stroke = host.argv("key:CTRL+SHIFT+TAB");
    let events = stroke["events"].as_array().unwrap().iter();
    let keys: Vec<_> = events
        .filter(|e| e["kind"] == 1)
        .map(|e| (e["code"].as_i64().unwrap(), e["value"].as_i64().unwrap()))
        .collect();
    assert_eq!(keys, [(29, 1), (42, 1), (15, 1), (15, 0), (42, 0), (29, 0)]);
    assert_eq!(stroke["keysym"], json!(["Tab", "CTRL SHIFT"]));

    for (args, why) in [
        (
            &["resolve-action", "quickshell:monitor-toggle"][..],
            "no installed IPC handler",
        ),
        (
            &["resolve-action", "hypr:hypr3d:unknown"],
            "unsupported room action",
        ),
        (
            &[
                "resolve-action",
                "tmux:key r",
                "--tmux-client",
                "/dev/pts/7",
            ],
            "prefix",
        ),
        (&["normalize", "BTN_NOT_REAL"], "BTN_NOT_REAL"),
        (&["normalize", "SUPER+CTRL"], "SUPER+CTRL"),
    ] {
        let said = host.refused(args);
        assert!(said.contains(why), "{args:?}: {said}");
    }
    let own = "[keybindings.global.action_argv]\n\"quickshell:lock\" = [\"/usr/bin/true\", \"operator-lock\"]\n";
    let own = Host::with(own).argv("quickshell:lock");
    assert_eq!(own, json!(["/usr/bin/true", "operator-lock"]));
}
