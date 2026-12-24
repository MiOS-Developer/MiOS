// AI-hint: Portal service links and embed metadata, the same-origin terminal and chat pages, and the HTTP and WebSocket proxy to registered loopback services.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal_proxy/pages.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, src/mios-rs/mios-agent-pipe/src/routing/portal.rs
use crate::{
    app::App,
    auth, http, info,
    kernel::config::{self, Config},
    py, warning,
};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{
        ws::{self, WebSocket, WebSocketUpgrade},
        Request,
    },
    http::{
        header::{self, InvalidHeaderValue},
        request::Parts,
        HeaderMap, HeaderName, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{future::BoxFuture, Sink, SinkExt, Stream, StreamExt};
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, Notify},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    tungstenite::{
        self,
        error::ProtocolError,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{CloseFrame, Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

mod pages;
pub use pages::{render_terminal_html, render_v1_chat_html};

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];
const NON_UI_CONTAINERS: &[&str] = &[
    "mios-webtools-crawl4ai",
    "mios-webtools-firecrawl-api",
    "mios-llm-heavy",
    "mios-headscale",
    "mios-radosgw",
];
const NON_UI_PATHS: &[&str] = &["/healthz", "/v1/models", "/metrics"];
const DIRECT_HTTP_MARKERS: &[&str] = &[
    "open-webui",
    "open webui",
    "owui",
    "code-server",
    "code server",
    "guacamole",
];
/// The WebSocket limits the Python server and client libraries applied: a ping to the service every 20 s answered within
/// 20 s, 10 s to connect or to close, 16 MiB for one message from a browser.
const WS_PING: Duration = Duration::from_secs(20);
const WS_OPEN_CLOSE: Duration = Duration::from_secs(10);
const WS_BROWSER_MAX: usize = 16 << 20;

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

// ---- links -----------------------------------------------------------------------------------

/// The first value of a header; "" when absent.
fn first_header(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).map_or(String::new(), |v| {
        v.as_bytes().iter().map(|b| char::from(*b)).collect()
    })
}

/// The first entry of a comma-separated forwarding header.
fn forwarded(headers: &HeaderMap, name: &str) -> String {
    let all = first_header(headers, name);
    all.split(',').next().unwrap_or("").trim().to_owned()
}

/// "http" or "https": the first X-Forwarded-Proto value when it is one of them, else the `auth::Scope` scheme when it is, else "http".
pub fn request_scheme(request: &Parts) -> String {
    [
        forwarded(&request.headers, "x-forwarded-proto"),
        auth::scope(request).scheme.trim().to_owned(),
    ]
    .iter()
    .map(|scheme| scheme.to_lowercase())
    .find(|scheme| matches!(scheme.as_str(), "http" | "https"))
    .unwrap_or_else(|| "http".into())
}

/// The host without its port (an IPv6 address keeps its brackets); empty when it is not a plain host.
pub fn strip_host_port(host: &str) -> String {
    let digits = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    let host = host.trim();
    if host.contains(|c: char| c.is_whitespace() || c.is_ascii_control() || "@/\\?#;".contains(c)) {
        return String::new();
    }
    let name = if let Some(inner) = host.strip_prefix('[') {
        inner.split_once(']').and_then(|(inner, rest)| {
            let plain = !inner.is_empty() && !inner.contains('[');
            let port = rest.is_empty() || rest.strip_prefix(':').is_some_and(digits);
            (plain && port).then(|| &host[..inner.len() + 2])
        })
    } else {
        match host.split_once(':') {
            Some((name, port)) => (!name.is_empty() && digits(port)).then_some(name),
            None => Some(host),
        }
    };
    name.unwrap_or("").to_owned()
}

/// The scheme of the service's own address.
fn local_scheme(svc: &Value) -> String {
    py::str_or_empty(&svc["local"])
        .split_once("://")
        .map(|(scheme, _)| scheme.to_lowercase())
        .filter(|scheme| !scheme.is_empty())
        .unwrap_or_else(|| "http".into())
}

fn service_path(svc: &Value) -> String {
    Some(py::str_or_empty(&svc["path"]))
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/".into())
}

/// The address a browser opens for service `svc`: MIOS_PUBLIC_HOST, then `public_host_cfg`, then the request's own host, then `default_host`.
pub fn resolve_public_url(
    app: &Arc<App>,
    request: &Parts,
    svc: &Value,
    default_host: &str,
    public_host_cfg: &str,
) -> String {
    let end = format!("{}{}", py::str(&svc["port"]), service_path(svc));
    let from_env = config::env_str(app, "MIOS_PUBLIC_HOST", "");
    let explicit = [from_env.trim(), public_host_cfg.trim()]
        .into_iter()
        .find(|host| !host.is_empty());
    if let Some(host) = explicit {
        return format!("https://{host}:{end}");
    }
    let mut own = forwarded(&request.headers, "x-forwarded-host");
    if own.is_empty() {
        own = first_header(&request.headers, "host");
    }
    let own = strip_host_port(&own);
    if !own.is_empty() {
        return format!("{}://{own}:{end}", request_scheme(request));
    }
    let mut host = strip_host_port(default_host);
    if host.is_empty() {
        host = "localhost".into();
    }
    format!("{}://{host}:{end}", local_scheme(svc))
}

/// (embeddable, embed_url) of a service card; the URL is empty when it cannot be embedded.
pub fn embed_metadata(request: &Parts, svc: &Value, public_url: &str) -> (bool, String) {
    let port = py::str(&svc["port"]);
    let path = service_path(svc);
    if svc["kind"] == "terminal" {
        return (true, format!("/portal/terminal/{port}"));
    }
    let container = py::str_or_empty(&svc["container_name"]).to_lowercase();
    let name = py::str_or_empty(&svc["name"]).to_lowercase();
    if NON_UI_PATHS.contains(&path.as_str()) || NON_UI_CONTAINERS.contains(&container.as_str()) {
        return (false, String::new());
    }
    let direct = DIRECT_HTTP_MARKERS
        .iter()
        .any(|mark| container.contains(mark) || name.contains(mark));
    if direct && request_scheme(request) == "http" {
        return (true, public_url.to_owned());
    }
    (true, format!("/portal/proxy/{port}{path}"))
}

// ---- what the proxy refuses and rewrites -------------------------------------------------------

