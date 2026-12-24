// AI-hint: Drives the Windows desktop (windows, mouse, keyboard, UI elements, screenshots) through the verified OS-control executor.
// AI-related: usr/libexec/mios/mios-pc-control, usr/libexec/mios/mios-window, usr/libexec/mios/mios-windows, usr/share/mios/windows/mios-pc-control.ps1
use crate::{
    shared::mios_oscontrol_client::{executor_endpoint, request_json, Failure},
    support::{float_repr, Json},
};
use base64::{
    alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
    Engine,
};
use std::{
    io::Write,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

const USAGE: &str = r#"usage: mios-pc-control <subcommand> [args...]

  screenshot <out-path>
  click <x> <y> [button]
  double-click <x> <y>
  mouse-move <x> <y>
  type "<text>"
  key <name>
  key-combo "Ctrl+C" | ...
  window-list
  window-focus <hwnd-or-pid>
  window-move <hwnd> <x> <y>
  window-resize <hwnd> <w> <h>
  ui-find <name>
  ui-click <name>
  ui-list
  ui-tree
  ui-set-value <name> <text>
  help"#;
const PS1_HELPER: &str = "/usr/share/mios/windows/mios-pc-control.ps1";

/// Python's b64decode(validate=True): stray low bits in the last symbol are not refused.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

/// Exit code and what stderr says.
type Refusal = (i32, String);

/// One executor call: its path, its body (a GET without one, else a POST) and its limit in seconds.
type Call = (String, Option<Json>, u64);

/// Python's int(text). A number beyond 64 bits is clamped, which no window or screen answers to.
fn int(text: &str) -> Result<i64, Refusal> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !digits.split('_').all(numeric) {
        return Err((1, format!("not an integer: {text:?}")));
    }
    let limit = if text.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    Ok(text.replace('_', "").parse().unwrap_or(limit))
}

/// The executor call `sub` stands for, or None when only the PowerShell helper may know it.
fn plan(sub: &str, args: &[String]) -> Result<Option<Call>, Refusal> {
    let need = |count: usize, what: &str| {
        if args.len() < count {
            return Err((64, format!("{sub} needs {what}")));
        }
        Ok(())
    };
    let get = |path: &str, seconds| (path.to_owned(), None, seconds);
    let post = |path: &str, rows: Vec<(&str, Json)>, seconds| {
        let rows = rows.into_iter().map(|(key, value)| (key.into(), value));
        (path.to_owned(), Some(Json::Dict(rows.collect())), seconds)
    };
    let number = |index: usize| {
        args.get(index)
            .map_or(Ok(0), |text| int(text))
            .map(Json::Int)
    };
    let word = |index: usize, default: &str| {
        Json::Str(args.get(index).map_or(default, String::as_str).to_owned())
    };
    Ok(Some(match sub {
        "launch" => {
            need(1, "<app-name>")?;
            post("launch", vec![("app", Json::Str(args.join(" ")))], 30)
        }
        "window-list" => get("windows", 15),
        "window-close" | "window-focus" | "window-center" => {
            need(1, "an hwnd")?;
            let mut rows = vec![("hwnd", number(0)?)];
            if sub == "window-close" && args[1..].iter().any(|arg| arg == "--force") {
                rows.push(("force", Json::Bool(true)));
            }
            post(&sub.replace('-', "/"), rows, 15)
        }
        "window-move" => {
            need(3, "<hwnd> <x> <y>")?;
            let rows = vec![("hwnd", number(0)?), ("x", number(1)?), ("y", number(2)?)];
            post("window/move", rows, 15)
        }
        "window-resize" => {
            need(3, "<hwnd> <w> <h>")?;
            let (width, height) = (number(1)?, number(2)?);
            let rows = vec![("hwnd", number(0)?), ("width", width), ("height", height)];
            post("window/resize", rows, 15)
        }
        "ui-list" => get("ui/list", 25),
        "ui-tree" => get("ui/tree", 60),
        "ui-set-value" => {
            need(2, "<name> <text>")?;
            let text = Json::Str(args[1..].join(" "));
            post(
                "ui/set-value",
                vec![("name", word(0, "")), ("text", text)],
                25,
            )
        }
        "ui-find" | "ui-click" => {
            need(1, "<name>")?;
            let rows = vec![("name", Json::Str(args.join(" ")))];
            post(&sub.replace('-', "/"), rows, 25)
        }
        "screen-layout" => get(sub, 15),
        "screenshot" => {
            need(1, "<out-path>")?;
            get(sub, 30)
        }
        "mouse-move" | "click" | "double-click" => {
            let mut rows = vec![("x", number(0)?), ("y", number(1)?)];
            if sub == "click" {
                rows.push(("button", word(2, "left")));
            }
            post(&format!("input/{sub}"), rows, 15)
        }
        "type" => {
            let (mut words, mut hwnd) = (Vec::new(), None);
            let mut rest = args.iter().map(String::as_str).peekable();
            while let Some(arg) = rest.next() {
                let flag = ["--handle", "--hwnd", "--window-handle"].contains(&arg);
                match rest.next_if(|_| flag) {
                    Some(value) => hwnd = int(value).ok().or(hwnd),
                    None => words.push(arg),
                }
            }
            let mut rows = vec![("text", Json::Str(words.join(" ")))];
            rows.extend(hwnd.map(|hwnd| ("hwnd", Json::Int(hwnd))));
            post("input/type", rows, 15)
        }
        "key" => post("input/key", vec![("name", word(0, ""))], 15),
        "key-combo" => {
            let rows = vec![("combo", Json::Str(args.join(" ")))];
            post("input/key-combo", rows, 15)
        }
        _ => return Ok(None),
    }))
}

