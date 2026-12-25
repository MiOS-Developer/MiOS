// AI-hint: Shared global chord and Linux controller-code parser for gate and runtime.
// AI-related: usr/share/mios/keybinds/chord-vectors.json, tools/native/mios-inputd, src/mios-rs/mios-gate
use std::collections::BTreeSet;

/// Chord parser checked against the gate's shared conformance vectors. Underscores in
/// evdev names are significant; only modifier aliases use underscore separators.
pub fn normalize_chord(chord: &str, separator: &str) -> Result<String, String> {
    if separator.is_empty() {
        return Err("chord_sep must not be empty".into());
    }
    let compact = chord.split_whitespace().collect::<Vec<_>>().join(" ");
    let compact = compact.replace(" +", "+").replace("+ ", "+");
    let steps: Vec<_> = compact.split(separator).filter(|s| !s.is_empty()).collect();
    if steps.is_empty() {
        return Err("empty chord".into());
    }
    steps
        .into_iter()
        .map(normalize_step)
        .collect::<Result<Vec<_>, _>>()
        .map(|s| s.join(separator))
}
fn normalize_step(step: &str) -> Result<String, String> {
    let step = step
        .replace("SUPER_CTRL", "SUPER+CTRL")
        .replace("SUPER_SHIFT", "SUPER+SHIFT")
        .replace("CTRL_ALT", "CTRL+ALT")
        .replace("CTRL_SHIFT", "CTRL+SHIFT");
    let tokens: Vec<_> = step.split('+').collect();
    if tokens.iter().all(|t| t.starts_with("BTN_")) {
        let mut buttons = BTreeSet::new();
        for t in tokens {
            button_code(t)?;
            let t = match t {
                "BTN_A" | "BTN_GAMEPAD" => "BTN_SOUTH",
                "BTN_B" => "BTN_EAST",
                "BTN_X" => "BTN_NORTH",
                "BTN_Y" => "BTN_WEST",
                _ => t,
            };
            if !buttons.insert(t) {
                return Err(format!("duplicate button {t}"));
            }
        }
        return Ok(buttons.into_iter().collect::<Vec<_>>().join("+"));
    }
    let mut mods = BTreeSet::new();
    let mut key = None;
    for token in tokens {
        let token = token.trim();
        let upper = token.to_ascii_uppercase();
        let modifier = match upper.as_str() {
            "SUPER" | "META" | "WIN" | "MOD4" => Some("SUPER"),
            "CTRL" | "CONTROL" => Some("CTRL"),
            "RIGHTCTRL" | "RCTRL" => Some("RIGHTCTRL"),
            "LEFTCTRL" | "LCTRL" => Some("LEFTCTRL"),
            "ALT" | "MOD1" => Some("ALT"),
            "SHIFT" => Some("SHIFT"),
            _ => None,
        };
        if let Some(m) = modifier {
            if !mods.insert(m) {
                return Err(format!("duplicate modifier {m}"));
            }
        } else {
            if token.is_empty() || key.is_some() {
                return Err(format!("invalid chord step {step}"));
            }
            let canonical = match upper.as_str() {
                "ENTER" | "RETURN" => "Return".into(),
                "SPACE" => "Space".into(),
                "ESC" | "ESCAPE" => "Escape".into(),
                "TAB" => "Tab".into(),
                "BACKSPACE" => "BackSpace".into(),
                "DELETE" => "Delete".into(),
                "INSERT" => "Insert".into(),
                "LEFT" => "Left".into(),
                "RIGHT" => "Right".into(),
                "UP" => "Up".into(),
                "DOWN" => "Down".into(),
                "HOME" => "Home".into(),
                "END" => "End".into(),
                "PAGEUP" => "Prior".into(),
                "PAGEDOWN" => "Next".into(),
                _ if token.len() == 1 => token.to_ascii_lowercase(),
                _ if upper.starts_with('F')
                    && upper[1..]
                        .parse::<u8>()
                        .is_ok_and(|n| (1..=35).contains(&n)) =>
                {
                    upper
                }
                _ if token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') =>
                {
                    token.into()
                }
                _ => return Err(format!("invalid key {token}")),
            };
            key = Some(canonical.to_ascii_lowercase());
        }
    }
    let key = key.ok_or_else(|| format!("chord has no key: {step}"))?;
    let mut out: Vec<_> = ["SUPER", "CTRL", "ALT", "SHIFT", "LEFTCTRL", "RIGHTCTRL"]
        .into_iter()
        .filter(|m| mods.contains(m))
        .map(str::to_owned)
        .collect();
    out.push(key);
    Ok(out.join("+"))
}

