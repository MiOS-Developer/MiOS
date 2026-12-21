// AI-hint: Reaches the Windows OS-control executor at its layered endpoint, over HTTP or WSL interop, and accepts only literal, consistent success verdicts.
// AI-related: usr/lib/mios/mios_oscontrol_client.py, usr/libexec/mios/mios-windows, usr/libexec/mios/mios-pc-control, usr/libexec/mios/mios-oscontrol-health
//! Transport success is not evidence that a desktop action succeeded.
use crate::support::{self, at, Json};
use base64::Engine;
use std::{
    io::Write,
    net::{IpAddr, Ipv6Addr},
    os::unix::fs::MetadataExt,
    process::Command,
    sync::mpsc,
    time::Duration,
};

/// `kind` is all a caller may print: the message never holds a remote body, but can name a path.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub kind: &'static str,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

fn failure(kind: &'static str, message: impl Into<String>) -> Failure {
    let message = message.into();
    Failure { kind, message }
}

fn refuse<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(failure("ValueError", message))
}

/// Any desktop account may ask, so a layer of secrets it cannot read is skipped, not an error.
fn config() -> Result<toml::Value, Failure> {
    match mios_resolver::resolve_merged_readable(None, false) {
        Ok((config, _)) if at(&config, "os_control").is_none_or(toml::Value::is_table) => {
            Ok(config)
        }
        Ok(_) => refuse("[os_control] must be a table"),
        Err(_) => refuse("the layered mios.toml cannot be read"),
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether [os_control].executor_transport is windows-interop; false is plain http.
pub fn uses_windows_interop() -> Result<bool, Failure> {
    match at(&config()?, "os_control.executor_transport").map(toml::Value::as_str) {
        None | Some(Some("http")) => Ok(false),
        Some(Some("windows-interop")) => Ok(true),
        _ => refuse("OS-control executor transport must be http or windows-interop"),
    }
}

/// The layered endpoint, else the loopback service port; never a router.
pub fn executor_endpoint() -> Result<String, Failure> {
    let config = config()?;
    let named = match (
        env("MIOS_OSCONTROL_EXECUTOR"),
        at(&config, "os_control.executor_endpoint"),
    ) {
        (Some(named), _) => named,
        (None, None) => String::new(),
        (None, Some(toml::Value::String(named))) => named.clone(),
        _ => return refuse("OS-control executor endpoint must be a URL"),
    };
    if !named.is_empty() {
        return checked_endpoint(&named);
    }
    match at(&config, "ports.oscontrol").and_then(toml::Value::as_integer) {
        Some(port @ 1..=65535) => Ok(format!("http://127.0.0.1:{port}")),
        _ => refuse("SSOT ports.oscontrol must be a valid TCP port"),
    }
}

fn checked_endpoint(named: &str) -> Result<String, Failure> {
    let endpoint = named.trim().trim_end_matches('/');
    match split_url(endpoint) {
        Some((_, "", "")) => Ok(endpoint.to_owned()),
        _ => {
            refuse("OS-control endpoint must be an HTTP URL without credentials, query or fragment")
        }
    }
}

/// Host, query and fragment of an HTTP URL that has a host, no credentials and no bad port.
fn split_url(url: &str) -> Option<(&str, &str, &str)> {
    if url.contains(|c| c < '!' || c == '"' || c == '\\') {
        return None;
    }
    let (rest, fragment) = url.split_once('#').unwrap_or((url, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (scheme, rest) = rest.split_once("://")?;
    let place = rest.split('/').next()?;
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str())
        || !place.is_ascii()
        || place.contains('@')
    {
        return None;
    }
    let (host, port) = if let Some(rest) = place.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        host.parse::<Ipv6Addr>().ok()?;
        (
            host,
            if tail.is_empty() {
                ""
            } else {
                tail.strip_prefix(':')?
            },
        )
    } else {
        place.split_once(':').unwrap_or((place, ""))
    };
    let port_ok = port.is_empty()
        || port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p != 0);
    (port_ok && !host.is_empty() && !host.contains(['[', ']'])).then_some((host, query, fragment))
}

fn truthy(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null) => false,
        Some(Json::Bool(value)) => *value,
        Some(Json::Int(value)) => *value != 0,
        Some(Json::Float(value)) => *value != 0.0,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
    }
}

