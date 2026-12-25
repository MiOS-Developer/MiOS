// AI-hint: Desktop sessions for the computer-use tool: the fresh session inventory, the checks that bind a command to one session, launches on registered executors and window lists.
// AI-related: usr/libexec/mios/mios-computer-use, tools/native/mios-gen/src/app_preflight.rs
use super::cu_base::{cfg, delegate_pc_control, env, executor_endpoint, is_wsl, which};
use crate::support::{http, run, Json, Outcome, Reply};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[];

/// The status that tells the caller to launch through the ordinary desktop bridge.
const USE_LOCAL_BRIDGE: i32 = 64;
const REPLY_LIMIT: usize = 1 << 20;
const PROBE_LIMIT: Duration = Duration::from_millis(3500);

/// A row's execution target with all four identity fields, trimmed; None when any is missing.
pub fn session_target(row: &Json) -> Option<Json> {
    let target = row.get("execution_target")?;
    let fields = ["id", "platform", "session_id", "backend"].map(|key| {
        let value = target.get(key)?.as_str()?.trim();
        (!value.is_empty()).then(|| (key.to_owned(), Json::Str(value.to_owned())))
    });
    fields
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .map(Json::Dict)
}

fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn list<'a>(row: &'a Json, key: &str) -> &'a [Json] {
    match row.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn is_true(row: &Json, key: &str) -> bool {
    row.get(key) == Some(&Json::Bool(true))
}

/// `row[key] = value`, as a Python dict does it.
fn set(row: &mut Json, key: &str, value: Json) {
    if let Json::Dict(rows) = row {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn print(text: &str) -> Outcome<i32> {
    writeln!(std::io::stdout().lock(), "{text}")?;
    Ok(0)
}

/// The standard output of a command that must succeed within `limit`; `what` names it in an error.
fn output(what: &str, argv: &[&str], limit: Duration) -> Outcome<String> {
    let (send, done) = std::sync::mpsc::channel();
    let argv: Vec<String> = argv.iter().map(|word| word.to_string()).collect();
    // `run` kills the command at `limit`, but then waits for any descendant that still holds its output.
    std::thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = send.send(run(&argv, None, Some(limit)));
    });
    let done = done.recv_timeout(limit + Duration::from_millis(250)).ok();
    match done.transpose()? {
        Some(done) if !done.timed_out && done.code == 0 => Ok(String::from_utf8(done.stdout)?),
        Some(done) if !done.timed_out => Err(format!("{what} failed").into()),
        _ => Err(format!("{what} timed out").into()),
    }
}

/// An environment variable, empty when unset. Bytes that are not UTF-8 still count as set, so a
/// garbled session name never reads as "no session asked for".
fn setting(name: &str) -> String {
    std::env::var_os(name)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn launch_budget() -> Outcome<Duration> {
    cfg("desktop", "launch")
        .and_then(|policy| policy.get("overall_timeout_ms")?.as_integer())
        .filter(|budget| (1000..=60000).contains(budget))
        .map(|budget| Duration::from_millis(budget as u64))
        .ok_or_else(|| "Invalid desktop launch discovery budget".into())
}

/// Ask the native registry which sessions exist now; the answer is never cached.
pub fn invocation_inventory() -> Outcome<Json> {
    let budget = launch_budget()?;
    let native = which("mios-gen").ok_or("Native session discovery is unavailable")?;
    let argv = [&*native.to_string_lossy(), "app-preflight", "--sessions"];
    let data = Json::parse(&output("Native session discovery", &argv, budget)?)?;
    let listed = |key| matches!(data.get(key), Some(Json::List(_)));
    if !is_true(&data, "ok") || !listed("sessions") || !listed("registered_endpoints") {
        return Err("Native session discovery returned an invalid inventory".into());
    }
    Ok(data)
}

fn session_matches(row: &Json, requested: &str) -> bool {
    session_target(row).is_some_and(|target| {
        ["id", "session_id", "platform"]
            .iter()
            .any(|key| text(&target, key) == requested)
    })
}

/// The runtime directory and instance signature that bind a command to one compositor, checked now
/// against the socket this user owns.
fn local_session(row: &Json) -> Outcome<(PathBuf, String)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let target = session_target(row)
        .filter(|target| {
            is_true(row, "available")
                && text(target, "platform") == "linux"
                && text(target, "backend") == "hyprland"
        })
        .ok_or("Requested native desktop session is unavailable")?;
    let runtime: PathBuf = Path::new(text(row, "runtime")).components().collect();
    let signature = text(&target, "session_id");
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_.-".contains(&b);
    if !runtime.is_absolute() || !signature.bytes().all(plain) || [".", ".."].contains(&signature) {
        return Err("Invalid desktop session identity".into());
    }
    let socket = runtime.join("hypr").join(signature).join(".socket.sock");
    let metadata = socket.symlink_metadata()?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let user = unsafe { libc::getuid() };
    if socket.canonicalize()? != socket
        || socket.to_str() != Some(text(&target, "id"))
        || !metadata.file_type().is_socket()
        || metadata.uid() != user
    {
        return Err("Desktop session ownership changed".into());
    }
    Ok((runtime, signature.to_owned()))
}

