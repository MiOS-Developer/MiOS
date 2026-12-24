// AI-hint: What the computer-use modules share: settings with MIOS_CU_* overrides, session detection, the remote executor route, screen geometry and handing work to the Windows control tool.
// AI-related: usr/libexec/mios/mios-computer-use, usr/share/mios/mios.toml
use crate::support::{http, run, Json, Outcome};
use base64::Engine;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[];

pub const PROG: &str = "mios-computer-use";
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
pub const INPUT_ACTIONS: &[&str] = &[
    "click",
    "double-click",
    "mouse-move",
    "type",
    "key",
    "key-combo",
];
/// The window actions that change something; `window-list` is the read-only one.
pub const WINDOW_CHANGES: &[&str] = &["window-focus", "window-move", "window-resize"];

/// Report a failure on stderr; the exit status.
pub fn die(message: &str) -> i32 {
    let row = [("error", message), ("prog", PROG)];
    eprintln!("{}", object(&row).dumps(false, true));
    1
}

fn object(rows: &[(&str, &str)]) -> Json {
    Json::Dict(
        rows.iter()
            .map(|(key, value)| (key.to_string(), Json::Str(value.to_string())))
            .collect(),
    )
}

/// A set, non-empty environment variable.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

pub fn which(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| {
            path.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

fn merge(layers: &[PathBuf]) -> toml::Value {
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in layers {
        // One unreadable layer must not take the desktop tools down, and a bad colour or port in a
        // layer must not lose its executor endpoint: that would send input to the wrong desktop.
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(table) = text.trim_start_matches('\u{feff}').parse::<toml::Table>() {
            let mut layer = toml::Value::Table(table);
            mios_resolver::merge::normalize_mons_layer(&mut layer);
            mios_resolver::merge::deep_merge(&mut merged, layer);
        }
    }
    mios_resolver::ports::derive_ports(&mut merged);
    merged
}

/// The layered mios.toml, with the file MIOS_TOML names on top of every tier.
pub fn config() -> &'static toml::Value {
    static MERGED: OnceLock<toml::Value> = OnceLock::new();
    MERGED.get_or_init(|| {
        let mut layers = mios_resolver::layers::resolve_layer_paths(None);
        layers.extend(env("MIOS_TOML").map(PathBuf::from));
        merge(&layers)
    })
}

/// `[section].key`; an empty string counts as not set.
pub fn cfg(section: &str, key: &str) -> Option<&'static toml::Value> {
    let value = config().get(section)?.get(key)?;
    (value.as_str() != Some("")).then_some(value)
}

/// `[computer_use].key` as text; MIOS_CU_<KEY> wins.
pub fn cu(key: &str) -> Option<String> {
    env(&format!("MIOS_CU_{}", key.to_uppercase())).or_else(|| cfg("computer_use", key).map(plain))
}

fn plain(value: &toml::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

pub fn restore_token_path() -> PathBuf {
    if let Some(path) = cu("restore_token_path") {
        return path.into();
    }
    let base = env("XDG_STATE_HOME").map_or_else(
        || {
            let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
            Path::new(&home).join(".local/state")
        },
        PathBuf::from,
    );
    base.join("mios/cu-restore-token")
}

pub fn is_wsl() -> bool {
    env("WSL_DISTRO_NAME").is_some()
        || env("WSL_INTEROP").is_some()
        || std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|text| text.to_lowercase().contains("microsoft"))
}

pub fn have_wayland() -> bool {
    env("WAYLAND_DISPLAY").is_some()
}

pub fn desktop() -> String {
    env("XDG_CURRENT_DESKTOP")
        .or_else(|| env("XDG_SESSION_DESKTOP"))
        .unwrap_or_default()
        .to_lowercase()
}