/// `urllib.parse.unquote`
pub(crate) fn unquote(text: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16));
    let (from, mut to, mut at) = (text.as_bytes(), Vec::with_capacity(text.len()), 0);
    while at < from.len() {
        match (from[at], hex(from.get(at + 1)), hex(from.get(at + 2))) {
            (b'%', Some(high), Some(low)) => {
                to.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                to.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&to).into_owned()
}

/// `urllib.parse.quote(text, safe=safe)`
pub(crate) fn quote(text: &str, safe: &str) -> String {
    text.bytes()
        .map(|b| match char::from(b) {
            c if c.is_ascii_alphanumeric() || "_.-~".contains(c) || safe.contains(c) => c.into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A path that climbs, however many times it is percent-encoded (ten layers are undone).
fn has_path_traversal(path: &str) -> bool {
    let climbs = |p: &str| p.contains(['\\', '\0']) || p.split('/').any(|part| part == "..");
    let mut now = path.to_owned();
    for _ in 0..10 {
        if climbs(&now) {
            return true;
        }
        let next = unquote(&now);
        if next == now {
            return false;
        }
        now = next;
    }
    climbs(&now)
}

/// The cookies without the Portal's own session and device cookies.
fn strip_portal_cookie(cookies: &str) -> String {
    let ours = |item: &str| {
        let name = item.split('=').next().unwrap_or("").trim();
        let name = name.strip_prefix("__Host-").unwrap_or(name);
        matches!(name, "mios_portal" | "mios_device")
    };
    let kept: Vec<&str> = cookies
        .split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty() && !ours(item))
        .collect();
    kept.join("; ")
}

fn rewrite_csp(csp: &str, port: i64) -> String {
    static OWN: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?i)(?:https?|wss?)://(?:127\.0\.0\.1|localhost):([0-9]+)\b"));
    let port = port.to_string();
    let mut kept: Vec<String> = csp
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty() && !part.to_lowercase().starts_with("frame-ancestors"))
        .map(|part| {
            OWN.replace_all(part, |m: &Captures| {
                if m[1] == port { "'self'" } else { &m[0] }.to_owned()
            })
            .into_owned()
        })
        .collect();
    kept.push("frame-ancestors 'self'".into());
    kept.join("; ")
}

fn rewrite_location(to: &str, port: i64) -> String {
    static OWN: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^(?i:https?://(?:127\.0\.0\.1|localhost)):([0-9]+)(/.*)?$"));
    let prefix = format!("/portal/proxy/{port}");
    if let Some(own) = OWN.captures(to).filter(|m| m[1] == port.to_string()) {
        return prefix + own.get(2).map_or("/", |path| path.as_str());
    }
    if to.starts_with('/') && !to.starts_with("//") && !to.starts_with(&format!("{prefix}/")) {
        return prefix + to;
    }
    to.to_owned()
}

fn rewrite_set_cookie(cookie: &str, port: i64, scheme: &str) -> String {
    let prefix = format!("/portal/proxy/{port}");
    let mut parts = cookie.split(';').map(str::trim).filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return cookie.to_owned();
    };
    let (mut out, mut has_path) = (vec![first.to_owned()], false);
    for part in parts {
        let lower = part.to_lowercase();
        if lower.starts_with("domain=") || scheme == "http" && lower == "secure" {
            continue;
        }
        if lower.starts_with("path=") {
            has_path = true;
            let path = part.split_once('=').map_or("", |(_, path)| path.trim());
            if !path.starts_with(&prefix) {
                let slash = if path.starts_with('/') { "" } else { "/" };
                out.push(format!("Path={prefix}{slash}{path}"));
                continue;
            }
        }
        out.push(part.to_owned());
    }
    if !has_path {
        out.push(format!("Path={prefix}/"));
    }
    out.join("; ")
}

/// Root-relative links into the proxy, and the page's `<base>` kept on its own folder: an app under a path loads its
/// files by relative name, so a base at the proxy root would ask for them in the wrong place.
fn rewrite_html(text: &str, port: i64, path: &str) -> String {
    static BASE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<base\b"));
    static BASE_HREF: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"(?i)(<base\b[^>]*\bhref\s*=\s*["'])([^"']*)(["'])"#));
    static HEAD: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)<head\b[^>]*>"));
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"(?i)\b(?:href|src|action)\s*=\s*["']/"#));
    let prefix = format!("/portal/proxy/{port}");
    let parents = path.rsplit_once('/').map_or("", |(parents, _)| parents);
    // The path arrives decoded: a quote in it must not end the attribute.
    let folder: String = parents
        .split('/')
        .filter(|part| !part.is_empty())
        .map(|part| format!("/{}", quote(part, "")))
        .collect();
    let own_folder = format!("{prefix}{folder}/");
    let text = if BASE.is_match(text) {
        BASE_HREF.replacen(text, 1, |m: &Captures| {
            let href = &m[2];
            let kept = if !href.starts_with('/') || href.starts_with("//") {
                own_folder.clone()
            } else if href.starts_with(&format!("{prefix}/")) {
                href.to_owned()
            } else {
                prefix.clone() + &quote(href, "/%")
            };
            format!("{}{kept}{}", &m[1], &m[3])
        })
    } else {
        HEAD.replacen(text, 1, |m: &Captures| {
            format!(r#"{}<base href="{own_folder}">"#, &m[0])
        })
    };
    let own = format!("{}/", &prefix[1..]);
    let (mut out, mut done, mut at) = (String::with_capacity(text.len()), 0, 0);
    while let Some(link) = LINK.find_at(&text, at) {
        let rest = &text[link.end()..];
        at = link.end();
        let proxied = rest
            .get(..own.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(&own));
        if !rest.starts_with('/') && !proxied {
            out.push_str(&text[done..link.end() - 1]);
            out.push_str(&prefix);
            out.push('/');
            done = link.end();
            at += rest.find(['"', '\'']).unwrap_or(rest.len());
        }
    }
    out.push_str(&text[done..]);
    out
}

// ---- HTTP ------------------------------------------------------------------------------------

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

/// The entry for `port`; the last one when two share it.
fn service(services: &[Value], port: i64) -> Option<&Value> {
    services
        .iter()
        .rev()
        .find(|svc| py::int(&svc["port"]) == Some(port))
}

/// The service's address for this path and query, percent-encoded; None when it cannot be a URL.
fn target(scheme: &str, port: i64, path: &str, query: Option<&str>) -> Option<reqwest::Url> {
    let mut raw = format!(
        "{scheme}://127.0.0.1:{port}/{}",
        path.trim_start_matches('/')
    );
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        raw = format!("{raw}?{query}");
    }
    if raw.contains(|c: char| c.is_ascii_control()) {
        return None;
    }
    reqwest::Url::parse(&raw).ok()
}