/// The nested `verdict` object, None when absent or null; `refusal` is said of anything else.
fn nested<'a>(response: &'a Json, refusal: &str) -> Result<Option<&'a Json>, Failure> {
    match response.get("verdict") {
        None | Some(Json::Null) => Ok(None),
        Some(nested @ Json::Dict(_)) => Ok(Some(nested)),
        _ => refuse(refusal),
    }
}

/// Require literal positive booleans and reject contradictory success fields.
pub fn require_verdict(response: Json, required: Option<&str>) -> Result<Json, Failure> {
    const VERDICTS: [&str; 4] = ["ok", "verified", "launched", "success"];
    const YES: Json = Json::Bool(true);
    if !matches!(response, Json::Dict(_)) {
        return refuse("executor response must be a JSON object");
    }
    if VERDICTS.iter().all(|key| response.get(key).is_none()) {
        return refuse("executor response has no success verdict");
    }
    if let Some(key) = required.filter(|key| response.get(key) != Some(&YES)) {
        return refuse(format!("executor did not confirm {key}"));
    }
    let denied = |object: &Json, key: &str| object.get(key).is_some_and(|value| *value != YES);
    if let Some(key) = VERDICTS.iter().find(|key| denied(&response, key)) {
        return refuse(format!("executor verdict {key} is not literal true"));
    }
    if denied(&response, "fired") {
        return refuse("executor fired verdict contradicts success");
    }
    if truthy(response.get("error")) {
        return refuse("executor returned an error with a success verdict");
    }
    if let Some(inner) = nested(&response, "executor nested verdict must be a JSON object")? {
        if let Some(key) = VERDICTS.iter().find(|key| denied(inner, key)) {
            return refuse(format!("executor nested verdict {key} contradicts success"));
        }
    }
    Ok(response)
}

/// The program is constant: the URL, method and payload enter only as JSON on stdin, so no
/// caller data is evaluated as PowerShell or shown on its argv.
const WINDOWS_HTTP_SCRIPT: &str = r"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
try {
    $inputRequest = [Console]::In.ReadToEnd() | ConvertFrom-Json
    $uri = [Uri]$inputRequest.url
    if (-not $uri.IsAbsoluteUri -or -not $uri.IsLoopback -or
        $uri.Scheme -notin @('http', 'https') -or $uri.UserInfo -or $uri.Fragment) {
        throw 'Invalid loopback executor URL'
    }
    $request = [System.Net.HttpWebRequest]::Create($uri)
    $request.AllowAutoRedirect = $false
    $request.Proxy = $null
    $request.Method = [string]$inputRequest.method
    $request.Timeout = [int]$inputRequest.timeout_ms
    $request.ReadWriteTimeout = [int]$inputRequest.timeout_ms
    if ($null -ne $inputRequest.body) {
        $bytes = [System.Text.Encoding]::UTF8.GetBytes([string]$inputRequest.body)
        $request.ContentType = 'application/json'
        $request.ContentLength = $bytes.Length
        $stream = $request.GetRequestStream()
        try { $stream.Write($bytes, 0, $bytes.Length) }
        finally { $stream.Dispose() }
    }
    try { $response = $request.GetResponse() }
    catch [System.Net.WebException] {
        if ($null -eq $_.Exception.Response) { throw }
        $response = $_.Exception.Response
    }
    try {
        $reader = New-Object System.IO.StreamReader($response.GetResponseStream(), [System.Text.Encoding]::UTF8)
        try { $body = $reader.ReadToEnd() }
        finally { $reader.Dispose() }
        [Console]::Out.Write((@{status = [int]$response.StatusCode; body = $body} | ConvertTo-Json -Compress))
    }
    finally { $response.Dispose() }
}
catch {
    [Console]::Error.Write('OS-control Windows interop transport failed')
    exit 1
}
";

/// The argv prefix that runs a WSL-mounted Windows executable: empty when this process can run
/// it, else non-interactive sudo to [os_control].windows_interop_user ("auto" is the drvfs owner,
/// the only account WSL lets run it by default). This grants nothing: sudo must already allow it.
pub fn windows_interop_prefix(executable: &str) -> Result<Vec<String>, Failure> {
    let path = std::ffi::CString::new(executable.as_bytes())
        .or_else(|_| refuse("a Windows executable path cannot hold a NUL"))?;
    // SAFETY: access(2) on a NUL-terminated path.
    if unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0 {
        return Ok(Vec::new());
    }
    match at(&config()?, "os_control.windows_interop_user") {
        None => Ok(Vec::new()),
        Some(toml::Value::String(user)) if user.is_empty() => Ok(Vec::new()),
        Some(toml::Value::String(user)) => sudo_prefix(executable, user),
        _ => refuse("Windows interop user must be auto or an existing non-root account name"),
    }
}