/// A real controller button: an evdev key code a device can report. Every controller role (chords, the legacy
/// Hypr3D buttons, Guide/cursor, the room table, quirks, the agent pad) takes only these. The stick pseudo-keys
/// (LS_*/RS_*) are refused here: they are accepted by [`system_layer_code`] only.
pub fn button_code(name: &str) -> Result<u16, String> {
    let code = system_layer_code(name)?;
    if is_stick_pseudo(code) {
        return Err(format!("{name} is a stick direction, accepted only as a [controller.system_layer] key, not a button"));
    }
    Ok(code)
}
/// A Guide system-layer key: a real button ([`button_code`]) or, since I4 (C-15b), a stick direction pseudo-key
/// (LS_*/RS_*: one action per flick). Only the system layer resolves names through this.
pub fn system_layer_code(name: &str) -> Result<u16, String> {
    match name {
        "BTN_SOUTH" | "BTN_A" | "BTN_GAMEPAD" => Ok(0x130),
        "BTN_EAST" | "BTN_B" => Ok(0x131),
        "BTN_NORTH" | "BTN_X" => Ok(0x133),
        "BTN_WEST" | "BTN_Y" => Ok(0x134),
        "BTN_TL" => Ok(0x136),
        "BTN_TR" => Ok(0x137),
        "BTN_TL2" => Ok(0x138),
        "BTN_TR2" => Ok(0x139),
        "BTN_SELECT" => Ok(0x13a),
        "BTN_START" => Ok(0x13b),
        "BTN_MODE" => Ok(0x13c),
        "BTN_THUMBL" => Ok(0x13d),
        "BTN_THUMBR" => Ok(0x13e),
        "BTN_DPAD_UP" => Ok(0x220),
        "BTN_DPAD_DOWN" => Ok(0x221),
        "BTN_DPAD_LEFT" => Ok(0x222),
        "BTN_DPAD_RIGHT" => Ok(0x223),
        // I4 (C-15b): stick directions as pseudo-keys for the Guide system layer (one action per flick). They lie past
        // KEY_MAX (0x2ff), so no evdev event can ever carry one; nav parses LS_*/RS_* as stick inputs before this.
        "LS_UP" => Ok(STICK_PSEUDO),
        "LS_DOWN" => Ok(STICK_PSEUDO + 1),
        "LS_LEFT" => Ok(STICK_PSEUDO + 2),
        "LS_RIGHT" => Ok(STICK_PSEUDO + 3),
        "RS_UP" => Ok(STICK_PSEUDO + 4),
        "RS_DOWN" => Ok(STICK_PSEUDO + 5),
        "RS_LEFT" => Ok(STICK_PSEUDO + 6),
        "RS_RIGHT" => Ok(STICK_PSEUDO + 7),
        _ => Err(format!("unknown controller button {name}")),
    }
}
/// First stick pseudo-key code (LS_UP); LS_* then RS_* in UP, DOWN, LEFT, RIGHT order. Never a real evdev code.
pub const STICK_PSEUDO: u16 = 0x300;
/// A stick pseudo-key (LS_*/RS_*), not a button a device can press.
pub fn is_stick_pseudo(code: u16) -> bool {
    (STICK_PSEUDO..STICK_PSEUDO + 8).contains(&code)
}
pub fn axis_code(name: &str) -> Result<u16, String> {
    match name {
        "ABS_X" => Ok(0),
        "ABS_Y" => Ok(1),
        "ABS_Z" => Ok(2),
        "ABS_RX" => Ok(3),
        "ABS_RY" => Ok(4),
        "ABS_RZ" => Ok(5),
        "ABS_HAT0X" => Ok(16),
        "ABS_HAT0Y" => Ok(17),
        _ => Err(format!("unknown controller axis {name}")),
    }
}

