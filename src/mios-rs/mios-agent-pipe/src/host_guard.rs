// AI-hint: DNS-rebinding guard: refuses a request whose Host or Origin names a machine this one does not answer to.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/host_guard.py, usr/share/mios/mios.toml [security]
//! A page on another site can point its name at 127.0.0.1 and call agent-pipe with the browser's reach. It cannot hide the
//! name: Host and Origin carry it. An address cannot be rebound, so it passes; a name must be in
//! `[security].allowlist_hosts` or `host_guard_extra_hosts`, end in one of `host_guard_suffixes`, or be this machine's own.
use crate::{app::App, auth, kernel::config, py};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{collections::HashSet, net::IpAddr, sync::Arc};

struct Allowed {
    names: HashSet<String>,
    suffixes: Vec<String>,
}

/// This machine's own name, "" when it cannot be read.
pub fn hostname() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    name.trim_end().to_owned()
}

/// What `[security]` allows, or None when the guard is off.
fn allowed(section: &Value) -> Option<Allowed> {
    if section["host_guard"] == Value::Bool(false) {
        return None;
    }
    let texts = |key: &str| {
        let rows = section[key].as_array().into_iter().flatten();
        rows.map(|row| py::str(row).to_lowercase())
            .collect::<Vec<_>>()
    };
    let mut names: HashSet<String> = texts("allowlist_hosts").into_iter().collect();
    names.extend(texts("host_guard_extra_hosts"));
    names.insert(hostname().to_lowercase());
    Some(Allowed {
        names,
        suffixes: texts("host_guard_suffixes"),
    })
}

/// The host in `user@host:port/...`, in lower case and without brackets; "" when it is malformed.
fn host_in(value: &str) -> String {
    // A browser drops tabs from an address as well.
    let value = value.replace('\t', "");
    let place = value.split(['/', '?', '#']).next().unwrap_or_default();
    let brackets = place.contains('[');
    if brackets != place.contains(']') {
        return String::new();
    }
    let place = place.rsplit('@').next().unwrap_or_default();
    let Some((before, rest)) = place.split_once('[') else {
        if brackets {
            return String::new(); // only the user name has them
        }
        let name = place.split(':').next().unwrap_or_default();
        return name.to_lowercase();
    };
    match rest.split_once(']') {
        Some((name, after))
            if before.is_empty()
                && (after.is_empty() || after.starts_with(':'))
                && name.contains(':')
                && is_address(name) =>
        {
            name.to_lowercase()
        }
        _ => String::new(),
    }
}

fn is_address(name: &str) -> bool {
    match name.split_once('%') {
        // The interface an IPv6 address belongs to.
        Some((address, zone)) => {
            !zone.is_empty()
                && !zone.contains('%')
                && address.parse::<IpAddr>().is_ok_and(|a| a.is_ipv6())
        }
        None => name.parse::<IpAddr>().is_ok(),
    }
}

/// Why the request is refused, or None when its Host, and its Origin if it has one, are allowed.
fn refusal(host: Option<&str>, origin: Option<&str>, allowed: &Allowed) -> Option<String> {
    let ok = |value: &str| {
        let name = host_in(value);
        !name.is_empty()
            && (is_address(&name)
                || allowed.names.contains(&name)
                || allowed.suffixes.iter().any(|end| name.ends_with(end)))
    };
    let outside = |what: &str, value: &str| {
        let value = py::repr_str(value);
        Some(format!(
            "{what} {value} is outside [security].allowlist_hosts"
        ))
    };
    if let Some(host) = host.filter(|host| !ok(host)) {
        return outside("Host", host);
    }
    match origin.unwrap_or_default() {
        "" => None,
        "null" => Some("Origin 'null' is not allowed".into()),
        origin => {
            let place = origin.split_once("://").map_or(origin, |(_, place)| place);
            if ok(place) {
                None
            } else {
                outside("Origin", origin)
            }
        }
    }
}

/// A header's text; every byte is one character, as HTTP has it.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    let bytes = headers.get(name)?.as_bytes();
    Some(bytes.iter().map(|byte| char::from(*byte)).collect())
}

