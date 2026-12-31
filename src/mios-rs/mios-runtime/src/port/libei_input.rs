// AI-hint: Maps 0-1000 or pixel coordinates onto the Wayland monitors, drives wlrctl's virtual pointer and keyboard, and reports each action as JSON.
// AI-related: usr/libexec/mios/ui/libei_input.py, usr/libexec/mios/mios-computer-use
use crate::support::{float_repr, quiet_pipe, run, Json, Outcome};
use std::{io::Write, time::Duration};

pub const TOOLS: &[crate::Tool] = &[("libei_input.py", main)];

const USAGE: &str = "\
usage: libei_input.py [-h] [--click X Y] [--mouse-action MOUSE_ACTION]
                      [--keyboard-action KEYBOARD_ACTION] [--x X] [--y Y]
                      [--display-id DISPLAY_ID] [--type TYPE]
                      [--button BUTTON] [--dry-run]
";
const HELP: &str = "
MiOS Libei & WLR Synthetic Input Injector

options:
  -h, --help            show this help message and exit
  --click X Y           Emit synthetic click at (X, Y)
  --mouse-action MOUSE_ACTION
                        Emit rich mouse action (move, click, right_click,
                        etc.)
  --keyboard-action KEYBOARD_ACTION
                        Emit rich keyboard action (type, press, combo)
  --x X                 Normalized X coordinate [0..1000]
  --y Y                 Normalized Y coordinate [0..1000]
  --display-id DISPLAY_ID
                        Target display index
  --type TYPE           Emit synthetic text typing
  --button BUTTON       Mouse button (BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, left,
                        right)
  --dry-run             Simulate input injection
";
const OPTIONS: [&str; 10] = [
    "--help",
    "--click",
    "--mouse-action",
    "--keyboard-action",
    "--x",
    "--y",
    "--display-id",
    "--type",
    "--button",
    "--dry-run",
];
const POINTER: &str = "wlr-virtual-pointer-unstable-v1";
const KEYBOARD: &str = "wlr-virtual-keyboard-v1";
const SCREEN: (i64, i64) = (1920, 1080);

#[derive(Default)]
struct Args {
    help: bool,
    click: Option<(f64, f64)>,
    mouse: String,
    keyboard: String,
    x: Option<f64>,
    y: Option<f64>,
    display: i64,
    text: Option<String>,
    button: Option<String>,
    dry_run: bool,
}

/// The long option `arg` spells in full or by a unique prefix, or None when it is not an option.
fn option(arg: &str) -> Result<Option<&'static str>, String> {
    let name = arg.split('=').next().unwrap_or_default();
    if arg.starts_with("-h") {
        return Ok(Some("--help"));
    }
    if !name.starts_with("--") {
        return Ok(None);
    }
    if let Some(exact) = OPTIONS.iter().find(|o| **o == name) {
        return Ok(Some(exact));
    }
    let near: Vec<_> = OPTIONS
        .into_iter()
        .filter(|o| o.starts_with(name))
        .collect();
    match near[..] {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => Err(format!(
            "ambiguous option: {arg} could match {}",
            near.join(", ")
        )),
    }
}

/// Whether `arg` can be an option's value: text, a lone dash, a negative number or a dashed phrase.
fn is_value(arg: &str) -> bool {
    let number = |digits: &str| {
        digits.ends_with(|c: char| c.is_ascii_digit())
            && !digits.contains(['e', 'E', '+', '-'])
            && digits.parse::<f64>().is_ok()
    };
    match arg.strip_prefix('-') {
        None | Some("") => true,
        Some(rest) => {
            matches!(option(arg), Ok(None)) && (number(rest) || (arg != "--" && arg.contains(' ')))
        }
    }
}

