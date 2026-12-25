// AI-hint: Evidence for desktop actions: reads launch receipts and destination sessions, compares window snapshots, matches windows to a target, and lists the registered desktop executors.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol_evidence.py, src/mios-rs/mios-agent-pipe/src/routing/oscontrol.rs, src/mios-rs/mios-runtime/src/shared/mios_oscontrol_client.rs
use crate::{
    app::App,
    kernel::config::{effective, merged, section},
    py,
};
use futures_util::future::BoxFuture;
use mios_runtime::{shared::mios_oscontrol_client as client, support::Json};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

/// A registered desktop executor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub label: String,
    /// Without a trailing slash.
    pub url: String,
    /// The configuration key it comes from, such as `os_control.executor_endpoint`.
    pub registration_id: String,
}

/// Windows that appeared and disappeared between two snapshots.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowDiff {
    pub opened: Vec<Value>,
    pub closed: Vec<Value>,
}

// ---- executors -----------------------------------------------------------------------------------

/// The parts of an address the checks below look at, split as Python's `urlsplit` does.
struct Address<'a> {
    scheme: String,
    host: String,
    port: &'a str,
    /// It names a user, a query or a fragment.
    extras: bool,
}

/// An IPv6 address without its interface ("%eth0").
fn without_zone(host: &str) -> &str {
    host.split_once('%')
        .map_or(host, |(ip, _)| if ip.contains(':') { ip } else { host })
}

/// None where `urlsplit` raises.
fn split_url(url: &str) -> Option<Address<'_>> {
    let (scheme, rest) = url
        .split_once(':')
        .filter(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        })
        .unwrap_or(("", url));
    let after = rest.strip_prefix("//");
    let (place, tail) = after.map_or(("", rest), |rest| {
        rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()))
    });
    let (user, at) = place
        .rsplit_once('@')
        .map_or((None, place), |(user, at)| (Some(user), at));
    let (host, port) = if place.contains(['[', ']']) {
        // Brackets hold an IPv6 address and nothing else, with only a port after them.
        let (host, port) = at.strip_prefix('[')?.split_once(']')?;
        without_zone(host).parse::<Ipv6Addr>().ok()?;
        let port = if port.is_empty() {
            port
        } else {
            port.strip_prefix(':')?
        };
        (host, port)
    } else {
        at.split_once(':').unwrap_or((at, ""))
    };
    let (path, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let query = path.split_once('?').map_or("", |(_, query)| query);
    Some(Address {
        scheme: scheme.to_ascii_lowercase(),
        host: host.to_lowercase(),
        port,
        extras: user.is_some() || !query.is_empty() || !fragment.is_empty(),
    })
}

/// Whether `url` is a plain http(s) address without credentials. Err: it cannot be read at all.
fn usable(url: &str) -> Result<bool, String> {
    let address = split_url(url).ok_or("invalid URL")?;
    if !matches!(address.scheme.as_str(), "http" | "https")
        || address.host.is_empty()
        || address.extras
    {
        return Ok(false);
    }
    if address.port.is_empty() {
        return Ok(true);
    }
    if !address.port.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid port".into());
    }
    match address.port.parse::<u16>() {
        Ok(port) => Ok(port != 0),
        Err(_) => Err("port out of range 0-65535".into()),
    }
}

/// Read from the configuration on every call; an entry with an unsafe URL is left out.
pub fn load_oscontrol_endpoints(app: &Arc<App>) -> BoxFuture<'_, Vec<Endpoint>> {
    Box::pin(async move {
        registered(&effective(app)).unwrap_or_else(|_| {
            crate::warning!("registered desktop discovery failed");
            Vec::new()
        })
    })
}

/// Err when any address cannot be read: then none of the entries is used.
fn registered(config: &Value) -> Result<Vec<Endpoint>, String> {
    let mut out = Vec::new();
    for (name, own) in [
        ("os_control", "local-executor"),
        ("computer_use", "computer-use-executor"),
    ] {
        let table = section(config, name);
        let mut rows = vec![(
            format!("{name}.executor_endpoint"),
            own.to_owned(),
            &table["executor_endpoint"],
        )];
        for (node, row) in table["nodes"].as_object().into_iter().flatten() {
            rows.push((
                format!("{name}.nodes.{node}"),
                node.clone(),
                &row["endpoint"],
            ));
        }
        for (registration_id, label, url) in rows {
            let url = url.as_str().unwrap_or("").trim().trim_end_matches('/');
            if url.is_empty() || !usable(url)? {
                continue;
            }
            if url.contains(|c: char| c.is_whitespace() || c < ' ') {
                continue;
            }
            out.push(Endpoint {
                label,
                url: url.to_owned(),
                registration_id,
            });
        }
    }
    Ok(out)
}