/// The outermost layer: `axum::middleware::from_fn_with_state(app, host_guard_mw)`.
/// The unix socket has no browser behind it and is not checked; neither is a websocket, as in the Python server.
pub fn host_guard_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move {
        let (parts, body) = request.into_parts();
        let scope = auth::scope(&parts);
        let unchecked = scope.is_unix_socket || matches!(scope.scheme.as_str(), "ws" | "wss");
        let why = if unchecked {
            None
        } else {
            allowed(&config::toml_section(&app, "security")).and_then(|allowed| {
                let text = |name| header(&parts.headers, name);
                refusal(text("host").as_deref(), text("origin").as_deref(), &allowed)
            })
        };
        match why {
            Some(why) => (
                StatusCode::FORBIDDEN,
                Json(json!({"error": {"message": why, "type": "host_guard", "code": 403}})),
            )
                .into_response(),
            None => next.run(Request::from_parts(parts, body)).await,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    #[test]
    fn only_addresses_and_known_names_pass() {
        let known = Allowed {
            names: ["localhost", "blade"].map(String::from).into(),
            suffixes: vec![".ts.net".into()],
        };
        let why = |host, origin| refusal(host, origin, &known);
        // Decisions and texts are those of the Python module.
        for host in [
            "localhost:8700",
            "LOCALHOST",
            "127.0.0.1:1",
            "[::1]:8700",
            "[fe80::1%eth0]",
            "[::ffff:1.2.3.4]",
            "a.ts.net",
            "u@localhost",
            "localhost/evil",
            "localhost?x",
            "localhost:99999",
            "\tlocal\thost",
        ] {
            assert_eq!(why(Some(host), None), None, "{host}");
        }
        for host in [
            "evil.example",
            "::1",
            "",
            "ts.net",
            "localhost@evil.example",
            "evil/localhost",
            "[::1",
            "x[::1]",
            "[::1]x",
            "[localhost]",
            "[1.2.3.4]",
            "[::1]@evil",
            "[::1]@localhost",
            "127.1",
            "0127.0.0.1",
            "localhost.",
        ] {
            let want = format!("Host '{host}' is outside [security].allowlist_hosts");
            assert_eq!(why(Some(host), None), Some(want));
        }
        assert_eq!(why(None, None), None);
        for origin in [
            "",
            "https://localhost:1",
            "app://localhost/x",
            "blade",
            "https://a.ts.net",
        ] {
            assert_eq!(why(Some("localhost"), Some(origin)), None, "{origin}");
        }
        for origin in ["https://evil.example", "a://b://localhost"] {
            let want = format!("Origin '{origin}' is outside [security].allowlist_hosts");
            assert_eq!(why(Some("localhost"), Some(origin)), Some(want));
        }
        let null = why(Some("localhost"), Some("null"));
        assert_eq!(null.as_deref(), Some("Origin 'null' is not allowed"));
    }

    #[test]
    fn only_false_turns_the_guard_off() {
        assert!(allowed(&json!({"host_guard": false})).is_none());
        let set = allowed(&json!({"host_guard": 0, "allowlist_hosts": ["A", 3],
            "host_guard_extra_hosts": ["B"], "host_guard_suffixes": [".TS.net"]}))
        .unwrap();
        assert!(["a", "3", "b", &hostname().to_lowercase()]
            .iter()
            .all(|name| set.names.contains(*name)));
        assert_eq!(set.suffixes, [".ts.net"]);
    }

    #[tokio::test]
    async fn a_refused_request_does_not_reach_the_routes() {
        let app = App::for_test("[security]\nallowlist_hosts = ['localhost']", &[]);
        let routes = axum::Router::new()
            .route("/", axum::routing::get(|| async { "in" }))
            .layer(axum::middleware::from_fn_with_state(app, host_guard_mw));
        let ask = |host: &str, scope: auth::Scope| {
            let mut request = Request::builder().uri("/").header("host", host);
            request.extensions_mut().unwrap().insert(scope);
            let answer = routes
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap());
            async {
                let (parts, body) = answer.await.unwrap().into_parts();
                let body = axum::body::to_bytes(body, 9999).await.unwrap();
                (
                    parts.status.as_u16(),
                    String::from_utf8(body.into()).unwrap(),
                )
            }
        };
        let tcp = auth::Scope::default;
        assert_eq!(ask("localhost:1", tcp()).await, (200, "in".into()));
        let refused = r#"{"error":{"message":"Host 'evil.example' is outside [security].allowlist_hosts","type":"host_guard","code":403}}"#;
        assert_eq!(ask("evil.example", tcp()).await, (403, refused.into()));
        let unix = auth::Scope {
            is_unix_socket: true,
            ..tcp()
        };
        assert_eq!(ask("evil.example", unix).await.0, 200);
    }
}