/// One field as Python's str() shows it.
fn shown(value: Option<&Json>, absent: &str) -> String {
    match value {
        None => absent.to_owned(),
        Some(Json::Null) => "None".into(),
        Some(Json::Bool(value)) => if *value { "True" } else { "False" }.into(),
        Some(Json::Float(value)) if value.is_nan() => "nan".into(),
        Some(Json::Float(value)) => float_repr(*value),
        Some(Json::Str(text)) => text.clone(),
        Some(value) => value.dumps(false, false),
    }
}

/// The window table; the raw reply follows whatever part of it could be read.
fn window_table(reply: &Json) -> String {
    let mut lines = vec!["hwnd pid x y w h title".to_owned()];
    let windows = match reply.get("windows") {
        None => &[],
        Some(Json::List(windows)) => windows.as_slice(),
        // An empty object or string holds no window either.
        Some(Json::Dict(rows)) if rows.is_empty() => &[],
        Some(Json::Str(text)) if text.is_empty() => &[],
        Some(_) => std::slice::from_ref(&Json::Null),
    };
    for window in windows {
        if !matches!(window, Json::Dict(_)) {
            lines.push(reply.dumps(false, true));
            break;
        }
        let mut cells = ["hwnd", "pid", "x", "y", "w", "h"]
            .map(|key| shown(window.get(key), "0"))
            .to_vec();
        cells.push(shown(window.get("title"), ""));
        lines.push(cells.join(" "));
    }
    lines.join("\n")
}

fn save_screenshot(reply: &Json, path: &str) -> Result<String, Refusal> {
    let encoded = reply.get("image_b64").and_then(Json::as_str);
    let Some(encoded) = encoded.filter(|text| !text.is_empty()) else {
        return Err((1, "executor returned no image".into()));
    };
    let failed = |error: String| (1, format!("failed to parse screenshot: {error}"));
    let image = BASE64
        .decode(encoded)
        .map_err(|error| failed(error.to_string()))?;
    std::fs::write(path, image).map_err(|error| failed(format!("{path}: {error}")))?;
    let (width, height) = (reply.get("width"), reply.get("height"));
    Ok(format!(
        "[mios-pc-control] screenshot saved to {path} ({}x{})",
        shown(width, "None"),
        shown(height, "None")
    ))
}