/// Python's repr() of a string, as argparse quotes a refused value.
fn quoted(value: &str) -> String {
    let mark = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(mark);
    for c in value.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == '\\' || c == mark => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(mark);
    out
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut extra = Vec::new();
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            extra.push(arg);
            extra.extend(rest);
            break;
        }
        let Some(name) = option(arg)? else {
            extra.push(arg);
            continue;
        };
        let inline = arg.split_once('=').map(|pair| pair.1);
        if matches!(name, "--help" | "--dry-run") {
            if let Some(value) = inline {
                let shown = if name == "--help" { "-h/--help" } else { name };
                return Err(format!(
                    "argument {shown}: ignored explicit argument {}",
                    quoted(value)
                ));
            }
            if name == "--help" {
                parsed.help = true;
                return Ok(parsed);
            }
            parsed.dry_run = true;
            continue;
        }
        let float = |value: &str| {
            value
                .trim()
                .parse::<f64>()
                .map_err(|_| format!("argument {name}: invalid float value: {}", quoted(value)))
        };
        if name == "--click" {
            let mut next = || rest.next_if(|a| inline.is_none() && *a != "--");
            let (Some(x), Some(y)) = (next(), next()) else {
                return Err("argument --click: expected 2 arguments".into());
            };
            parsed.click = Some((float(x)?, float(y)?));
            continue;
        }
        let value = inline
            .or_else(|| rest.next_if(|a| is_value(a)))
            .ok_or_else(|| format!("argument {name}: expected one argument"))?;
        match name {
            "--mouse-action" => parsed.mouse = value.into(),
            "--keyboard-action" => parsed.keyboard = value.into(),
            "--x" => parsed.x = Some(float(value)?),
            "--y" => parsed.y = Some(float(value)?),
            "--type" => parsed.text = Some(value.into()),
            "--button" => parsed.button = Some(value.into()),
            _ => {
                parsed.display = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument {name}: invalid int value: {}", quoted(value)))?
            }
        }
    }
    if extra.is_empty() {
        Ok(parsed)
    } else {
        Err(format!("unrecognized arguments: {}", extra.join(" ")))
    }
}

/// HYPR_MONITORS_JSON, else hyprctl's answer, else nothing (the caller then assumes `SCREEN`).
fn monitors() -> Json {
    std::env::var_os("HYPR_MONITORS_JSON")
        .and_then(|text| Json::parse(&text.to_string_lossy()).ok())
        .or_else(|| {
            let limit = Some(Duration::from_secs(3));
            let done = run(&["hyprctl", "monitors", "-j"], None, limit).ok()?;
            let rows = Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok()?;
            (done.code == 0 && matches!(rows, Json::List(_))).then_some(rows)
        })
        .unwrap_or(Json::List(Vec::new()))
}

fn number(value: &Json) -> Option<f64> {
    match value {
        Json::Bool(flag) => Some(f64::from(*flag)),
        Json::Int(whole) => Some(*whole as f64),
        Json::Float(float) => Some(*float),
        _ => None,
    }
}

/// The physical pixel for (x, y) in 0..1000 on the monitor `display`, else the focused, else the first.
fn physical(x: f64, y: f64, display: i64, monitors: &Json) -> Outcome<(i64, i64)> {
    let rows = match monitors {
        Json::List(rows) if rows.iter().all(|row| matches!(row, Json::Dict(_))) => &rows[..],
        Json::Dict(rows) if rows.is_empty() => &[],
        _ => return Err("the monitor list is not a JSON list of objects".into()),
    };
    let focused = |row: &&Json| match row.get("focused") {
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
        Some(value) => number(value).is_some_and(|n| n != 0.0),
        None => false,
    };
    let monitor = rows
        .iter()
        .find(|row| row.get("id").and_then(number) == Some(display as f64))
        .or_else(|| rows.iter().find(focused))
        .or(rows.first());
    let field = |key: &str, default: f64| {
        match monitor.and_then(|row| row.get(key)) {
            None => Some(default),
            Some(Json::Str(text)) => text.trim().parse().ok(),
            Some(value) => number(value),
        }
        .ok_or_else(|| format!("monitor {key} is not a number"))
    };
    let scale = match field("scale", 1.0)? {
        0.0 => 1.0,
        scale => scale,
    };
    let pixel = |at: f64, origin: f64, size: f64| {
        let pixel = (origin + at / 1000.0 * (size / scale)).round_ties_even();
        if pixel.is_finite() {
            Ok(pixel as i64)
        } else {
            Err("the coordinates do not give a finite pixel")
        }
    };
    let (width, height) = (
        field("width", SCREEN.0 as f64)?,
        field("height", SCREEN.1 as f64)?,
    );
    Ok((
        pixel(x, field("x", 0.0)?, width)?,
        pixel(y, field("y", 0.0)?, height)?,
    ))
}