fn is_loopback_url(url: &str) -> bool {
    split_url(url).is_some_and(|address| {
        address.host == "localhost"
            || without_zone(&address.host)
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
    })
}

/// Whether this executor is reached by starting a Windows program instead of over HTTP.
pub fn should_use_windows_interop<'a>(
    app: &'a Arc<App>,
    endpoint: &'a Endpoint,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        endpoint.registration_id.starts_with("os_control.")
            && is_loopback_url(&endpoint.url)
            && interop_configured(app)
    })
}

/// `executor_transport() == "windows-interop"`; false for an unknown transport.
fn interop_configured(app: &App) -> bool {
    section(&merged(app), "os_control")["executor_transport"] == "windows-interop"
}

/// The executor on the Windows host this machine runs in, when it is reached by interop.
pub(super) async fn interop_endpoint(app: &App) -> Option<Endpoint> {
    if !interop_configured(app) {
        return None;
    }
    let url = tokio::task::spawn_blocking(client::executor_endpoint).await;
    Some(Endpoint {
        label: "windows-interop".into(),
        url: url.ok()?.ok()?,
        registration_id: "os_control.executor_endpoint".into(),
    })
}

/// One call to that executor. The reply must carry a success verdict; `required` names one it must have.
pub(super) async fn interop_request(
    url: String,
    method: &'static str,
    body: Option<&Value>,
    timeout_s: f64,
    required: Option<&'static str>,
) -> Result<Value, String> {
    let body = body.map(Json::deserialize).transpose();
    let body = body.map_err(|e| e.to_string())?;
    let timeout = Duration::from_secs_f64(timeout_s);
    let call = move || client::request_json(&url, method, body.as_ref(), timeout, required);
    let reply = tokio::task::spawn_blocking(call).await;
    let reply = reply
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    serde_json::to_value(reply).map_err(|e| e.to_string())
}

// ---- receipts ------------------------------------------------------------------------------------

/// Unicode dashes become "-" and soft hyphens go; a URL or URI stays as it is.
pub fn normalize_target_text(text: &str) -> String {
    let is_uri = text.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    if is_uri || text.contains("://") {
        return text.to_owned();
    }
    text.chars()
        .filter(|c| *c != '\u{ad}')
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{fe58}' | '\u{fe63}' | '\u{ff0d}' => '-',
            c => c,
        })
        .collect()
}

/// The `execution_target` of a receipt or probe (`id`, `platform`, `session_id`, `backend`), None unless all four are given.
pub fn execution_target(data: &Value) -> Option<Value> {
    let target = data["execution_target"].as_object()?;
    ["id", "platform", "session_id", "backend"]
        .into_iter()
        .map(|key| {
            let text = target.get(key)?.as_str()?.trim();
            (!text.is_empty()).then(|| (key.to_owned(), Value::from(text)))
        })
        .collect::<Option<Map<_, _>>>()
        .map(Value::Object)
}

/// The JSON object a launcher printed: its whole output, else the last line that holds one.
fn launch_receipt(result: &Value) -> Option<Value> {
    let object = |text: &str| {
        serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
    };
    let printed = py::str_or_empty(&result["output"]);
    let printed = printed.trim();
    object(printed).or_else(|| {
        printed
            .rsplit([
                '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
                '\u{2029}',
            ])
            .find_map(|line| object(line.get(line.find('{')?..=line.rfind('}')?)?))
    })
}

/// The `execution_target` in the launch receipt a command printed.
pub fn receipt_target(result: &Value) -> Option<Value> {
    execution_target(&launch_receipt(result)?)
}

