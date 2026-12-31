// AI-hint: Who may call agent-pipe and what it sends upstream: caller keys, the credential each backend gets, and the tailnet identity of a caller from another machine.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/authn.py, src/mios-rs/mios-agent-pipe/src/auth.rs, usr/share/mios/mios.toml [security]
use crate::{
    app::{App, Part},
    auth, ctx,
    federation::a2a_crl,
    kernel::config::{hostport, toml_section, Config},
    py,
    server::settings::Settings,
};
use axum::http::HeaderMap;
use futures_util::future::BoxFuture;
use mios_runtime::shared::mios_callers::owner;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const PRIORITY_HEADER: &str = "X-MiOS-Priority";

/// `_dispatch_prio_var`: the gate priority of the current dispatch (higher = more urgent), unset outside one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DispatchPrio(pub f64);

/// The caller-key file as last read, and its modification time then.
#[derive(Default)]
pub struct CallerKeys {
    cache: Mutex<(Option<SystemTime>, Value)>,
}

impl Part for CallerKeys {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// The key agent-pipe shows its own backend: the environment first, then the gateway's api.env; "" without one.
pub fn load_backend_key(app: &App) -> String {
    app.part::<Settings>().backend_key.clone()
}

/// Set the engine's "priority" (lower = more urgent) from `DispatchPrio`; nothing outside a dispatch.
pub fn apply_priority_body(payload: &mut Value) {
    if let (Some(DispatchPrio(prio)), Some(body)) = (ctx::get(), payload.as_object_mut()) {
        body.insert("priority".into(), json!(-prio));
    }
}

/// Add the credential for `endpoint`, replacing one of the same name in any case, and the dispatch priority.
pub fn apply_outbound_auth(app: &Arc<App>, headers: &mut Vec<(String, String)>, endpoint: &str) {
    if let Some(DispatchPrio(prio)) = ctx::get() {
        headers.retain(|(name, _)| name != PRIORITY_HEADER);
        headers.push((PRIORITY_HEADER.into(), general(prio)));
    }
    for (name, value) in probe_auth_headers(app, endpoint) {
        headers.retain(|(have, _)| !have.eq_ignore_ascii_case(&name));
        headers.push((name, value));
    }
}

/// `f"{value:g}"`
fn general(value: f64) -> String {
    let short = |text: &str| match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => text.to_owned(),
    };
    let scientific = format!("{value:.5e}");
    match scientific.split_once('e') {
        Some((digits, power)) => match power.parse::<i32>() {
            Ok(power @ -4..=5) => short(&format!("{value:.*}", (5 - power) as usize)),
            Ok(power) => {
                let sign = if power < 0 { '-' } else { '+' };
                format!("{}e{sign}{:02}", short(digits), power.abs())
            }
            Err(_) => scientific,
        },
        None => scientific.to_lowercase(), // inf, nan
    }
}

/// The credential for a liveness or model-list probe; empty when the endpoint asks for none.
pub fn probe_auth_headers(app: &Arc<App>, endpoint: &str) -> Vec<(String, String)> {
    let (config, keys) = (app.part::<Config>(), app.part::<Settings>());
    let host = hostport(endpoint);
    if !keys.backend_key.is_empty() && config.auth_hostports.contains(host) {
        let bearer = format!("Bearer {}", keys.backend_key);
        return vec![("Authorization".into(), bearer)];
    }
    let agents = config
        .agent_auth_by_hostport
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    agents
        .get(host)
        .and_then(|header| header.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .filter(|(name, value)| !name.is_empty() && !value.is_empty())
        .into_iter()
        .collect()
}

/// The caller's entry in the key file, which is read again when it changed. A file that does not parse leaves the
/// keys as they were; without a file there are none.
fn caller_key(app: &Arc<App>, token: &str) -> Option<Value> {
    let (keys, path) = (
        app.part::<CallerKeys>(),
        &app.part::<Settings>().caller_keys_path,
    );
    let mut cache = keys.cache.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(changed) = std::fs::metadata(path).and_then(|file| file.modified()) else {
        // The time stays: a file put back with the time it had does not bring its keys back.
        cache.1 = Value::Null;
        return None;
    };
    if cache.0 != Some(changed) {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string());
        if let Ok(data) = text.and_then(|text| py::loads_ids(&text)) {
            let held = data.get("keys").cloned().unwrap_or(data);
            *cache = (Some(changed), held);
        }
    }
    cache
        .1
        .get(token)
        .filter(|entry| py::truthy(entry))
        .cloned()
}