/// Best effort: a missing, failing or hung wlrctl changes nothing in the report.
fn wlrctl(live: bool, args: &[&str]) {
    if live {
        let argv = [&["wlrctl"], args].concat();
        let _ = run(&argv, None, Some(Duration::from_secs(2)));
    }
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

/// How often wlrctl moves the pointer for `action`, and the button it clicks after each move.
fn strokes<'a>(action: &str, button: &'a str) -> (usize, Option<&'a str>) {
    let named = match button {
        "right" | "middle" => button,
        _ => "left",
    };
    match action {
        "move" | "hover" => (1, None),
        "click" | "press_and_release" => (1, Some(named)),
        "double_click" => (2, Some(named)),
        "triple_click" => (3, Some(named)),
        "right_click" => (1, Some("right")),
        "middle_click" => (1, Some("middle")),
        _ => (0, None),
    }
}

fn mouse(args: &Args, button: &str, live: bool) -> Outcome<Json> {
    let (px, py) = match (args.x, args.y) {
        (Some(x), Some(y)) => {
            // NaN passes this check and is refused as a non-finite pixel.
            if x < 0.0 || x > 1000.0 || y < 0.0 || y > 1000.0 {
                // json.dumps spells these NaN and Infinity; repr() spells them nan and inf.
                let shown = |at: f64| match at.is_finite() {
                    true => float_repr(at),
                    false => at.to_string().to_lowercase(),
                };
                return Err(format!(
                    "Coordinates out of bounds: ({}, {}). Expected range [0, 1000].",
                    shown(x),
                    shown(y)
                )
                .into());
            }
            physical(x, y, args.display, &monitors())?
        }
        _ => (0, 0),
    };
    let (moves, click) = strokes(&args.mouse, button);
    for _ in 0..moves {
        wlrctl(live, &["pointer", "move", &px.to_string(), &py.to_string()]);
        if let Some(button) = click {
            wlrctl(live, &["pointer", "click", button]);
        }
    }
    let given = |at: Option<f64>| at.map_or(Json::Null, Json::Float);
    Ok(dict(vec![
        ("status", text("ok")),
        ("action", text(&args.mouse)),
        ("normalized_x", given(args.x)),
        ("normalized_y", given(args.y)),
        ("physical_x", Json::Int(px)),
        ("physical_y", Json::Int(py)),
        ("button", text(button)),
        ("protocol", text(POINTER)),
    ]))
}

fn keyboard(args: &Args, live: bool) -> Json {
    if let ("type", Some(typed)) = (args.keyboard.as_str(), args.text.as_deref()) {
        wlrctl(live && !typed.is_empty(), &["keyboard", "type", typed]);
    }
    dict(vec![
        ("status", text("ok")),
        ("action", text(&args.keyboard)),
        ("text", args.text.as_deref().map_or(Json::Null, text)),
        ("key", Json::Null),
        ("combo", Json::Null),
        ("keys", Json::Null),
        ("protocol", text(KEYBOARD)),
    ])
}

