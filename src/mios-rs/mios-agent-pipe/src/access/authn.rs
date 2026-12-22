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
pub fn from_tailscaled(app: &Arc<App>, peer: SocketAddr, here: SocketAddr) -> bool {
    const GROUP: &str = "/sys/fs/cgroup/system.slice/tailscaled.service";
    matches!(owner(peer, here), Some((0, group))
        if std::fs::metadata(GROUP).is_ok_and(|unit| unit.ino() == group))
}

/// What the local tailscaled answers for an address, or None.
pub fn whois<'a>(
    app: &'a Arc<App>,
    address: &'a str,
    socket: &'a str,
) -> BoxFuture<'a, Option<Value>> {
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
    use std::{io::Write, path::Path};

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

    #[test]
    fn a_backend_gets_only_its_own_credential() {
        let app = App::for_test(
            "",
            &[
                ("MIOS_AGENT_PIPE_BACKEND", "http://gate:1/v1"),
                ("MIOS_AGENT_PIPE_BACKEND_KEY", " k1 "),
            ],
        );
        let config = app.part::<Config>();
        let mut agents = config.agent_auth_by_hostport.lock().unwrap();
        agents.insert("peer:2".into(), "X-Key: secret:x ".into());
        agents.insert("odd:3".into(), "X-Key:".into());
        drop(agents);
        let sent = |endpoint: &str, name: &str| {
            let mut headers = vec![(name.to_owned(), "old".to_owned())];
            apply_outbound_auth(&app, &mut headers, endpoint);
            headers
        };
        let pair = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        assert_eq!(
            sent("http://gate:1/v1/chat", "AUTHORIZATION"),
            pair("Authorization", "Bearer k1")
        );
        assert_eq!(sent("http://peer:2", "x-key"), pair("X-Key", "secret:x"));
        for other in ["http://odd:3/v1", "http://gate:12/v1", ""] {
            assert_eq!(sent(other, "x-key"), pair("x-key", "old"), "{other}");
            assert_eq!(probe_auth_headers(&app, other), []);
        }
    }

    #[tokio::test]
    async fn the_dispatch_priority_goes_with_the_request() {
        let app = App::for_test("", &[]);
        ctx::scope(async {
            ctx::set(DispatchPrio(2.5));
            let (mut headers, mut body) = (Vec::new(), json!({"model": "m"}));
            apply_outbound_auth(&app, &mut headers, "http://nobody:1");
            apply_priority_body(&mut body);
            assert_eq!(headers, [(PRIORITY_HEADER.to_owned(), "2.5".to_owned())]);
            assert_eq!(body, json!({"model": "m", "priority": -2.5}));
        })
        .await;
        let values = [
            0.0, 0.5, 10.0, 1234567.0, 0.00001234, 100000.0, 1e20, -3.25, 0.1234567,
        ];
        assert_eq!(
            values.map(general).join(" "),
            "0 0.5 10 1.23457e+06 1.234e-05 100000 1e+20 -3.25 0.123457"
        );
    }

    #[test]
    fn a_shared_key_is_the_operator_and_nothing_else_is() {
        let env = [
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "k1"),
            ("MIOS_AGENT_PIPE_INGRESS_KEY", "k2"),
            ("MIOS_CALLER_KEYS_PATH", "/nonexistent/keys.json"),
        ];
        let app = App::for_test("", &env);
        let operator = json!({"principal": "operator", "scope": "full", "via": "shared-key"});
        assert_eq!(
            check_inbound_principal(&app, " k1 "),
            Some(operator.clone())
        );
        assert_eq!(check_inbound_principal(&app, "k2"), Some(operator));
        let open = App::for_test("", &env[2..]);
        for (app, token) in [(&app, "k3"), (&app, ""), (&open, ""), (&open, "k1")] {
            assert_eq!(check_inbound_principal(app, token), None, "{token}");
        }
    }

    #[test]
    fn the_key_file_is_read_again_when_it_changes() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap().to_owned();
        let app = App::for_test("", &[("MIOS_CALLER_KEYS_PATH", &path)]);
        let mut write = |text: &str, at: u64| {
            file.as_file().set_len(0).unwrap();
            std::io::Seek::rewind(&mut file).unwrap();
            file.write_all(text.as_bytes()).unwrap();
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
            file.as_file().set_modified(at).unwrap();
        };
        write(r#"{"keys": {"a": {"principal": "ci"}}}"#, 1);
        assert_eq!(caller_key(&app, "a"), Some(json!({"principal": "ci"})));
        write("{broken", 2);
        assert!(caller_key(&app, "a").is_some(), "the keys stay");
        write(r#"{"b": "bob", "c": ""}"#, 3);
        assert_eq!(caller_key(&app, "b"), Some(json!("bob")));
        assert_eq!((caller_key(&app, "a"), caller_key(&app, "c")), (None, None));
        write(
            r#"{"n": {"principal": "night", "since": NaN, "seen": 1e999}}"#,
            4,
        );
        assert_eq!(caller_key(&app, "n").unwrap()["principal"], "night");
        let away = tempfile::tempdir().unwrap();
        std::fs::rename(&path, away.path().join("keys")).unwrap();
        assert_eq!(caller_key(&app, "n"), None);
        std::fs::rename(away.path().join("keys"), &path).unwrap();
        assert_eq!(caller_key(&app, "n"), None, "the time it had");
        write(r#"{"n": "night"}"#, 5);
        assert!(caller_key(&app, "n").is_some());
    }

    #[tokio::test]
    async fn only_an_allowed_person_or_tag_has_a_tailnet_identity() {
        let folder = tempfile::tempdir().unwrap();
        let socket = tailscaled(folder.path());
        let app = App::for_test(
            &format!(
                "[security]\noffbox_accept = [\"whois\"]\ntailnet_allow_users = [\"owner@example.com\"]\n\
                 tailnet_allow_tags = [\"tag:mios-admin\"]\ntailscaled_socket = \"{socket}\""
            ),
            &[],
        );
        let policy = offbox_policy(&app);
        for (address, want) in [
            ("100.64.0.9", "tailnet:owner@example.com"),
            ("100.64.0.11", "tailnet:tag:mios-admin"),
            ("100.64.0.12", ""),
            ("100.64.0.99", ""),
            ("100.64.0.9 HTTP/1.0\r\nX: y", ""),
            ("fd7a::9", "tailnet:owner@example.com"),
            ("fd7a::9%eth0", ""),
        ] {
            let found = whois(&app, address, &policy.socket).await;
            assert_eq!(whois_identity(found.as_ref(), &policy), want, "{address}");
        }
        assert_eq!(whois(&app, "100.64.0.9", "/nonexistent.sock").await, None);
        let odd = json!({"Node": {"Tags": "tag:mios-admin"}, "UserProfile": {"LoginName": "owner@example.com"}});
        assert_eq!(whois_identity(Some(&odd), &policy), "");
        let mixed = json!({"Node": {"Tags": ["tag:mios-admin", {"x": 1}]}});
        assert_eq!(whois_identity(Some(&mixed), &policy), "");
    }

    #[test]
    fn a_name_someone_else_points_here_is_not_ours() {
        let app = App::for_test("[security]\nallowlist_hosts = [\"localhost\"]", &[]);
        let me = machine_name();
        let ours = |host: &str| {
            let mut headers = HeaderMap::new();
            if !host.is_empty() {
                headers.insert("host", host.parse().unwrap());
            }
            named_by_us(&app, &headers)
        };
        for host in [
            "",
            "192.168.1.2:8700",
            "[fd7a::1]:8700",
            "Portal.t.ts.net",
            "localhost:1",
            &me,
            &format!("{me}.lan"),
        ] {
            assert!(ours(host), "{host}");
        }
        for host in ["rebound.example", "ts.net.evil.example", "a:b:c", "[::1"] {
            assert!(!ours(host), "{host}");
        }
        assert!(loopback("::ffff:127.0.0.1".parse().unwrap()));
        assert_eq!(bind_host(true, " "), "0.0.0.0");
        assert_eq!(bind_host(false, ""), "127.0.0.1");
    }
}
