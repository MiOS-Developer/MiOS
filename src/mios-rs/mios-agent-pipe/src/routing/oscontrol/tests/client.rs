// AI-hint: Tests of the calls to a desktop executor, over HTTP and through a Windows program, in a process with its own settings.
// AI-related: src/mios-rs/mios-runtime/src/shared/mios_oscontrol_client.rs, src/mios-rs/mios-agent-pipe/src/routing/oscontrol.rs, usr/libexec/mios/mios-windows
use super::*;
use axum::extract::State;
use base64::Engine;
use mios_runtime::{shared::mios_oscontrol_client as client, support::Json as Data};
use std::{
    ffi::CString,
    fs,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::chown, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

/// What the executor answers to everything but /health when `healthy` is set, and the method, path and body it was sent.
#[derive(Default)]
struct Executor {
    healthy: Mutex<bool>,
    reply: Mutex<(u16, String)>,
    sent: Mutex<Vec<(String, String, String)>>,
}

/// Stands in for the Windows program and for sudo: keeps its arguments and input, and answers as told.
const PROGRAM: &str = r#"#!/bin/sh
d=@DIR@
echo "${0##*/}" >>"$d/calls"
printf '%s\n' "$@" >"$d/argv"
cat >"$d/stdin"
[ ! -e "$d/slow" ] || exec sleep 5
cat "$d/stdout"
echo "private executor diagnostic" >&2
exit "$(cat "$d/code")"
"#;
/// The accounts: `peer`, `grouped` and `fixture_actor` are neighbours of the one that runs this, and `grouped` is in its group.
const GETENT: &str = r#"#!/bin/sh
me=$(id -u); peer=$((me + 1))
case $2 in
root | root_alias | 0) echo "$2:x:0:0::/:/bin/sh" ;;
self | "$me") echo "self:x:$me:$me::/:/bin/sh" ;;
peer | grouped | fixture_actor) echo "$2:x:$peer:$peer::/:/bin/sh" ;;
"$peer") echo "peer:x:$peer:$peer::/:/bin/sh" ;;
*) exit 2 ;;
esac
"#;
const ID: &str = r#"#!/bin/sh
[ "$1" = -G ] || exec @ID@ "$@"
[ "$3" = grouped ] && @ID@ -g || echo 4242
"#;

struct Fixture {
    dir: PathBuf,
    program: String,
    url: String,
    executor: Arc<Executor>,
}

impl Fixture {
    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }
    fn settings(&self, text: &str) {
        self.write("vendor.toml", text);
    }
    fn interop(&self, more: &str) {
        self.settings(&format!(
            "[os_control]\nexecutor_transport = 'windows-interop'\n{more}"
        ));
    }
    fn answers(&self, status: u16, body: &str) {
        *self.executor.reply.lock().unwrap() = (status, body.to_owned());
    }
    /// The Windows program's exit code and output.
    fn prints(&self, code: i32, text: &str) {
        self.write("code", &code.to_string());
        self.write("stdout", text);
    }
    fn relays(&self, status: u16, body: &str) {
        self.prints(0, &json!({"status": status, "body": body}).to_string());
    }
    fn mode(&self, mode: u32) {
        fs::set_permissions(&self.program, PermissionsExt::from_mode(mode)).unwrap();
    }
    /// The programs started and the requests received since the last call.
    fn used(&self) -> (String, usize) {
        let calls = self.read("calls").trim().replace('\n', " ");
        let _ = fs::remove_file(self.dir.join("calls"));
        let sent = std::mem::take(&mut *self.executor.sent.lock().unwrap());
        (calls, sent.len())
    }
}

fn data(value: &Value) -> Data {
    Data::parse(&value.to_string()).unwrap()
}
fn value(data: Data) -> Value {
    serde_json::to_value(data).unwrap()
}
type Answer = Result<Value, client::Failure>;
fn get(url: &str, required: Option<&str>) -> Answer {
    client::request_json(url, "GET", None, Duration::from_secs(20), required).map(value)
}
fn launch(url: &str) -> Answer {
    let app = data(&json!({"app": "Fixture"}));
    client::request_launch(url, &app, Duration::from_secs(20)).map(value)
}