// ---- D1: when a literal compositor bind IS a global row's realization -----------------------------------------------
// One rule for mios-gen (render-hyprland suppresses the row's dispatch handle) and the gate (a realized_by row on a
// chord the compositor holds for anything else is a finding). A literal realizes a row only when it runs exactly what
// mios-inputd would run for the row's action; sharing a word with it (`alacritty -e ... --action system` for
// `exec:alacritty`) is another action, and the row would be dead.

/// The command mios-gen binds as a global row's own dispatch handle (`'` shell-quoted).
pub fn dispatch_command(action: &str) -> String {
    format!(
        "/usr/libexec/mios/mios-inputd dispatch '{}'",
        action.replace('\'', "'\\''")
    )
}

fn ssot_at<'a>(v: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(v, |v, k| v.get(k))
}

/// Whether a compositor exec bind running `command` runs `action` itself:
/// - an action with [keybindings.global.action_argv] runs exactly that argv;
/// - `exec:mios-terminal` runs exactly the `desktop_command` of the [[keybindings.actions]] `terminal` row (what
///   mios-inputd resolves it to);
/// - any other `exec:<prog>` runs exactly `prog` (or `/path/prog`) with no arguments.
pub fn command_realizes(ssot: &toml::Value, action: &str, command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    if let Some(argv) = ssot_at(ssot, "keybindings.global.action_argv")
        .and_then(|a| a.get(action))
        .and_then(toml::Value::as_array)
    {
        let argv: Option<Vec<&str>> = argv.iter().map(toml::Value::as_str).collect();
        return argv.is_some_and(|a| !a.is_empty() && a == words);
    }
    let Some(prog) = action
        .strip_prefix("exec:")
        .filter(|p| !p.is_empty() && !p.contains(char::is_whitespace))
    else {
        return false;
    };
    if prog == "mios-terminal" {
        let terminal = ssot_at(ssot, "keybindings.actions")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .find(|a| a.get("id").and_then(toml::Value::as_str) == Some("terminal"))
            .and_then(|a| a.get("desktop_command"))
            .and_then(toml::Value::as_str);
        return terminal.is_some_and(|t| t.split_whitespace().eq(words.iter().copied()));
    }
    matches!(words.as_slice(), [w] if *w == prog || w.rsplit_once('/').is_some_and(|(_, base)| base == prog))
}

/// The command of a literal `hl.dsp.exec_cmd("...")` Lua dispatcher (string escapes undone), else None.
pub fn lua_exec_command(dispatcher: &str) -> Option<String> {
    let body = dispatcher
        .trim_start()
        .strip_prefix("hl.dsp.exec_cmd(")?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                d if d.is_ascii_digit() => {
                    let mut n = d.to_digit(10)?;
                    for _ in 0..2 {
                        n = n * 10 + chars.next()?.to_digit(10)?;
                    }
                    out.push(char::from_u32(n)?);
                }
                o => out.push(o),
            },
            c => out.push(c),
        }
    }
    None
}

/// Whether the literal Lua compositor `dispatcher` (an `hl.dsp.*` expression) runs `action` itself: an exec bind by
/// [`command_realizes`], or the native dispatcher of the hypr: verbs the compositor tables carry.
pub fn lua_dispatcher_realizes(ssot: &toml::Value, action: &str, dispatcher: &str) -> bool {
    if let Some(cmd) = lua_exec_command(dispatcher) {
        return command_realizes(ssot, action, &cmd);
    }
    let d = dispatcher.trim_start();
    match action {
        "hypr:killactive" => d.starts_with("hl.dsp.window.close("),
        "hypr:fullscreen" => {
            d.starts_with("hl.dsp.window.fullscreen(") && d.contains("\"fullscreen\"")
        }
        _ => false,
    }
}