/// Who a bearer token belongs to (`principal`, `via`, and `scope` or the key's own fields), or None.
pub fn check_inbound_principal(app: &Arc<App>, token: &str) -> Option<Value> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let shared = [
        &app.part::<Settings>().backend_key,
        &app.part::<Config>().ingress_key,
    ];
    if shared.into_iter().any(|key| auth::same(key, token)) {
        return Some(json!({"principal": "operator", "scope": "full", "via": "shared-key"}));
    }
    let entry = caller_key(app, token)?;
    let mut principal = json!({"principal": "caller", "via": "caller-key"});
    match &entry {
        Value::Object(own) => own.iter().for_each(|(name, value)| {
            principal[name] = value.clone();
        }),
        name => principal["principal"] = py::str(name).into(),
    }
    let entry = match entry {
        Value::Object(_) => entry,
        name => json!({"principal": py::str(&name)}),
    };
    (!a2a_crl::caller_key_revoked(app, token, Some(&entry))).then_some(principal)
}

/// The address to listen on: `configured` when set, else loopback unless callers must sign in.
pub fn bind_host(require_auth: bool, configured: &str) -> String {
    match configured.trim() {
        "" if require_auth => "0.0.0.0".into(),
        "" => "127.0.0.1".into(),
        host => host.into(),
    }
}

/// What besides a Portal session signs a caller from another machine in ([security]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffboxPolicy {
    pub accept: BTreeSet<String>,
    pub users: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub socket: String,
}

pub fn offbox_policy(app: &Arc<App>) -> OffboxPolicy {
    let security = toml_section(app, "security");
    let names = |key: &str| {
        let list = security[key].as_array().into_iter().flatten();
        list.filter_map(|name| name.as_str().map(str::to_owned))
            .collect()
    };
    OffboxPolicy {
        accept: names("offbox_accept"),
        users: names("tailnet_allow_users"),
        tags: names("tailnet_allow_tags"),
        socket: Some(py::str_or_empty(&security["tailscaled_socket"]))
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| "/run/tailscale/tailscaled.sock".into()),
    }
}

/// `ipaddress.ip_address`, which also takes an IPv6 address with a zone; the zone is left out.
pub(crate) fn ip_address(text: &str) -> Option<IpAddr> {
    match text.split_once('%') {
        Some((address, zone)) if !zone.is_empty() && !zone.contains('%') => {
            address.parse().ok().map(IpAddr::V6)
        }
        Some(_) => None,
        None => text.parse().ok(),
    }
}

/// Whether an address is this machine's loopback, also when written as an IPv4-mapped one.
pub fn loopback(address: IpAddr) -> bool {
    address.to_canonical().is_loopback()
}

/// Whether the connection belongs to the local tailscaled, so that its X-Forwarded-For names the caller.
/// Reads the kernel's socket tables: call it on a blocking thread.
pub fn from_tailscaled(peer: SocketAddr, here: SocketAddr) -> bool {
    const GROUP: &str = "/sys/fs/cgroup/system.slice/tailscaled.service";
    matches!(owner(peer, here), Some((0, group))
        if std::fs::metadata(GROUP).is_ok_and(|unit| unit.ino() == group))
}

/// What the local tailscaled answers for an address, or None.
pub fn whois<'a>(address: &'a str, socket: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        // Only a link-local address has a zone, and none of the tailnet's is one.
        let address = ip_address(address).filter(|_| !address.contains('%'))?;
        let request = format!(
            "GET /localapi/v0/whois?addr={address} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\
             Sec-Tailscale: localapi\r\nConnection: close\r\n\r\n"
        );
        let ask = async {
            let mut stream = tokio::net::UnixStream::connect(socket).await.ok()?;
            stream.write_all(request.as_bytes()).await.ok()?;
            let mut raw = Vec::new();
            let mut answer = stream.take((1 << 20) + 65536);
            answer.read_to_end(&mut raw).await.ok()?;
            Some(raw)
        };
        let raw = tokio::time::timeout(Duration::from_secs(auth::ANSWER_S), ask)
            .await
            .ok()??;
        let end = raw.windows(4).position(|end| end == b"\r\n\r\n")?;
        if raw[..end].split(|byte| *byte == b' ').nth(1) != Some(b"200") {
            return None;
        }
        let found: Value = serde_json::from_slice(&raw[end + 4..]).ok()?;
        found.is_object().then_some(found)
    })
}