/// The settings files, the programs and the account an executor call uses belong to the process, so this test runs its
/// cases in a process of its own.
#[test]
fn the_executor_is_believed_only_when_it_says_so() {
    if let Some(dir) = std::env::var_os("MIOS_TEST_EXECUTOR") {
        let threads = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build();
        return threads.unwrap().block_on(cases(dir.into()));
    }
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let programs = at("bin").into_os_string().into_string().unwrap();
    let path = format!("{programs}:{}", std::env::var("PATH").unwrap());
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "--nocapture"])
        .arg("routing::oscontrol::tests::client::the_executor_is_believed_only_when_it_says_so")
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir.path())
        .env("MIOS_TEST_EXECUTOR", dir.path())
        .env("MIOS_WINDOWS_PWSH", at("bin/pwsh"))
        .env("MIOS_RESOLVER_NATIVE", "0");
    for tier in ["vendor", "host", "user"] {
        let name = format!("MIOS_{}_TOML", tier.to_uppercase());
        child
            .env(format!("{name}_D"), at(&format!("{tier}.d")))
            .env(name, at(&format!("{tier}.toml")));
    }
    let done = child.output().unwrap();
    let said = String::from_utf8_lossy(&done.stdout);
    let why = String::from_utf8_lossy(&done.stderr);
    assert!(
        done.status.success() && said.contains("1 passed"),
        "{said}{why}"
    );
    // Written past the test harness, which hides what a passed test prints.
    for skipped in why.lines().filter(|line| line.starts_with("SKIPPED")) {
        writeln!(std::io::stderr(), "{skipped}").unwrap();
    }
}

async fn cases(dir: PathBuf) {
    let executor = Arc::new(Executor::default());
    let answer = |State(held): State<Arc<Executor>>,
                  method: axum::http::Method,
                  uri: axum::http::Uri,
                  body: String| async move {
        let request = (method.to_string(), uri.path().to_owned(), body);
        held.sent.lock().unwrap().push(request);
        if uri.path() == "/health" && *held.healthy.lock().unwrap() {
            return (StatusCode::OK, r#"{"ok":true}"#.to_owned());
        }
        let (status, text) = held.reply.lock().unwrap().clone();
        (StatusCode::from_u16(status).unwrap(), text)
    };
    let routes = axum::Router::new().fallback(answer);
    let url = serve(routes.with_state(executor.clone())).await;
    let real = std::env::var("PATH").unwrap();
    let real = real.split(':').map(|folder| Path::new(folder).join("id"));
    let real = real.into_iter().find(|id| id.exists()).unwrap();
    fs::create_dir(dir.join("bin")).unwrap();
    for (name, text) in [
        ("pwsh", PROGRAM),
        ("sudo", PROGRAM),
        ("getent", GETENT),
        ("id", ID),
    ] {
        let text = text.replace("@DIR@", dir.to_str().unwrap());
        let path = dir.join("bin").join(name);
        fs::write(&path, text.replace("@ID@", real.to_str().unwrap())).unwrap();
        fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let program = dir.join("bin/pwsh").to_str().unwrap().to_owned();
    let held = Fixture {
        dir,
        program,
        url,
        executor,
    };
    the_launcher_tells_the_receipt(&held);
    let theirs = give_up_root(&held);
    settings_name_the_executor(&held);
    http_answers(&held);
    launch_receipts(&held);
    windows_program(&held).await;
    accounts(&held, theirs);
}

/// The shell launcher answers with the executor's own receipt, and exits 0 only when its window was confirmed.
fn the_launcher_tells_the_receipt(held: &Fixture) {
    held.settings("[ports]\noscontrol = 9659\n");
    *held.executor.healthy.lock().unwrap() = true;
    let unresolved = |target: &str| {
        json!({"fired": false, "launched": false, "failure_kind": "unresolved", "target": target,
            "resolution": "unresolved_name", "native_error_code": 2})
    };
    for (status, body, code, told) in [
        (
            200,
            json!({"launched": true, "fired": true}),
            0,
            "confirmed",
        ),
        (
            200,
            json!({"fired": true, "launched": false}),
            69,
            "dispatched_unconfirmed",
        ),
        (200, unresolved("https://example.invalid"), 1, "unresolved"),
        (200, unresolved("Missing"), 1, "unresolved"),
        (200, json!({"received": true}), 69, "unknown"),
        (200, json!({"launched": "false"}), 69, "unknown"),
        (500, json!({"launched": true}), 69, "unknown"),
    ] {
        held.answers(status, &body.to_string());
        let done = Command::new("bash")
            .arg(repository().join("usr/libexec/mios/mios-windows"))
            .args(["launch", "https://example.invalid"])
            .env("MIOS_OSCONTROL_EXECUTOR", &held.url)
            .output()
            .unwrap();
        let why = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(code), "{body}: {why}");
        let said = String::from_utf8(done.stdout).unwrap();
        let last: Value = serde_json::from_str(said.trim().lines().last().unwrap()).unwrap();
        assert_eq!(last["status"], told, "{body}");
        assert_eq!(last["confirmed"] == true, code == 0, "{body}");
        assert_eq!(last["dispatched"] == true, body["fired"] == true, "{body}");
        assert_eq!(held.used().1, 2, "{body}");
    }
    *held.executor.healthy.lock().unwrap() = false;
}

/// Root may do everything, so its cases would show nothing. True when a file of another account could be made.
fn give_up_root(held: &Fixture) -> bool {
    // SAFETY: geteuid(2) cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return false;
    }
    let theirs = held.dir.join("theirs");
    fs::write(&theirs, "").unwrap();
    fs::set_permissions(&theirs, PermissionsExt::from_mode(0o500)).unwrap();
    chown(&theirs, Some(65534), Some(65534)).unwrap();
    for folder in [held.dir.clone(), held.dir.join("bin")] {
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap().path();
            if entry != theirs {
                chown(&entry, Some(65533), Some(65533)).unwrap();
            }
        }
    }
    let dir = CString::new(held.dir.as_os_str().as_bytes()).unwrap();
    // SAFETY: plain system calls on a path that ends in NUL; this process runs nothing but these cases.
    unsafe {
        assert_eq!(libc::chown(dir.as_ptr(), 65533, 65533), 0);
        assert_eq!(libc::setgroups(0, std::ptr::null()), 0);
        assert_eq!(libc::setgid(65533), 0);
        assert_eq!(libc::setuid(65533), 0);
    }
    true
}