// ---- Device binding columns of a [[keybindings.global.bindings]] row ---------------------------------------------------
// One grammar for the gate, the generators and the editors. A row carries one column per device beside its keyboard
// `chord`: `mouse`, `touch`, `touchpad` (a device chord: modifiers + exactly one device token) and `controller` (a
// Guide or button token). "none" is the only unbind word; "" is never a value. Vectors: chord-vectors.json
// `device_cases`.

/// The only unbind word of every binding column.
pub const UNBOUND: &str = "none";
/// The columns that take a device chord (modifiers + one device token).
pub const CHORD_DEVICES: &[&str] = &["mouse", "touch", "touchpad"];
/// The wheel tokens of the mouse column (the compositor's own spelling; also accepted in a keyboard `chord`).
pub const MOUSE_WHEEL: &[&str] = &["mouse_up", "mouse_down", "mouse_left", "mouse_right"];

const DIRECTIONS: &[&str] = &["up", "down", "left", "right"];

fn fingers(raw: &str, range: std::ops::RangeInclusive<u8>, what: &str) -> Result<(), String> {
    match raw.parse::<u8>() {
        Ok(n) if range.contains(&n) && raw.len() == 1 => Ok(()),
        _ => Err(format!(
            "{what} takes {}..={} fingers, not {raw:?}",
            range.start(),
            range.end()
        )),
    }
}
fn direction(raw: &str) -> Result<(), String> {
    if DIRECTIONS.contains(&raw) {
        Ok(())
    } else {
        Err(format!("unknown direction {raw:?} (up, down, left, right)"))
    }
}

/// Whether `token` (already lowercase) is a mouse token: `mouse:N` (an evdev pointer button, BTN_LEFT 272 ..= BTN_TASK
/// 279) or a wheel token ([`MOUSE_WHEEL`]).
pub fn is_mouse_token(token: &str) -> bool {
    MOUSE_WHEEL.contains(&token)
        || token.strip_prefix("mouse:").is_some_and(|n| {
            n.len() == 3
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u16>().is_ok_and(|n| (272..=279).contains(&n))
        })
}

/// Check one lowercase device token (no modifiers); one touch finger and two touchpad fingers stay the application's:
/// - mouse:    `mouse:N` (272..=279), `mouse_up|down|left|right`
/// - touch:    `touch:swipe:<3-5>:<dir>`, `touch:edge:<edge>:<dir>` (never outward), `touch:tap|hold:<2-5>`
/// - touchpad: `touchpad:swipe:<3-5>:<dir>`, `touchpad:pinch:<2-5>:<in|out>`, `touchpad:hold:<3-5>`
pub fn device_token(device: &str, token: &str) -> Result<(), String> {
    let parts: Vec<&str> = token.split(':').collect();
    match (device, parts.as_slice()) {
        ("mouse", _) if is_mouse_token(token) => Ok(()),
        ("mouse", _) => Err(format!(
            "{token:?} is not a mouse token (mouse:272..=279, {})",
            MOUSE_WHEEL.join(", ")
        )),
        ("touch", ["touch", "swipe", n, d]) => fingers(n, 3..=5, "touch:swipe").and(direction(d)),
        ("touch", ["touch", "edge", edge, d]) => {
            let outward = match *edge {
                "left" => "left",
                "right" => "right",
                "top" => "up",
                "bottom" => "down",
                _ => return Err(format!("unknown edge {edge:?} (left, right, top, bottom)")),
            };
            direction(d)?;
            if *d == outward {
                return Err(format!("touch:edge:{edge}:{d} swipes off the screen"));
            }
            Ok(())
        }
        ("touch", ["touch", "tap", n]) => fingers(n, 2..=5, "touch:tap"),
        ("touch", ["touch", "hold", n]) => fingers(n, 2..=5, "touch:hold"),
        ("touchpad", ["touchpad", "swipe", n, d]) => {
            fingers(n, 3..=5, "touchpad:swipe").and(direction(d))
        }
        ("touchpad", ["touchpad", "pinch", n, d]) => {
            fingers(n, 2..=5, "touchpad:pinch")?;
            if matches!(*d, "in" | "out") {
                Ok(())
            } else {
                Err(format!("touchpad:pinch takes in or out, not {d:?}"))
            }
        }
        ("touchpad", ["touchpad", "hold", n]) => fingers(n, 3..=5, "touchpad:hold"),
        ("touch" | "touchpad", _) => Err(format!("{token:?} is not a {device} gesture token")),
        _ => Err(format!("unknown binding device {device:?}")),
    }
}