fn sudo_prefix(executable: &str, user: &str) -> Result<Vec<String>, Failure> {
    let named = regex::Regex::new(r"\A[A-Za-z_][A-Za-z0-9_.-]*[$]?\z");
    if !named.is_ok_and(|pattern| pattern.is_match(user)) {
        return refuse("Windows interop user must be auto or an existing non-root account name");
    }
    let file = std::fs::metadata(executable).ok();
    let Some((name, uid, gid)) = (match (user, &file) {
        ("auto", None) => None,
        ("auto", Some(file)) => account(&file.uid().to_string()),
        _ => account(user),
    }) else {
        return refuse("Windows interop user must be auto or an existing non-root account");
    };
    if uid == 0 {
        return refuse("Windows interop user must not be root");
    }
    // SAFETY: geteuid(2) cannot fail.
    if unsafe { libc::geteuid() } == uid {
        return Ok(Vec::new());
    }
    let can_execute = file.is_some_and(|file| {
        let bit = if file.uid() == uid {
            0o100
        } else if file.gid() == gid {
            0o010
        } else {
            match in_group(&name, file.gid()) {
                Some(true) => 0o010,
                Some(false) => 0o001,
                None => 0,
            }
        };
        file.mode() & bit != 0
    });
    if !can_execute {
        return refuse(format!(
            "Windows interop user {name} cannot execute {executable}; \
             set [os_control].windows_interop_user to auto or to the account that owns it"
        ));
    }
    Ok(["sudo", "-n", "-u", &name, "--"].map(String::from).into())
}

/// Name, uid and gid of a login name or uid. getent, because a static binary has no NSS and
/// would miss the accounts an image keeps outside /etc/passwd.
fn account(key: &str) -> Option<(String, u32, u32)> {
    let row = output("getent", &["passwd", key])?;
    let mut fields = row.trim_end().split(':');
    let name = fields.next()?.to_owned();
    let (uid, gid) = (fields.nth(1)?, fields.next()?);
    Some((name, uid.parse().ok()?, gid.parse().ok()?))
}

/// None when the groups cannot be listed.
fn in_group(name: &str, gid: u32) -> Option<bool> {
    let ids = output("id", &["-G", "--", name])?;
    Some(ids.split_whitespace().any(|id| id == gid.to_string()))
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let done = Command::new(program).args(args).output().ok()?;
    done.status
        .success()
        .then(|| String::from_utf8(done.stdout).ok())?
}

fn interop_json(
    executable: &str,
    url: &str,
    method: &str,
    data: Option<&Json>,
    timeout: Duration,
) -> Result<Json, Failure> {
    let loopback = split_url(url).is_some_and(|(host, _, fragment)| {
        fragment.is_empty()
            && (host.eq_ignore_ascii_case("localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
    });
    if !loopback {
        return refuse(
            "Windows interop requires a loopback HTTP URL without credentials or fragment",
        );
    }
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_alphabetic())
        || timeout.is_zero()
        || timeout > Duration::from_secs(2_147_483)
    {
        return refuse("Windows interop requires a valid HTTP method and positive timeout");
    }
    let request = Json::Dict(vec![
        ("url".into(), Json::Str(url.into())),
        ("method".into(), Json::Str(method.into())),
        (
            "timeout_ms".into(),
            Json::Int(timeout.as_nanos().div_ceil(1_000_000) as i64),
        ),
        (
            "body".into(),
            data.map_or(Json::Null, |data| Json::Str(data.dumps(false, true))),
        ),
    ])
    .dumps(false, true);
    let script: Vec<u8> = WINDOWS_HTTP_SCRIPT
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut argv = windows_interop_prefix(executable)?;
    argv.extend(
        [
            executable,
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
        ]
        .map(String::from),
    );
    argv.push(base64::engine::general_purpose::STANDARD.encode(script));
    // support::run waits for every holder of the pipes, and killing sudo leaves its child holding
    // them, so the wait is bounded here; the margin lets run() kill the child first.
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = send.send(support::run(&argv, Some(request.as_bytes()), Some(timeout)));
    });
    let done = match receive.recv_timeout(timeout + Duration::from_millis(250)) {
        Ok(Ok(done)) if !done.timed_out => done,
        Ok(Err(_)) => return refuse("Windows interop executor transport is unavailable"),
        _ => {
            return Err(failure(
                "TimeoutError",
                "Windows interop executor request timed out",
            ))
        }
    };
    if done.code != 0 {
        return refuse("Windows interop executor request failed");
    }
    let envelope = parse(&done.stdout);
    let field = |key| envelope.as_ref().and_then(|envelope| envelope.get(key));
    let (Some(Json::Int(status)), Some(Json::Str(body))) = (field("status"), field("body")) else {
        return refuse("Windows interop executor returned an invalid response");
    };
    if !(200..300).contains(status) {
        return refuse(format!("executor HTTP status {status}"));
    }
    parse(body.as_bytes()).ok_or_else(|| {
        failure(
            "ValueError",
            "Windows interop executor returned invalid JSON",
        )
    })
}