/// The headers the service gets; None when one cannot be sent on.
fn upstream_headers(headers: &HeaderMap, origin: &str, port: i64) -> Option<Vec<(String, String)>> {
    // A page is rewritten here, so the app's validators do not describe what the browser holds: a page is always
    // fetched whole, and files keep their caching.
    let page = matches!(
        first_header(headers, "sec-fetch-dest").as_str(),
        "document" | "iframe" | "frame"
    ) || first_header(headers, "accept").contains("text/html");
    let (mut out, mut cookies) = (Vec::<(String, String)>::new(), Vec::new());
    for (name, value) in headers {
        let name = name.as_str();
        if HOP_BY_HOP.contains(&name)
            || matches!(
                name,
                "host" | "origin" | "content-length" | "accept-encoding"
            )
            || page && matches!(name, "if-none-match" | "if-modified-since")
        {
            continue;
        }
        let value = value.to_str().ok()?;
        if name == "cookie" {
            cookies.push(strip_portal_cookie(value));
        } else if let Some((_, held)) = out.iter_mut().find(|(have, _)| have == name) {
            *held = value.to_owned();
        } else {
            out.push((name.to_owned(), value.to_owned()));
        }
    }
    cookies.retain(|cookie| !cookie.is_empty());
    if !cookies.is_empty() {
        out.push(("cookie".into(), cookies.join("; ")));
    }
    // Named here because the client leaves it out of a request for a range.
    out.push(("accept-encoding".into(), "gzip, deflate".into()));
    out.push(("host".into(), format!("127.0.0.1:{port}")));
    out.push(("origin".into(), origin.into()));
    Some(out)
}

/// The value in the one byte per character it came in; text beyond that goes out as the UTF-8 it was.
fn header_value(text: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let bytes: Option<Vec<u8>> = text.chars().map(|c| u8::try_from(c).ok()).collect();
    HeaderValue::from_bytes(&bytes.unwrap_or_else(|| text.into()))
}

/// The service's answer as the browser gets it.
fn relayed(
    status: u16,
    headers: &[(String, String)],
    mut content: Vec<u8>,
    decoded: bool,
    port: i64,
    path: &str,
    scheme: &str,
) -> Response {
    let find = |name: &str| {
        let found = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
        let values: Vec<&str> = found.map(|(_, value)| value.as_str()).collect();
        values.join(", ")
    };
    // The client has undone gzip and deflate; any other encoding was not asked for and is passed on with its label.
    let coding = find("content-encoding");
    let coding = coding.trim();
    let encoded = !decoded && !coding.is_empty() && !coding.eq_ignore_ascii_case("identity");
    let content_type = find("content-type");
    let html = content_type.to_lowercase().contains("text/html");
    if html && !encoded {
        content = rewrite_html(&String::from_utf8_lossy(&content), port, path).into_bytes();
    }
    let mut response = Response::new(Body::from(content));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let out = response.headers_mut();
    let mut add = |name: &str, value: &str| {
        let name = HeaderName::from_bytes(name.as_bytes());
        if let (Ok(name), Ok(value)) = (name, header_value(value)) {
            out.append(name, value);
        }
    };
    let media = content_type.split(';').next().unwrap_or("").trim();
    if media.starts_with("text/") {
        add("content-type", &format!("{media}; charset=utf-8"));
    } else if !media.is_empty() {
        add("content-type", media);
    }
    for (name, value) in headers {
        match name.to_ascii_lowercase().as_str() {
            "content-encoding" if encoded => add(name, value),
            // The last two would take over the whole Portal, or sign the person out of it.
            "x-frame-options"
            | "content-length"
            | "content-encoding"
            | "content-type"
            | "service-worker-allowed"
            | "clear-site-data" => {}
            lower if HOP_BY_HOP.contains(&lower) => {}
            // The rewritten page is not the app's bytes: the browser must not revalidate it against the app.
            "etag" | "last-modified" | "cache-control" | "expires" if html => {}
            "content-security-policy" => add(name, &rewrite_csp(value, port)),
            "location" => add(name, &rewrite_location(value, port)),
            "set-cookie" => add(name, &rewrite_set_cookie(value, port, scheme)),
            _ => add(name, value),
        }
    }
    if html {
        add("cache-control", "no-cache");
    }
    response
}

/// Forward `request` to the entry of `services` (the Portal's service list) whose "port" is `port`; `path` is the
/// decoded rest of the route. An unknown port is a 404, a path that climbs or a body that breaks off is a 400, a failed
/// upstream is a 502.
pub fn proxy_http<'a>(
    app: &'a Arc<App>,
    request: Request,
    port: i64,
    path: &'a str,
    services: &'a [Value],
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let Some(svc) = service(services, port) else {
            return refuse(StatusCode::NOT_FOUND, "unknown service port");
        };
        if has_path_traversal(path) {
            return refuse(StatusCode::BAD_REQUEST, "invalid path");
        }
        let scheme = local_scheme(svc);
        let (parts, body) = request.into_parts();
        let Ok(body) = to_bytes(body, usize::MAX).await else {
            return (StatusCode::BAD_REQUEST, "Invalid HTTP request received.").into_response();
        };
        let sent = async {
            let url = target(&scheme, port, path, parts.uri.query()).ok_or("InvalidURL")?;
            let origin = format!("{scheme}://127.0.0.1:{port}");
            let mut headers =
                upstream_headers(&parts.headers, &origin, port).ok_or("InvalidHeader")?;
            if body.is_empty() && matches!(parts.method.as_str(), "POST" | "PUT" | "PATCH") {
                // Some servers refuse such a request without a length.
                headers.push(("content-length".into(), "0".into()));
            }
            let reply = http::Request::new(parts.method.as_str(), url)
                .headers(headers)
                .body(body)
                .timeout(20.0)
                .verify(app.part::<Config>().probe_verify_tls)
                .send()
                .await
                .map_err(|e| error_name(&e))?;
            if reply.status < 200 {
                // Nobody asked it to change the protocol.
                return Err("RemoteProtocolError");
            }
            let (status, headers) = (reply.status, reply.headers.clone());
            let content = reply.bytes_limited(usize::MAX).await;
            Ok::<_, &str>((status, headers, content.map_err(|e| error_name(&e))?))
        };
        match sent.await {
            Ok((status, headers, content)) => relayed(
                status,
                &headers,
                content,
                scheme == "https", // curl has undone any encoding
                port,
                &format!("/{}", path.trim_start_matches('/')),
                &request_scheme(&parts),
            ),
            Err(why) => {
                // The kind only: the full text can hold the address with its query.
                warning!("portal proxy HTTP :{port} failed ({why})");
                refuse(StatusCode::BAD_GATEWAY, "upstream unavailable")
            }
        }
    })
}

fn error_name(error: &http::Error) -> &'static str {
    match error {
        http::Error::ConnectTimeout(_) => "ConnectTimeout",
        http::Error::ReadTimeout(_) => "ReadTimeout",
        http::Error::Connect(_) => "ConnectError",
        http::Error::Other(_) => "TransportError",
    }
}