/// Fractions of `SCREEN` when both are within 0..1, else pixels clamped to it. Reports only.
fn click(x: f64, y: f64, button: &str, dry_run: bool) -> Json {
    let fraction = (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
    let pixel = |at: f64, size: i64| {
        let pixel = if fraction {
            at * size as f64
        } else {
            at.min((size - 1) as f64).max(0.0)
        };
        Json::Int(pixel as i64)
    };
    let mut rows = vec![
        ("status", text(if dry_run { "dry_run" } else { "success" })),
        ("action", text("click")),
        ("button", text(button)),
        (
            "coordinates",
            dict(vec![("x", pixel(x, SCREEN.0)), ("y", pixel(y, SCREEN.1))]),
        ),
    ];
    if dry_run {
        let size = vec![
            ("width", Json::Int(SCREEN.0)),
            ("height", Json::Int(SCREEN.1)),
        ];
        rows.push(("display", dict(size)));
        rows.push(("ripple_animated", Json::Bool(true)));
    }
    dict(rows)
}

fn typed(value: &str, dry_run: bool) -> Json {
    let length = Json::Int(value.chars().count() as i64);
    let mut rows = vec![
        ("status", text(if dry_run { "dry_run" } else { "success" })),
        ("action", text("type")),
        ("text_length", length.clone()),
    ];
    if dry_run {
        rows.push(("keystrokes_count", length));
    }
    dict(rows)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args = match parse(args) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{USAGE}libei_input.py: error: {error}");
            return 2;
        }
    };
    let live = !args.dry_run && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty());
    let button = args.button.as_deref().unwrap_or("BTN_LEFT");
    let report = match (&args.click, args.text.as_deref()) {
        _ if args.help => None,
        _ if !args.mouse.is_empty() => match mouse(&args, button, live) {
            Ok(report) => Some(report),
            Err(error) => {
                eprintln!("libei_input.py: {error}");
                return 1;
            }
        },
        _ if !args.keyboard.is_empty() => Some(keyboard(&args, live)),
        (Some((x, y)), _) => Some(click(*x, *y, button, args.dry_run)),
        (None, Some(value)) if !value.is_empty() => Some(typed(value, args.dry_run)),
        _ => None,
    };
    let shown = match report {
        Some(report) => report.pretty(2, false, true) + "\n",
        None => format!("{USAGE}{HELP}"),
    };
    if let Err(error) = std::io::stdout().write_all(shown.as_bytes()) {
        eprintln!("libei_input.py: cannot write the report: {error}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_become_pixels_strokes_and_reports() {
        let args = |line: &[&str]| parse(&line.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["--click", "-1e3", "5"]).unwrap().click,
            Some((-1e3, 5.0))
        );
        assert_eq!(
            args(&["--t", "-x y"]).unwrap().text.as_deref(),
            Some("-x y")
        );
        for (line, error) in [
            (
                &["--d"][..],
                "ambiguous option: --d could match --display-id, --dry-run",
            ),
            (
                &["--=1"],
                "ambiguous option: --=1 could match --help, --click, --mouse-action, --keyboard-action, --x, --y, --display-id, --type, --button, --dry-run",
            ),
            (&["--type", "-x"], "argument --type: expected one argument"),
            (&["--x", "-1e3"], "argument --x: expected one argument"),
            (
                &["--click", "1", "--help"],
                "argument --click: invalid float value: '--help'",
            ),
            (
                &["--click=1", "2"],
                "argument --click: expected 2 arguments",
            ),
            (
                &["--x", "it's\n\\"],
                r#"argument --x: invalid float value: "it's\n\\""#,
            ),
            (&["--click", "1", "2", "3"], "unrecognized arguments: 3"),
            (
                &["--display-id", "1.5"],
                "argument --display-id: invalid int value: '1.5'",
            ),
        ] {
            assert_eq!(args(line).err().as_deref(), Some(error), "{line:?}");
        }

        let two = r#"[{"id":0,"width":2560,"height":1440,"x":0,"y":0,"scale":1.25},
            {"id":1,"width":1920,"height":1080,"x":2048,"y":-100,"scale":0,"focused":true}]"#;
        let right = r#"[{"id":1,"width":2560,"height":1440,"x":1920,"y":0,"scale":1.25}]"#;
        let truthy = r#"[{"x":1},{"x":7,"focused":{"a":1}}]"#;
        // Halves round to even.
        let tiny = r#"[{"id":0,"width":1,"height":"3"}]"#;
        for (monitors, x, y, display, want) in [
            (two, 500.0, 500.0, 0, Some((1024, 576))),
            (two, 333.3, 1.0, 1, Some((2688, -99))),
            (two, 1000.0, 1000.0, 0, Some((2048, 1152))),
            (two, 10.0, 10.0, 9, Some((2067, -89))),
            (right, 500.0, 500.0, 1, Some((2944, 576))),
            ("[]", 500.0, 500.0, 0, Some((960, 540))),
            ("[]", 0.0, 0.0, 0, Some((0, 0))),
            ("[]", 1000.0, 1000.0, 0, Some((1920, 1080))),
            ("[]", 1000.0, 0.5, 0, Some((1920, 1))),
            (truthy, 0.0, 0.0, 0, Some((7, 0))),
            (tiny, 500.0, 500.0, 0, Some((0, 2))),
            ("5", 500.0, 500.0, 0, None),
            ("null", 500.0, 500.0, 0, None),
            ("[5]", 500.0, 500.0, 0, None),
            (r#"{"a":1}"#, 500.0, 500.0, 0, None),
            (r#"[{"id":0,"scale":null}]"#, 500.0, 500.0, 0, None),
            (r#"[{"id":0,"height":"abc"}]"#, 500.0, 500.0, 0, None),
            ("[]", f64::NAN, 1.0, 0, None),
        ] {
            let got = physical(x, y, display, &Json::parse(monitors).unwrap());
            assert_eq!(got.ok(), want, "({x}, {y}) on {display} of {monitors}");
        }

        for (action, button, want) in [
            ("move", "right", (1, None)),
            ("click", "right", (1, Some("right"))),
            ("click", "BTN_RIGHT", (1, Some("left"))),
            ("double_click", "middle", (2, Some("middle"))),
            ("triple_click", "left", (3, Some("left"))),
            ("right_click", "left", (1, Some("right"))),
            ("middle_click", "left", (1, Some("middle"))),
            ("scroll", "left", (0, None)),
        ] {
            assert_eq!(strokes(action, button), want, "{action} {button}");
        }

        let moused = |line: &[&str]| mouse(&args(line).unwrap(), "BTN_LEFT", false);
        for (report, want) in [
            (
                Ok(click(-5.0, f64::NAN, "BTN_RIGHT", false)),
                r#"{"status": "success", "action": "click", "button": "BTN_RIGHT", "coordinates": {"x": 0, "y": 1079}}"#,
            ),
            (
                Ok(click(500.0, 300.0, "BTN_LEFT", false)),
                r#"{"status": "success", "action": "click", "button": "BTN_LEFT", "coordinates": {"x": 500, "y": 300}}"#,
            ),
            (
                Ok(click(2500.0, -100.0, "BTN_LEFT", false)),
                r#"{"status": "success", "action": "click", "button": "BTN_LEFT", "coordinates": {"x": 1919, "y": 0}}"#,
            ),
            (
                Ok(click(0.25, 0.75, "BTN_RIGHT", true)),
                r#"{"status": "dry_run", "action": "click", "button": "BTN_RIGHT", "coordinates": {"x": 480, "y": 810}, "display": {"width": 1920, "height": 1080}, "ripple_animated": true}"#,
            ),
            (
                Ok(click(0.5, 0.5, "BTN_LEFT", true)),
                r#"{"status": "dry_run", "action": "click", "button": "BTN_LEFT", "coordinates": {"x": 960, "y": 540}, "display": {"width": 1920, "height": 1080}, "ripple_animated": true}"#,
            ),
            (
                Ok(typed("h\u{e9}y", true)),
                r#"{"status": "dry_run", "action": "type", "text_length": 3, "keystrokes_count": 3}"#,
            ),
            (
                moused(&["--mouse", "bogus", "--x", "1"]),
                r#"{"status": "ok", "action": "bogus", "normalized_x": 1.0, "normalized_y": null, "physical_x": 0, "physical_y": 0, "button": "BTN_LEFT", "protocol": "wlr-virtual-pointer-unstable-v1"}"#,
            ),
            (
                moused(&["--mouse-action", "click", "--x", "1001", "--y", "5"]),
                "Coordinates out of bounds: (1001.0, 5.0). Expected range [0, 1000].",
            ),
            (
                moused(&["--mouse-action", "click", "--x", "1e16", "--y", "NaN"]),
                "Coordinates out of bounds: (1e+16, nan). Expected range [0, 1000].",
            ),
        ] {
            // A report starts with a brace and no error does.
            let got = report.map_or_else(|e| e.to_string(), |r| r.dumps(false, true));
            assert_eq!(got, want);
        }
        for (x, y) in [
            (-100, 1500),
            (1001, 500),
            (500, -1),
            (-50, -50),
            (1500, 2000),
        ] {
            let (at_x, at_y) = (format!("--x={x}"), format!("--y={y}"));
            let refused = moused(&["--mouse-action", "click", &at_x, &at_y]).unwrap_err();
            let want =
                format!("Coordinates out of bounds: ({x}.0, {y}.0). Expected range [0, 1000].");
            assert_eq!(refused.to_string(), want);
        }
    }
}