/// `tailnet:NAME` for an answer the policy allows, or "". A tagged device is its tags, never the person who tagged it.
pub fn whois_identity(found: Option<&Value>, policy: &OffboxPolicy) -> String {
    let named = || {
        let found = found?;
        let tags = &found.get("Node")?.as_object()?.get("Tags");
        if let Some(tags) = tags.filter(|tags| py::truthy(tags)) {
            // Anything but a list of names is still a tagged device, and matches nothing.
            let tags = tags.as_array()?;
            if tags.iter().any(|tag| tag.is_object() || tag.is_array()) {
                return None;
            }
            let worn: Vec<_> = tags.iter().filter_map(Value::as_str).collect();
            return policy.tags.iter().find(|tag| worn.contains(&tag.as_str()));
        }
        let login = found.get("UserProfile")?.get("LoginName")?.as_str()?;
        policy.users.get(login)
    };
    named().map_or_else(String::new, |name| format!("tailnet:{name}"))
}

/// This machine's name now, in lower case.
pub(crate) fn machine_name() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    name.trim().to_lowercase()
}

/// Whether [security].allowlist_hosts has this name.
pub(crate) fn allowlisted(app: &App, host: &str) -> bool {
    let security = toml_section(app, "security");
    let hosts = security["allowlist_hosts"].as_array();
    hosts.is_some_and(|hosts| hosts.iter().any(|name| name == host))
}