/// `[computer_use].executor_endpoint`, else the `[os_control]` one; empty when neither is set.
pub fn executor_endpoint() -> String {
    // `false` in the file means none, not an endpoint of that name.
    let set = |section| {
        cfg(section, "executor_endpoint")
            .filter(|value| value.as_bool() != Some(false))
            .map(plain)
    };
    env("MIOS_CU_EXECUTOR_ENDPOINT")
        .or_else(|| set("computer_use"))
        .filter(|endpoint| !endpoint.trim().is_empty())
        .or_else(|| set("os_control"))
        .map(|endpoint| endpoint.trim().trim_end_matches('/').to_owned())
        .unwrap_or_default()
}

pub fn endpoint_up(endpoint: &str) -> bool {
    let url = format!("{endpoint}/health");
    http("GET", &url, &[], None, Duration::from_secs(3))
        .is_ok_and(|reply| (200..300).contains(&reply.status))
}

/// GET without a body, POST with one; `sub` names the action in an error.
fn call(endpoint: &str, sub: &str, path: &str, body: Option<Json>) -> Outcome<Json> {
    let text = body.map(|body| body.dumps(false, true));
    let (method, headers): (_, &[_]) = match text {
        Some(_) => ("POST", &[("Content-Type", "application/json")]),
        None => ("GET", &[]),
    };
    let url = format!("{endpoint}{path}");
    let reply = http(
        method,
        &url,
        headers,
        text.as_deref().map(str::as_bytes),
        HTTP_TIMEOUT,
    )
    .and_then(|reply| match reply.status {
        200..=299 => Ok(reply),
        status => Err(format!("HTTP Error {status}").into()),
    })
    .map_err(|e| format!("remote executor {endpoint} unreachable ({sub}): {e}"))?;
    if reply.body.is_empty() {
        return Ok(Json::Dict(vec![]));
    }
    Json::parse(String::from_utf8_lossy(&reply.body).trim_start_matches('\u{feff}'))
        .map_err(|e| format!("remote executor {endpoint} sent invalid JSON ({sub}): {e}").into())
}

/// Send one action to a remote executor. `print_windows` gets its window list and execution target;
/// `act` runs cu_act with a query and a button.
pub fn route_remote(
    endpoint: &str,
    sub: &str,
    args: &[String],
    print_windows: impl FnOnce(&[Json], Option<&Json>) -> Outcome<i32>,
    act: impl FnOnce(&str, &str) -> Outcome<i32>,
) -> Outcome<i32> {
    let arg = |at: usize| -> Outcome<&str> {
        let found = args.get(at).map(String::as_str);
        found.ok_or_else(|| format!("{sub} needs more arguments").into())
    };
    let int = |at: usize| -> Outcome<Json> {
        let text = arg(at)?;
        let number = text.trim().parse();
        Ok(Json::Int(number.map_err(|_| {
            format!("{sub}: {text:?} is not a whole number")
        })?))
    };
    // An (x, y) or (width, height) pair, after `head`.
    let pair = |mut head: Json, names: [&str; 2], from: usize| -> Outcome<Json> {
        if let Json::Dict(rows) = &mut head {
            rows.push((names[0].into(), int(from)?));
            rows.push((names[1].into(), int(from + 1)?));
        }
        Ok(head)
    };
    let id = || Ok::<_, Box<dyn std::error::Error + Send + Sync>>(object(&[("id", arg(0)?)]));
    let point = || pair(object(&[]), ["x", "y"], 0);
    let (path, body) = match sub {
        "screenshot" => {
            let out = arg(0)?;
            let reply = call(endpoint, sub, "/screenshot", None)?;
            let image = reply.get("image_b64").and_then(Json::as_str);
            let image = image
                .filter(|text| !text.is_empty())
                .ok_or("remote executor returned no image")?;
            let packed: Vec<u8> = image.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
            let png = base64::engine::general_purpose::STANDARD.decode(packed)?;
            std::fs::write(out, png).map_err(|e| format!("cannot write {out}: {e}"))?;
            let side = |key| match reply.get(key) {
                None | Some(Json::Null) => "None".into(),
                Some(Json::Str(text)) => text.clone(),
                Some(size) => size.dumps(false, true),
            };
            println!(
                "[{PROG}] screenshot saved to {out} ({}x{}) via {endpoint}",
                side("width"),
                side("height")
            );
            return Ok(0);
        }
        "window-list" => {
            let reply = call(endpoint, sub, "/windows", None)?;
            let refused = ["ok", "success"]
                .iter()
                .any(|key| reply.get(key) == Some(&Json::Bool(false)));
            return match reply.get("windows") {
                Some(Json::List(windows)) if !refused => {
                    print_windows(windows, reply.get("execution_target"))
                }
                _ => Err("remote executor did not return a successful window list".into()),
            };
        }
        "cu_act" => {
            let query = args.first().ok_or("cu_act needs a query")?;
            return act(query, args.get(1).map_or("left", String::as_str));
        }
        "screen-layout" => ("/screen-layout", None),
        "atspi-query" => ("/atspi/query", Some(object(&[("query", arg(0)?)]))),
        "ground" => ("/ground", Some(object(&[("query", arg(0)?)]))),
        "click" => {
            let mut body = point()?;
            if let Json::Dict(rows) = &mut body {
                let button = args.get(2).map_or("left", String::as_str);
                rows.push(("button".into(), Json::Str(button.into())));
            }
            ("/input/click", Some(body))
        }
        "double-click" => ("/input/double-click", Some(point()?)),
        "mouse-move" => ("/input/mouse-move", Some(point()?)),
        "type" => ("/input/type", Some(object(&[("text", &args.join(" "))]))),
        "key" => {
            let name = args.first().map_or("", String::as_str);
            ("/input/key", Some(object(&[("name", name)])))
        }
        "key-combo" => (
            "/input/key-combo",
            Some(object(&[("combo", &args.join(" "))])),
        ),
        "window-focus" => ("/window/focus", Some(id()?)),
        "window-move" => ("/window/move", Some(pair(id()?, ["x", "y"], 1)?)),
        "window-resize" => ("/window/resize", Some(pair(id()?, ["width", "height"], 1)?)),
        _ => return Err(format!("unknown subcommand for remote route: {sub}").into()),
    };
    println!("{}", call(endpoint, sub, path, body)?.dumps(false, true));
    Ok(0)
}