fn has_contradiction(receipt: &Value) -> bool {
    matches!(
        receipt["status"].as_str(),
        Some("not_dispatched" | "unresolved" | "unknown")
    ) || ["dispatched", "fired", "ok", "success"]
        .iter()
        .any(|key| receipt[key] == false)
        || py::truthy(&receipt["error"])
        || py::truthy(&receipt["fire_error"])
        || matches!(
            receipt["failure_kind"].as_str(),
            Some("unresolved" | "dispatch_error")
        )
}

/// Exit code 69 with a receipt that names its destination and does not contradict the dispatch.
pub fn is_dispatched_unconfirmed(result: &Value) -> bool {
    py::int(&result["exit_code"]) == Some(69)
        && launch_receipt(result).is_some_and(|receipt| {
            execution_target(&receipt).is_some()
                && !has_contradiction(&receipt)
                && (receipt["status"] == "dispatched_unconfirmed"
                    || receipt["dispatched"] == true
                    || receipt["fired"] == true)
        })
}

/// Success, exit code 0 and no contradicting receipt.
pub fn command_succeeded(result: &Value) -> bool {
    py::truthy(&result["success"])
        && py::int(&result["exit_code"]) == Some(0)
        && !launch_receipt(result).is_some_and(|receipt| has_contradiction(&receipt))
}

// ---- windows -------------------------------------------------------------------------------------

pub(super) fn windows(snapshot: &Value) -> &[Value] {
    snapshot["windows"].as_array().map_or(&[], Vec::as_slice)
}

/// `hwnd`, else `id`, as text; "" when the window has neither.
pub(super) fn window_id(window: &Value) -> String {
    let id = if py::truthy(&window["hwnd"]) {
        &window["hwnd"]
    } else {
        &window["id"]
    };
    py::str_or_empty(id).trim().to_owned()
}

/// The snapshot limited to one destination session; not `ok` when the snapshot does not hold exactly that session.
pub fn target_snapshot(snapshot: &Value, target: Option<&Value>) -> Value {
    let held = target.filter(|target| {
        py::truthy(&snapshot["ok"])
            && target["id"]
                .as_str()
                .is_some_and(|id| snapshot["targets"].get(id) == Some(target))
    });
    let kept: Vec<Value> = held.map_or_else(Vec::new, |target| {
        windows(snapshot)
            .iter()
            .filter(|window| window["_execution_target_id"] == target["id"])
            .cloned()
            .collect()
    });
    let mut errors = snapshot["errors"].as_array().cloned().unwrap_or_default();
    if held.is_none() {
        errors.push(
            "The launch destination session could not be matched to this window probe".into(),
        );
    }
    let mut out = snapshot.as_object().cloned().unwrap_or_default();
    out.insert("ok".into(), held.is_some().into());
    out.insert("count".into(), kept.len().into());
    out.insert("windows".into(), kept.into());
    out.insert("errors".into(), errors.into());
    out.into()
}

/// One executor's window list as a snapshot, each window marked with `_source` and `_execution_target_id`.
pub fn probe_windows(data: &Value, source: &str) -> Result<Value, String> {
    if !data["windows"].is_array() || data["ok"] == false || data["success"] == false {
        return Err("window probe returned no successful windows array".into());
    }
    let mut found: Vec<Value> = Vec::new();
    let mut at = HashMap::new();
    // A window seen twice keeps its first place and its last description.
    let mut take = |rows: &Value, target: &Value| {
        for row in windows(rows) {
            let Some(row) = row.as_object() else { continue };
            let mut row = row.clone();
            row.insert("_source".into(), source.into());
            row.insert("_execution_target_id".into(), target["id"].clone());
            let row = Value::Object(row);
            let key = json!([target["id"], window_id(&row), row["pid"], row["title"]]).to_string();
            let place = *at.entry(key).or_insert(found.len());
            match found.get_mut(place) {
                Some(held) => *held = row,
                None => found.push(row),
            }
        }
    };
    let target = execution_target(data).unwrap_or(Value::Null);
    let mut targets = Map::new();
    if let Some(id) = target["id"].as_str() {
        targets.insert(id.to_owned(), target.clone());
    }
    take(data, &target);
    let inventory = &data["session_inventory"];
    if inventory["ok"] == true {
        for session in inventory["sessions"].as_array().into_iter().flatten() {
            let Some(destination) = execution_target(session) else {
                continue;
            };
            if session["available"] != true || !session["windows"].is_array() {
                continue;
            }
            let id = destination["id"].as_str().unwrap_or_default();
            if targets.get(id).is_some_and(|known| *known != destination) {
                return Err("session inventory contains conflicting execution identities".into());
            }
            take(session, &destination);
            targets.insert(id.to_owned(), destination);
        }
    }
    Ok(json!({
        "ok": true,
        "execution_target": target,
        "targets": targets,
        "session_inventory": if inventory.is_object() { inventory } else { &Value::Null },
        "windows": found,
    }))
}