fn session_windows(row: &Json) -> Outcome<Json> {
    let (runtime, signature) = local_session(row)?;
    let runtime = format!("XDG_RUNTIME_DIR={}", runtime.display());
    let signature = format!("HYPRLAND_INSTANCE_SIGNATURE={signature}");
    let argv = ["env", &runtime, &signature, "hyprctl", "-j", "clients"];
    let clients = output(
        "Selected compositor window query",
        &argv,
        Duration::from_secs(5),
    )?;
    let Json::List(clients) = Json::parse(&clients)? else {
        return Err("Selected compositor returned invalid windows".into());
    };
    let window = |client: &Json| -> Outcome<Json> {
        let field = |key, missing| client.get(key).cloned().unwrap_or(missing);
        let pair = |key| match client.get(key) {
            None => Ok([Json::Int(0), Json::Int(0)]),
            Some(Json::List(both)) if both.len() >= 2 => Ok([both[0].clone(), both[1].clone()]),
            _ => Err("Selected compositor returned invalid windows"),
        };
        let ([x, y], [w, h]) = (pair("at")?, pair("size")?);
        Ok(dict([
            ("id", field("address", Json::Null)),
            ("pid", field("pid", Json::Null)),
            ("title", field("title", Json::Str(String::new()))),
            ("class", field("class", Json::Str(String::new()))),
            ("mapped", field("mapped", Json::Null)),
            ("x", x),
            ("y", y),
            ("w", w),
            ("h", h),
        ]))
    };
    clients
        .iter()
        .filter(|client| matches!(client, Json::Dict(_)))
        .map(window)
        .collect::<Outcome<_>>()
        .map(Json::List)
}

/// `support::http`, which sends a plain http request through whichever proxy variable is set. Only
/// http_proxy is meant for one: without it this goes straight to the executor, and stops reading a
/// reply that is over the limit.
fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Outcome<Reply> {
    let proxied = ["http_proxy", "HTTP_PROXY"]
        .iter()
        .any(|name| env(name).is_some());
    if proxied || !url.starts_with("http://") {
        return http(method, url, headers, body, timeout);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = match body {
        Some(bytes) => agent.run(request.body(bytes)?)?,
        None => agent.run(request.body(())?)?,
    };
    let mut body = vec![];
    let reader = response.body_mut().as_reader();
    reader.take(REPLY_LIMIT as u64 + 1).read_to_end(&mut body)?;
    Ok(Reply {
        status: response.status().as_u16(),
        body,
    })
}

/// Call an executor whose URL the native inventory validated; any sign of failure is an error.
fn registered_request(
    endpoint: &str,
    path: &str,
    body: Option<&Json>,
    timeout: Duration,
) -> Outcome<Json> {
    let url = format!("{}{path}", endpoint.trim_end_matches('/'));
    let body = body.map(|body| body.dumps(false, true));
    let (method, headers): (_, &[_]) = match body {
        Some(_) => ("POST", &[("Content-Type", "application/json")]),
        None => ("GET", &[]),
    };
    let body = body.as_deref().map(str::as_bytes);
    let reply = request(method, &url, headers, body, timeout)?;
    if !(200..300).contains(&reply.status) {
        return Err("Registered executor request failed".into());
    }
    if reply.body.len() > REPLY_LIMIT {
        return Err("Registered executor response exceeds its bound".into());
    }
    let data = Json::parse(std::str::from_utf8(&reply.body)?.trim_start_matches('\u{feff}'))?;
    let no_error = match data.get("error") {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => true,
        Some(Json::Str(text)) => text.is_empty(),
        Some(Json::List(rows)) => rows.is_empty(),
        Some(Json::Dict(rows)) => rows.is_empty(),
        Some(Json::Float(number)) => *number == 0.0,
        Some(_) => false,
    };
    let refused = ["ok", "success", "verified", "launched"]
        .iter()
        .any(|key| data.get(key).is_some() && !is_true(&data, key));
    if !matches!(data, Json::Dict(_)) || !no_error || refused {
        return Err("Registered executor returned a negative verdict".into());
    }
    Ok(data)
}

/// The one registered executor that answers as `requested`: its inventory row with the live
/// execution target, windows and capabilities.
fn registered_session(inventory: &Json, requested: &str) -> Outcome<Json> {
    let named = |row: &Json| {
        let name = text(row, "registration_id");
        name == requested || name.rsplit(".nodes.").next() == Some(requested)
    };
    let mut candidates: Vec<&Json> = list(inventory, "registered_endpoints")
        .iter()
        .filter(|row| {
            ["endpoint", "registration_id"]
                .iter()
                .all(|key| row.get(key).and_then(Json::as_str).is_some())
        })
        .collect();
    if candidates.iter().any(|row| named(row)) {
        candidates.retain(|row| named(row));
    }
    let budget = cfg("desktop", "launch")
        .and_then(|policy| policy.get("probe_timeout_ms"))
        .and_then(|value| value.as_float().or(value.as_integer().map(|ms| ms as f64)))
        .filter(|ms| !ms.is_nan())
        .unwrap_or(3000.0);
    let deadline = Instant::now() + Duration::from_secs_f64((budget / 1000.0).clamp(0.0, 6.0));
    let mut found: Vec<Json> = vec![];
    for candidate in candidates.into_iter().take(64) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let endpoint = text(candidate, "endpoint");
        let Ok(data) = registered_request(endpoint, "/windows", None, left.min(PROBE_LIMIT)) else {
            continue;
        };
        let (Some(target), Some(windows @ Json::List(_))) =
            (session_target(&data), data.get("windows"))
        else {
            continue;
        };
        if !named(candidate) && !session_matches(&data, requested) {
            continue;
        }
        let mut row = candidate.clone();
        set(&mut row, "windows", windows.clone());
        let capabilities = data.get("capabilities").cloned().unwrap_or(Json::Null);
        set(&mut row, "capabilities", capabilities);
        set(&mut row, "scope", Json::Str("registered".into()));
        // Two registrations of one session are one session; the last answer wins.
        found.retain(|other| {
            session_target(other).is_none_or(|known| text(&known, "id") != text(&target, "id"))
        });
        set(&mut row, "execution_target", target);
        found.push(row);
    }
    match found.pop() {
        Some(only) if found.is_empty() => Ok(only),
        _ => Err("Requested registered desktop session is unavailable or ambiguous".into()),
    }
}