/// Forward /portal/search to the search service's port.
pub fn proxy_search(app: &Arc<App>, request: Request) -> BoxFuture<'_, Response> {
    Box::pin(async move {
        let port = match config::ssot_port(app, "searxng", "MIOS_PORTS_SEARXNG", "") {
            Ok(port) => i64::from(port),
            Err(why) => {
                crate::error!("portal search: {why}");
                return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                    .into_response();
            }
        };
        let search = json!({"port": port, "local": format!("http://127.0.0.1:{port}/")});
        proxy_http(app, request, port, "search", &[search]).await
    })
}

// ---- WebSocket -------------------------------------------------------------------------------

/// Returns once the service has left a ping unanswered. (The server itself pings every browser: `server::run`.)
async fn silent<S: Sink<Message> + Unpin>(to: &Mutex<S>, pong: &Notify) {
    loop {
        sleep(WS_PING).await;
        // The wait starts once the ping is out: a large frame may take a slow link longer than the limit.
        let _ = to.lock().await.send(Message::Ping(Bytes::new())).await;
        if timeout(WS_PING, pong.notified()).await.is_err() {
            return;
        }
    }
}

/// Send the close frame and read on until the other side has closed too, for at most `WS_OPEN_CLOSE`; the connection
/// ends with this, however long the other one takes. When it closed first the frame is refused, and reading on is what
/// sends the answer to its own.
async fn close<M, S: Sink<M> + Unpin, R: Stream + Unpin>(to: Mutex<S>, mut from: R, frame: M) {
    let closing = async {
        let _ = to.lock().await.send(frame).await;
        while from.next().await.is_some() {}
    };
    let _ = timeout(WS_OPEN_CLOSE, closing).await;
}

/// What went one way. A slow or unfinished write shows which side holds the other up.
struct Traffic(std::sync::Mutex<Counts>);

struct Counts {
    frames: u64,
    /// Bytes, or characters of text.
    units: usize,
    last: Instant,
    slowest: Duration,
    writing_since: Option<Instant>,
}

impl Traffic {
    fn new(started: Instant) -> Traffic {
        Traffic(std::sync::Mutex::new(Counts {
            frames: 0,
            units: 0,
            last: started,
            slowest: Duration::ZERO,
            writing_since: None,
        }))
    }
    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn start_write(&self) {
        self.counts().writing_since = Some(Instant::now());
    }
    fn finish_write(&self, units: usize) {
        let mut counts = self.counts();
        let now = Instant::now();
        if let Some(since) = counts.writing_since.take() {
            counts.slowest = counts.slowest.max(now - since);
        }
        counts.frames += 1;
        counts.units += units;
        counts.last = now;
    }
}

impl Counts {
    fn slowest_ms(&self) -> f64 {
        self.slowest.as_secs_f64() * 1000.0
    }
    fn pending_ms(&self) -> f64 {
        self.writing_since
            .map_or(0.0, |since| since.elapsed().as_secs_f64() * 1000.0)
    }
}

/// The close code for a side that broke the protocol; None when its connection just ended.
fn fault(why: &tungstenite::Error) -> Option<u16> {
    match why {
        tungstenite::Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => None,
        tungstenite::Error::Protocol(_) => Some(1002),
        tungstenite::Error::Utf8(_) => Some(1007),
        tungstenite::Error::Capacity(_) => Some(1009),
        _ => None,
    }
}

/// `fault` of a browser's connection.
pub(super) fn browser_fault(why: &axum::Error) -> Option<u16> {
    std::error::Error::source(why)?
        .downcast_ref()
        .and_then(fault)
}

/// Which side ended a connection, the close code or the kind of failure, and what a side that broke the protocol is told.
type Ended = (&'static str, String, u16);

async fn bridge<S>(
    ws: WebSocket,
    upstream: WebSocketStream<S>,
    encode_text: bool,
    trace_desktop: bool,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (to_browser, mut browser) = ws.split();
    let (to_upstream, mut service) = upstream.split();
    let (to_browser, to_upstream) = (Mutex::new(to_browser), Mutex::new(to_upstream));
    let pong = Notify::new();
    let started = Instant::now();
    let (sent, received) = (Traffic::new(started), Traffic::new(started));

    let upward = async {
        loop {
            let message = match browser.next().await {
                Some(Ok(ws::Message::Text(text))) if encode_text => Message::Binary(text.into()),
                Some(Ok(ws::Message::Text(text))) => Message::text(text.as_str()),
                Some(Ok(ws::Message::Binary(bytes))) => Message::Binary(bytes),
                Some(Ok(ws::Message::Ping(_) | ws::Message::Pong(_))) => continue,
                Some(Ok(ws::Message::Close(frame))) => {
                    let code = frame.map_or(1005, |f| f.code);
                    break ("browser", code.to_string(), 1000);
                }
                Some(Err(why)) => {
                    let code = browser_fault(&why);
                    break (
                        "browser",
                        code.unwrap_or(1006).to_string(),
                        code.unwrap_or(1000),
                    );
                }
                None => break ("browser", "1006".into(), 1000),
            };
            let units = match &message {
                Message::Text(text) if trace_desktop => text.chars().count(),
                message => message.len(),
            };
            sent.start_write();
            if to_upstream.lock().await.send(message).await.is_err() {
                break ("desktop-write", "ConnectionClosed".into(), 1000);
            }
            sent.finish_write(units);
        }
    };
    let downward = async {
        loop {
            let message = match service.next().await {
                Some(Ok(Message::Text(text))) => ws::Message::text(text.as_str()),
                Some(Ok(Message::Binary(bytes))) => ws::Message::Binary(bytes),
                Some(Ok(Message::Pong(_))) => {
                    pong.notify_one();
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Frame(_))) => continue,
                Some(Ok(Message::Close(frame))) => {
                    let code = frame.map_or(1005, |f| u16::from(f.code));
                    let clean = matches!(code, 1000 | 1001 | 1005);
                    let side = if clean { "desktop" } else { "desktop-read" };
                    break (side, code.to_string(), 1000);
                }
                Some(Err(why)) => {
                    break ("desktop-read", "1006".into(), fault(&why).unwrap_or(1000))
                }
                None => break ("desktop-read", "1006".into(), 1000),
            };
            let units = match &message {
                ws::Message::Text(text) if trace_desktop => text.chars().count(),
                ws::Message::Binary(bytes) => bytes.len(),
                _ => 0,
            };
            received.start_write();
            if to_browser.lock().await.send(message).await.is_err() {
                break ("browser-write", "ConnectionClosed".into(), 1000);
            }
            received.finish_write(units);
        }
    };
    let (side, status, told): Ended = tokio::select! {
        ended = upward => ended,
        ended = downward => ended,
        () = silent(&to_upstream, &pong) => ("desktop-read", "1006".into(), 1011),
    };
    if trace_desktop {
        let (sent, received) = (sent.counts(), received.counts());
        info!(
            "Guacamole tunnel ended: first={side} status={status} elapsed={:.1}s \
             browser_frames={} desktop_frames={} browser_idle={:.1}s desktop_idle={:.1}s \
             browser_payload_units={} desktop_payload_units={} \
             to_desktop_max_write_ms={:.1} to_browser_max_write_ms={:.1} \
             to_desktop_pending_ms={:.1} to_browser_pending_ms={:.1}",
            started.elapsed().as_secs_f64(),
            sent.frames,
            received.frames,
            sent.last.elapsed().as_secs_f64(),
            received.last.elapsed().as_secs_f64(),
            sent.units,
            received.units,
            sent.slowest_ms(),
            received.slowest_ms(),
            sent.pending_ms(),
            received.pending_ms()
        );
    }
    let (to_tell_browser, to_tell_service) = match side {
        "browser" => (told, 1000),
        _ => (1000, told),
    };
    let browser_end = ws::Message::Close(Some(ws::CloseFrame {
        code: to_tell_browser,
        reason: "".into(),
    }));
    let service_end = Message::Close(Some(CloseFrame {
        code: to_tell_service.into(),
        reason: "".into(),
    }));
    tokio::join!(
        close(to_browser, browser, browser_end),
        close(to_upstream, service, service_end)
    );
}