const FALLBACK_SIZE: (i64, i64) = (1920, 1080);

/// The logical screen size for absolute pointer axes, 1920x1080 when no compositor tool answers.
pub fn screen_size() -> (i64, i64) {
    type Parse = fn(&str) -> Option<(i64, i64)>;
    let sources: [(&[&str], Parse); 2] = [
        (&["wlr-randr"], parse_wlr_randr),
        (&["hyprctl", "monitors", "-j"], parse_hyprctl_mon),
    ];
    sources
        .iter()
        .find_map(|(argv, parse)| {
            let done = run(argv, None, Some(Duration::from_secs(5))).ok()?;
            parse(
                std::str::from_utf8(&done.stdout)
                    .ok()
                    .filter(|_| !done.timed_out)?,
            )
        })
        .unwrap_or(FALLBACK_SIZE)
}

/// The size in a PNG's header, 1920x1080 when `path` is not a readable PNG.
pub fn png_size(path: &Path) -> (i64, i64) {
    let mut head = [0; 24];
    let read = std::fs::File::open(path)
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut head));
    if read.is_err() || !head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return FALLBACK_SIZE;
    }
    let side = |at: usize| {
        head[at..at + 4]
            .iter()
            .fold(0, |sum, byte| sum << 8 | i64::from(*byte))
    };
    (side(16), side(20))
}

fn parse_wlr_randr(text: &str) -> Option<(i64, i64)> {
    text.lines()
        .filter(|line| line.contains("current"))
        .find_map(|line| {
            let mode = line.split_whitespace().next()?.to_lowercase();
            let (width, height) = mode.split_once('x')?;
            Some((width.parse().ok()?, height.parse::<f64>().ok()? as i64))
        })
}