fn requested_session() -> String {
    setting("MIOS_EXECUTION_SESSION").trim().to_owned()
}

/// The one local session `wanted` names, with the variables that bind a program to its compositor;
/// an empty object when no session is wanted.
pub fn select_session(wanted: &str) -> Outcome<i32> {
    let inventory = invocation_inventory()?;
    if wanted.is_empty() {
        return print("{}");
    }
    let sessions = list(&inventory, "sessions").iter();
    let matches: Vec<&Json> = sessions
        .filter(|row| session_matches(row, wanted))
        .collect();
    let [row] = matches[..] else {
        return Err("Requested desktop session is no longer ready".into());
    };
    let (runtime, signature) = local_session(row)?;
    let runtime = Json::Str(runtime.to_string_lossy().into_owned());
    let environment = dict([
        ("XDG_RUNTIME_DIR", runtime),
        ("HYPRLAND_INSTANCE_SIGNATURE", Json::Str(signature)),
    ]);
    let selected = dict([("session", row.clone()), ("environment", environment)]);
    print(&selected.dumps(false, true))
}

/// Launch an application on the registered session MIOS_EXECUTION_SESSION names; status 64 when
/// none is named or it is a local one, which the ordinary desktop bridge serves.
pub fn requested_session_launch(name: &str, arguments: &[String]) -> Outcome<i32> {
    let requested = requested_session();
    if requested.is_empty() {
        return Ok(USE_LOCAL_BRIDGE);
    }
    let inventory = invocation_inventory()?;
    let sessions = list(&inventory, "sessions").iter();
    match sessions
        .filter(|row| session_matches(row, &requested))
        .count()
    {
        0 => {}
        1 => return Ok(USE_LOCAL_BRIDGE),
        _ => return Err("Requested desktop session is ambiguous".into()),
    }
    let selected = registered_session(&inventory, &requested)?;
    if !arguments.is_empty() {
        return Err("Registered executor launch does not support extra arguments".into());
    }
    let able = |key| {
        selected
            .get("capabilities")
            .is_some_and(|all| is_true(all, key))
    };
    if !able("launch") || !able("target_precondition") {
        return Err("Registered executor does not support session-bound application launch".into());
    }
    let target = session_target(&selected).ok_or("Registered session has no identity")?;
    let position = std::env::var("MIOS_LAUNCH_POSITION").unwrap_or_else(|_| "default".into());
    let body = dict([
        ("app", Json::Str(name.into())),
        ("position", Json::Str(position)),
        ("execution_target", target.clone()),
    ]);
    let endpoint = text(&selected, "endpoint");
    let mut response = registered_request(endpoint, "/launch", Some(&body), launch_budget()?)?;
    let launched = is_true(&response, "launched");
    if !(launched || is_true(&response, "dispatched"))
        || session_target(&response).as_ref() != Some(&target)
    {
        return Err("Registered launch did not confirm the selected execution session".into());
    }
    let confirmed = launched && is_true(&response, "confirmed");
    set(&mut response, "dispatched", Json::Bool(true));
    set(&mut response, "confirmed", Json::Bool(confirmed));
    set(&mut response, "execution_target", target);
    print(&response.dumps(false, true))
}