fn parse(bytes: &[u8]) -> Option<Json> {
    Json::parse(std::str::from_utf8(bytes).ok()?).ok()
}

/// The http_proxy that applies to `place`, a host with or without a port. HTTPS_PROXY and ALL_PROXY never carry an http request:
/// a desktop that sets them for the web must still reach its own executor.
fn http_proxy(place: &str, read: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |lower: &str, upper| read(lower).or_else(|| read(upper));
    let proxy = set("http_proxy", "HTTP_PROXY").filter(|proxy| !proxy.is_empty())?;
    let excluded = set("no_proxy", "NO_PROXY").unwrap_or_default();
    let place = place.to_ascii_lowercase();
    let host = place
        .rsplit_once(':')
        .map_or(place.as_str(), |(host, port)| {
            if port.bytes().all(|b| b.is_ascii_digit()) {
                host
            } else {
                &place
            }
        });
    let covers = |name: &str| {
        let name = name.trim().trim_start_matches('.').to_ascii_lowercase();
        !name.is_empty()
            && [host, &place].iter().any(|own| {
                own.strip_suffix(&name)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            })
    };
    (excluded.trim() != "*" && !excluded.split(',').any(covers)).then_some(proxy)
}

/// support::http, except that a plain http request heeds only http_proxy.
fn send(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> support::Outcome<support::Reply> {
    let (scheme, rest) = url.split_once("://").ok_or("not a URL")?;
    if !scheme.eq_ignore_ascii_case("http") {
        let url = format!("{}://{rest}", scheme.to_ascii_lowercase());
        return support::http(method, &url, headers, body, timeout);
    }
    split_url(url).ok_or("not a usable URL")?;
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let proxy = http_proxy(place, |name| std::env::var(name).ok())
        .map(|proxy| ureq::Proxy::new(&proxy))
        .transpose()?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .proxy(proxy)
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
    let status = response.status().as_u16();
    let body = response.body_mut().with_config().limit(256 << 20);
    let body = body.read_to_vec()?;
    Ok(support::Reply { status, body })
}

fn direct_json(
    url: &str,
    method: &str,
    data: Option<&Json>,
    timeout: Duration,
) -> Result<Json, Failure> {
    let body = data.map(|data| data.dumps(false, true));
    let headers: &[_] = match body {
        Some(_) => &[("Content-Type", "application/json")],
        None => &[],
    };
    let bytes = body.as_deref().map(str::as_bytes);
    let reply =
        send(method, url, headers, bytes, timeout).map_err(|error| match error.downcast_ref() {
            Some(ureq::Error::Timeout(_)) => failure("TimeoutError", "executor request timed out"),
            _ => failure("URLError", "executor request failed"),
        })?;
    if !(200..300).contains(&reply.status) {
        let message = format!("executor HTTP status {}", reply.status);
        return Err(failure("HTTPError", message));
    }
    parse(&reply.body).ok_or_else(|| failure("JSONDecodeError", "executor returned invalid JSON"))
}

fn fetch(url: &str, method: &str, data: Option<&Json>, timeout: Duration) -> Result<Json, Failure> {
    if !uses_windows_interop()? {
        return direct_json(url, method, data, timeout);
    }
    let executable = env("MIOS_WINDOWS_PWSH").unwrap_or_else(|| {
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe".to_owned()
    });
    interop_json(&executable, url, method, data, timeout)
}

/// One executor call whose response must carry a success verdict (`required` names one).
pub fn request_json(
    url: &str,
    method: &str,
    data: Option<&Json>,
    timeout: Duration,
    required: Option<&str>,
) -> Result<Json, Failure> {
    require_verdict(fetch(url, method, data, timeout)?, required)
}

/// Launch, keeping dispatch evidence apart from the broker's window verdict: the reply gains
/// `dispatched`, `confirmed` and `status`. Only this contract accepts an unconfirmed dispatch, so
/// callers must read `confirmed`. A missing or contradictory receipt is unknown, not a failure.
pub fn request_launch(url: &str, data: &Json, timeout: Duration) -> Result<Json, Failure> {
    launch_receipt(fetch(url, "POST", Some(data), timeout)?)
}

fn launch_receipt(body: Json) -> Result<Json, Failure> {
    let (Some(&Json::Bool(fired)), Some(&Json::Bool(launched))) =
        (body.get("fired"), body.get("launched"))
    else {
        return refuse("executor launch receipt requires literal booleans");
    };
    if launched && !fired {
        return refuse("executor window verdict contradicts dispatch");
    }
    let fits = |key: &&str| match body.get(key) {
        None => true,
        Some(Json::Bool(value)) => *value || !launched,
        _ => false,
    };
    if !["ok", "success", "verified"].iter().all(fits) {
        return refuse("executor launch verdict is contradictory");
    }
    let inner = nested(&body, "executor nested launch verdict must be an object")?
        .and_then(|inner| inner.get("launched"));
    if inner.is_some_and(|value| *value != Json::Bool(launched)) {
        return refuse("executor nested launch verdict is contradictory");
    }
    if launched && truthy(body.get("error")) || fired && truthy(body.get("fire_error")) {
        return refuse("executor launch error contradicts its verdict");
    }
    let text = |key| body.get(key).and_then(Json::as_str);
    let unresolved = text("failure_kind") == Some("unresolved");
    let explained = match (
        text("target"),
        text("resolution"),
        body.get("native_error_code"),
    ) {
        (Some(""), Some("empty"), None | Some(Json::Null)) => true,
        (Some(target), Some("unresolved_name"), Some(Json::Int(2))) => !target.is_empty(),
        _ => false,
    };
    if unresolved && (fired || !explained) {
        return refuse("executor unresolved verdict contradicts dispatch or resolution");
    }
    let status = match (launched, fired, unresolved) {
        (true, ..) => "confirmed",
        (_, true, _) => "dispatched_unconfirmed",
        (.., true) => "unresolved",
        _ => "not_dispatched",
    };
    let Json::Dict(mut rows) = body else {
        return refuse("executor launch receipt must be an object");
    };
    for (key, value) in [
        ("dispatched", Json::Bool(fired)),
        ("confirmed", Json::Bool(launched)),
        ("status", Json::Str(status.into())),
    ] {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
    Ok(Json::Dict(rows))
}

fn main(args: &[String]) -> i32 {
    let done = match args {
        [verb] if verb == "endpoint" => executor_endpoint().and_then(|endpoint| {
            writeln!(std::io::stdout(), "{endpoint}")
                .map_err(|_| failure("BrokenPipeError", "stdout is closed"))
        }),
        [verb] if verb == "health" => executor_endpoint().and_then(|endpoint| {
            let url = endpoint + "/health";
            request_json(&url, "GET", None, Duration::from_secs(3), Some("ok")).map(drop)
        }),
        _ => refuse("usage: mios_oscontrol_client.py endpoint|health"),
    };
    // The kind alone: a message or a remote body could hold what the caller must not log.
    done.map_or_else(
        |error| {
            let _ = writeln!(
                std::io::stderr(),
                "OS-control contract failed: {}",
                error.kind
            );
            1
        },
        |()| 0,
    )
}

pub const TOOLS: &[crate::Tool] = &[("mios_oscontrol_client.py", main)];

#[cfg(test)]
mod tests {
    use super::*;

    fn told<T: std::fmt::Debug>(result: Result<T, Failure>) -> String {
        result.unwrap_err().message
    }

    #[test]
    fn a_verdict_must_be_literal_and_consistent() {
        let ask = |text: &str, required| require_verdict(Json::parse(text).unwrap(), required);
        assert!(ask(
            r#"{"ok":true,"error":"","verdict":{"launched":true}}"#,
            Some("ok")
        )
        .is_ok());
        for (text, required, said) in [
            ("[]", None, "executor response must be a JSON object"),
            (
                r#"{"fired":true}"#,
                None,
                "executor response has no success verdict",
            ),
            (
                r#"{"success":true}"#,
                Some("ok"),
                "executor did not confirm ok",
            ),
            (
                r#"{"ok":1}"#,
                None,
                "executor verdict ok is not literal true",
            ),
            (
                r#"{"ok":true,"fired":null}"#,
                None,
                "executor fired verdict contradicts success",
            ),
            (
                r#"{"ok":true,"error":"x"}"#,
                None,
                "executor returned an error with a success verdict",
            ),
            (
                r#"{"ok":true,"verdict":[]}"#,
                None,
                "executor nested verdict must be a JSON object",
            ),
            (
                r#"{"ok":true,"verdict":{"ok":false}}"#,
                None,
                "executor nested verdict ok contradicts success",
            ),
        ] {
            assert_eq!(told(ask(text, required)), said);
        }
    }

    #[test]
    fn a_launch_receipt_keeps_dispatch_apart_from_the_window() {
        let read = |text: &str| launch_receipt(Json::parse(text).unwrap());
        for (text, status) in [
            (r#"{"fired":true,"launched":true}"#, "confirmed"),
            (
                r#"{"fired":true,"launched":false,"ok":false,"error":"no window"}"#,
                "dispatched_unconfirmed",
            ),
            (r#"{"fired":false,"launched":false}"#, "not_dispatched"),
            (
                r#"{"fired":false,"launched":false,"failure_kind":"unresolved","target":"x","resolution":"unresolved_name","native_error_code":2}"#,
                "unresolved",
            ),
        ] {
            assert_eq!(
                read(text).unwrap().get("status"),
                Some(&Json::Str(status.into()))
            );
        }
        assert_eq!(
            read(r#"{"status":"old","fired":true,"launched":false}"#)
                .unwrap()
                .dumps(false, true),
            r#"{"status": "dispatched_unconfirmed", "fired": true, "launched": false, "dispatched": true, "confirmed": false}"#
        );
        for text in [
            "[]",
            r#"{"fired":1,"launched":false}"#,
            r#"{"fired":false,"launched":true}"#,
            r#"{"fired":true,"launched":true,"ok":false}"#,
            r#"{"fired":true,"launched":false,"verdict":{"launched":true}}"#,
            r#"{"fired":true,"launched":false,"fire_error":"x"}"#,
            r#"{"fired":false,"launched":false,"failure_kind":"unresolved","target":"x","resolution":"empty"}"#,
        ] {
            assert!(read(text).is_err(), "{text}");
        }
    }

    #[test]
    fn an_endpoint_is_a_plain_http_url() {
        assert_eq!(
            checked_endpoint(" http://[::1]:8950// ").unwrap(),
            "http://[::1]:8950"
        );
        for url in [
            "ftp://h",
            "http:///x",
            "http://u:p@h",
            "http://u@h",
            "http://h/?q",
            "http://h/#f",
            "http://h:0",
            "http://h:65536",
            "http://h:+80",
            "http://[::1]x",
            "http://h/a b",
            "http://h\\x",
            "h:80",
        ] {
            assert!(checked_endpoint(url).is_err(), "{url}");
        }
    }

    #[test]
    fn only_http_proxy_carries_a_plain_request() {
        let ask = |host: &str, set: &[(&str, &str)]| {
            http_proxy(host, |name| {
                set.iter()
                    .find(|row| row.0 == name)
                    .map(|row| row.1.to_owned())
            })
            .is_some()
        };
        let proxy = ("HTTP_PROXY", "http://p:1");
        assert!(ask("h", &[proxy]));
        assert!(!ask("h", &[("HTTPS_PROXY", "p"), ("ALL_PROXY", "p")]));
        assert!(!ask("h", &[proxy, ("http_proxy", "")]));
        assert!(!ask("h", &[proxy, ("no_proxy", "*")]));
        assert!(!ask("a.H", &[proxy, ("NO_PROXY", "x, .h")]));
        assert!(ask("ah", &[proxy, ("no_proxy", "h,,")]));
        assert!(!ask("h:80", &[proxy, ("no_proxy", "h")]));
        assert!(!ask("h:80", &[proxy, ("no_proxy", "h:80")]));
        assert!(ask("h:80", &[proxy, ("no_proxy", "h:81")]));
    }

    /// A stand-in for powershell.exe. A child writes it, so no other test's fork holds it open.
    fn stub(folder: &tempfile::TempDir, body: &str) -> String {
        let path = folder.path().join("pwsh").display().to_string();
        let made = Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$1" >"$0" && chmod 755 "$0""#,
                &path,
                body,
            ])
            .status();
        assert!(made.unwrap().success());
        path
    }

    #[test]
    fn interop_sends_the_payload_on_stdin_only() {
        let folder = tempfile::tempdir().unwrap();
        let program = stub(
            &folder,
            r#"printf '%s ' "$@" >"$0.argv"; cat >"$0.stdin"; printf '{"status":200,"body":"{\\"ok\\":true}"}'"#,
        );
        let data = Json::parse(r#"{"a":"é","n":1.5}"#).unwrap();
        let limit = Duration::from_secs(20);
        let reply = interop_json(
            &program,
            "http://localhost:9/a?b=1",
            "POST",
            Some(&data),
            limit,
        );
        assert_eq!(reply.unwrap(), Json::parse(r#"{"ok":true}"#).unwrap());
        assert_eq!(
            std::fs::read_to_string(format!("{program}.stdin")).unwrap(),
            r#"{"url": "http://localhost:9/a?b=1", "method": "POST", "timeout_ms": 20000, "body": "{\"a\": \"\\u00e9\", \"n\": 1.5}"}"#
        );
        let argv = std::fs::read_to_string(format!("{program}.argv")).unwrap();
        assert!(argv.starts_with(
            "-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand CgAkAEUA"
        ));
        assert!(!argv.contains("localhost"));
    }

    #[test]
    fn interop_failures_say_nothing_the_remote_said() {
        let folder = tempfile::tempdir().unwrap();
        let ask = |body: &str, url: &str, limit| {
            interop_json(
                &stub(&folder, body),
                url,
                "GET",
                None,
                Duration::from_millis(limit),
            )
        };
        let url = "http://127.0.0.1:9/";
        for (body, said) in [
            (
                "echo secret >&2; exit 3",
                "Windows interop executor request failed",
            ),
            (
                "echo secret",
                "Windows interop executor returned an invalid response",
            ),
            (
                r#"echo '{"status":500,"body":"secret"}'"#,
                "executor HTTP status 500",
            ),
            (
                r#"echo '{"status":200,"body":"secret"}'"#,
                "Windows interop executor returned invalid JSON",
            ),
        ] {
            assert_eq!(told(ask(body, url, 20_000)), said);
        }
        assert!(told(ask("", "http://10.0.0.1:9/", 20_000)).contains("loopback"));
        // The stub's own child outlives it and holds the pipes.
        let start = std::time::Instant::now();
        assert_eq!(
            ask("sleep 5; :", url, 200).unwrap_err().kind,
            "TimeoutError"
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn http_replies_need_a_2xx_and_json() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/launch", server.server_addr());
        let worker = std::thread::spawn(move || {
            for (status, body) in [(200, r#"{"ok":true}"#), (404, "{}"), (200, "nope")] {
                let mut request = server.recv().unwrap();
                let mut sent = String::new();
                request.as_reader().read_to_string(&mut sent).unwrap();
                assert_eq!(sent, r#"{"app": "x"}"#);
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let data = Json::parse(r#"{"app":"x"}"#).unwrap();
        let ask = || direct_json(&url, "POST", Some(&data), Duration::from_secs(5));
        assert_eq!(ask().unwrap(), Json::parse(r#"{"ok":true}"#).unwrap());
        assert_eq!(told(ask()), "executor HTTP status 404");
        assert_eq!(ask().unwrap_err().kind, "JSONDecodeError");
        worker.join().unwrap();
        assert_eq!(ask().unwrap_err().kind, "URLError");
    }

    #[test]
    fn interop_never_runs_as_root_or_an_unknown_account() {
        let folder = tempfile::tempdir().unwrap();
        let program = stub(&folder, "");
        for (user, said) in [
            ("root", "Windows interop user must not be root"),
            (
                "no-such-user",
                "Windows interop user must be auto or an existing non-root account",
            ),
            (
                "a b",
                "Windows interop user must be auto or an existing non-root account name",
            ),
            (
                "-u",
                "Windows interop user must be auto or an existing non-root account name",
            ),
        ] {
            assert_eq!(told(sudo_prefix(&program, user)), said);
        }
    }
}