/// What makes a window the same one in two snapshots: its number, else its title and program.
fn window_key(window: &Value) -> String {
    if !window.is_object() {
        return json!(["?", py::str(window)]).to_string();
    }
    let place = if py::truthy(&window["_execution_target_id"]) {
        &window["_execution_target_id"]
    } else {
        &window["_source"]
    };
    for kind in ["hwnd", "id"] {
        if py::truthy(&window[kind]) {
            return json!([place, kind, py::str(&window[kind])]).to_string();
        }
    }
    json!([
        window["_source"],
        "tp",
        said(window, "title"),
        said(window, "proc")
    ])
    .to_string()
}

pub fn window_diff(before: &Value, after: &Value) -> WindowDiff {
    // Of two windows with one key the last description counts.
    fn keyed(snapshot: &Value) -> HashMap<String, usize> {
        let rows = windows(snapshot).iter().enumerate();
        rows.map(|(at, window)| (window_key(window), at)).collect()
    }
    let (old, new) = (keyed(before), keyed(after));
    let only = |mine: &HashMap<String, usize>, other: &HashMap<String, usize>, of: &Value| {
        let mut places: Vec<usize> = mine
            .iter()
            .filter(|(key, _)| !other.contains_key(*key))
            .map(|(_, at)| *at)
            .collect();
        places.sort_unstable();
        places.iter().map(|at| windows(of)[*at].clone()).collect()
    };
    WindowDiff {
        opened: only(&new, &old, after),
        closed: only(&old, &new, before),
    }
}

/// `str(window.get(key, ""))`
fn said(window: &Value, key: &str) -> String {
    window.get(key).map_or_else(String::new, py::str)
}