/// Print the windows of the requested, configured or current desktop session. `local_only` never
/// leaves this machine's compositors.
pub fn invocation_window_list(as_json: bool, local_only: bool) -> Outcome<i32> {
    let mut inventory = invocation_inventory()?;
    let (mut rows, mut failed) = (vec![], vec![]);
    let sessions = list(&inventory, "sessions").iter();
    for row in sessions.filter(|row| is_true(row, "available")) {
        match session_windows(row) {
            Ok(windows) => {
                let mut row = row.clone();
                set(&mut row, "windows", windows);
                rows.push(row);
            }
            Err(_) => failed.push(dict([
                (
                    "execution_target",
                    session_target(row).unwrap_or(Json::Null),
                ),
                ("available", Json::Bool(false)),
                ("reason", Json::Str("Session window probe failed".into())),
            ])),
        }
    }
    if !failed.is_empty() {
        let known = list(&inventory, "unavailable").iter().cloned();
        let all = known.chain(failed).collect();
        set(&mut inventory, "unavailable", Json::List(all));
    }
    set(&mut inventory, "sessions", Json::List(rows.clone()));

    let requested = if local_only {
        String::new()
    } else {
        requested_session()
    };
    let endpoint = if local_only {
        String::new()
    } else {
        executor_endpoint()
    };
    let selected = if !requested.is_empty() {
        rows.retain(|row| session_matches(row, &requested));
        match rows.len() {
            0 => registered_session(&inventory, &requested)?,
            1 => rows.remove(0),
            _ => return Err("Requested desktop session is ambiguous".into()),
        }
    } else if !endpoint.is_empty() {
        let registered = list(&inventory, "registered_endpoints")
            .iter()
            .find(|row| text(row, "endpoint") == endpoint)
            .ok_or("Configured executor has no valid registered session")?;
        registered_session(&inventory, text(registered, "registration_id"))?
    } else {
        let current = Some(setting("HYPRLAND_INSTANCE_SIGNATURE")).filter(|name| !name.is_empty());
        let desktopless = rows.is_empty() && current.is_none();
        match &current {
            Some(current) => {
                rows.retain(|row| {
                    row.get("execution_target")
                        .is_some_and(|target| text(target, "session_id") == current)
                });
                if rows.is_empty() {
                    return Err("The current desktop session is no longer ready".into());
                }
            }
            None => rows.retain(|row| text(row, "scope") == "operator"),
        }
        if rows.len() != 1 {
            if !local_only && desktopless && is_wsl() && which("mios-pc-control").is_some() {
                return delegate_pc_control("window-list", &[], as_json);
            }
            return Err("No unique operator desktop session is ready".into());
        }
        rows.remove(0)
    };
    if !as_json {
        return print_windows(list(&selected, "windows"));
    }
    let field = |key| selected.get(key).cloned().unwrap_or(Json::Null);
    let result = dict([
        ("windows", field("windows")),
        (
            "local",
            Json::Bool(text(&selected, "scope") != "registered"),
        ),
        ("execution_target", field("execution_target")),
        ("session_inventory", inventory),
    ]);
    print(&result.dumps(false, true))
}