/// Whether the request's Host is an address or a name of this machine, not one a stranger points at it.
pub fn named_by_us(app: &Arc<App>, headers: &HeaderMap) -> bool {
    let host = auth::requested_host(headers).to_lowercase();
    let me = machine_name();
    ip_address(&host).is_some()
        || host.ends_with(".ts.net")
        || !me.is_empty() && (host == me || host.starts_with(&format!("{me}.")))
        || allowlisted(app, &host)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        access::policy::stub,
        routing::{
            chat, classify::route_domain, refine::refine_intent, router::route,
            routing::RoutingDomains, toolcatalogue::ensure_action_route,
            vision::client_tools_complete,
        },
        server::enrich::RoutedDomain,
    };
    use std::{io::Write, path::Path};
    use tower::ServiceExt;

    /// tailscaled's LocalAPI on a unix socket, answering in two parts.
    pub(crate) fn tailscaled(folder: &Path) -> String {
        let path = folder.join("tailscaled.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut asked = vec![0; 4096];
                let n = stream.read(&mut asked).await.unwrap();
                let asked = String::from_utf8_lossy(&asked[..n]).into_owned();
                let address = asked.split("addr=").nth(1).unwrap().split(' ').next();
                let found = match address.unwrap() {
                    "100.64.0.9" | "fd7a::9" => {
                        json!({"Node": {"Tags": null}, "UserProfile": {"LoginName": "owner@example.com"}})
                    }
                    "100.64.0.10" => {
                        json!({"Node": {"Tags": null}, "UserProfile": {"LoginName": "guest@example.com"}})
                    }
                    "100.64.0.11" => {
                        json!({"Node": {"Tags": ["tag:mios-admin"]}, "UserProfile": {"LoginName": "tagged-devices"}})
                    }
                    "100.64.0.12" => {
                        json!({"Node": {"Tags": ["tag:printer"]}, "UserProfile": {"LoginName": "owner@example.com"}})
                    }
                    _ => {
                        let none = b"HTTP/1.0 404 Not Found\r\n\r\nno match for IP:port";
                        stream.write_all(none).await.unwrap();
                        continue;
                    }
                };
                stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.unwrap();
                stream.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                let body = found.to_string();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        path.to_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn only_a_proven_caller_has_a_name() {
        // The shared keys are the operator's, and nothing else is.
        let env = [
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "k1"),
            ("MIOS_AGENT_PIPE_INGRESS_KEY", "k2"),
            ("MIOS_CALLER_KEYS_PATH", "/nonexistent/keys.json"),
        ];
        let (app, open) = (App::for_test("", &env), App::for_test("", &env[2..]));
        let operator = json!({"principal": "operator", "scope": "full", "via": "shared-key"});
        for (app, token, who) in [
            (&app, " k1 ", Some(&operator)),
            (&app, "k2", Some(&operator)),
            (&app, "k3", None),
            (&app, "", None),
            (&open, "", None),
            (&open, "k1", None),
        ] {
            assert_eq!(check_inbound_principal(app, token).as_ref(), who, "{token}");
        }

        // The key file is read again when it changes.
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap().to_owned();
        let app = App::for_test("", &[("MIOS_CALLER_KEYS_PATH", &path)]);
        let named = |token: &str| {
            let entry = caller_key(&app, token)?;
            Some(py::str(entry.get("principal").unwrap_or(&entry)))
        };
        for (at, text, token, who) in [
            (
                1,
                r#"{"keys": {"a": {"principal": "ci"}}}"#,
                "a",
                Some("ci"),
            ),
            (2, "{broken", "a", Some("ci")),
            (3, r#"{"b": "bob", "c": ""}"#, "b", Some("bob")),
            (3, r#"{"b": "bob", "c": ""}"#, "a", None),
            (3, r#"{"b": "bob", "c": ""}"#, "c", None),
            (
                4,
                r#"{"n": {"principal": "night", "since": NaN, "seen": 1e999}}"#,
                "n",
                Some("night"),
            ),
            (4, "moved away", "n", None),
            (4, "put back with the time it had", "n", None),
            (5, r#"{"n": "night"}"#, "n", Some("night")),
        ] {
            let away = format!("{path}.away");
            if text == "moved away" {
                std::fs::rename(&path, &away).unwrap();
            } else if text.starts_with("put back") {
                std::fs::rename(&away, &path).unwrap();
            } else {
                file.as_file().set_len(0).unwrap();
                std::io::Seek::rewind(&mut file).unwrap();
                file.write_all(text.as_bytes()).unwrap();
                let at = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
                file.as_file().set_modified(at).unwrap();
            }
            assert_eq!(named(token).as_deref(), who, "{token}: {text}");
        }

        // On the tailnet, an allowed person or tag.
        let folder = tempfile::tempdir().unwrap();
        let socket = tailscaled(folder.path());
        let app = App::for_test(
            &format!(
                "[security]\noffbox_accept = [\"whois\"]\ntailnet_allow_users = [\"owner@example.com\"]\n\
                 tailnet_allow_tags = [\"tag:mios-admin\"]\ntailscaled_socket = \"{socket}\"\n\
                 allowlist_hosts = [\"localhost\"]"
            ),
            &[],
        );
        let policy = offbox_policy(&app);
        for (address, want) in [
            ("100.64.0.9", "tailnet:owner@example.com"),
            ("100.64.0.10", ""),
            ("100.64.0.11", "tailnet:tag:mios-admin"),
            ("100.64.0.12", ""),
            ("100.64.0.99", ""),
            ("100.64.0.9 HTTP/1.0\r\nX: y", ""),
            ("fd7a::9", "tailnet:owner@example.com"),
            ("fd7a::9%eth0", ""),
        ] {
            let found = whois(address, &policy.socket).await;
            assert_eq!(whois_identity(found.as_ref(), &policy), want, "{address}");
        }
        assert_eq!(whois("100.64.0.9", "/nonexistent.sock").await, None);
        for odd in [
            json!({"Node": {"Tags": "tag:mios-admin"}, "UserProfile": {"LoginName": "owner@example.com"}}),
            json!({"Node": {"Tags": ["tag:mios-admin", {"x": 1}]}}),
        ] {
            assert_eq!(whois_identity(Some(&odd), &policy), "", "{odd}");
        }

        // A name someone else points here is not ours.
        let me = machine_name();
        for (host, ours) in [
            ("", true),
            ("192.168.1.2:8700", true),
            ("[fd7a::1]:8700", true),
            ("Portal.t.ts.net", true),
            ("localhost:1", true),
            (&me, true),
            (&format!("{me}.lan"), true),
            ("rebound.example", false),
            ("ts.net.evil.example", false),
            ("a:b:c", false),
            ("[::1", false),
        ] {
            let mut headers = HeaderMap::new();
            if !host.is_empty() {
                headers.insert("host", host.parse().unwrap());
            }
            assert_eq!(named_by_us(&app, &headers), ours, "{host}");
        }
        assert!(loopback("::ffff:127.0.0.1".parse().unwrap()));
        assert_eq!(bind_host(true, " "), "0.0.0.0");
        assert_eq!(bind_host(false, ""), "127.0.0.1");
    }

    const BYPASS_OFF: &str = "[routing]\nprefilter_conversational_bypass_mode = 'off'";

    /// An unusable `[routing]` value is logged with its origin, and a usable one is not. The log is the process's own
    /// output, so the test that `name` is runs once more, by itself, to build the settings.
    fn unusable_settings_are_logged(name: &str) {
        const TIMEOUT: &str = "prefilter_classify_timeout_s";
        const CTX: &str = "router_ctx";
        const BYPASS: &str = "prefilter_conversational_bypass_mode";
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let shipped = std::fs::read_to_string(tree.join("usr/share/mios/mios.toml")).unwrap();
        let mut rows = vec![
            (shipped, vec![], vec![]),
            (String::new(), vec![], vec![]),
            (
                format!("[routing]\n{TIMEOUT} = 2.5\n{CTX} = 1024\n{BYPASS} = '  OFF '"),
                vec![
                    (
                        "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S".to_owned(),
                        " 0.5 ",
                    ),
                    ("MIOS_ROUTING_ROUTER_CTX".to_owned(), ""),
                ],
                vec![],
            ),
            (
                format!("[routing]\n{TIMEOUT} = 'x'"),
                vec![
                    ("MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S".to_owned(), "y"),
                    ("MIOS_PREFILTER_CLASSIFY_TIMEOUT_S".to_owned(), "z"),
                ],
                vec![
                    "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S='y'".to_owned(),
                    "MIOS_PREFILTER_CLASSIFY_TIMEOUT_S='z'".to_owned(),
                    "[routing].prefilter_classify_timeout_s='x'".to_owned(),
                ],
            ),
        ];
        for (key, tables, variables) in [
            (
                TIMEOUT,
                &["'banana'", "0", "-3", "True", "'1e400'", "[6]"][..],
                &["banana", "inf", "nan", "-inf", "1e400"][..],
            ),
            (
                CTX,
                &["'banana'", "0", "-100", "1.5", "16384.0", "True"],
                &["banana", "inf", "nan", "-inf", "1e400", "²"],
            ),
            (
                BYPASS,
                &["'banana'", "'yolo'", "'  '", "'on'", "1", "True"],
                &["on"],
            ),
        ] {
            for shown in tables {
                let toml = shown.replace("True", "true");
                rows.push((
                    format!("[routing]\n{key} = {toml}"),
                    vec![],
                    vec![format!("[routing].{key}={shown}")],
                ));
            }
            for value in variables {
                let name = format!("MIOS_ROUTING_{}", key.to_uppercase());
                let want = vec![format!("{name}='{value}'")];
                rows.push((String::new(), vec![(name, *value)], want));
            }
        }
        if std::env::var_os("MIOS_TEST_LOGGED").is_some() {
            for (toml, env, _) in &rows {
                crate::info!("next row");
                let env: Vec<_> = env.iter().map(|(name, value)| (&**name, *value)).collect();
                App::for_test(toml, &env).part::<Config>();
            }
            return;
        }
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("MIOS_TEST_LOGGED", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
        let logged: Vec<Vec<_>> = said
            .split("INFO next row")
            .skip(1)
            .map(|part| {
                let lines = part.lines();
                lines
                    .filter_map(|line| line.split_once(" WARNING routing: rejected "))
                    .map(|(_, what)| {
                        what.strip_suffix("; falling back to the next layer or the legacy default")
                            .unwrap()
                    })
                    .collect()
            })
            .collect();
        assert_eq!(logged.len(), rows.len());
        for (at, ((_, env, want), got)) in rows.iter().zip(logged).enumerate() {
            assert_eq!(got, *want, "row {at}, {env:?}");
        }
    }

    #[tokio::test]
    async fn what_goes_upstream_and_what_comes_back_from_a_failure() {
        unusable_settings_are_logged(
            "access::authn::tests::what_goes_upstream_and_what_comes_back_from_a_failure",
        );
        if std::env::var_os("MIOS_TEST_LOGGED").is_some() {
            return;
        }

        // A backend gets its own credential only.
        let app = App::for_test(
            "",
            &[
                ("MIOS_AGENT_PIPE_BACKEND", "http://gate:1/v1"),
                ("MIOS_AGENT_PIPE_BACKEND_KEY", " k1 "),
            ],
        );
        for (host, header) in [("peer:2", "X-Key: secret:x "), ("odd:3", "X-Key:")] {
            let config = app.part::<Config>();
            let mut agents = config.agent_auth_by_hostport.lock().unwrap();
            agents.insert(host.into(), header.into());
        }
        for (endpoint, given, sent) in [
            (
                "http://gate:1/v1/chat",
                "AUTHORIZATION",
                Some(("Authorization", "Bearer k1")),
            ),
            ("http://peer:2", "x-key", Some(("X-Key", "secret:x"))),
            ("http://odd:3/v1", "x-key", None),
            ("http://gate:12/v1", "x-key", None),
            ("", "x-key", None),
        ] {
            let pair = |(name, value): (&str, &str)| vec![(name.to_owned(), value.to_owned())];
            let mut headers = pair((given, "old"));
            apply_outbound_auth(&app, &mut headers, endpoint);
            assert_eq!(headers, pair(sent.unwrap_or((given, "old"))), "{endpoint}");
            let probe = sent.map(pair).unwrap_or_default();
            assert_eq!(probe_auth_headers(&app, endpoint), probe, "{endpoint}");
        }
        for (prio, text) in [
            (2.5, "2.5"),
            (0.0, "0"),
            (0.5, "0.5"),
            (10.0, "10"),
            (1234567.0, "1.23457e+06"),
            (0.00001234, "1.234e-05"),
            (100000.0, "100000"),
            (1e20, "1e+20"),
            (-3.25, "-3.25"),
            (0.1234567, "0.123457"),
        ] {
            let (headers, body) = ctx::scope(async {
                ctx::set(DispatchPrio(prio));
                let (mut headers, mut body) = (Vec::new(), json!({"model": "m"}));
                apply_outbound_auth(&app, &mut headers, "http://nobody:1");
                apply_priority_body(&mut body);
                (headers, body)
            })
            .await;
            assert_eq!(headers, [(PRIORITY_HEADER.to_owned(), text.to_owned())]);
            assert_eq!(body, json!({"model": "m", "priority": -prio}));
        }

        // `[routing]` holds an upstream question to a time, a length and a trust in its answer; a value that cannot be
        // used gives way to the next layer, then to what each call always had.
        const TIMEOUT: &str = "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S";
        const CTX: &str = "MIOS_ROUTING_ROUTER_CTX";
        const BYPASS: &str = "MIOS_ROUTING_PREFILTER_CONVERSATIONAL_BYPASS_MODE";
        let set = |key: &str, value: &str, env: &[(&str, &str)]| {
            let toml = match value {
                "" => String::new(),
                value => format!("[routing]\n{key} = {value}"),
            };
            App::for_test(&toml, env).part::<Config>()
        };
        for (toml, env, want) in [
            ("", None, None),
            ("6", None, Some(6.0)),
            ("2.5", None, Some(2.5)),
            ("2.5", Some((TIMEOUT, "11")), Some(11.0)),
            ("2.5", Some((TIMEOUT, " 0.5 ")), Some(0.5)),
            (
                "2.5",
                Some(("MIOS_PREFILTER_CLASSIFY_TIMEOUT_S", "4")),
                Some(4.0),
            ),
            ("6", Some((TIMEOUT, "banana")), Some(6.0)),
            ("6", Some((TIMEOUT, "inf")), Some(6.0)),
            ("6", Some((TIMEOUT, "-inf")), Some(6.0)),
            ("6", Some((TIMEOUT, "nan")), Some(6.0)),
            ("6", Some((TIMEOUT, "1e400")), Some(6.0)),
            ("'banana'", None, None),
            ("0", None, None),
            ("-3", None, None),
            ("true", None, None),
            ("nan", None, None),
            ("inf", None, None),
            ("-inf", None, None),
            ("'1e400'", None, None),
            ("[6]", None, None),
        ] {
            let config = set("prefilter_classify_timeout_s", toml, env.as_slice());
            assert_eq!(
                config.prefilter_classify_timeout_s, want,
                "{toml:?} {env:?}"
            );
        }
        // Half the window in characters, from 256 to 2000. A bad 1024 shows as anything but 512.
        for (toml, env, want) in [
            ("", None, 2000),
            ("16384", None, 2000),
            ("65536", None, 2000),
            ("1024", None, 512),
            ("10", None, 256),
            ("1024", Some((CTX, " 65536 ")), 2000),
            ("65536", Some(("MIOS_ROUTER_CTX", "1024")), 512),
            ("1024", Some((CTX, "inf")), 512),
            ("1024", Some((CTX, "-inf")), 512),
            ("1024", Some((CTX, "nan")), 512),
            ("1024", Some((CTX, "1e400")), 512),
            ("1024", Some((CTX, "16384.0")), 512),
            ("1024", Some((CTX, "²")), 512),
            ("1024", Some((CTX, "")), 512),
            ("'banana'", None, 2000),
            ("0", None, 2000),
            ("-100", None, 2000),
            ("1.5", None, 2000),
            ("1024.0", None, 2000),
            ("true", None, 2000),
            ("[1]", None, 2000),
            ("nan", None, 2000),
            ("inf", None, 2000),
            ("-inf", None, 2000),
        ] {
            let config = set("router_ctx", toml, env.as_slice());
            assert_eq!(
                config.prefilter_classify_input_chars, want,
                "{toml:?} {env:?}"
            );
        }
        for (toml, env, want) in [
            ("", None, "model"),
            ("'model'", None, "model"),
            ("'off'", None, "off"),
            ("'  OFF '", None, "off"),
            ("'off'", Some((BYPASS, "model")), "model"),
            (
                "'model'",
                Some(("MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE", " Off ")),
                "off",
            ),
            ("'off'", Some((BYPASS, "on")), "off"),
            ("'banana'", None, "model"),
            ("'yolo'", None, "model"),
            ("'  '", None, "model"),
            ("''", None, "model"),
            ("'on'", None, "model"),
            ("1", None, "model"),
            ("true", None, "model"),
        ] {
            let config = set("prefilter_conversational_bypass_mode", toml, env.as_slice());
            assert_eq!(
                config.prefilter_conversational_bypass_mode, want,
                "{toml:?} {env:?}"
            );
        }

        // The domain question carries the settings' length and time.
        let web = r#"{"choices": [{"message": {"content": "{\"domain\": \"web\"}"}}]}"#;
        let (at, seen) = stub::serve(move |_, _| (200, web.into())).await;
        let late = stub::late(2.5, web.into()).await;
        let ask = |at: &str, routing: &str, budget: &str| {
            let app = App::for_test(
                &format!("[routing]\n{routing}"),
                &[
                    ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", at),
                    ("MIOS_AGENT_PIPE_ROUTER_MODEL", "small"),
                    ("MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S", budget),
                ],
            );
            app.preset(RoutingDomains {
                domains: json!({"web": {"desc": "web research", "verbs": ["web_search"]}}),
                enabled: true,
            });
            async move {
                let started = std::time::Instant::now();
                let domain = route_domain(&app, &"x".repeat(3000)).await;
                (domain.is_some(), started.elapsed().as_secs_f64())
            }
        };
        for (routing, chars) in [
            ("", 2000),
            ("router_ctx = 1024", 512),
            ("router_ctx = 10", 256),
        ] {
            assert!(ask(&at, routing, "30").await.0, "{routing}");
            let asked = seen.lock().unwrap().pop().unwrap();
            let body: Value = serde_json::from_str(asked.split_once(' ').unwrap().1).unwrap();
            let text = body["messages"][1]["content"].as_str().unwrap();
            assert_eq!(text, "x".repeat(chars), "{routing}");
        }
        let (short, legacy, unusable, long) = tokio::join!(
            ask(&late, "prefilter_classify_timeout_s = 0.2", "30"),
            ask(&late, "", "1"),
            ask(&late, "prefilter_classify_timeout_s = 'banana'", "1"),
            ask(&late, "prefilter_classify_timeout_s = 30", "1"),
        );
        for (case, (answered, took), least, most) in [
            ("its own limit", short, 0.2, 0.99),
            ("none set", legacy, 1.0, 2.49),
            ("an unusable one", unusable, 1.0, 2.49),
        ] {
            assert!(
                !answered && (least..most).contains(&took),
                "{case}: {took} s"
            );
        }
        assert!(long.0, "the setting wins over the call's own limit");

        // A turn's plan, from the model's verdict to its route.
        let chat = json!({"intent": "chat", "refined_text": "hello there", "reply": "Hi!",
            "web": false, "news": false, "local_state": false});
        let tool = json!({"intent": "dispatch", "refined_text": "open example.org", "tool": "open_url",
            "args": {"url": "https://example.org"}, "web": false, "news": false, "local_state": false});
        let env_off = Some(("MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE", "off"));
        let odd = "[routing]\nprefilter_conversational_bypass_mode = 'banana'";
        for (routing, env, text, verdict, mode, why) in [
            (
                "",
                None,
                "hello there",
                Some(&chat),
                "chat",
                "conversational reply",
            ),
            (
                odd,
                None,
                "hello there",
                Some(&chat),
                "chat",
                "conversational reply",
            ),
            (
                BYPASS_OFF,
                None,
                "hello there",
                Some(&chat),
                "agent",
                "bypass disabled",
            ),
            (
                "",
                env_off,
                "hello there",
                Some(&chat),
                "agent",
                "bypass disabled",
            ),
            (
                "",
                None,
                "open example.org",
                Some(&tool),
                "dispatch",
                "single verb",
            ),
            (
                BYPASS_OFF,
                None,
                "open example.org",
                Some(&tool),
                "dispatch",
                "single verb",
            ),
            ("", None, "hello there", None, "agent", "unclassified"),
            (
                BYPASS_OFF,
                None,
                "hello there",
                None,
                "agent",
                "unclassified",
            ),
        ] {
            let reply = verdict.map(|verdict| {
                json!({"choices": [{"message": {"content": verdict.to_string()}}]}).to_string()
            });
            let at = match &reply {
                Some(reply) => {
                    let reply = reply.clone();
                    stub::serve(move |_, _| (200, reply.clone())).await.0
                }
                None => late.clone(),
            };
            let mut all = vec![
                ("MIOS_REFINE_ENDPOINT", &*at),
                ("MIOS_REFINE_MODEL", "small"),
                ("MIOS_REFINE_ATTEMPTS", "1"),
                ("MIOS_REFINE_TIMEOUT_SECONDS", "1"),
                ("MIOS_PGVECTOR_ENABLE", "false"),
            ];
            all.extend(env);
            let toml = format!("{routing}\n[verbs.open_url]\nsection = 't'\npermission = 'write'");
            let app = App::for_test(&toml, &all);
            let plan = ctx::scope(async {
                ctx::set(RoutedDomain(Some("web".into())));
                refine_intent(&app, text, &[], None, None).await.unwrap()
            })
            .await;
            assert_eq!(plan.is_some(), verdict.is_some(), "{text}");
            let plan = ensure_action_route(&app, plan, text, &Value::Null, &json!({}));
            let route = route(&app, plan.as_ref()).to_dict();
            let reason = route["reason"].as_str().unwrap();
            assert_eq!(route["mode"], mode, "{routing} {env:?} {route}");
            assert!(reason.contains(why), "{routing} {env:?} {route}");
        }

        // What a backend's failure says stays here.
        const CANARY: &str = "private-internal-path-and-credential-canary";
        let (broken, _) = stub::serve(|_, _| (200, CANARY.into())).await;
        for at in [&*broken, "http://127.0.0.1:1"] {
            let port = at.rsplit(':').next().unwrap();
            let tools = format!("{at}/{CANARY}/v1");
            let app = App::for_test(
                &format!("[ports]\nagent_pipe = {port}"),
                &[
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND", &tools),
                    ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", &tools),
                    ("MIOS_PGVECTOR_ENABLE", "false"),
                ],
            );
            let request = axum::extract::Request::post("/v1/responses")
                .body(axum::body::Body::from(
                    r#"{"model": "mios-orchestrator", "input": "hello"}"#,
                ))
                .unwrap();
            let responses = chat::router().with_state(app.clone()).oneshot(request);
            let turn = json!({"messages": [{"role": "user", "content": "hello"}],
                "tools": [{"type": "function", "function": {"name": "caller_tool"}}]});
            let relay = ctx::scope(client_tools_complete(&app, &turn, false, "chat", "public"));
            for (what, reply) in [
                ("response", responses.await.unwrap()),
                ("tool", relay.await),
            ] {
                let status = reply.status().as_u16();
                let body = axum::body::to_bytes(reply.into_body(), 1 << 20)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(status, 502, "{what} {at}: {body}");
                assert_eq!(
                    body["error"]["message"],
                    format!("The {what} backend is unavailable"),
                    "{at}: {body}"
                );
                assert!(!body.to_string().contains(CANARY), "{body}");
            }
        }
    }
}