fn parse_hyprctl_mon(text: &str) -> Option<(i64, i64)> {
    let Json::List(monitors) = Json::parse(text).ok()? else {
        return None;
    };
    let side = |key| match monitors.first()?.get(key)? {
        Json::Int(n) => Some(*n),
        Json::Float(n) => Some(*n as i64),
        _ => None,
    };
    Some((side("width")?, side("height")?))
}

/// Run the Windows control tool with this process's own streams; its exit status.
pub fn delegate_pc_control(sub: &str, args: &[String], as_json: bool) -> Outcome<i32> {
    use std::os::unix::process::ExitStatusExt;
    let tool = which("mios-pc-control").ok_or("WSL2 host but mios-pc-control not on PATH")?;
    let status = Command::new(tool)
        .arg(sub)
        .args(as_json.then_some("--json"))
        .args(args)
        .status()?;
    Ok(status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0)))
}

/// Hand an action to Windows, but never one that changes something while a Linux desktop is, or may
/// be, available. `inventory` is the fresh session inventory and `target` a row's execution target.
pub fn delegate_wsl_desktop(
    sub: &str,
    args: &[String],
    as_json: bool,
    inventory: impl FnOnce() -> Outcome<Json>,
    target: impl Fn(&Json) -> Option<Json>,
) -> Outcome<i32> {
    if sub == "cu_act" || INPUT_ACTIONS.contains(&sub) || WINDOW_CHANGES.contains(&sub) {
        let found = inventory().ok();
        let Some(Json::List(rows)) = found.as_ref().and_then(|all| all.get("sessions")) else {
            return Err("Desktop discovery unavailable; refusing Windows input fallback".into());
        };
        let linux = Json::Str("linux".into());
        if rows.iter().any(|row| {
            row.get("available") == Some(&Json::Bool(true))
                && target(row).is_some_and(|found| found.get("platform") == Some(&linux))
        }) {
            return Err(
                "Linux desktop is available but input is not bound to it; refusing Windows fallback"
                    .into(),
            );
        }
    }
    delegate_pc_control(sub, args, as_json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A loopback executor and the "METHOD path body" lines it received.
    fn executor() -> (String, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let seen = Arc::new(Mutex::new(vec![]));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let url = request.url().to_owned();
                let line = format!("{} {url} {body}", request.method());
                log.lock().unwrap().push(line.trim().to_owned());
                let (code, text) = match url.as_str() {
                    "/screenshot" => (200, r#"{"image_b64":"iVBO\nRw==","width":3}"#),
                    "/windows" => (
                        200,
                        r#"{"windows":[{"id":1}],"execution_target":{"id":"t"}}"#,
                    ),
                    "/window/focus" => (404, "{}"),
                    _ => (200, ""),
                };
                let _ =
                    request.respond(tiny_http::Response::from_string(text).with_status_code(code));
            }
        });
        (endpoint, seen)
    }

    fn route(endpoint: &str, sub: &str, args: &[&str]) -> Result<i32, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        route_remote(
            endpoint,
            sub,
            &args,
            |rows, target| Ok(rows.len() as i32 * 10 + target.is_some() as i32),
            |query, button| Err(format!("act {query} {button}").into()),
        )
        .map_err(|e| e.to_string())
    }

    #[test]
    fn actions_reach_the_remote_executor() {
        let (endpoint, seen) = executor();
        assert!(endpoint_up(&endpoint));
        let calls: [(&str, &[&str]); 6] = [
            ("click", &["1", "2"]),
            ("double-click", &["1", "2"]),
            ("type", &["hé", "you"]),
            ("key", &[]),
            ("window-resize", &["0xa", "6", "7"]),
            ("screen-layout", &[]),
        ];
        for (sub, args) in calls {
            assert_eq!(route(&endpoint, sub, args), Ok(0), "{sub}");
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [
                "GET /health",
                r#"POST /input/click {"x": 1, "y": 2, "button": "left"}"#,
                r#"POST /input/double-click {"x": 1, "y": 2}"#,
                r#"POST /input/type {"text": "h\u00e9 you"}"#,
                r#"POST /input/key {"name": ""}"#,
                r#"POST /window/resize {"id": "0xa", "width": 6, "height": 7}"#,
                "GET /screen-layout",
            ]
        );
        assert_eq!(route(&endpoint, "window-list", &[]), Ok(11));
        assert_eq!(
            route(&endpoint, "cu_act", &["Save"]),
            Err("act Save left".into())
        );
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("o.png");
        assert_eq!(
            route(&endpoint, "screenshot", &[out.to_str().unwrap()]),
            Ok(0)
        );
        assert_eq!(std::fs::read(out).unwrap(), b"\x89PNG");
    }

    #[test]
    fn remote_failures_are_reported() {
        let (endpoint, seen) = executor();
        assert_eq!(
            route(&endpoint, "window-focus", &["9"]),
            Err(format!(
                "remote executor {endpoint} unreachable (window-focus): HTTP Error 404"
            ))
        );
        assert_eq!(
            route(&endpoint, "bogus", &[]),
            Err("unknown subcommand for remote route: bogus".into())
        );
        assert!(route(&endpoint, "click", &["1"]).is_err());
        assert!(route(&endpoint, "click", &["1", "b"]).is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(!endpoint_up("http://127.0.0.1:9"));
    }

    #[test]
    fn windows_never_gets_input_meant_for_linux() {
        let ask = |sub: &str, sessions: Outcome<&str>| {
            delegate_wsl_desktop(
                sub,
                &[],
                false,
                || Json::parse(sessions?),
                |row| row.get("execution_target").cloned(),
            )
            .unwrap_err()
            .to_string()
        };
        let linux = r#"{"sessions":[{"available":true,"execution_target":{"platform":"linux"}}]}"#;
        assert!(ask("type", Ok(linux)).starts_with("Linux desktop is available"));
        assert!(ask("cu_act", Err("down".into())).starts_with("Desktop discovery unavailable"));
        assert!(ask("window-move", Ok("{}")).starts_with("Desktop discovery unavailable"));
        // A read, or no Linux session, gets as far as the Windows tool, which is not installed here.
        for (sub, sessions) in [("window-list", linux), ("type", r#"{"sessions":[]}"#)] {
            assert_eq!(
                ask(sub, Ok(sessions)),
                "WSL2 host but mios-pc-control not on PATH"
            );
        }
    }

    #[test]
    fn screen_sizes_are_parsed() {
        let modes = "DP-1\n  Modes:\n    800x600 px, 60 Hz\n    2560x1440 px, 59.9 Hz (preferred, current)\n";
        assert_eq!(parse_wlr_randr(modes), Some((2560, 1440)));
        assert_eq!(parse_wlr_randr("no current mode x"), None);
        let monitors = r#"[{"width":3840,"height":2160.0},{"width":1,"height":1}]"#;
        assert_eq!(parse_hyprctl_mon(monitors), Some((3840, 2160)));
        assert_eq!(parse_hyprctl_mon("[]"), None);
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x01\x02\0\0\0\x03").unwrap();
        assert_eq!(png_size(&png), (258, 3));
        std::fs::write(&png, b"GIF").unwrap();
        assert_eq!(png_size(&png), FALLBACK_SIZE);
    }

    #[test]
    fn a_broken_layer_is_skipped_and_an_empty_string_overrides_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let texts = [
            "[computer_use]\ninput_backend = \"portal\"\ncapture_backend = \"grim\"",
            "not toml",
            "[computer_use]\ninput_backend = \"\"\ncapture_backend = \"native\"\n[colors]\naccent = \"\"\n[ports]\nx = 0",
        ];
        let layers: Vec<PathBuf> = (0..4).map(|n| dir.path().join(n.to_string())).collect();
        for (path, text) in layers.iter().zip(texts) {
            std::fs::write(path, text).unwrap();
        }
        let merged = merge(&layers);
        assert_eq!(
            merged["computer_use"]["input_backend"].as_str(),
            Some("portal")
        );
        assert_eq!(
            merged["computer_use"]["capture_backend"].as_str(),
            Some("native")
        );
    }
}