/// Normalize the value of a `mouse`, `touch` or `touchpad` column: `Ok(None)` for "none", else the canonical device
/// chord (modifiers in [`normalize_chord`] order, then the one device token). Rejects "", a multi-step chord, a
/// keyboard key, a controller button and a token of another device.
pub fn normalize_device_chord(device: &str, chord: &str) -> Result<Option<String>, String> {
    if !CHORD_DEVICES.contains(&device) {
        return Err(format!("unknown binding device {device:?}"));
    }
    if chord.is_empty() {
        return Err("\"\" is not a value; use \"none\" to unbind".into());
    }
    if chord == UNBOUND {
        return Ok(None);
    }
    let canonical = normalize_chord(chord, "\0")?;
    let token = canonical.rsplit('+').next().unwrap_or("");
    device_token(device, token)?;
    Ok(Some(canonical))
}

/// The modifier part of a canonical single-step chord (`SUPER+CTRL` of `SUPER+CTRL+mouse:274`); "" when it has none.
pub fn chord_modifiers(canonical: &str) -> &str {
    canonical.rsplit_once('+').map_or("", |(mods, _)| mods)
}

/// Normalize one `controller` column token (`Ok(None)` for "none"). The column documents the binding;
/// [keybindings.global.controller] stays the source mios-inputd reads.
/// - `guide:tap|double|hold`: the Guide button alone;
/// - `guide:<key>`: Guide held + a system-layer key ([`system_layer_code`]);
/// - `<BTN>[+<BTN>...][:tap|:hold]`: a button or a button chord.
pub fn normalize_controller_binding(token: &str) -> Result<Option<String>, String> {
    if token.is_empty() {
        return Err("\"\" is not a value; use \"none\" to unbind".into());
    }
    if token == UNBOUND {
        return Ok(None);
    }
    if let Some(rest) = token.strip_prefix("guide:") {
        if matches!(rest, "tap" | "double" | "hold") {
            return Ok(Some(token.to_owned()));
        }
        let code = system_layer_code(rest)?;
        let key = if is_stick_pseudo(code) {
            rest.to_owned()
        } else {
            normalize_step(rest)?
        };
        return Ok(Some(format!("guide:{key}")));
    }
    let (buttons, edge) = match token.rsplit_once(':') {
        Some((b, e @ ("tap" | "hold"))) => (b, Some(e)),
        Some((_, e)) => return Err(format!("unknown controller edge {e:?} (tap, hold)")),
        None => (token, None),
    };
    if buttons.is_empty() || !buttons.split('+').all(|b| b.starts_with("BTN_")) {
        return Err(format!(
            "{token:?} is not a controller token (guide:tap|double|hold, guide:<key>, BTN_*[:tap|:hold])"
        ));
    }
    let chord = normalize_step(buttons)?;
    Ok(Some(match edge {
        Some(e) => format!("{chord}:{e}"),
        None => chord,
    }))
}