/// Copy frames both ways until either side ends, then close both. `encode_text` sends the browser's text frames as
/// binary (the terminal); `trace_desktop` logs which side closed first, never a payload.
pub fn bridge_ws<S>(
    ws: WebSocket,
    upstream: WebSocketStream<S>,
    encode_text: bool,
    trace_desktop: bool,
) -> BoxFuture<'static, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    Box::pin(bridge(ws, upstream, encode_text, trace_desktop))
}

/// Open a WebSocket to a loopback service. The handshake is done here because the client library refuses a service
/// that ignores the subprotocols it was offered.
async fn connect(
    url: reqwest::Url,
    origin: &str,
    subprotocols: &[String],
) -> Result<WebSocketStream<reqwest::Upgraded>, &'static str> {
    if url.scheme() != "http" {
        return Err("no TLS for WebSocket services");
    }
    let key = generate_key();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "ClientError")?;
    let mut request = client
        .get(url)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key)
        .header(header::ORIGIN, origin);
    if !subprotocols.is_empty() {
        request = request.header(header::SEC_WEBSOCKET_PROTOCOL, subprotocols.join(", "));
    }
    let reply = request.send().await.map_err(|_| "ConnectError")?;
    if reply.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err("InvalidStatus");
    }
    let answer = |name| first_header(reply.headers(), name).to_lowercase();
    let mut connection = answer("connection");
    connection.retain(|c| c != ' ');
    if answer("upgrade") != "websocket"
        || !connection.split(',').any(|token| token == "upgrade")
        || !answer("sec-websocket-extensions").is_empty()
    {
        return Err("InvalidUpgrade");
    }
    let answer = |name| first_header(reply.headers(), name);
    if answer("sec-websocket-accept") != derive_accept_key(key.as_bytes()) {
        return Err("InvalidHandshake");
    }
    let chosen = answer("sec-websocket-protocol");
    if !chosen.is_empty() && !subprotocols.contains(&chosen) {
        return Err("NegotiationError");
    }
    let stream = reply.upgrade().await.map_err(|_| "InvalidUpgrade")?;
    let limits = WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None);
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(limits)).await)
}