fn powershell(helper: &str, sub: &str, json: bool, args: &[String]) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let args: Vec<String> = args.iter().map(|arg| quote(arg)).collect();
    let flag = if json { "-Json" } else { "" };
    let (helper, sub) = (quote(helper), quote(sub));
    let command = format!("& {helper} -Action {sub} {flag} {}", args.join(" "));
    command.trim().to_owned()
}

/// Become the Windows helper; returns only when that fails.
fn hand_over(sub: &str, json: bool, args: &[String]) -> Refusal {
    let found = Command::new("wslpath")
        .args(["-w", PS1_HELPER])
        .stderr(Stdio::null())
        .stdin(Stdio::inherit())
        .output();
    let path = found
        .ok()
        .filter(|done| done.status.success())
        .and_then(|done| String::from_utf8(done.stdout).ok());
    let Some(path) = path else {
        return (1, format!("wslpath failed for {PS1_HELPER}"));
    };
    let command = powershell(path.trim(), sub, json, args);
    let error = Command::new("mios-windows").args(["ps", &command]).exec();
    (1, format!("mios-windows: {error}"))
}

fn perform(
    sub: &str,
    args: &[String],
    endpoint: Result<String, Failure>,
    request: impl Fn(&str, &str, Option<&Json>, Duration, Option<&str>) -> Result<Json, Failure>,
) -> Result<String, Refusal> {
    let json = args.first().is_some_and(|arg| arg == "--json");
    let args = &args[usize::from(json)..];
    let endpoint = endpoint.map_err(|_| (2, "invalid executor configuration".to_owned()))?;
    let planned = plan(sub, args);
    if planned == Ok(None) {
        return Err(hand_over(sub, json, args));
    }
    let ask = |path: &str, body: Option<&Json>, seconds, required: Option<&str>| {
        let method = if body.is_some() { "POST" } else { "GET" };
        let limit = Duration::from_secs(seconds);
        // The kind alone: the message can hold a path or a remote value.
        request(&format!("{endpoint}/{path}"), method, body, limit, required)
            .map_err(|error| (1, format!("executor request failed ({})", error.kind)))
    };
    act(sub, json, args, planned, ask)
}

/// Check the executor, make the planned call through `ask` and say what came back.
fn act(
    sub: &str,
    json: bool,
    args: &[String],
    planned: Result<Option<Call>, Refusal>,
    ask: impl Fn(&str, Option<&Json>, u64, Option<&str>) -> Result<Json, Refusal>,
) -> Result<String, Refusal> {
    // An executor that is down is reported before bad arguments are.
    ask("health", None, 3, Some("ok"))?;
    let Some((path, body, seconds)) = planned? else {
        return Ok(String::new());
    };
    let required = match body {
        None => Some("ok"),
        Some(_) => (sub == "launch").then_some("launched"),
    };
    let reply = ask(&path, body.as_ref(), seconds, required)?;
    match sub {
        "window-list" if !json => Ok(window_table(&reply)),
        "screenshot" => save_screenshot(&reply, &args[0]),
        _ => Ok(reply.dumps(false, true)),
    }
}

fn main(args: &[String]) -> i32 {
    let done = match args.split_first() {
        None => Ok(USAGE.to_owned()),
        Some((sub, _)) if ["-h", "--help", "help"].contains(&sub.as_str()) => Ok(USAGE.to_owned()),
        Some((sub, rest)) => perform(sub, rest, executor_endpoint(), request_json),
    };
    match done {
        Ok(text) => i32::from(writeln!(std::io::stdout(), "{text}").is_err()),
        Err((code, why)) => {
            let _ = writeln!(std::io::stderr(), "mios-pc-control: {why}");
            code
        }
    }
}

pub const TOOLS: &[crate::Tool] = &[("mios-pc-control", main)];

#[cfg(test)]
mod tests {
    use super::*;

    /// A subcommand and its arguments, separated by `|`.
    fn split(line: &str) -> (&str, Vec<String>) {
        let mut words = line.split('|');
        (words.next().unwrap(), words.map(String::from).collect())
    }