/// The titles of the first 12 windows, separated by commas.
pub fn win_titles(windows: &[Value]) -> String {
    windows
        .iter()
        .take(12)
        .filter_map(|window| {
            ["title", "proc"]
                .iter()
                .map(|key| said(window, key).trim().to_owned())
                .find(|text| !text.is_empty())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn window_delta_text(diff: &WindowDiff) -> String {
    let bits: Vec<String> = [("opened", &diff.opened), ("closed", &diff.closed)]
        .iter()
        .filter(|(_, windows)| !windows.is_empty())
        .map(|(what, windows)| format!("{what}: {}", win_titles(windows)))
        .collect();
    if bits.is_empty() {
        return "no visible window change detected".into();
    }
    bits.join("; ")
}

/// The first of these arguments that is set, as text without the space around it.
pub(super) fn first_arg(args: &Value, keys: [&str; 4]) -> String {
    keys.iter()
        .map(|key| &args[*key])
        .find(|value| py::truthy(value))
        .map_or_else(String::new, |value| py::str(value).trim().to_owned())
}

/// The app, title, name or URL an action is about, normalized and in lower case.
pub fn os_target(args: &Value) -> String {
    normalize_target_text(&first_arg(args, ["app", "title", "name", "url"])).to_lowercase()
}

/// The text of a window that a target is searched in, normalized and in lower case.
pub fn win_hay(window: &Value) -> String {
    let texts = ["title", "proc", "class", "app_id", "initialClass"];
    normalize_target_text(&texts.map(|key| py::str_or_empty(&window[key])).join(" ")).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Value {
        json!({"id": "pc", "platform": "linux", "session_id": "1", "backend": "hyprland"})
    }

    #[tokio::test]
    async fn executors_are_the_safe_registered_addresses() {
        let listed = |toml: &str| {
            let app = App::for_test(toml, &[]);
            async move {
                let rows = load_oscontrol_endpoints(&app).await;
                rows.into_iter()
                    .map(|e| (e.label, e.url, e.registration_id))
                    .collect::<Vec<_>>()
            }
        };
        let row = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(
            listed(
                r#"
                [os_control]
                executor_endpoint = " http://127.0.0.1:8950// "
                [os_control.nodes.console]
                endpoint = "HTTPS://console.invalid/x"
                [os_control.nodes.user]
                endpoint = "http://me:pw@h"
                [os_control.nodes.query]
                endpoint = "http://h/?a=1"
                [os_control.nodes.space]
                endpoint = "http://h/a b"
                [os_control.nodes.file]
                endpoint = "file:///etc/passwd"
                [os_control.nodes.zero]
                endpoint = "http://h:0"
                [computer_use]
                executor_endpoint = ""
                [computer_use.nodes.mobile]
                endpoint = "http://[::1]:9"
                "#
            )
            .await,
            [
                row(
                    "local-executor",
                    "http://127.0.0.1:8950",
                    "os_control.executor_endpoint"
                ),
                row(
                    "console",
                    "HTTPS://console.invalid/x",
                    "os_control.nodes.console"
                ),
                row("mobile", "http://[::1]:9", "computer_use.nodes.mobile"),
            ]
        );
        // As in Python, one unreadable port turns discovery off.
        assert!(listed(
            "[os_control.nodes.a]\nendpoint = \"http://h\"\n[os_control.nodes.b]\nendpoint = \"http://h:x\""
        )
        .await
        .is_empty());

        // Interop is for this machine's own executor.
        let endpoint = |url: &str, id: &str| Endpoint {
            label: "x".into(),
            url: url.into(),
            registration_id: id.into(),
        };
        let on = "[os_control]\nexecutor_transport = \"windows-interop\"";
        let app = App::for_test(on, &[]);
        for (url, id, expected) in [
            ("http://127.0.0.1:1", "os_control.executor_endpoint", true),
            ("http://localhost", "os_control.nodes.a", true),
            ("http://[::1]:1", "os_control.nodes.a", true),
            ("http://node.invalid", "os_control.nodes.a", false),
            ("http://node[::1]", "os_control.nodes.a", false),
            ("http://[::1]node", "os_control.nodes.a", false),
            ("http://127.0.0.1", "computer_use.executor_endpoint", false),
        ] {
            let used = should_use_windows_interop(&app, &endpoint(url, id)).await;
            assert_eq!(used, expected, "{url} {id}");
        }
        let plain = App::for_test("", &[]);
        let own = endpoint("http://127.0.0.1", "os_control.executor_endpoint");
        assert!(!should_use_windows_interop(&plain, &own).await);
        assert_eq!(interop_endpoint(&plain).await, None);
    }

    #[test]
    fn receipts_and_windows_decide_what_happened() {
        let result = |code: i64, receipt: Value| {
            let output = format!("launching {{x}}\n{receipt}\n");
            json!({"success": code == 0, "exit_code": code, "output": output})
        };
        let full = |extra: Value| {
            let mut receipt = json!({"execution_target": target()});
            for (key, value) in extra.as_object().unwrap() {
                receipt[key] = value.clone();
            }
            receipt
        };
        assert_eq!(receipt_target(&result(0, full(json!({})))), Some(target()));
        for (extra, ok) in [
            (json!({"fired": true}), true),
            (json!({"already_running": true}), true),
            (json!({"fired": false, "launched": true}), false),
            (json!({"status": "not_dispatched"}), false),
            (json!({"error": "failed"}), false),
            (json!({"failure_kind": "unresolved"}), false),
        ] {
            assert_eq!(
                command_succeeded(&result(0, full(extra.clone()))),
                ok,
                "{extra}"
            );
        }
        assert!(!command_succeeded(
            &json!({"success": true, "exit_code": null})
        ));
        assert!(!command_succeeded(&json!({"success": true})));
        for (code, receipt, dispatched) in [
            (69, full(json!({"status": "dispatched_unconfirmed"})), true),
            (69, full(json!({"dispatched": true})), true),
            (69, full(json!({"dispatched": null})), false),
            (69, json!({"dispatched": true}), false),
            (69, full(json!({"dispatched": true, "ok": false})), false),
            (3, full(json!({"dispatched": true})), false),
        ] {
            let seen = is_dispatched_unconfirmed(&result(code, receipt.clone()));
            assert_eq!(seen, dispatched, "{code} {receipt}");
        }
        let mut blank = json!({"execution_target": target()});
        blank["execution_target"]["backend"] = " ".into();
        assert_eq!(execution_target(&blank), None);

        // A snapshot keeps the sessions apart.
        let nested = json!({"id": "n", "platform": "linux", "session_id": "n", "backend": "x"});
        let mut off = target();
        off["id"] = "off".into();
        let data = json!({
            "execution_target": target(),
            "windows": [
                {"id": "7", "title": "Old", "pid": 1}, "junk",
                {"hwnd": 7, "title": "Old", "pid": 1, "w": 5},
            ],
            "session_inventory": {"ok": true, "sessions": [
                {"execution_target": nested, "available": true, "windows": [{"id": "obs", "title": "OBS"}]},
                {"execution_target": {"id": "off"}, "available": false, "windows": []},
                {"execution_target": off, "available": false, "windows": [{"id": "x"}]},
            ]},
        });
        let probe = probe_windows(&data, "native").unwrap();
        assert_eq!(probe["targets"], json!({"pc": target(), "n": nested}));
        assert_eq!(
            probe["windows"],
            json!([
                {"hwnd": 7, "title": "Old", "pid": 1, "w": 5, "_source": "native", "_execution_target_id": "pc"},
                {"id": "obs", "title": "OBS", "_source": "native", "_execution_target_id": "n"},
            ])
        );
        let only = target_snapshot(&probe, Some(&nested));
        assert_eq!((&only["ok"], &only["count"]), (&json!(true), &json!(1)));
        let mut other = nested.clone();
        other["session_id"] = "changed".into();
        for wrong in [Some(&other), None] {
            let none = target_snapshot(&probe, wrong);
            let told = (&none["ok"], &none["count"]);
            assert_eq!(told, (&json!(false), &json!(0)), "{wrong:?}");
            assert_eq!(none["errors"].as_array().unwrap().len(), 1, "{wrong:?}");
        }
        for bad in [json!({}), json!({"windows": [], "ok": false}), json!([])] {
            assert!(probe_windows(&bad, "x").is_err(), "{bad}");
        }
        let mut conflict = data.clone();
        conflict["session_inventory"]["sessions"][0]["execution_target"]["id"] = "pc".into();
        assert!(probe_windows(&conflict, "x").is_err());

        // Windows are told apart by their number, whatever their title.
        let shell = json!({"hwnd": 1, "title": "Program Manager", "proc": "explorer"});
        let sample = json!({"hwnd": 42, "title": "Sample App - Home", "proc": "msrdc"});
        let bare = json!({"hwnd": 42, "proc": "msrdc"});
        let old = json!({"title": "A", "proc": "a"});
        let named = |title: &str| json!({"id": "0x1", "title": title, "_source": "linux"});
        let none = "no visible window change detected";
        for (before, after, opened, closed, text) in [
            (
                json!([shell]),
                json!([shell, sample]),
                vec![&sample],
                vec![],
                "opened: Sample App - Home",
            ),
            (
                json!([shell, sample]),
                json!([shell]),
                vec![],
                vec![&sample],
                "closed: Sample App - Home",
            ),
            (json!([shell]), json!([shell]), vec![], vec![], none),
            (
                json!([named("OBS")]),
                json!([named("OBS Studio")]),
                vec![],
                vec![],
                none,
            ),
            (
                json!([named("OBS"), old]),
                json!([named("OBS Studio"), bare]),
                vec![&bare],
                vec![&old],
                "opened: msrdc; closed: A",
            ),
        ] {
            let snapshot = |windows: &Value| json!({ "windows": windows });
            let diff = window_diff(&snapshot(&before), &snapshot(&after));
            let seen: [Vec<&Value>; 2] =
                [diff.opened.iter().collect(), diff.closed.iter().collect()];
            assert_eq!(seen, [opened, closed], "{before} {after}");
            assert_eq!(window_delta_text(&diff), text, "{before} {after}");
        }
        assert_eq!(normalize_target_text("a\u{2011}b\u{ad}c"), "a-bc");
        assert_eq!(
            normalize_target_text("steam:a\u{2011}b"),
            "steam:a\u{2011}b"
        );
        assert_eq!(
            os_target(&json!({"app": "", "name": " Dark\u{2013}Theme "})),
            "dark-theme"
        );
        assert_eq!(win_hay(&json!({"title": "X", "app_id": 7})), "x   7 ");
    }
}