/// The answer to a WebSocket request for a service in `services`: the upgrade, whose task connects and bridges, or a
/// 403 for an unknown port or a path that climbs. `request` is the upgrade request itself.
pub fn proxy_ws(
    upgrade: WebSocketUpgrade,
    request: &Parts,
    port: i64,
    path: &str,
    services: &[Value],
) -> Response {
    let Some(svc) = service(services, port).filter(|_| !has_path_traversal(path)) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let scheme = local_scheme(svc);
    let origin = format!("{scheme}://127.0.0.1:{port}");
    // The Python's client refused a fragment.
    let url = target(&scheme, port, path, request.uri.query()).filter(|_| !path.contains('#'));
    let offered = first_header(&request.headers, "sec-websocket-protocol");
    let subprotocols: Vec<String> = offered
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let trace_desktop = path.trim_start_matches('/') == "guacamole/websocket-tunnel";
    upgrade
        .protocols(subprotocols.first().cloned())
        .max_message_size(WS_BROWSER_MAX)
        .max_frame_size(WS_BROWSER_MAX)
        .on_upgrade(move |mut ws| async move {
            let opened = async { connect(url.ok_or("InvalidURI")?, &origin, &subprotocols).await };
            match timeout(WS_OPEN_CLOSE, opened)
                .await
                .unwrap_or(Err("TimeoutError"))
            {
                Ok(upstream) => bridge(ws, upstream, false, trace_desktop).await,
                Err(why) => {
                    warning!("portal proxy WS :{port} failed ({why})");
                    let failed = ws::Message::Close(Some(ws::CloseFrame {
                        code: ws::close_code::ERROR,
                        reason: "".into(),
                    }));
                    let _ = timeout(WS_OPEN_CLOSE, async {
                        if ws.send(failed).await.is_ok() {
                            while ws.recv().await.is_some() {}
                        }
                    })
                    .await;
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, State},
        routing::any,
        Router,
    };
    use tokio::net::TcpListener;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{
            client::IntoClientRequest, protocol::frame::coding::CloseCode, Error as WsError,
        },
    };

    fn parts(headers: &[(&str, &str)], scheme: &str) -> Parts {
        let mut request = axum::http::Request::new(());
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
            request.headers_mut().append(name, value.parse().unwrap());
        }
        request.extensions_mut().insert(auth::Scope {
            scheme: scheme.into(),
            ..Default::default()
        });
        request.into_parts().0
    }

    async fn serve(router: Router) -> i64 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        port.into()
    }

    #[test]
    fn links_follow_the_request_and_never_a_malformed_host() {
        let app = App::for_test("", &[]);
        let svc = json!({"name": "Open WebUI", "port": 9301, "path": "/",
                         "container_name": "mios-open-webui", "local": "http://127.0.0.1:9301/"});
        let url = |headers: &[(&str, &str)], public: &str| {
            resolve_public_url(&app, &parts(headers, "http"), &svc, "fallback-host", public)
        };
        assert_eq!(
            url(&[("host", "localhost:8700")], ""),
            "http://localhost:9301/"
        );
        assert_eq!(
            url(
                &[
                    ("x-forwarded-host", "[fd7a::1]:8700, x"),
                    ("x-forwarded-proto", "https")
                ],
                ""
            ),
            "https://[fd7a::1]:9301/"
        );
        assert_eq!(
            url(&[("host", "evil@localhost:8700")], ""),
            "http://fallback-host:9301/"
        );
        assert_eq!(
            url(&[("host", "h")], " p.example "),
            "https://p.example:9301/"
        );
        let set = App::for_test("", &[("MIOS_PUBLIC_HOST", "env.example")]);
        assert_eq!(
            resolve_public_url(&set, &parts(&[], ""), &svc, "", "p"),
            "https://env.example:9301/"
        );
        let odd = parts(&[("x-forwarded-proto", "javascript")], "https");
        assert_eq!(request_scheme(&odd), "https");
        let hosts = [
            "localhost:8700",
            "[fd7a::1]:8700",
            "[fd7a::1]x",
            "[]",
            "[a",
            "[[a]",
            " h ",
            "a b",
            "h:",
            "h:1x",
            ":80",
            "h/e",
            "h;",
            "a:1:2",
        ];
        assert_eq!(
            hosts.map(strip_host_port),
            [
                "localhost",
                "[fd7a::1]",
                "",
                "",
                "",
                "",
                "h",
                "",
                "",
                "",
                "",
                "",
                "",
                ""
            ]
        );

        let plain = parts(&[], "http");
        assert_eq!(embed_metadata(&plain, &svc, "u"), (true, "u".into()));
        let proxied = (true, "/portal/proxy/9301/".to_owned());
        assert_eq!(embed_metadata(&odd, &svc, "u"), proxied);
        let forge = json!({"name": "Forge", "port": 9302});
        let proxied = (true, "/portal/proxy/9302/".to_owned());
        assert_eq!(embed_metadata(&plain, &forge, "u"), proxied);
        let hidden = json!({"port": 1, "path": "/healthz"});
        assert_eq!(embed_metadata(&plain, &hidden, "u"), (false, String::new()));
        let shell = json!({"port": 7, "kind": "terminal"});
        assert_eq!(
            embed_metadata(&plain, &shell, "u"),
            (true, "/portal/terminal/7".into())
        );
    }

    #[test]
    fn rewrites_match_the_python() {
        for (from, to) in [
            (
                "default-src 'self' http://127.0.0.1:9302; frame-ancestors 'none'",
                "default-src 'self' 'self'; frame-ancestors 'self'",
            ),
            (
                "connect-src WS://localhost:9302/x http://localhost:93021 https://localhost:9302a ; ;",
                "connect-src 'self'/x http://localhost:93021 https://localhost:9302a; frame-ancestors 'self'",
            ),
        ] {
            assert_eq!(rewrite_csp(from, 9302), to);
        }
        for (from, to) in [
            ("http://127.0.0.1:9302/login", "/portal/proxy/9302/login"),
            ("HTTPS://LocalHost:9302", "/portal/proxy/9302/"),
            ("http://localhost:9303/x", "http://localhost:9303/x"),
            ("/a", "/portal/proxy/9302/a"),
            ("//h/a", "//h/a"),
            ("/portal/proxy/9302/a", "/portal/proxy/9302/a"),
            ("a", "a"),
        ] {
            assert_eq!(rewrite_location(from, 9302), to);
        }
        for (from, scheme, to) in [
            (
                "sid=abc; Path=/; Domain=127.0.0.1; Secure; HttpOnly",
                "http",
                "sid=abc; Path=/portal/proxy/9302/; HttpOnly",
            ),
            (
                "a=1; Secure; path=app",
                "https",
                "a=1; Secure; Path=/portal/proxy/9302/app",
            ),
            ("a=1", "https", "a=1; Path=/portal/proxy/9302/"),
            (" ; ", "http", " ; "),
        ] {
            assert_eq!(rewrite_set_cookie(from, 9302, scheme), to);
        }
        for (from, path, to) in [
            (
                r#"<html><head></head><body><a href="/repo">r</a><img src="/logo.png"><a href="//cdn/x"></body></html>"#,
                "/index.html",
                r#"<html><head><base href="/portal/proxy/9302/"></head><body><a href="/portal/proxy/9302/repo">r</a><img src="/portal/proxy/9302/logo.png"><a href="//cdn/x"></body></html>"#,
            ),
            (
                "<HEAD lang=x><base target=_b HREF='/guacamole/ü\"'>",
                "/",
                "<HEAD lang=x><base target=_b HREF='/portal/proxy/9302/guacamole/%C3%BC\"'>",
            ),
            (
                r#"<head><base href="./"><script src = "/a src="/b">"#,
                "/a \"b/c//d.html",
                r#"<head><base href="/portal/proxy/9302/a%20%22b/c/"><script src = "/portal/proxy/9302/a src="/b">"#,
            ),
            (
                r#"<base href="/portal/proxy/9302/k/"><form ACTION="/portal/proxy/9302/z src="/y"><a data-href="/q" xhref="/n">"#,
                "/guacamole/",
                r#"<base href="/portal/proxy/9302/k/"><form ACTION="/portal/proxy/9302/z src="/portal/proxy/9302/y"><a data-href="/portal/proxy/9302/q" xhref="/n">"#,
            ),
        ] {
            assert_eq!(rewrite_html(from, 9302, path), to);
        }
        for path in [
            "..",
            "a/../b",
            "%25252e%25252e/secret",
            "..%5csecret",
            "a/..%2fb",
            "a%00",
        ] {
            assert!(has_path_traversal(path), "{path}");
        }
        for path in ["a..b/c", "%zz/%", "ok/%C3%A9", ""] {
            assert!(!has_path_traversal(path), "{path}");
        }
        assert_eq!(strip_portal_cookie("__Host-mios_device=1;;mios_portal"), "");
        assert_eq!(
            strip_portal_cookie("a=b=c; mios_portalx=1"),
            "a=b=c; mios_portalx=1"
        );
    }

    #[tokio::test]
    async fn a_page_goes_through_whole_and_without_the_portals_session() {
        // Answers with the page; the request it saw is in the x-saw header.
        let upstream = serve(Router::new().fallback(any(|request: Request| async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, 99).await.unwrap();
            let mut saw =
                json!({"url": parts.uri.to_string(), "body": String::from_utf8_lossy(&body)});
            for (name, value) in &parts.headers {
                saw[name.as_str()] = value.to_str().unwrap().into();
            }
            let file = parts.uri.path().ends_with(".js");
            let mut reply = Response::new(Body::from("<head></head>"));
            for (name, value) in [
                (
                    "content-type",
                    if file {
                        "application/javascript; v=1"
                    } else {
                        "text/html"
                    },
                ),
                ("x-saw", &saw.to_string()),
                ("x-frame-options", "DENY"),
                ("clear-site-data", "*"),
                ("etag", "\"e\""),
                ("set-cookie", "a=1"),
                ("set-cookie", "b=2; Secure"),
            ] {
                reply.headers_mut().append(name, value.parse().unwrap());
            }
            reply
        })))
        .await;
        let app = App::for_test("", &[]);
        let services =
            [json!({"port": upstream, "local": format!("http://127.0.0.1:{upstream}/")})];
        let send = |path: &'static str, headers: &[(&str, &str)], body: &'static str| {
            let mut head = parts(headers, "http");
            head.method = axum::http::Method::POST;
            head.uri = "/x?q=1%202".parse().unwrap();
            let request = Request::from_parts(head, Body::from(body));
            proxy_http(&app, request, upstream, path, &services)
        };
        let common = [
            ("cookie", "mios_portal=abc.sig; keep=1"),
            ("cookie", "mios_device=2"),
            ("origin", "http://portal"),
            ("if-none-match", "\"old\""),
            ("te", "trailers"),
        ];
        let page = send(
            "app/é x",
            &[&common[..], &[("accept", "text/html,*/*")]].concat(),
            "hi",
        )
        .await;
        let saw = |r: &Response| -> Value {
            serde_json::from_slice(r.headers()["x-saw"].as_bytes()).unwrap()
        };
        let own = format!("127.0.0.1:{upstream}");
        let seen = saw(&page);
        assert_eq!(seen["url"], "/app/%C3%A9%20x?q=1%202");
        assert_eq!(
            (&seen["cookie"], &seen["body"]),
            (&json!("keep=1"), &json!("hi"))
        );
        assert_eq!(
            (&seen["host"], &seen["origin"]),
            (&json!(own), &json!(format!("http://{own}")))
        );
        assert!(seen["if-none-match"].is_null() && seen["te"].is_null());
        assert_eq!(saw(&send("empty", &[], "").await)["content-length"], "0");
        let has = |r: &Response, name: &str| r.headers().contains_key(name);
        assert!(
            !has(&page, "x-frame-options") && !has(&page, "clear-site-data") && !has(&page, "etag")
        );
        assert_eq!(page.headers()["cache-control"], "no-cache");
        assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
        let cookies: Vec<_> = page.headers().get_all("set-cookie").iter().collect();
        let base = format!("/portal/proxy/{upstream}/");
        assert_eq!(
            cookies,
            [&format!("a=1; Path={base}"), &format!("b=2; Path={base}")]
        );
        let body = to_bytes(page.into_body(), 999).await.unwrap();
        assert_eq!(body, format!("<head><base href=\"{base}app/\"></head>"));

        let file = send("app/x.js", &common, "").await;
        assert_eq!(saw(&file)["if-none-match"], "\"old\"");
        assert_eq!(file.headers()["etag"], "\"e\"");
        assert_eq!(file.headers()["content-type"], "application/javascript");
        assert_eq!(
            to_bytes(file.into_body(), 999).await.unwrap(),
            "<head></head>"
        );

        assert_eq!(send("a/..%2fb", &[], "").await.status(), 400);
        assert_eq!(send("a\nb", &[], "").await.status(), 502);
        let ranged = send("empty", &[("range", "bytes=0-1")], "").await;
        assert_eq!(saw(&ranged)["accept-encoding"], "gzip, deflate");
        let mut broken = Request::new(Body::from_stream(futures_util::stream::iter([Err::<
            Bytes,
            _,
        >(
            "cut"
        )])));
        *broken.method_mut() = axum::http::Method::POST;
        let refused = proxy_http(&app, broken, upstream, "x", &services).await;
        assert_eq!(refused.status(), 400);
        let ask = |port, services| proxy_http(&app, Request::default(), port, "", services);
        assert_eq!(ask(1, &services[..]).await.status(), 404);
        let dead = ask(1, &[json!({"port": 1})]).await;
        assert_eq!(dead.status(), 502);
        let why = to_bytes(dead.into_body(), 99).await.unwrap();
        assert_eq!(why, r#"{"error":"upstream unavailable"}"#);

        let settings = format!("[ports]\nsearxng = {upstream}");
        let found = proxy_search(&App::for_test(&settings, &[]), Request::default()).await;
        assert_eq!(saw(&found)["url"], "/search");
        assert_eq!(proxy_search(&app, Request::default()).await.status(), 500);
    }

    #[test]
    fn an_encoding_nobody_asked_for_is_passed_on_with_its_label() {
        let headers = [("content-type", "text/html"), ("content-encoding", "gzip")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let reply = |decoded| relayed(200, &headers, b"<head>".to_vec(), decoded, 1, "/", "http");
        assert_eq!(reply(false).headers()["content-encoding"], "gzip");
        assert!(!reply(true).headers().contains_key("content-encoding"));
    }

    #[test]
    fn header_values_keep_their_bytes_and_repeats_are_joined() {
        let headers = [
            ("content-type", "text/plain"),
            ("content-type", "text/html"),
            ("x-name", "caf\u{e9}\u{ff}"),
            ("x-price", "1 \u{20ac}"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let reply = relayed(200, &headers, Vec::new(), false, 1, "/", "http");
        let value = |name: &str| reply.headers()[name].as_bytes();
        assert_eq!(value("x-name"), b"caf\xe9\xff");
        assert_eq!(value("x-price"), "1 \u{20ac}".as_bytes());
        assert_eq!(
            value("content-type"),
            b"text/plain, text/html; charset=utf-8"
        );
    }

    type Shared = Arc<Vec<Value>>;

    async fn portal(services: Vec<Value>) -> i64 {
        let route = |State(services): State<Shared>,
                     Path((port, path)): Path<(i64, String)>,
                     upgrade: WebSocketUpgrade,
                     request: Parts| async move {
            proxy_ws(upgrade, &request, port, &path, &services)
        };
        serve(
            Router::new()
                .route("/p/{port}/{*path}", any(route))
                .with_state(Arc::new(services)),
        )
        .await
    }

    #[tokio::test]
    async fn websocket_frames_cross_and_refusals_never_connect() {
        // Echoes frames, ignores the subprotocol, closes on "bye"; the first frame names what it was asked.
        let upstream = serve(Router::new().fallback(any(
            |upgrade: WebSocketUpgrade, request: Parts| async move {
                let text = |name: &str| first_header(&request.headers, name);
                let asked = format!(
                    "{} {} {} [{}]",
                    request.uri,
                    text("origin"),
                    text("sec-websocket-protocol"),
                    text("cookie")
                );
                upgrade.on_upgrade(|mut ws| async move {
                    ws.send(ws::Message::text(asked)).await.unwrap();
                    while let Some(Ok(message)) = ws.recv().await {
                        if message == ws::Message::text("bye") {
                            return;
                        }
                        ws.send(message).await.unwrap();
                    }
                })
            },
        )))
        .await;
        let services = vec![json!({"port": upstream}), json!({"port": 1})];
        let portal = portal(services).await;
        let url = |port: i64, rest: &str| format!("ws://127.0.0.1:{portal}/p/{port}/{rest}");

        let mut request = url(upstream, "ws/é?t=1").into_client_request().unwrap();
        for (name, value) in [
            ("sec-websocket-protocol", "guacamole, b"),
            ("cookie", "mios_portal=s"),
        ] {
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        let (mut client, reply) = connect_async(request).await.unwrap();
        assert_eq!(reply.headers()["sec-websocket-protocol"], "guacamole");
        let asked = format!("/ws/%C3%A9?t=1 http://127.0.0.1:{upstream} guacamole, b []");
        assert_eq!(client.next().await.unwrap().unwrap(), Message::text(asked));
        for message in [Message::text("é"), Message::binary(vec![0, 200])] {
            client.send(message.clone()).await.unwrap();
            assert_eq!(client.next().await.unwrap().unwrap(), message);
        }
        let (mut leaving, _) = connect_async(url(upstream, "ws")).await.unwrap();
        leaving.next().await.unwrap().unwrap();
        leaving.close(None).await.unwrap();
        // The side that closes first gets its answer.
        assert!(matches!(leaving.next().await, Some(Ok(Message::Close(_)))));

        client.send(Message::text("bye")).await.unwrap();
        let Message::Close(Some(frame)) = client.next().await.unwrap().unwrap() else {
            panic!("no close frame");
        };
        assert_eq!(frame.code, CloseCode::Normal);

        for (port, path) in [
            (9, "ws"),
            (upstream, "..%2fb"),
            (upstream, "%252e%252e/secret"),
        ] {
            match connect_async(url(port, path)).await {
                Err(WsError::Http(reply)) => assert_eq!(reply.status(), 403),
                other => panic!("{other:?}"),
            }
        }
        let (mut client, _) = connect_async(url(1, "ws")).await.unwrap();
        let Message::Close(Some(frame)) = client.next().await.unwrap().unwrap() else {
            panic!("no close frame");
        };
        assert_eq!(frame.code, CloseCode::Error);
    }

    /// A bridge between a client and the server side of a second connection, both held by the test.
    async fn bridged() -> (
        impl Stream<Item = Message> + Unpin,
        impl Sink<Message> + Unpin,
        WebSocket,
    ) {
        let (hand, mut given) = tokio::sync::mpsc::unbounded_channel();
        let service = serve(Router::new().fallback(any(
            move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |ws| async move {
                    let _ = hand.send(ws);
                })
            },
        )))
        .await;
        let browser = serve(Router::new().fallback(any(
            move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |ws| async move {
                    let upstream = connect_async(format!("ws://127.0.0.1:{service}/"))
                        .await
                        .unwrap();
                    bridge_ws(ws, upstream.0, true, true).await;
                })
            },
        )))
        .await;
        let (client, _) = connect_async(format!("ws://127.0.0.1:{browser}/"))
            .await
            .unwrap();
        let (to, from) = client.split();
        (
            from.filter_map(|m| std::future::ready(m.ok())),
            to,
            given.recv().await.unwrap(),
        )
    }

    #[tokio::test]
    async fn a_terminal_gets_bytes_and_each_side_ends_by_itself() {
        let (mut from, mut to, mut service) = bridged().await;
        assert!(to.send(Message::text("0ls")).await.is_ok());
        let first = service.recv().await.unwrap().unwrap();
        assert_eq!(first, ws::Message::Binary("0ls".into()));
        // The service does not answer the close, and the browser does not wait for it.
        assert!(to.send(Message::Close(None)).await.is_ok());
        let ended = async { while from.next().await.is_some() {} };
        timeout(Duration::from_secs(5), ended).await.unwrap();
        let end = service.recv().await;
        assert!(matches!(end, Some(Ok(ws::Message::Close(Some(f)))) if f.code == 1000));

        let (mut from, _to, service) = bridged().await;
        drop(service);
        let end = timeout(Duration::from_secs(5), from.next()).await.unwrap();
        assert!(matches!(end, Some(Message::Close(Some(f))) if f.code == CloseCode::Normal));
    }

    #[test]
    fn a_held_write_shows_in_the_counts() {
        let traffic = Traffic::new(Instant::now());
        traffic.start_write();
        std::thread::sleep(Duration::from_millis(20));
        assert!(traffic.counts().pending_ms() >= 20.0, "unfinished");
        traffic.finish_write(7);
        traffic.start_write();
        traffic.finish_write(3);
        let counts = traffic.counts();
        assert_eq!((counts.frames, counts.units), (2, 10), "totals");
        assert!(counts.slowest_ms() >= 20.0, "slowest");
        assert_eq!(counts.pending_ms(), 0.0, "finished");
    }

    #[tokio::test]
    async fn a_broken_handshake_or_frame_gets_its_own_close_code() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = serve(Router::new().fallback(any(
            |upgrade: WebSocketUpgrade, request: Parts| async move {
                let mut reply =
                    upgrade.on_upgrade(|mut ws| async move { while ws.recv().await.is_some() {} });
                if request.uri.path() == "/extended" {
                    let name = header::SEC_WEBSOCKET_EXTENSIONS;
                    reply.headers_mut().insert(name, "x".parse().unwrap());
                }
                reply
            },
        )))
        .await;
        let portal = portal(vec![json!({"port": upstream})]).await;
        for (path, frame, code) in [
            ("extended", &[][..], 1011u16),
            ("a%23b", &[], 1011),
            ("ok", &[0x83, 0x80, 0, 0, 0, 0], 1002),
            ("ok", &[0x81, 0x81, 0, 0, 0, 0, 0xff], 1007),
        ] {
            let mut client = tokio::net::TcpStream::connect(format!("127.0.0.1:{portal}"))
                .await
                .unwrap();
            let head = format!(
                "GET /p/{upstream}/{path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            );
            client.write_all(head.as_bytes()).await.unwrap();
            client.write_all(frame).await.unwrap();
            let mut got = Vec::new();
            while !got.ends_with(&code.to_be_bytes()) {
                let byte = timeout(Duration::from_secs(5), client.read_u8()).await;
                got.push(byte.expect(path).expect(path));
            }
            assert!(got.ends_with(&[&[0x88, 2][..], &code.to_be_bytes()].concat()));
        }
    }
}