    #[test]
    fn a_command_line_becomes_one_call_after_the_health_check() {
        // The path and body as Python sends them, or the exit code of a refusal.
        for (line, want) in [
            ("launch|my|app", Ok(r#"launch {"app": "my app"}"#)),
            ("window-list", Ok("windows")),
            ("window-focus| 1_000 ", Ok(r#"window/focus {"hwnd": 1000}"#)),
            (
                "window-close|5|--force",
                Ok(r#"window/close {"hwnd": 5, "force": true}"#),
            ),
            ("window-close|5", Ok(r#"window/close {"hwnd": 5}"#)),
            (
                "window-center|+7|--force",
                Ok(r#"window/center {"hwnd": 7}"#),
            ),
            (
                "window-move|1|-2|3",
                Ok(r#"window/move {"hwnd": 1, "x": -2, "y": 3}"#),
            ),
            (
                "window-resize|1|2|3",
                Ok(r#"window/resize {"hwnd": 1, "width": 2, "height": 3}"#),
            ),
            (
                "ui-set-value|n|é b|c",
                Ok(r#"ui/set-value {"name": "n", "text": "\u00e9 b c"}"#),
            ),
            ("mouse-move|3", Ok(r#"input/mouse-move {"x": 3, "y": 0}"#)),
            (
                "click",
                Ok(r#"input/click {"x": 0, "y": 0, "button": "left"}"#),
            ),
            (
                "type|a|--handle|12|b|--hwnd|zz",
                Ok(r#"input/type {"text": "a b", "hwnd": 12}"#),
            ),
            (
                "type|a|--handle",
                Ok(r#"input/type {"text": "a --handle"}"#),
            ),
            (
                "key-combo|Ctrl+C",
                Ok(r#"input/key-combo {"combo": "Ctrl+C"}"#),
            ),
            ("launch", Err(64)),
            ("window-focus", Err(64)),
            ("window-move|1|2", Err(64)),
            ("ui-set-value|n", Err(64)),
            ("window-close|--force", Err(1)),
            ("window-focus|0x1", Err(1)),
            ("click|1__0", Err(1)),
            ("mouse-move|", Err(1)),
        ] {
            let (sub, args) = split(line);
            let got = plan(sub, &args).map(|call| {
                let (path, body, _) = call.unwrap();
                body.map_or(path.clone(), |body| {
                    format!("{path} {}", body.dumps(false, true))
                })
            });
            let got = got.as_deref().map_err(|refusal| refusal.0);
            assert_eq!(got, want, "{line}");
        }
        assert_eq!(plan("bogus", &[]), Ok(None));

        // The verdict each call asks for; an executor that is down is reported before bad arguments.
        let run = |line: &str, healthy: bool| {
            let (sub, args) = split(line);
            let asked = std::cell::RefCell::new(Vec::new());
            let ask = |path: &str, _: Option<&Json>, _: u64, required: Option<&str>| {
                let required = required.unwrap_or("-");
                asked.borrow_mut().push(format!("{path} {required}"));
                if healthy {
                    Ok(Json::parse(r#"{"ok":true}"#).unwrap())
                } else {
                    Err((1, "down".to_owned()))
                }
            };
            let done = act(sub, false, &args, plan(sub, &args), ask);
            (
                done.map_err(|refusal| refusal.0),
                asked.into_inner().join(", "),
            )
        };
        let ok = || Ok(r#"{"ok": true}"#.to_owned());
        for (line, done, asked) in [
            ("key|a", ok(), "health ok, input/key -"),
            ("launch|a", ok(), "health ok, launch launched"),
            ("ui-list", ok(), "health ok, ui/list ok"),
            ("launch", Err(64), "health ok"),
            ("click|x", Err(1), "health ok"),
        ] {
            assert_eq!(run(line, true), (done, asked.into()), "{line}");
            assert_eq!(run(line, false), (Err(1), "health ok".into()), "{line}");
        }

        for (sub, json, args, command) in [
            (
                "bogus",
                false,
                "it's|b",
                r"& 'W:\x' -Action 'bogus'  'it''s' 'b'",
            ),
            ("a'b", true, "", r"& 'W:\x' -Action 'a''b' -Json"),
        ] {
            let args: Vec<_> = args.split_terminator('|').map(String::from).collect();
            assert_eq!(powershell(r"W:\x", sub, json, &args), command);
        }
    }

    #[test]
    fn replies_become_a_window_table_or_an_image_file() {
        // The rows, and whether the raw reply follows them.
        for (windows, rows, raw) in [
            (
                r#"[{"hwnd":5,"pid":7,"x":-1,"y":2.0,"w":1e20,"h":null,"title":"é A"},{"hwnd":1},3]"#,
                "\n5 7 -1 2.0 1e+20 None é A\n1 0 0 0 0 0 ",
                true,
            ),
            ("{}", "", false),
            (r#""""#, "", false),
            ("[]", "", false),
            ("null", "", true),
            ("5", "", true),
        ] {
            let reply = Json::parse(&format!(r#"{{"ok":true,"windows":{windows}}}"#)).unwrap();
            let mut table = format!("hwnd pid x y w h title{rows}");
            if raw {
                table.push('\n');
                table.push_str(&reply.dumps(false, true));
            }
            assert_eq!(window_table(&reply), table, "{windows}");
        }

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("x.png").display().to_string();
        for (reply, size, file) in [
            (r#"{"ok":true}"#, Err(1), None),
            (r#"{"image_b64":"a b="}"#, Err(1), None),
            (
                r#"{"image_b64":"iVBORw==","width":3}"#,
                Ok("3xNone"),
                Some(&b"\x89PNG"[..]),
            ),
            (r#"{"image_b64":"aGl="}"#, Ok("NonexNone"), Some(&b"hi"[..])),
        ] {
            let saved = save_screenshot(&Json::parse(reply).unwrap(), &path);
            let want =
                size.map(|size| format!("[mios-pc-control] screenshot saved to {path} ({size})"));
            assert_eq!(saved.map_err(|refusal| refusal.0), want, "{reply}");
            assert_eq!(std::fs::read(&path).ok().as_deref(), file, "{reply}");
        }
    }

    #[test]
    fn from_test_mios_oscontrol() {
        use crate::shared::mios_oscontrol_client::require_verdict;
        let run = |line: &[&str], body: &str| {
            let args: Vec<String> = line[1..].iter().map(|arg| arg.to_string()).collect();
            let done = perform(
                line[0],
                &args,
                Ok("http://a".into()),
                |url, _, _, _, required| {
                    let reply = [body, r#"{"ok":true}"#][usize::from(url == "http://a/health")];
                    require_verdict(Json::parse(reply).unwrap(), required)
                },
            );
            done.map_or_else(|refusal| refusal.0, |_| 0)
        };
        let unproven = &[r#"{"ok":false}"#, r#"{"status":"ok"}"#][..];
        let no_launch = &[
            r#"{"received":true}"#,
            r#"{"fired":true,"launched":false}"#,
            r#"{"ok":true}"#,
            r#"{"launched":"false"}"#,
        ][..];
        for (line, good, bad) in [
            (
                &["window-list", "--json"][..],
                r#"{"ok":true,"windows":[]}"#,
                unproven,
            ),
            (&["ui-list"], r#"{"ok":true,"elements":[]}"#, unproven),
            (&["ui-tree"], r#"{"ok":true,"tree":{}}"#, unproven),
            (&["screen-layout"], r#"{"ok":true,"screens":[]}"#, unproven),
            (&["mouse-move", "1", "2"], r#"{"ok":true}"#, unproven),
            (
                &["launch", "a"],
                r#"{"launched":true,"fired":true}"#,
                no_launch,
            ),
        ] {
            assert_eq!(run(line, good), 0, "{line:?}");
            for body in bad {
                assert_eq!(run(line, body), 1, "{line:?} {body}");
            }
        }
    }
}