fn settings_name_the_executor(held: &Fixture) {
    let endpoint = || client::executor_endpoint().ok();
    let plain = "[ports]\noscontrol = 9659\n";
    let named = |url: &str| format!("{plain}[os_control]\nexecutor_endpoint = '{url}'\n");
    for (text, url) in [
        (plain.to_owned(), Some("http://127.0.0.1:9659")),
        (
            named("http://localhost:9660/"),
            Some("http://localhost:9660"),
        ),
        ("[ports]\noscontrol = false".into(), None),
        ("[ports]\noscontrol = 0".into(), None),
        ("[ports]\noscontrol = 65536".into(), None),
        ("[ports]\noscontrol = '8950'".into(), None),
        ("[ports]\n".into(), None),
    ] {
        held.settings(&text);
        assert_eq!(endpoint().as_deref(), url, "{text}");
    }
    held.settings(&named("http://localhost:9660/"));
    for (url, usable) in [
        ("http://192.0.2.10:9661", true),
        ("file:///tmp/executor", false),
        ("http://localhost:0", false),
        ("http://localhost:70000", false),
        ("http://user:password@localhost:9659", false),
        ("http://localhost:9659/\"", false),
        ("http://localhost:9659/?secret=x", false),
    ] {
        std::env::set_var("MIOS_OSCONTROL_EXECUTOR", url);
        assert_eq!(endpoint().as_deref(), usable.then_some(url), "{url}");
    }
    std::env::remove_var("MIOS_OSCONTROL_EXECUTOR");

    // Each layer over the one below it, and the port that follows from the merged ones.
    held.settings("[ports.categories.control]\nbase=9650\nstride=1\nmembers=[\"oscontrol\"]\n");
    held.write("host.toml", "[ports.categories.control]\nbase=9651\n");
    fs::create_dir(held.dir.join("host.d")).unwrap();
    held.write(
        "host.d/99-local.toml",
        "[ports.categories.control]\nbase=9652\n[os_control]\nexecutor_transport=\"windows-interop\"\n\
         windows_interop_user=\"fixture_actor\"\n",
    );
    held.write(
        "user.toml",
        "[os_control]\nexecutor_endpoint=\"http://localhost:9662\"\n",
    );
    assert_eq!(endpoint().as_deref(), Some("http://localhost:9662"));
    assert_eq!(client::uses_windows_interop(), Ok(true));
    // A program that this account cannot run and the configured one can.
    held.write("theirs-to-run", "");
    let file = held.dir.join("theirs-to-run");
    fs::set_permissions(&file, PermissionsExt::from_mode(0o005)).unwrap();
    let actor = client::windows_interop_prefix(file.to_str().unwrap()).unwrap();
    assert_eq!(actor, ["sudo", "-n", "-u", "fixture_actor", "--"]);
    fs::remove_file(held.dir.join("user.toml")).unwrap();
    assert_eq!(endpoint().as_deref(), Some("http://127.0.0.1:9652"));
    fs::remove_dir_all(held.dir.join("host.d")).unwrap();
    fs::remove_file(held.dir.join("host.toml")).unwrap();

    // The registered executors of both tables follow their settings.
    let app = App::from_process();
    let nodes = |mobile: &str| {
        held.settings(&format!(
            "[os_control.nodes.console]\nendpoint = 'http://console.invalid'\n\
             [computer_use.nodes.mobile]\nendpoint = '{mobile}'\n"
        ));
        crate::kernel::config::reload(&app);
        let listed = load_oscontrol_endpoints(&app);
        let listed =
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(listed));
        listed
            .into_iter()
            .map(|row| (row.registration_id, row.url))
            .collect::<Vec<_>>()
    };
    for mobile in ["http://mobile.invalid", "http://replacement.invalid"] {
        let rows = [
            ("os_control.nodes.console", "http://console.invalid"),
            ("computer_use.nodes.mobile", mobile),
        ];
        assert_eq!(
            nodes(mobile),
            rows.map(|row| (row.0.to_owned(), row.1.to_owned())),
            "{mobile}"
        );
    }
}