#[cfg(test)]
mod device_tests {
    use super::*;
    #[test]
    fn device_chords_normalize_and_foreign_tokens_are_refused() {
        assert_eq!(normalize_device_chord("mouse", "none"), Ok(None));
        assert_eq!(
            normalize_device_chord("mouse", "ctrl + super + mouse:274")
                .unwrap()
                .as_deref(),
            Some("SUPER+CTRL+mouse:274")
        );
        assert_eq!(
            normalize_device_chord("mouse", "SUPER+mouse_up")
                .unwrap()
                .as_deref(),
            Some("SUPER+mouse_up")
        );
        assert_eq!(
            normalize_device_chord("touch", "touch:edge:bottom:up")
                .unwrap()
                .as_deref(),
            Some("touch:edge:bottom:up")
        );
        assert_eq!(
            normalize_device_chord("touchpad", "SUPER+touchpad:swipe:4:down")
                .unwrap()
                .as_deref(),
            Some("SUPER+touchpad:swipe:4:down")
        );
        assert_eq!(chord_modifiers("SUPER+CTRL+mouse:274"), "SUPER+CTRL");
        assert_eq!(chord_modifiers("touch:tap:3"), "");
        for (device, bad) in [
            ("mouse", ""),
            ("mouse", "SUPER+a"),
            ("mouse", "SUPER+mouse:1"),
            ("mouse", "SUPER+mouse:280"),
            ("mouse", "SUPER+mouse:0272"),
            ("mouse", "SUPER+mouse_wheel"),
            ("mouse", "SUPER+mouse:272 SUPER+mouse:273"),
            ("mouse", "touch:tap:3"),
            ("mouse", "BTN_MODE"),
            ("touch", "touch:swipe:2:up"),
            ("touch", "touch:swipe:3:north"),
            ("touch", "touch:edge:bottom:down"),
            ("touch", "touch:edge:middle:up"),
            ("touch", "touch:tap:1"),
            ("touch", "touchpad:swipe:3:up"),
            ("touchpad", "touchpad:swipe:2:up"),
            ("touchpad", "touchpad:pinch:2:up"),
            ("touchpad", "touch:tap:3"),
            ("touchpad", "SUPER"),
            ("keyboard", "SUPER+a"),
        ] {
            assert!(
                normalize_device_chord(device, bad).is_err(),
                "{device} {bad:?} must be rejected"
            );
        }
    }
    #[test]
    fn controller_tokens_normalize_and_unknown_ones_are_refused() {
        assert_eq!(normalize_controller_binding("none"), Ok(None));
        for (raw, want) in [
            ("guide:tap", "guide:tap"),
            ("guide:double", "guide:double"),
            ("guide:hold", "guide:hold"),
            ("guide:BTN_WEST", "guide:BTN_WEST"),
            ("guide:BTN_A", "guide:BTN_SOUTH"),
            ("guide:LS_UP", "guide:LS_UP"),
            ("BTN_SELECT:hold", "BTN_SELECT:hold"),
            ("BTN_THUMBR+BTN_THUMBL", "BTN_THUMBL+BTN_THUMBR"),
            ("BTN_THUMBR+BTN_THUMBL:tap", "BTN_THUMBL+BTN_THUMBR:tap"),
        ] {
            assert_eq!(
                normalize_controller_binding(raw).unwrap().as_deref(),
                Some(want),
                "{raw}"
            );
        }
        for bad in [
            "",
            "guide",
            "guide:",
            "guide:triple",
            "guide:BTN_NOT_REAL",
            "BTN_SELECT:double",
            "LS_UP",
            "SUPER+a",
            "BTN_NOT_REAL",
            "BTN_A+BTN_A",
            "tap",
        ] {
            assert!(
                normalize_controller_binding(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }
    /// The shared device vectors (usr/share/mios/keybinds/chord-vectors.json `device_cases`): every reader of a device
    /// column normalizes through these functions, so the file pins them.
    #[test]
    fn shared_device_vectors_hold() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../usr/share/mios/keybinds/chord-vectors.json");
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = v["device_cases"].as_array().unwrap();
        assert!(cases.len() >= 12);
        for c in cases {
            let (device, input) = (c["device"].as_str().unwrap(), c["input"].as_str().unwrap());
            let got = if device == "controller" {
                normalize_controller_binding(input)
            } else {
                normalize_device_chord(device, input)
            };
            match c.get("expect") {
                Some(e) => assert_eq!(got.unwrap().as_deref(), e.as_str(), "{device} {input:?}"),
                None => assert!(got.is_err(), "{device} {input:?} must be rejected"),
            }
        }
    }
}

#[cfg(test)]
mod realization_tests {
    use super::*;
    fn ssot() -> toml::Value {
        toml::from_str(
            r#"
[keybindings.global.action_argv]
"mios:screenshot-region" = ["/usr/bin/mios-shot", "region"]
[[keybindings.actions]]
id = "terminal"
desktop_command = "alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal"
[[keybindings.actions]]
id = "system"
desktop_command = "alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal --action system"
"#,
        )
        .unwrap()
    }
    fn exec(cmd: &str) -> String {
        format!("hl.dsp.exec_cmd({})", serde_json::to_string(cmd).unwrap())
    }
    #[test]
    fn argv_rows_need_the_exact_argv() {
        let s = ssot();
        assert!(command_realizes(
            &s,
            "mios:screenshot-region",
            "/usr/bin/mios-shot region"
        ));
        assert!(!command_realizes(
            &s,
            "mios:screenshot-region",
            "/usr/bin/mios-shot window"
        ));
        assert!(!command_realizes(
            &s,
            "mios:screenshot-region",
            "/usr/bin/mios-shot region --extra"
        ));
    }
    /// V1: an `exec:<prog>` row is realized only by the program itself (or, for mios-terminal, by the SSOT terminal
    /// action), never by a literal that merely mentions the program among its words. Each negative here was a
    /// silently dead row under the old any-word rule.
    #[test]
    fn exec_rows_are_never_realized_by_an_unrelated_literal() {
        let s = ssot();
        let system = "alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal --action system";
        let drawer = "quickshell ipc --path /usr/share/mios/quickshell/Config.qml --any-display call drawer toggle";
        let terminal = "alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal";
        assert!(!command_realizes(&s, "exec:alacritty", system));
        assert!(!command_realizes(&s, "exec:mios-terminal", system));
        assert!(!command_realizes(
            &s,
            "exec:mios-terminal",
            &format!("{terminal} --action ai")
        ));
        assert!(!command_realizes(&s, "exec:quickshell", drawer));
        assert!(!command_realizes(&s, "exec:env", terminal));
        assert!(!command_realizes(
            &s,
            "exec:mios-terminal",
            "/usr/libexec/mios/mios-terminal"
        ));
        // positive controls: the row's own realization
        assert!(command_realizes(&s, "exec:mios-terminal", terminal));
        assert!(command_realizes(&s, "exec:alacritty", "alacritty"));
        assert!(command_realizes(&s, "exec:alacritty", "/usr/bin/alacritty"));
        assert!(!command_realizes(&s, "exec:", "alacritty"));
    }
    #[test]
    fn lua_dispatchers() {
        let s = ssot();
        assert_eq!(
            lua_exec_command(r#"hl.dsp.exec_cmd("a \"b\" \065"), {repeating=true}"#).as_deref(),
            Some("a \"b\" A")
        );
        assert!(lua_dispatcher_realizes(
            &s,
            "mios:screenshot-region",
            &exec("/usr/bin/mios-shot region")
        ));
        assert!(!lua_dispatcher_realizes(
            &s,
            "exec:alacritty",
            &exec("alacritty -e env -u TMUX /usr/libexec/mios/mios-terminal --action system")
        ));
        assert!(lua_dispatcher_realizes(
            &s,
            "hypr:killactive",
            "hl.dsp.window.close()"
        ));
        assert!(!lua_dispatcher_realizes(
            &s,
            "hypr:killactive",
            "hl.dsp.layout(\"togglesplit\")"
        ));
        assert!(lua_dispatcher_realizes(
            &s,
            "hypr:fullscreen",
            r#"hl.dsp.window.fullscreen({["mode"] = "fullscreen"})"#
        ));
        assert!(!lua_dispatcher_realizes(
            &s,
            "hypr:fullscreen",
            r#"hl.dsp.window.fullscreen({["mode"] = "maximized"})"#
        ));
        assert_eq!(
            dispatch_command("tmux:key it's"),
            "/usr/libexec/mios/mios-inputd dispatch 'tmux:key it'\\''s'"
        );
    }
}