/// The plain-text window table.
pub fn print_windows(windows: &[Json]) -> Outcome<i32> {
    let mut lines = vec!["id pid x y w h title".to_owned()];
    for window in windows {
        let shown = |keys: &[&str], missing: &str| match keys.iter().find_map(|key| window.get(key))
        {
            None => missing.to_owned(),
            Some(Json::Str(text)) => text.clone(),
            Some(Json::Null) => "None".into(),
            Some(Json::Bool(value)) => if *value { "True" } else { "False" }.into(),
            Some(value) => value.dumps(false, true),
        };
        let number = |key| shown(&[key], "0");
        lines.push(format!(
            "{} {} {} {} {} {} {}",
            shown(&["id", "hwnd"], "0"),
            number("pid"),
            number("x"),
            number("y"),
            number("w"),
            number("h"),
            shown(&["title"], "")
        ));
    }
    print(&lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::{fs::PermissionsExt, net::UnixListener},
        sync::{Arc, Mutex},
    };

    /// What an executor may say to /windows without being the session that was asked for. TARGET is
    /// a whole identity.
    const NOT_READY: [&str; 9] = [
        r#"{"windows":[],"local":true}"#,
        r#"{"windows":[],"local":"true","execution_target":{"id":"partial"}}"#,
        r#"{"ok":false,"windows":[],TARGET}"#,
        r#"{"success":false,"windows":[],TARGET}"#,
        r#"{"error":"unavailable","windows":[],TARGET}"#,
        r#"{"error":"unavailable"}"#,
        r#"{"windows":{},TARGET}"#,
        r#"{"ok":"true","windows":[],TARGET}"#,
        r#"[]"#,
    ];

    /// Runs one public function in the process `desktop` starts, where the environment is a desktop.
    #[test]
    fn child() {
        let Some(call) = env("CU_WINDOWS_CALL") else {
            return;
        };
        let words: Vec<String> = call.split(' ').map(str::to_owned).collect();
        let json = words.iter().any(|w| w == "--json");
        let done = match words[0].as_str() {
            "inventory" => (0..2).try_fold(0, |_, _| {
                let rows = invocation_inventory()?;
                print(&list(&rows, "sessions").len().to_string())
            }),
            "window-list" => invocation_window_list(json, words.iter().any(|w| w == "--local")),
            "session-select" => select_session(words.get(1).map_or("", String::as_str)),
            _ => requested_session_launch(&words[1], &words[2..]),
        };
        let code = done.unwrap_or_else(|e| super::super::cu_base::die(&e.to_string()));
        std::process::exit(code);
    }

    /// A directory with two compositor sockets, stub programs and an executor on loopback.
    struct Desktop {
        dir: tempfile::TempDir,
        endpoint: String,
        /// The paths asked of the executor.
        asked: Arc<Mutex<Vec<String>>>,
        _sockets: Vec<UnixListener>,
    }

    impl Desktop {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", server.server_addr());
            let target = r#""execution_target":{"id":"r","platform":"windows","session_id":"9","backend":"win32","extra":"dropped"}"#;
            let asked = Arc::new(Mutex::new(vec![]));
            let log = asked.clone();
            std::thread::spawn(move || {
                for mut request in server.incoming_requests() {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    log.lock().unwrap().push(request.url().to_owned());
                    let refusal = request.url().strip_suffix("/windows").and_then(|path| {
                        let at: usize = path.trim_start_matches('/').parse().ok()?;
                        Some(NOT_READY[at].replace("TARGET", target))
                    });
                    let text = match request.url() {
                        _ if refusal.is_some() => refusal.unwrap(),
                        "/bare/windows" => format!(r#"{{"windows":[],{target}}}"#),
                        "/weak/windows" => {
                            format!(r#"{{"windows":[],{target},"capabilities":{{"launch":true}}}}"#)
                        }
                        "/large/windows" => format!(
                            r#"{{"windows":[],{target},"pad":"{}"}}"#,
                            "x".repeat(REPLY_LIMIT)
                        ),
                        "/windows" => format!(
                            r#"{{"ok":true,"local":true,"windows":[{{"hwnd":7,"title":"Edit","pid":null}}],{target},"capabilities":{{"launch":true,"target_precondition":true}}}}"#
                        ),
                        "/launch" if body.contains(r#""app": "moved""#) => {
                            format!(
                                r#"{{"launched":true,{}}}"#,
                                target.replace("\"9\"", "\"10\"")
                            )
                        }
                        "/launch" if body.contains(r#""app": "queued""#) => {
                            format!(r#"{{"dispatched":true,"confirmed":true,{target}}}"#)
                        }
                        "/launch" if body.contains(r#""app": "refused""#) => {
                            format!(r#"{{"dispatched":true,"launched":false,{target}}}"#)
                        }
                        "/launch" if body.contains(r#""app": "received""#) => {
                            format!(r#"{{"received":true,{target}}}"#)
                        }
                        "/launch" if body.contains(r#""app": "said""#) => {
                            format!(r#"{{"launched":"true",{target}}}"#)
                        }
                        _ => format!(
                            r#"{{"dispatched":false,"launched":true,{target},"seen":{}}}"#,
                            Json::Str(body).dumps(false, true)
                        ),
                    };
                    let _ = request.respond(tiny_http::Response::from_string(text));
                }
            });
            let mut sockets = vec![];
            let mut sessions = vec![];
            for (name, scope) in [("main", "operator"), ("inner", "nested")] {
                let home = root.join("hypr").join(name);
                std::fs::create_dir_all(&home).unwrap();
                let socket = home.join(".socket.sock");
                sockets.push(UnixListener::bind(&socket).unwrap());
                sessions.push(format!(
                    r#"{{"available":true,"scope":"{scope}","runtime":"{}","execution_target":{{"id":"{}","platform":"linux","session_id":"{name}","backend":"hyprland"}}}}"#,
                    root.display(), socket.display()
                ));
            }
            let inventory = format!(
                r#"{{"ok":true,"sessions":[{}],"registered_endpoints":[{{"registration_id":"os_control.nodes.pc","endpoint":"{endpoint}"}},{{"registration_id":"os_control.nodes.off","endpoint":"http://127.0.0.1:9"}}]}}"#,
                sessions.join(",")
            );
            std::fs::write(root.join("inventory"), inventory).unwrap();
            for (name, script) in [
                (
                    "mios-gen",
                    "cd \"${0%/*}\"; [ \"$*\" = 'app-preflight --sessions' ] && cat inventory && if [ -f next ]; then mv next inventory; fi",
                ),
                ("mios-pc-control", "echo \"windows $*\"; exit 3"),
                (
                    "hyprctl",
                    r#"[ -d "$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE" ] && [ "$HYPRLAND_INSTANCE_SIGNATURE $*" != "$CU_BROKEN -j clients" ] && if [ -n "$CU_EMPTY" ]; then echo '[]'; exit; fi && printf '[{"address":"0x%s","pid":5,"title":"é","class":"org.example.Recorder","at":[1,2],"size":[3,4],"mapped":true},3]' "$HYPRLAND_INSTANCE_SIGNATURE""#,
                ),
            ] {
                let path = root.join(name);
                std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
                std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
            }
            Desktop {
                dir,
                endpoint,
                asked,
                _sockets: sockets,
            }
        }

        /// The paths asked of the executor since the last time.
        fn asked(&self) -> String {
            std::mem::take(&mut *self.asked.lock().unwrap()).join(" ")
        }

        fn run(&self, call: &str, vars: &[(&str, &str)]) -> (i32, String, String) {
            let root = self.dir.path().canonicalize().unwrap();
            let settings = root.join("mios.toml");
            let policy = "[desktop.launch]\noverall_timeout_ms = 5000\nprobe_timeout_ms = 3000\n[os_control]\nexecutor_endpoint = \"\"\n";
            std::fs::write(&settings, policy).unwrap();
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture", "port::cu_windows::tests::child"])
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
                .env("HOME", &root)
                .env("MIOS_TOML", settings)
                .env("CU_WINDOWS_CALL", call)
                .envs(vars.iter().copied())
                .output()
                .unwrap();
            let stdout = String::from_utf8(done.stdout).unwrap();
            // The test harness prints its own lines first.
            let stdout = stdout.trim_start_matches("\nrunning 1 test\n");
            let stdout = stdout
                .replace(root.to_str().unwrap(), "ROOT")
                .replace(&self.endpoint, "EXEC");
            let error = String::from_utf8(done.stderr).unwrap();
            let error = error
                .strip_prefix(r#"{"error": ""#)
                .and_then(|text| text.split('"').next())
                .unwrap_or(&error)
                .to_owned();
            (done.status.code().unwrap(), stdout, error)
        }
    }

    const HEAD: &str = "id pid x y w h title\n";
    const PC: (&str, &str) = ("MIOS_EXECUTION_SESSION", "pc");

    #[test]
    fn the_window_list_shows_the_session_asked_for() {
        let desk = Desktop::new();
        let ok = |id: &str| (0, format!("{HEAD}{id} é\n"), String::new());
        let main = ok("0xmain 5 1 2 3 4");
        let inner = ok("0xinner 5 1 2 3 4");
        assert_eq!(desk.run("window-list", &[]), main);
        assert_eq!(desk.run("window-list --local", &[PC]), main);
        let current = [("HYPRLAND_INSTANCE_SIGNATURE", "inner")];
        assert_eq!(desk.run("window-list", &current), inner);
        let nested = [("MIOS_EXECUTION_SESSION", " inner ")];
        assert_eq!(desk.run("window-list", &nested), inner);
        let remote = (0, format!("{HEAD}7 None 0 0 0 0 Edit\n"), String::new());
        assert_eq!(desk.run("window-list", &[PC]), remote);
        let other_proxy = ("HTTPS_PROXY", "http://127.0.0.1:9");
        assert_eq!(desk.run("window-list", &[PC, other_proxy]), remote);

        // No windows is an answer; a query that failed is not.
        let none = (0, HEAD.to_owned(), String::new());
        assert_eq!(desk.run("window-list", &[("CU_EMPTY", "1")]), none);

        // The default is the operator's own session, and every ready one is listed with its target.
        let id = |row: &Json| {
            let target = session_target(row).unwrap();
            format!(
                "{} {}",
                text(&target, "platform"),
                text(&target, "session_id")
            )
        };
        for (vars, target, local) in [
            (&[][..], "linux main", true),
            (&nested, "linux inner", true),
            (&[PC], "windows 9", false),
        ] {
            let (code, stdout, _) = desk.run("window-list --json", vars);
            let shown = Json::parse(&stdout).unwrap();
            assert_eq!((code, &*id(&shown)), (0, target));
            assert_eq!(is_true(&shown, "local"), local, "{target}");
            assert!(shown
                .get("execution_target")
                .unwrap()
                .get("extra")
                .is_none());
            let sessions = list(shown.get("session_inventory").unwrap(), "sessions");
            let ids: Vec<_> = sessions.iter().map(id).collect();
            assert_eq!(ids, ["linux main", "linux inner"]);
        }

        let (code, stdout, _) = desk.run("window-list --json", &[("CU_BROKEN", "inner")]);
        let window = r#"{"id": "0xmain", "pid": 5, "title": "\u00e9", "class": "org.example.Recorder", "mapped": true, "x": 1, "y": 2, "w": 3, "h": 4}"#;
        let target = |name| {
            format!(
                r#"{{"id": "ROOT/hypr/{name}/.socket.sock", "platform": "linux", "session_id": "{name}", "backend": "hyprland"}}"#
            )
        };
        let (main, inner) = (target("main"), target("inner"));
        let expected = format!(
            r#"{{"windows": [{window}], "local": true, "execution_target": {main}, "session_inventory": {{"ok": true, "sessions": [{{"available": true, "scope": "operator", "runtime": "ROOT", "execution_target": {main}, "windows": [{window}]}}], "registered_endpoints": [{{"registration_id": "os_control.nodes.pc", "endpoint": "EXEC"}}, {{"registration_id": "os_control.nodes.off", "endpoint": "http://127.0.0.1:9"}}], "unavailable": [{{"execution_target": {inner}, "available": false, "reason": "Session window probe failed"}}]}}}}"#
        );
        assert_eq!((code, stdout), (0, expected + "\n"));
    }

    #[test]
    fn no_other_session_stands_in_for_a_missing_one() {
        let desk = Desktop::new();
        let refused = |vars: &[(&str, &str)], reason: &str| {
            let expected = (1, String::new(), reason.to_owned());
            assert_eq!(desk.run("window-list", vars), expected);
        };
        let missing = "Requested registered desktop session is unavailable or ambiguous";
        refused(&[("MIOS_EXECUTION_SESSION", "off")], missing);
        refused(&[("MIOS_EXECUTION_SESSION", "unknown")], missing);
        let offline = ("MIOS_CU_EXECUTOR_ENDPOINT", "http://127.0.0.1:9");
        refused(&[offline], missing);
        assert_eq!(desk.asked(), "/windows"); // Only "unknown" had to look at the one that answers.
        refused(
            &[("MIOS_EXECUTION_SESSION", "linux")],
            "Requested desktop session is ambiguous",
        );
        refused(
            &[("HYPRLAND_INSTANCE_SIGNATURE", "gone")],
            "The current desktop session is no longer ready",
        );
        refused(
            &[("MIOS_CU_EXECUTOR_ENDPOINT", "http://127.0.0.1:1")],
            "Configured executor has no valid registered session",
        );
        let none = "No unique operator desktop session is ready";
        refused(&[("CU_BROKEN", "main")], none);

        let path = desk.dir.path().join("inventory");
        let inventory = std::fs::read_to_string(&path).unwrap();
        for (at, said) in NOT_READY.iter().enumerate() {
            let endpoint = format!("{}/{at}", desk.endpoint);
            std::fs::write(&path, inventory.replace(&desk.endpoint, &endpoint)).unwrap();
            let expected = (1, String::new(), missing.to_owned());
            assert_eq!(desk.run("window-list", &[PC]), expected, "{said}");
        }
        std::fs::write(path, inventory.replace("nested", "operator")).unwrap();
        refused(&[], none);

        let empty = r#"{"ok":true,"sessions":[],"registered_endpoints":[]}"#;
        std::fs::write(desk.dir.path().join("inventory"), empty).unwrap();
        let wsl = [("WSL_DISTRO_NAME", "d")];
        let windows = (3, "windows window-list --json\n".into(), String::new());
        assert_eq!(desk.run("window-list --json", &wsl), windows);
        assert_eq!(desk.run("window-list --local", &wsl).2, none);
        // The registry is read again for every use.
        std::fs::write(desk.dir.path().join("next"), empty).unwrap();
        std::fs::write(desk.dir.path().join("inventory"), inventory).unwrap();
        assert_eq!(desk.run("inventory", &[]).1, "2\n0\n");
        std::fs::write(desk.dir.path().join("inventory"), r#"{"sessions":[]}"#).unwrap();
        refused(
            &[],
            "Native session discovery returned an invalid inventory",
        );
        // A name that is not UTF-8 is still a name: neither the default desktop nor the bridge serves it.
        use std::os::unix::ffi::OsStrExt;
        let garbled = std::ffi::OsStr::from_bytes(b"\xff");
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "port::cu_windows::tests::child"])
            .env("CU_WINDOWS_CALL", "launch app")
            .env("PATH", desk.dir.path())
            .env("MIOS_TOML", desk.dir.path().join("mios.toml"))
            .env("MIOS_EXECUTION_SESSION", garbled)
            .output()
            .unwrap();
        assert_eq!(done.status.code(), Some(1));
    }

    #[test]
    fn one_local_session_is_bound_by_its_own_socket() {
        let desk = Desktop::new();
        let row = r#"{"session": {"available": true, "scope": "nested", "runtime": "ROOT", "execution_target": {"id": "ROOT/hypr/inner/.socket.sock", "platform": "linux", "session_id": "inner", "backend": "hyprland"}}, "environment": {"XDG_RUNTIME_DIR": "ROOT", "HYPRLAND_INSTANCE_SIGNATURE": "inner"}}"#;
        let gone = "Requested desktop session is no longer ready";
        for (call, code, stdout, error) in [
            ("session-select inner", 0, row, ""),
            ("session-select", 0, "{}", ""),
            ("session-select gone", 1, "", gone),
            ("session-select linux", 1, "", gone),
        ] {
            let stdout = stdout.to_owned() + if code == 0 { "\n" } else { "" };
            assert_eq!(desk.run(call, &[]), (code, stdout, error.into()), "{call}");
        }
        // A socket swapped for a plain file after the inventory was taken is not the session.
        let socket = desk.dir.path().join("hypr/inner/.socket.sock");
        std::fs::remove_file(&socket).unwrap();
        std::fs::write(&socket, "").unwrap();
        let changed = "Desktop session ownership changed";
        assert_eq!(desk.run("session-select inner", &[]).2, changed);
        std::fs::write(desk.dir.path().join("inventory"), "{}").unwrap();
        assert_eq!(desk.run("session-select", &[]).0, 1);
    }

    #[test]
    fn a_launch_is_confirmed_only_by_the_selected_session() {
        let desk = Desktop::new();
        let local = [("MIOS_EXECUTION_SESSION", "main")];
        let bridge = (64, String::new(), String::new());
        assert_eq!(desk.run("launch app", &[]), bridge);
        assert_eq!(desk.run("launch app", &local), bridge);

        let sent = r#"{"dispatched": true, "launched": true, "execution_target": {"id": "r", "platform": "windows", "session_id": "9", "backend": "win32"}, "seen": "{\"app\": \"app\", \"position\": \"left\", \"execution_target\": {\"id\": \"r\", \"platform\": \"windows\", \"session_id\": \"9\", \"backend\": \"win32\"}}", "confirmed": false}"#;
        let vars = [PC, ("MIOS_LAUNCH_POSITION", "left")];
        let launched = (0, format!("{sent}\n"), String::new());
        assert_eq!(desk.run("launch app", &vars), launched);
        assert_eq!(desk.asked(), "/windows /launch");
        let (code, stdout, _) = desk.run("launch queued", &[PC]);
        assert!(code == 0 && stdout.contains(r#""confirmed": false"#));
        assert!(stdout.contains(r#""dispatched": true"#));
        assert_eq!(desk.asked(), "/windows /launch");
        let elsewhere = [("MIOS_EXECUTION_SESSION", "unknown")];
        let missing = "Requested registered desktop session is unavailable or ambiguous";
        let refused = (1, String::new(), missing.to_owned());
        assert_eq!(desk.run("launch app", &elsewhere), refused);
        assert_eq!(desk.asked(), "/windows");
        for (call, reason) in [
            (
                "launch received",
                "Registered launch did not confirm the selected execution session",
            ),
            (
                "launch said",
                "Registered executor returned a negative verdict",
            ),
            (
                "launch moved",
                "Registered launch did not confirm the selected execution session",
            ),
            (
                "launch refused",
                "Registered executor returned a negative verdict",
            ),
            (
                "launch app extra",
                "Registered executor launch does not support extra arguments",
            ),
        ] {
            assert_eq!(desk.run(call, &[PC]), (1, String::new(), reason.into()));
            // One attempt, never a second one.
            let extra = call == "launch app extra";
            let asked = if extra {
                "/windows"
            } else {
                "/windows /launch"
            };
            assert_eq!(desk.asked(), asked, "{call}");
        }
        let path = desk.dir.path().join("inventory");
        let inventory = std::fs::read_to_string(&path).unwrap();
        for (kind, reason) in [
            (
                "weak",
                "Registered executor does not support session-bound application launch",
            ),
            (
                "bare",
                "Registered executor does not support session-bound application launch",
            ),
            ("large", missing),
        ] {
            let endpoint = format!("{}/{kind}", desk.endpoint);
            std::fs::write(&path, inventory.replace(&desk.endpoint, &endpoint)).unwrap();
            let refused = (1, String::new(), reason.into());
            assert_eq!(desk.run("launch app", &[PC]), refused);
            assert_eq!(desk.asked(), format!("/{kind}/windows"));
        }
    }

    #[test]
    fn a_descendant_holding_the_output_does_not_outlast_the_limit() {
        let started = Instant::now();
        let argv = ["sh", "-c", "sleep 5 & echo hi"];
        let error = output("It", &argv, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.to_string(), "It timed out");
        assert!(started.elapsed() < Duration::from_secs(3));
        let argv = ["sh", "-c", "echo hi"];
        let said = output("It", &argv, Duration::from_secs(5)).unwrap();
        assert_eq!(said, "hi\n");
    }

    #[test]
    fn a_session_is_bound_only_to_its_own_socket() {
        let desk = Desktop::new();
        let inventory = std::fs::read_to_string(desk.dir.path().join("inventory")).unwrap();
        let inventory = Json::parse(&inventory).unwrap();
        let row = &list(&inventory, "sessions")[0];
        assert!(local_session(row).is_ok());
        let refused = |key: &str, value: &str| {
            let mut target = session_target(row).unwrap();
            set(&mut target, key, Json::Str(value.into()));
            let mut row = row.clone();
            set(&mut row, "execution_target", target);
            assert!(local_session(&row).is_err(), "{key}={value}");
        };
        refused("id", "/other");
        refused("session_id", "..");
        refused("session_id", "main/../main");
        refused("backend", "x11");
        refused("backend", " ");
        let mut other = row.clone();
        set(&mut other, "available", Json::Str("true".into()));
        assert!(local_session(&other).is_err());

        // Neither a way in through a symlink nor a plain file in the socket's place is accepted.
        let root = desk.dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
        let (mut linked, mut target) = (row.clone(), session_target(row).unwrap());
        let socket = root.join("hypr/main/.socket.sock");
        let link = |tail: &str| Json::Str(root.join("link").join(tail).display().to_string());
        set(&mut linked, "runtime", link(""));
        set(&mut target, "id", link("hypr/main/.socket.sock"));
        set(&mut linked, "execution_target", target);
        assert!(local_session(&linked).is_err());
        std::fs::remove_file(&socket).unwrap();
        std::fs::write(&socket, "").unwrap();
        assert!(local_session(row).is_err());
    }
}