fn http_answers(held: &Fixture) {
    let plain = format!("[os_control]\nexecutor_endpoint = '{}'\n", held.url);
    held.settings(&plain);
    let health = client::TOOLS[0].1;
    // The kind of the refusal; empty for an answer that is believed.
    for (status, body, required, kind) in [
        (200, r#"{"ok":true}"#, None, ""),
        (200, r#"{"ok":true,"verified":true}"#, None, ""),
        (
            200,
            r#"{"fired":true,"launched":true}"#,
            Some("launched"),
            "",
        ),
        (
            200,
            r#"{"ok":true,"implementation":"powershell-win32"}"#,
            Some("ok"),
            "",
        ),
        (200, r#"{"ok":true,"backend":"portal"}"#, Some("ok"), ""),
        (500, r#"{"ok":true}"#, None, "HTTPError"),
        (200, "not-json", None, "JSONDecodeError"),
        (200, r#"{"received":true}"#, None, "ValueError"),
        (200, r#"{"status":"ok"}"#, Some("ok"), "ValueError"),
        (200, r#"{"status":"ok","windows":[]}"#, None, "ValueError"),
        (
            200,
            r#"{"fired":true,"launched":false}"#,
            None,
            "ValueError",
        ),
        (200, r#"{"ok":"false"}"#, None, "ValueError"),
        (200, r#"{"ok":"false"}"#, Some("ok"), "ValueError"),
        (200, r#"{"ok":1}"#, None, "ValueError"),
        (
            200,
            r#"{"ok":true,"verified":false}"#,
            Some("ok"),
            "ValueError",
        ),
        (200, r#"{"ok":true,"success":false}"#, None, "ValueError"),
        (200, r#"{"ok":true,"fired":false}"#, None, "ValueError"),
        (200, r#"{"ok":true,"error":"failed"}"#, None, "ValueError"),
        (
            200,
            r#"{"launched":true,"verdict":{"launched":false}}"#,
            None,
            "ValueError",
        ),
        (200, "[]", None, "ValueError"),
        (200, "null", None, "ValueError"),
    ] {
        held.answers(status, body);
        let reply = get(&held.url, required);
        match reply {
            Ok(reply) if kind.is_empty() => {
                let sent: Value = serde_json::from_str(body).unwrap();
                assert_eq!(reply, sent, "{body}");
            }
            reply => {
                let refused = reply.map_err(|refused| refused.kind);
                assert_eq!(refused, Err(kind), "{status} {body}");
            }
        }
        if required == Some("ok") {
            let code = health(&["health".to_owned()]);
            assert_eq!(code, i32::from(!kind.is_empty()), "{body}");
            let sent = held.executor.sent.lock().unwrap();
            let last = sent.last().unwrap();
            assert_eq!((&*last.0, &*last.1), ("GET", "/health"), "{body}");
        }
        assert_eq!(held.used().0, "", "{body}");
    }
    held.answers(200, r#"{"ok":true}"#);
    for transport in ["'auto'", "'ssh'", "''", "false", "[]"] {
        held.settings(&format!("[os_control]\nexecutor_transport = {transport}\n"));
        assert_eq!(
            get(&held.url, None).unwrap_err().kind,
            "ValueError",
            "{transport}"
        );
        assert_eq!(held.used(), (String::new(), 0), "{transport}");
    }
    held.settings("[os_control]\nexecutor_transport = 'http'\nwindows_interop_user = 'root'\n");
    assert!(
        get(&held.url, None).is_ok(),
        "the Windows account is nothing to HTTP"
    );
    held.used();
}

fn launch_receipts(held: &Fixture) {
    held.settings(&format!(
        "[os_control]\nexecutor_endpoint = '{}'\n",
        held.url
    ));
    let miss = |more: Value| {
        let base = json!({"fired": false, "launched": false, "failure_kind": "unresolved"});
        with(base, more)
    };
    let verdict = |fired: bool, launched: bool| {
        json!({"fired": fired, "launched": launched, "verdict": {"launched": launched},
            "execution_target": {"id": "fixture-session"}})
    };
    let name =
        json!({"target": "not-installed", "native_error_code": 2, "resolution": "unresolved_name"});
    let empty = json!({"target": "", "native_error_code": null, "resolution": "empty"});
    let link = json!({"target": "Fixture.lnk", "native_error_code": 2, "resolution": "start_menu"});
    // None is a receipt that is not believed.
    for (body, status) in [
        (verdict(true, true), Some("confirmed")),
        (verdict(true, false), Some("dispatched_unconfirmed")),
        (verdict(false, false), Some("not_dispatched")),
        (miss(name), Some("unresolved")),
        (miss(empty), Some("unresolved")),
        (Value::Null, None),
        (json!([]), None),
        (json!({}), None),
        (json!({"fired": true}), None),
        (json!({"fired": "true", "launched": false}), None),
        (json!({"fired": 1, "launched": true}), None),
        (json!({"fired": false, "launched": true}), None),
        (json!({"fired": true, "launched": "false"}), None),
        (
            json!({"fired": true, "launched": true, "verified": false}),
            None,
        ),
        (
            json!({"fired": true, "launched": true, "verdict": {"launched": false}}),
            None,
        ),
        (
            json!({"fired": true, "launched": false, "verdict": {"launched": true}}),
            None,
        ),
        (
            json!({"fired": true, "launched": false, "fire_error": "failed"}),
            None,
        ),
        (
            json!({"fired": true, "launched": true, "error": "failed"}),
            None,
        ),
        (
            json!({"fired": true, "launched": false, "failure_kind": "unresolved"}),
            None,
        ),
        (
            miss(json!({"target": "Fixture", "native_error_code": 5})),
            None,
        ),
        (
            miss(json!({"target": "Fixture", "native_error_code": true})),
            None,
        ),
        (miss(link), None),
    ] {
        held.answers(200, &body.to_string());
        let told = launch(&format!("{}/launch", held.url));
        let want = status.map(|status| {
            let (fired, launched) = (&body["fired"], &body["launched"]);
            let more = json!({"dispatched": fired, "confirmed": launched, "status": status});
            with(body.clone(), more)
        });
        match want {
            Some(want) => assert_eq!(told, Ok(want), "{body}"),
            None => {
                let refused = told.map_err(|refused| refused.kind);
                assert_eq!(refused, Err("ValueError"), "{body}");
            }
        }
        let sent = std::mem::take(&mut *held.executor.sent.lock().unwrap());
        let sent: Vec<_> = sent
            .iter()
            .map(|row| (row.0.as_str(), row.1.as_str(), row.2.as_str()))
            .collect();
        let launched = ("POST", "/launch", r#"{"app": "Fixture"}"#);
        assert_eq!(sent, [launched], "{body}");
        // An unconfirmed dispatch is no success to any other call.
        if status == Some("dispatched_unconfirmed") {
            let refused = get(&held.url, Some("launched")).unwrap_err();
            assert_eq!(refused.kind, "ValueError", "{body}");
            held.used();
        }
    }
}

async fn windows_program(held: &Fixture) {
    held.interop("");
    held.answers(200, r#"{"ok":true}"#);
    let flags = "-NoLogo\n-NoProfile\n-NonInteractive\n-WindowStyle\nHidden\n-EncodedCommand\n";
    held.relays(200, r#"{"launched":true}"#);
    let payload = json!({"app": "Milady'; $(Get-Item env:PATH); `\né🪷", "args": "a\\b\"c"});
    let url = "http://127.0.0.1:9659/launch";
    let limit = Duration::from_secs(45);
    let reply = client::request_json(url, "POST", Some(&data(&payload)), limit, Some("launched"));
    assert_eq!(reply.map(value), Ok(json!({"launched": true})));
    let argv = held.read("argv");
    let script = argv.strip_prefix(flags).unwrap().trim();
    let script = base64::engine::general_purpose::STANDARD
        .decode(script)
        .unwrap();
    let units: Vec<u16> = script
        .chunks(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let script = String::from_utf16(&units).unwrap();
    assert!(script.contains("AllowAutoRedirect = $false"));
    assert!(!script.contains("Milady") && !script.contains("9659"));
    let request: Value = serde_json::from_str(&held.read("stdin")).unwrap();
    let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
    assert_eq!(body, payload);
    let kept = (&request["url"], &request["method"], &request["timeout_ms"]);
    assert_eq!(kept, (&json!(url), &json!("POST"), &json!(45000)));
    assert_eq!(held.used(), ("pwsh".into(), 0));

    held.relays(200, r#"{"ok":true}"#);
    for url in [
        "http://localhost:9659/health",
        "http://127.0.0.1:9659/windows",
        "http://[::1]:9659/health",
    ] {
        assert_eq!(get(url, None), Ok(json!({"ok": true})), "{url}");
        let request: Value = serde_json::from_str(&held.read("stdin")).unwrap();
        assert_eq!(
            (&request["url"], &request["body"]),
            (&json!(url), &Value::Null),
            "{url}"
        );
        assert_eq!(held.used(), ("pwsh".into(), 0), "{url}");
    }
    let own = "http://localhost/health";
    let second = Duration::from_secs(1);
    for (url, method, limit) in [
        ("http://192.0.2.1:9659/", "GET", second),
        ("http://localhost.example/", "GET", second),
        ("http://2130706433/", "GET", second),
        ("file:///etc/passwd", "GET", second),
        ("http://user:secret@localhost/", "GET", second),
        ("http://localhost/#secret", "GET", second),
        ("http://localhost:70000/", "GET", second),
        ("http://localhost:0/", "GET", second),
        ("http://localhost/\nsecret", "GET", second),
        ("http://localhost/\"", "GET", second),
        ("http://localhost\\example/", "GET", second),
        ("https://example.test/", "GET", second),
        (own, "GET\r\nX-Test: value", second),
        (own, "$(Invoke-Expression x)", second),
        (own, "", second),
        (own, "GET", Duration::ZERO),
        (own, "GET", Duration::from_secs(2_147_484)),
    ] {
        let refused = client::request_json(url, method, None, limit, None).unwrap_err();
        assert_eq!(refused.kind, "ValueError", "{url} {method:?}");
        assert!(!refused.message.contains("secret"), "{url}");
        assert_eq!(held.used(), (String::new(), 0), "{url} {method:?}");
    }

    let secret = "private executor diagnostic";
    let relay = |status: u16, body: &str| json!({"status": status, "body": body}).to_string();
    let (yes, started) = (r#"{"ok":true}"#, r#"{"launched":true}"#);
    for (code, printed, required) in [
        (1, relay(200, yes), "ok"),
        (0, relay(302, yes), "ok"),
        (0, relay(503, yes), "ok"),
        (0, secret.to_owned(), "ok"),
        (0, format!(r#"{{"status":true,"body":"{secret}"}}"#), "ok"),
        (0, r#"{"status":200,"body":null}"#.into(), "ok"),
        (0, relay(200, secret), "ok"),
        (0, relay(200, r#"{"ok":true,"verified":false}"#), "ok"),
        (0, relay(200, r#"{"ok":"true"}"#), "ok"),
        (0, relay(200, r#"{"received":true}"#), "ok"),
        (1, relay(200, started), "launched"),
        (0, relay(503, started), "launched"),
        (0, relay(200, yes), "launched"),
        (
            0,
            relay(200, r#"{"launched":true,"verified":false}"#),
            "launched",
        ),
        (
            0,
            relay(200, r#"{"fired":true,"launched":false}"#),
            "launched",
        ),
        (
            0,
            relay(200, r#"{"launched":true,"verdict":{"launched":false}}"#),
            "launched",
        ),
    ] {
        held.prints(code, &printed);
        let refused = get(own, Some(required)).unwrap_err();
        assert_eq!(refused.kind, "ValueError", "{printed}");
        assert!(!refused.message.contains(secret), "{printed}");
        // Started once, and nothing else tried.
        assert_eq!(held.used(), ("pwsh".into(), 0), "{printed}");
    }
    held.relays(200, r#"{"fired":true,"launched":false}"#);
    assert_eq!(
        launch("http://localhost/launch").unwrap()["status"],
        "dispatched_unconfirmed"
    );
    let request: Value = serde_json::from_str(&held.read("stdin")).unwrap();
    let sent = json!({"url": "http://localhost/launch", "method": "POST", "timeout_ms": 20000,
        "body": r#"{"app": "Fixture"}"#});
    assert_eq!(request, sent);
    assert_eq!(held.used(), ("pwsh".into(), 0));

    // The executor beside this machine is asked by the program, one elsewhere over HTTP.
    let app = App::for_test("[os_control]\nexecutor_transport = 'windows-interop'", &[]);
    let windows = json!({"ok": true, "windows": [], "execution_target": target()}).to_string();
    held.relays(200, &windows);
    held.answers(200, &windows);
    for (name, used) in [
        ("os_control.executor_endpoint", ("pwsh", 0)),
        ("computer_use.nodes.b", ("", 1)),
    ] {
        let endpoint = Endpoint {
            label: "x".into(),
            url: held.url.clone(),
            registration_id: name.into(),
        };
        let found = probe_endpoint(app.clone(), endpoint).await.unwrap();
        assert_eq!(
            (&found["ok"], &found["registration_id"]),
            (&json!(true), &json!(name)),
            "{name}"
        );
        assert_eq!(held.used(), (used.0.to_owned(), used.1), "{name}");
    }

    // A program that is slow, forbidden or gone is not replaced by a request over HTTP.
    held.write("slow", "");
    let late = client::request_json(&held.url, "GET", None, Duration::from_secs(2), None);
    let late = late.unwrap_err();
    assert_eq!(late.kind, "TimeoutError");
    assert!(!late.message.contains(&held.program), "{}", late.message);
    assert_eq!(held.used(), ("pwsh".into(), 0), "a slow program");
    fs::remove_file(held.dir.join("slow")).unwrap();
    held.mode(0o644);
    let away = held.dir.join("away");
    for gone in [false, true] {
        if gone {
            fs::rename(&held.program, &away).unwrap();
        }
        let refused = get(&held.url, None).unwrap_err();
        assert_eq!(
            refused.message, "Windows interop executor transport is unavailable",
            "gone: {gone}"
        );
        assert_eq!(held.used(), (String::new(), 0), "gone: {gone}");
    }
    fs::rename(&away, &held.program).unwrap();
}

/// `theirs`: the folder holds a program of the neighbour that this account cannot run.
fn accounts(held: &Fixture, theirs: bool) {
    let sudo = |user: &str| Some(["sudo", "-n", "-u", user, "--"].map(str::to_owned).to_vec());
    let direct = || Some(Vec::new());
    let prefix = |user: &str, program: &str| {
        held.interop(user);
        client::windows_interop_prefix(program)
    };
    // The modes, for the owner (this account), its group and the others. None is a refusal.
    for (user, mode, wanted) in [
        // An account that would be wrong does not matter to a caller that can run the program.
        ("windows_interop_user = 'root'", 0o544, direct()),
        ("windows_interop_user = 'peer'", 0o500, direct()),
        ("", 0o005, direct()),
        ("windows_interop_user = ''", 0o005, direct()),
        ("windows_interop_user = 'self'", 0o444, direct()),
        ("windows_interop_user = 'auto'", 0o444, direct()),
        ("windows_interop_user = 'peer'", 0o005, sudo("peer")),
        ("windows_interop_user = 'grouped'", 0o050, sudo("grouped")),
        ("windows_interop_user = 'peer'", 0o050, None),
        ("windows_interop_user = 'grouped'", 0o005, None),
        ("windows_interop_user = 'root'", 0o005, None),
        ("windows_interop_user = 'root_alias'", 0o005, None),
        ("windows_interop_user = 'missing-account'", 0o005, None),
        ("windows_interop_user = 'not an account'", 0o005, None),
        ("windows_interop_user = '-u'", 0o005, None),
        ("windows_interop_user = '#0'", 0o005, None),
        ("windows_interop_user = '0'", 0o005, None),
        ("windows_interop_user = ' peer'", 0o005, None),
        ("windows_interop_user = \"peer\\nsecret\"", 0o005, None),
        ("windows_interop_user = '$(secret)'", 0o005, None),
        ("windows_interop_user = false", 0o005, None),
        ("windows_interop_user = []", 0o005, None),
        ("windows_interop_user = {}", 0o005, None),
    ] {
        held.mode(mode);
        let found = prefix(user, &held.program);
        assert_eq!(found.as_ref().ok(), wanted.as_ref(), "{user} {mode:o}");
        if wanted.is_none() {
            let refused = get(&held.url, None).unwrap_err();
            assert_eq!(refused.kind, "ValueError", "{user}");
            assert!(!refused.message.contains("secret"), "{user}");
            assert_eq!(held.used(), (String::new(), 0), "{user}");
        }
    }
    held.mode(0o050);
    let refused = prefix("windows_interop_user = 'peer'", &held.program).unwrap_err();
    assert!(refused.message.contains("cannot execute") && refused.message.contains("to auto"));
    let refused = prefix("windows_interop_user = 'missing-account'", &held.program).unwrap_err();
    let missing = "Windows interop user must be auto or an existing non-root account";
    assert_eq!(refused.message, missing);
    // "auto" is the program's owner, and never root.
    let refused = prefix("windows_interop_user = 'auto'", "/etc/passwd").unwrap_err();
    assert_eq!(refused.message, "Windows interop user must not be root");
    if theirs {
        // Its owner may run it, and nobody else.
        let program = held.dir.join("theirs");
        for user in ["auto", "peer"] {
            let named = format!("windows_interop_user = '{user}'");
            let found = prefix(&named, program.to_str().unwrap());
            assert_eq!(found.ok(), sudo("peer"), "{user}");
        }
    } else {
        // Only root can make a file of another account.
        eprintln!("SKIPPED: the account that owns the program, which needs a start as root");
    }

    // The other account runs the same program with the same input, once, and its failures stay failures.
    let ask = || {
        let payload = data(&json!({"app": "é🪷'; $(Get-Item env:PATH); `\n", "args": "a\\b"}));
        let limit = Duration::from_secs(17);
        client::request_json(
            "http://localhost:9659/launch",
            "POST",
            Some(&payload),
            limit,
            Some("launched"),
        )
    };
    held.mode(0o500);
    held.interop("");
    held.relays(200, r#"{"launched":true}"#);
    assert!(ask().is_ok(), "this account");
    assert_eq!(held.used(), ("pwsh".into(), 0), "this account");
    let direct = held.read("argv");
    held.mode(0o005);
    held.interop("windows_interop_user = 'peer'");
    for (code, status, body, believed) in [
        (0, 200, r#"{"launched":true}"#, true),
        (1, 200, r#"{"launched":true}"#, false),
        (0, 503, r#"{"launched":true}"#, false),
        (0, 200, r#"{"ok":true}"#, false),
        (0, 200, r#"{"launched":true,"verified":false}"#, false),
    ] {
        held.relays(status, body);
        held.write("code", &code.to_string());
        let label = format!("{code} {status} {body}");
        if believed {
            assert_eq!(ask().map(value), Ok(json!({"launched": true})), "{label}");
        } else {
            let refused = ask().map(value).expect_err(&label);
            assert_eq!(refused.kind, "ValueError", "{label}");
            let secret = "private executor diagnostic";
            assert!(!refused.message.contains(secret), "{label}");
        }
        assert_eq!(held.used(), ("sudo".into(), 0), "{label}");
        let argv = format!("-n\n-u\npeer\n--\n{}\n{direct}", held.program);
        assert_eq!(held.read("argv"), argv, "{label}");
        let request: Value = serde_json::from_str(&held.read("stdin")).unwrap();
        assert_eq!(request["timeout_ms"], 17000, "{label}");
        let sent: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
        assert_eq!(
            sent,
            json!({"app": "é🪷'; $(Get-Item env:PATH); `\n", "args": "a\\b"}),
            "{label}"
        );
    }
}
