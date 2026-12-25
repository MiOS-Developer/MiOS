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

/// Guacamole 1.6.0 decodes pictures with the browser's ImageDecoder where there is one (Safari since 27.3), never closes
/// the decoded frames and has no handler for a failed decode. Its display draws in order, so one picture that never
/// arrives freezes the desktop while taps still reach it. Without ImageDecoder it decodes with plain images, and a
/// failed one is skipped. Upstream closes the frames after 1.6.0 (Display.js drawStream).
const GUAC_PLAIN_IMAGES: &str = "<script>try{window.ImageDecoder=undefined;}catch(e){}</script>";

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
    if format!("{folder}/").starts_with("/guacamole/") {
        if let Some(head) = HEAD.find(&out) {
            out.insert_str(head.end(), GUAC_PLAIN_IMAGES);
        }
    }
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
            let headers = upstream_headers(&parts.headers, &origin, port).ok_or("InvalidHeader")?;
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
    /// A frame ends with a sync instruction; the browser answers it once the frame is drawn. Desktop syncs without
    /// browser syncs mean a frozen picture, whatever the other counters say.
    syncs: usize,
    last_sync: Instant,
}

impl Traffic {
    fn new(started: Instant) -> Traffic {
        Traffic(std::sync::Mutex::new(Counts {
            frames: 0,
            units: 0,
            last: started,
            slowest: Duration::ZERO,
            writing_since: None,
            syncs: 0,
            last_sync: started,
        }))
    }
    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn start_write(&self) {
        self.counts().writing_since = Some(Instant::now());
    }
    fn finish_write(&self, units: usize, syncs: usize) {
        let mut counts = self.counts();
        let now = Instant::now();
        if let Some(since) = counts.writing_since.take() {
            counts.slowest = counts.slowest.max(now - since);
        }
        counts.frames += 1;
        counts.units += units;
        counts.last = now;
        if syncs > 0 {
            counts.syncs += syncs;
            counts.last_sync = now;
        }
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

/// The characters and the sync instructions of a message of text.
fn measure(text: &str) -> (usize, usize) {
    (text.chars().count(), text.matches("4.sync,").count())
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

/// Keeps a browser's size requests from guacd until the desktop has drawn its first picture. guacd 1.6.0 uses its VNC
/// connection in the size handler without checking that it exists yet, so a size sent while it still waits for the
/// sign-in ends the connection's process. The last held size is sent afterwards.
#[derive(Default)]
struct SizeHold {
    ready: bool,
    held: String,
}

impl SizeHold {
    /// What of the browser's text goes on now.
    fn keep(&mut self, text: &str) -> String {
        if self.ready {
            return text.to_owned();
        }
        let (mut on, mut size) = (String::with_capacity(text.len()), None);
        for part in text.split_inclusive(';') {
            if part.starts_with("4.size,") && part.ends_with(';') {
                size = Some(part);
            } else {
                on.push_str(part);
            }
        }
        if let Some(size) = size {
            self.held = size.to_owned();
        }
        on
    }

    /// The size to send now: given once, with the text that carries the first picture on the desktop's own layer.
    fn release(&mut self, text: &str) -> Option<String> {
        static PICTURE: LazyLock<Regex> =
            LazyLock::new(|| regex(r"(?:^|;)3\.img,\d+\.\d+,\d+\.\d+,1\.0,"));
        if self.ready || !PICTURE.is_match(text) {
            return None;
        }
        self.ready = true;
        Some(std::mem::take(&mut self.held)).filter(|size| !size.is_empty())
    }
}

/// Which side ended a connection, the close code or the kind of failure, and what a side that broke the protocol is told.
type Ended = (&'static str, String, u16);

async fn bridge<S>(ws: WebSocket, upstream: WebSocketStream<S>, encode_text: bool, desktop: bool)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (to_browser, mut browser) = ws.split();
    let (to_upstream, mut service) = upstream.split();
    let (to_browser, to_upstream) = (Mutex::new(to_browser), Mutex::new(to_upstream));
    let pong = Notify::new();
    let started = Instant::now();
    let (sent, received) = (Traffic::new(started), Traffic::new(started));
    let hold = std::sync::Mutex::new(SizeHold::default());
    let hold = || hold.lock().unwrap_or_else(|e| e.into_inner());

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
            let message = match message {
                Message::Text(text) if desktop => Message::text(hold().keep(&text)),
                message => message,
            };
            if desktop && message.is_empty() {
                continue;
            }
            let (units, syncs) = match &message {
                Message::Text(text) if desktop => measure(text),
                message => (message.len(), 0),
            };
            sent.start_write();
            if to_upstream.lock().await.send(message).await.is_err() {
                break ("desktop-write", "ConnectionClosed".into(), 1000);
            }
            sent.finish_write(units, syncs);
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
            let (units, syncs) = match &message {
                ws::Message::Text(text) if desktop => measure(text),
                ws::Message::Binary(bytes) => (bytes.len(), 0),
                _ => (0, 0),
            };
            let shown = match &message {
                ws::Message::Text(text) if desktop => Some(text.clone()),
                _ => None,
            };
            received.start_write();
            if to_browser.lock().await.send(message).await.is_err() {
                break ("browser-write", "ConnectionClosed".into(), 1000);
            }
            received.finish_write(units, syncs);
            let size = shown.and_then(|text| hold().release(&text));
            if let Some(size) = size {
                if to_upstream
                    .lock()
                    .await
                    .send(Message::text(size))
                    .await
                    .is_err()
                {
                    break ("desktop-read", "ConnectionClosed".into(), 1000);
                }
            }
        }
    };
    let (side, status, told): Ended = tokio::select! {
        ended = upward => ended,
        ended = downward => ended,
        () = silent(&to_upstream, &pong) => ("desktop-read", "1006".into(), 1011),
    };
    if desktop {
        let (sent, received) = (sent.counts(), received.counts());
        info!(
            "Guacamole tunnel ended: first={side} status={status} elapsed={:.1}s \
             browser_frames={} desktop_frames={} browser_idle={:.1}s desktop_idle={:.1}s \
             browser_payload_units={} desktop_payload_units={} \
             to_desktop_max_write_ms={:.1} to_browser_max_write_ms={:.1} \
             to_desktop_pending_ms={:.1} to_browser_pending_ms={:.1} \
             browser_syncs={} desktop_syncs={} browser_sync_idle={:.1}s desktop_sync_idle={:.1}s",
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
            received.pending_ms(),
            sent.syncs,
            received.syncs,
            sent.last_sync.elapsed().as_secs_f64(),
            received.last_sync.elapsed().as_secs_f64()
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
/// binary (the terminal); `desktop`, for Guacamole's tunnel, holds sizes back (`SizeHold`) and logs which side closed
/// first, never a payload.
pub fn bridge_ws<S>(
    ws: WebSocket,
    upstream: WebSocketStream<S>,
    encode_text: bool,
    desktop: bool,
) -> BoxFuture<'static, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    Box::pin(bridge(ws, upstream, encode_text, desktop))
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
    let desktop = path.trim_start_matches('/') == "guacamole/websocket-tunnel";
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
                Ok(upstream) => bridge(ws, upstream, false, desktop).await,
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
    use crate::routing::portal;
    use axum::{
        extract::{Path, State},
        routing::any,
        Extension, Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::mpsc,
    };
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{client::IntoClientRequest, Error as WsError},
        MaybeTlsStream,
    };
    use tower::ServiceExt;

    /// A request with one header a line.
    fn parts(headers: &str, scheme: &str) -> Parts {
        let mut request = axum::http::Request::new(());
        for line in headers.lines() {
            let (name, value) = line.split_once(": ").unwrap();
            let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
            request.headers_mut().append(name, value.parse().unwrap());
        }
        request.extensions_mut().insert(auth::Scope {
            scheme: scheme.into(),
            ..Default::default()
        });
        request.into_parts().0
    }

    fn owned(headers: &[(&str, &str)]) -> Vec<(String, String)> {
        let own = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
        headers.iter().map(own).collect()
    }

    async fn serve(router: Router) -> i64 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        port.into()
    }

    #[test]
    fn links_rewrites_and_headers() {
        let app = App::for_test("", &[]);
        let owui = json!({"name": "Open WebUI", "port": 9301, "path": "/",
                          "container_name": "mios-open-webui", "local": "http://127.0.0.1:9301/"});
        let proto = "host: localhost:8700\nx-forwarded-proto: javascript";
        let ipv6 = "x-forwarded-host: [fd7a::1]:8700, x\nx-forwarded-proto: https";
        let set = App::for_test("", &[("MIOS_PUBLIC_HOST", "env.example")]);
        for (app, headers, public, url) in [
            (&app, "host: localhost:8700", "", "http://localhost"),
            (&app, ipv6, "", "https://[fd7a::1]"),
            (&app, proto, "", "http://localhost"),
            (&app, "", "", "http://fallback-host"),
            (
                &app,
                "host: evil@localhost:8700",
                "",
                "http://fallback-host",
            ),
            (&app, "host: localhost/evil", "", "http://fallback-host"),
            (&app, "host: h", " p.example ", "https://p.example"),
            (&set, "", "p", "https://env.example"),
        ] {
            let request = parts(headers, "http");
            let got = resolve_public_url(app, &request, &owui, "fallback-host", public);
            assert_eq!(got, format!("{url}:9301/"), "{headers} with {public:?}");
        }
        for (host, name) in [
            ("localhost:8700", "localhost"),
            ("[fd7a::1]:8700", "[fd7a::1]"),
            ("[fd7a::1]x", ""),
            ("[]", ""),
            ("[a", ""),
            ("[[a]", ""),
            (" h ", "h"),
            ("a b", ""),
            ("h:", ""),
            ("h:1x", ""),
            (":80", ""),
            ("h/e", ""),
            ("h;", ""),
            ("a:1:2", ""),
        ] {
            assert_eq!(strip_host_port(host), name, "host {host}");
        }

        let (plain, odd) = (parts("", "http"), parts(proto, "https"));
        assert_eq!(request_scheme(&odd), "https", "scheme of the connection");
        for (request, svc, embed) in [
            (&plain, owui.clone(), Some("u")),
            (&odd, owui, Some("/portal/proxy/9301/")),
            (
                &plain,
                json!({"name": "Forge", "port": 9302}),
                Some("/portal/proxy/9302/"),
            ),
            (&plain, json!({"port": 1, "path": "/healthz"}), None),
            (
                &plain,
                json!({"port": 1, "container_name": "mios-webtools-crawl4ai"}),
                None,
            ),
            (
                &plain,
                json!({"port": 7, "kind": "terminal"}),
                Some("/portal/terminal/7"),
            ),
        ] {
            let want = (embed.is_some(), embed.unwrap_or("").to_owned());
            assert_eq!(embed_metadata(request, &svc, "u"), want, "embed {svc}");
        }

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
            assert_eq!(rewrite_csp(from, 9302), to, "CSP {from}");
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
            assert_eq!(rewrite_location(from, 9302), to, "location {from}");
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
            assert_eq!(rewrite_set_cookie(from, 9302, scheme), to, "cookie {from}");
        }
        // Relative links stay: the base leads them to the page's own folder.
        const GUACAMOLE: &str = r#"<head><link href="images/logo-64.png"><link href="guacamole.css"></head><script src="guacamole-common-js/all.min.js">"#;
        let based = r#"<head><script>try{window.ImageDecoder=undefined;}catch(e){}</script><base href="/portal/proxy/9302/guacamole/">"#;
        let based = GUACAMOLE.replace("<head>", based);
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
            (GUACAMOLE, "/guacamole/", &based),
            (GUACAMOLE, "/guacamole/index.html", &based),
            (
                r#"<head><base href=""></head>"#,
                "/guacamole/",
                r#"<head><script>try{window.ImageDecoder=undefined;}catch(e){}</script><base href="/portal/proxy/9302/guacamole/"></head>"#,
            ),
            (
                r#"<head><base href="/a b"></head>"#,
                "/",
                r#"<head><base href="/portal/proxy/9302/a%20b"></head>"#,
            ),
            (
                "<head></head>",
                "/\"><script>alert(1)</script>/x",
                r#"<head><base href="/portal/proxy/9302/%22%3E%3Cscript%3Ealert%281%29%3C/script%3E/"></head>"#,
            ),
            // Guacamole's own pages, where the switch comes before every script.
            (
                r#"<header></header><HEAD lang="x"><script src="a.js"></script><head>"#,
                "/guacamole/app/index.html",
                r#"<header></header><HEAD lang="x"><script>try{window.ImageDecoder=undefined;}catch(e){}</script><base href="/portal/proxy/9302/guacamole/app/"><script src="a.js"></script><head>"#,
            ),
            (
                r#"<head><base href=""><script src="/b.js">"#,
                "//guacamole/",
                r#"<head><script>try{window.ImageDecoder=undefined;}catch(e){}</script><base href="/portal/proxy/9302/guacamole/"><script src="/portal/proxy/9302/b.js">"#,
            ),
            (
                "<head>",
                "/guacamole",
                r#"<head><base href="/portal/proxy/9302/">"#,
            ),
            (
                "<head>",
                "/app/guacamole/",
                r#"<head><base href="/portal/proxy/9302/app/guacamole/">"#,
            ),
        ] {
            assert_eq!(rewrite_html(from, 9302, path), to, "page {from} at {path}");
        }
        for (path, climbs) in [
            ("..", true),
            ("a/../b", true),
            ("%25252e%25252e/secret", true),
            ("..%5csecret", true),
            ("a/..%2fb", true),
            ("a%00", true),
            ("a..b/c", false),
            ("%zz/%", false),
            ("ok/%C3%A9", false),
            ("", false),
        ] {
            assert_eq!(has_path_traversal(path), climbs, "path {path}");
        }
        for (from, to) in [
            ("__Host-mios_device=1;;mios_portal", ""),
            ("a=b=c; mios_portalx=1", "a=b=c; mios_portalx=1"),
        ] {
            assert_eq!(strip_portal_cookie(from), to, "sent cookies {from}");
        }

        for (row, decoded, label) in [
            ("an encoding nobody asked for", false, Some("gzip")),
            ("an encoding undone here", true, None),
        ] {
            let headers = owned(&[("content-type", "text/html"), ("content-encoding", "gzip")]);
            let reply = relayed(200, &headers, b"<head>".to_vec(), decoded, 1, "/", "http");
            let got = reply.headers().get("content-encoding");
            assert_eq!(
                got.map(HeaderValue::as_bytes),
                label.map(str::as_bytes),
                "{row}"
            );
        }
        let headers = owned(&[
            ("content-type", "text/plain"),
            ("content-type", "text/html"),
            ("x-name", "caf\u{e9}\u{ff}"),
            ("x-price", "1 \u{20ac}"),
        ]);
        let reply = relayed(200, &headers, Vec::new(), false, 1, "/", "http");
        for (name, bytes) in [
            ("x-name", &b"caf\xe9\xff"[..]),
            ("x-price", "1 \u{20ac}".as_bytes()),
            ("content-type", b"text/plain, text/html; charset=utf-8"),
        ] {
            assert_eq!(reply.headers()[name].as_bytes(), bytes, "header {name}");
        }

        let traffic = Traffic::new(Instant::now());
        traffic.start_write();
        std::thread::sleep(Duration::from_millis(20));
        assert!(traffic.counts().pending_ms() >= 20.0, "unfinished write");
        traffic.finish_write(7, 2);
        traffic.start_write();
        traffic.finish_write(3, 0);
        let counts = traffic.counts();
        let totals = (counts.frames, counts.units, counts.syncs);
        assert_eq!(totals, (2, 10, 2), "write totals");
        assert!(counts.last_sync < counts.last, "a write without a sync");
        assert!(counts.slowest_ms() >= 20.0, "slowest write");
        assert_eq!(counts.pending_ms(), 0.0, "finished write");
    }

    #[tokio::test]
    async fn a_page_goes_through_whole_and_without_the_portals_session() {
        // Answers with the page; the request it saw is in the x-saw header.
        let asked = Arc::new(AtomicUsize::new(0));
        let hits = asked.clone();
        let upstream = serve(
            Router::new().fallback(any(move |request: Request| async move {
                hits.fetch_add(1, SeqCst);
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 99).await.unwrap();
                let mut saw =
                    json!({"url": parts.uri.to_string(), "body": String::from_utf8_lossy(&body)});
                for (name, value) in &parts.headers {
                    saw[name.as_str()] = value.to_str().unwrap().into();
                }
                let own = &parts.headers["host"].to_str().unwrap();
                let file = parts.uri.path().ends_with(".js");
                let kind = ["text/html", "application/javascript; v=1"][usize::from(file)];
                let csp = format!("img-src http://{own}; frame-ancestors 'none'");
                let mut reply = Response::new(Body::from("<head></head>"));
                for (name, value) in [
                    ("content-type", kind),
                    ("x-saw", &saw.to_string()),
                    ("x-frame-options", "DENY"),
                    ("clear-site-data", "*"),
                    ("etag", "\"e\""),
                    ("last-modified", "Fri, 12 Dec 2026 00:00:00 GMT"),
                    ("cache-control", "max-age=3600"),
                    ("content-security-policy", &csp),
                    ("location", &format!("http://{own}/login")),
                    ("set-cookie", "a=1"),
                    ("set-cookie", "b=2; Secure"),
                ] {
                    reply.headers_mut().append(name, value.parse().unwrap());
                }
                reply
            })),
        )
        .await;
        let app = App::for_test("", &[]);
        let services =
            [json!({"port": upstream, "local": format!("http://127.0.0.1:{upstream}/")})];
        let send = |path: &'static str, headers: &str, body: &'static str| {
            let mut head = parts(headers, "http");
            head.method = axum::http::Method::POST;
            head.uri = "/x?q=1%202".parse().unwrap();
            let request = Request::from_parts(head, Body::from(body));
            proxy_http(&app, request, upstream, path, &services)
        };
        let common =
            "cookie: mios_portal=abc.sig; keep=1\ncookie: mios_device=2\norigin: http://portal\n\
                      if-none-match: \"old\"\nif-modified-since: Thu, 11 Dec 2026 00:00:00 GMT\nte: trailers\n";
        let html = format!("{common}accept: text/html,*/*");
        let page = send("app/é x", &html, "hi").await;
        let file = send("app/x.js", common, "").await;
        let empty = send("empty", "range: bytes=0-1", "").await;
        let session = send("a", "cookie: mios_portal=abc.sig", "").await;
        let framed = send("a", &format!("{common}sec-fetch-dest: iframe"), "").await;
        let opened = send("a", &format!("{common}sec-fetch-dest: document"), "").await;
        let whole = json!({"if-none-match": null, "if-modified-since": null});
        let fresh = json!({"etag": [], "last-modified": [], "cache-control": ["no-cache"]});
        let saw = |row: &str, r: &Response| -> Value {
            let seen = r.headers().get("x-saw");
            let seen = seen.unwrap_or_else(|| panic!("{row}: {}", r.status()));
            serde_json::from_slice(seen.as_bytes()).unwrap()
        };
        let own = format!("127.0.0.1:{upstream}");
        let base = format!("/portal/proxy/{upstream}/");
        for (row, reply, sees, gets) in [
            (
                "page",
                &page,
                json!({"url": "/app/%C3%A9%20x?q=1%202", "body": "hi", "cookie": "keep=1", "host": own,
                       "origin": format!("http://{own}"), "if-none-match": null, "if-modified-since": null, "te": null}),
                json!({"x-frame-options": [], "clear-site-data": [], "etag": [], "last-modified": [], "cache-control": ["no-cache"],
                       "content-type": ["text/html; charset=utf-8"], "location": [format!("{base}login")],
                       "content-security-policy": ["img-src 'self'; frame-ancestors 'self'"],
                       "set-cookie": [format!("a=1; Path={base}"), format!("b=2; Path={base}")]}),
            ),
            (
                "file",
                &file,
                json!({"if-none-match": "\"old\"", "if-modified-since": "Thu, 11 Dec 2026 00:00:00 GMT"}),
                json!({"etag": ["\"e\""], "content-type": ["application/javascript"], "cache-control": ["max-age=3600"],
                       "last-modified": ["Fri, 12 Dec 2026 00:00:00 GMT"]}),
            ),
            ("page in a frame", &framed, whole.clone(), fresh.clone()),
            ("page opened by itself", &opened, whole, fresh),
            (
                "range without a body",
                &empty,
                json!({"content-length": "0", "accept-encoding": "gzip, deflate"}),
                json!({}),
            ),
            (
                "only the session",
                &session,
                json!({"cookie": null}),
                json!({}),
            ),
        ] {
            for (name, value) in sees.as_object().unwrap() {
                assert_eq!(
                    saw(row, reply)[name],
                    *value,
                    "{row}: the service sees {name}"
                );
            }
            for (name, values) in gets.as_object().unwrap() {
                let got = reply.headers().get_all(name).iter();
                let got: Vec<_> = got.map(|value| value.to_str().unwrap()).collect();
                assert_eq!(json!(got), *values, "{row}: the browser gets {name}");
            }
        }
        let based = format!("<head><base href=\"{base}app/\"></head>");
        for (row, reply, text) in [("page", page, &*based), ("file", file, "<head></head>")] {
            let body = to_bytes(reply.into_body(), 999).await.unwrap();
            assert_eq!(body, text, "{row}: body");
        }

        let before = asked.load(SeqCst);
        for (path, status) in [
            ("..", 400),
            ("a/../b", 400),
            ("%25252e%25252e/secret", 400),
            ("..%5csecret", 400),
            ("a/..%2fb", 400),
            ("a\nb", 502),
        ] {
            assert_eq!(send(path, "", "").await.status(), status, "path {path:?}");
        }
        let cut = futures_util::stream::iter([Err::<Bytes, _>("cut")]);
        let mut broken = Request::new(Body::from_stream(cut));
        *broken.method_mut() = axum::http::Method::POST;
        let refused = proxy_http(&app, broken, upstream, "x", &services).await;
        assert_eq!(refused.status(), 400, "a body that breaks off");
        let ask = |port, services| proxy_http(&app, Request::default(), port, "", services);
        assert_eq!(ask(1, &services[..]).await.status(), 404, "unknown port");
        let dead = ask(1, &[json!({"port": 1})]).await;
        assert_eq!(dead.status(), 502, "dead service");
        let why = to_bytes(dead.into_body(), 99).await.unwrap();
        assert_eq!(why, r#"{"error":"upstream unavailable"}"#, "dead service");

        // The same through the Portal's own routes.
        let settings = format!("[ports]\nsearxng = {upstream}");
        let open = App::for_test(&settings, &[("MIOS_PORTAL_REQUIRE_LOGIN", "0")]);
        open.preset(portal::PortalServices(services.to_vec()));
        let routes = portal::router()
            .layer(Extension(auth::Scope::default()))
            .with_state(open);
        let get = |path: String| {
            let request = Request::get(path).body(Body::empty()).unwrap();
            routes.clone().oneshot(request)
        };
        for (row, path, status) in [
            ("climbing", format!("{base}%2e%2e/b"), 400),
            ("unknown port", "/portal/proxy/1/".into(), 404),
        ] {
            assert_eq!(get(path).await.unwrap().status(), status, "route: {row}");
        }
        assert_eq!(asked.load(SeqCst), before, "a refusal asked the service");
        for (path, url) in [
            (format!("{base}index.html"), "/index.html"),
            ("/portal/search?q=linux".into(), "/search?q=linux"),
        ] {
            let found = get(path).await.unwrap();
            assert_eq!(saw(url, &found)["url"], url, "route: the service is asked");
        }
        let unset = proxy_search(&app, Request::default()).await;
        assert_eq!(unset.status(), 500, "search without a port");
    }

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    /// The proxy on loopback (`/p/{port}/{path}`), the terminal's bridge (`/t`), and a service whose connections the
    /// test holds itself, each with what it was asked.
    struct Relay {
        at: i64,
        service: i64,
        given: mpsc::UnboundedReceiver<(WebSocket, String)>,
    }

    impl Relay {
        async fn start() -> Relay {
            let (hand, given) = mpsc::unbounded_channel();
            let take = move |upgrade: WebSocketUpgrade, request: Parts| async move {
                let text = |name: &str| first_header(&request.headers, name);
                let asked = format!(
                    "{} {} {} [{}]",
                    request.uri,
                    text("origin"),
                    text("sec-websocket-protocol"),
                    text("cookie")
                );
                let path = request.uri.path();
                let known = (path == "/guacamole/websocket-tunnel").then_some("guacamole");
                let mut reply = upgrade.protocols(known).on_upgrade(|ws| async move {
                    let _ = hand.send((ws, asked));
                });
                if path == "/extended" {
                    let name = header::SEC_WEBSOCKET_EXTENSIONS;
                    reply.headers_mut().insert(name, "x".parse().unwrap());
                }
                reply
            };
            let service = serve(Router::new().fallback(any(take))).await;
            let proxy = |State(services): State<Arc<Vec<Value>>>,
                         Path((port, path)): Path<(i64, String)>,
                         upgrade: WebSocketUpgrade,
                         request: Parts| async move {
                proxy_ws(upgrade, &request, port, &path, &services)
            };
            let terminal = move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |ws| async move {
                    let upstream = connect_async(format!("ws://127.0.0.1:{service}/")).await;
                    bridge_ws(ws, upstream.unwrap().0, true, false).await;
                })
            };
            let services = vec![json!({"port": service}), json!({"port": 1})];
            let router = Router::new()
                .route("/p/{port}/{*path}", any(proxy))
                .route("/t", any(terminal))
                .with_state(Arc::new(services));
            Relay {
                at: serve(router).await,
                service,
                given,
            }
        }

        async fn connect(
            &self,
            path: &str,
            headers: &[(&'static str, &str)],
        ) -> Result<(Client, String), WsError> {
            let url = format!("ws://127.0.0.1:{}{path}", self.at);
            let mut request = url.into_client_request()?;
            for (name, value) in headers {
                request.headers_mut().insert(*name, value.parse().unwrap());
            }
            let (client, reply) = connect_async(request).await?;
            Ok((
                client,
                first_header(reply.headers(), "sec-websocket-protocol"),
            ))
        }

        /// Both ends of a connection through the proxy.
        async fn open(&mut self, path: &str) -> (Client, WebSocket) {
            let path = format!("/p/{}/{path}", self.service);
            let (client, _) = self.connect(&path, &[]).await.unwrap();
            (client, self.given.recv().await.unwrap().0)
        }
    }

    /// The code of the close frame that comes next.
    async fn told(client: &mut Client, row: &str) -> u16 {
        match timeout(Duration::from_secs(5), client.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => frame.code.into(),
            other => panic!("{row}: {other:?}"),
        }
    }

    async fn service_told(service: &mut WebSocket, row: &str) -> u16 {
        match timeout(Duration::from_secs(5), service.recv()).await {
            Ok(Some(Ok(ws::Message::Close(Some(frame))))) => frame.code,
            other => panic!("{row}: {other:?}"),
        }
    }

    fn bye(code: u16, reason: &'static str) -> Option<CloseFrame> {
        Some(CloseFrame {
            code: code.into(),
            reason: reason.into(),
        })
    }

    const TUNNEL: &str = "guacamole/websocket-tunnel";
    const SECRET: &str = "never-log-this-é";

    async fn websocket_cases() {
        let mut relay = Relay::start().await;
        let own = relay.service;
        let offered = [
            ("sec-websocket-protocol", "guacamole, b"),
            ("cookie", "mios_portal=s"),
        ];
        let path = format!("/p/{own}/ws/é?t=1");
        let (mut client, protocol) = relay.connect(&path, &offered).await.unwrap();
        let (mut service, asked) = relay.given.recv().await.unwrap();
        assert_eq!(protocol, "guacamole", "the service ignored the subprotocol");
        let want = format!("/ws/%C3%A9?t=1 http://127.0.0.1:{own} guacamole, b []");
        assert_eq!(asked, want, "what the service is asked");
        for (message, same) in [
            (Message::text("é"), ws::Message::text("é")),
            (
                Message::binary(vec![0, 200]),
                ws::Message::Binary(vec![0, 200].into()),
            ),
        ] {
            client.send(message.clone()).await.unwrap();
            assert_eq!(service.recv().await.unwrap().unwrap(), same, "up");
            service.send(same).await.unwrap();
            assert_eq!(client.next().await.unwrap().unwrap(), message, "down");
        }
        drop(service);
        assert_eq!(
            told(&mut client, "service gone").await,
            1000,
            "service gone"
        );

        let (mut client, _service) = relay.open("ws").await;
        client.close(None).await.unwrap();
        let answer = client.next().await;
        assert!(
            matches!(answer, Some(Ok(Message::Close(_)))),
            "the side that closes first gets its answer: {answer:?}"
        );

        for (port, path) in [
            (9, "ws"),
            (own, ".."),
            (own, "%2e%2e/b"),
            (own, "..%2fb"),
            (own, "a/..%2fb"),
            (own, "%252e%252e/secret"),
            (own, "..%5csecret"),
        ] {
            match relay.connect(&format!("/p/{port}/{path}"), &[]).await {
                Err(WsError::Http(reply)) => assert_eq!(reply.status(), 403, "{port} {path}"),
                other => panic!("{port} {path}: {other:?}"),
            }
        }
        assert!(relay.given.try_recv().is_err(), "a refusal connected");
        let (mut client, _) = relay.connect("/p/1/ws", &[]).await.unwrap();
        assert_eq!(
            told(&mut client, "dead service").await,
            1011,
            "dead service"
        );

        // The terminal: text goes up as bytes, and neither side's end waits for the other's answer.
        let (mut client, _) = relay.connect("/t", &[]).await.unwrap();
        let (mut service, _) = relay.given.recv().await.unwrap();
        client.send(Message::text("0ls")).await.unwrap();
        let first = service.recv().await.unwrap().unwrap();
        assert_eq!(first, ws::Message::Binary("0ls".into()), "terminal input");
        client.send(Message::Close(None)).await.unwrap();
        let ended = async { while client.next().await.is_some() {} };
        let ended = timeout(Duration::from_secs(5), ended).await;
        ended.expect("a page that leaves waits for its terminal");
        assert_eq!(
            service_told(&mut service, "page left").await,
            1000,
            "page left"
        );
        let (mut client, _) = relay.connect("/t", &[]).await.unwrap();
        drop(relay.given.recv().await.unwrap());
        assert_eq!(
            told(&mut client, "terminal gone").await,
            1000,
            "terminal gone"
        );

        // The log of these is read by the test that started this process, in this order.
        guacamole_round_trips(&mut relay).await;
        let (client, mut service) = relay.open(TUNNEL).await;
        drop(client);
        assert_eq!(
            service_told(&mut service, "phone gone").await,
            1000,
            "phone gone"
        );
        let (mut client, mut service) = relay.open(TUNNEL).await;
        client.close(bye(4001, SECRET)).await.unwrap();
        assert_eq!(
            service_told(&mut service, "phone closed").await,
            1000,
            "phone closed"
        );
        for code in [1000, 1011] {
            let (mut client, mut service) = relay.open(TUNNEL).await;
            service.send(ws::Message::text(SECRET)).await.unwrap();
            let bye = ws::CloseFrame {
                code,
                reason: SECRET.into(),
            };
            service.send(ws::Message::Close(Some(bye))).await.unwrap();
            assert_eq!(client.next().await.unwrap().unwrap(), Message::text(SECRET));
            assert_eq!(told(&mut client, "desktop closed").await, 1000, "{code}");
        }
        // More than the sockets hold, for a phone that does not read.
        let (mut client, mut service) = relay.open(TUNNEL).await;
        let frame = SECRET.repeat(2 << 20);
        service.send(ws::Message::text(frame)).await.unwrap();
        sleep(Duration::from_millis(200)).await;
        client.send(Message::Close(None)).await.unwrap();
        assert_eq!(
            service_told(&mut service, "phone held it up").await,
            1000,
            "phone held it up"
        );
        // Several syncs in a message count, one in bytes or over two messages does not.
        let (mut client, mut service) = relay.open(TUNNEL).await;
        sleep(Duration::from_millis(300)).await;
        for text in ["4.sync,1.0;4.sync,1.1;", "4.sync,1.2;", "4.sy", "nc,1.3;"] {
            service.send(ws::Message::text(text)).await.unwrap();
            assert_eq!(client.next().await.unwrap().unwrap(), Message::text(text));
        }
        let bytes = ws::Message::Binary("4.sync,1.4;".into());
        service.send(bytes).await.unwrap();
        client.next().await.unwrap().unwrap();
        client.send(Message::text("4.sync,1.0;")).await.unwrap();
        service.recv().await.unwrap().unwrap();
        client.send(Message::Close(None)).await.unwrap();
        assert_eq!(
            service_told(&mut service, "frozen picture").await,
            1000,
            "frozen picture"
        );
        let (client, mut service) = relay.open("another/websocket-tunnel").await;
        drop(client);
        assert_eq!(
            service_told(&mut service, "another service").await,
            1000,
            "another service"
        );

        for (row, path, frame, code) in [
            ("an extension nobody offered", "extended", &[][..], 1011u16),
            ("a fragment", "a%23b", &[], 1011),
            ("a reserved opcode", "ok", &[0x83, 0x80, 0, 0, 0, 0], 1002),
            ("no UTF-8", "ok", &[0x81, 0x81, 0, 0, 0, 0, 0xff], 1007),
        ] {
            let mut client = TcpStream::connect(format!("127.0.0.1:{}", relay.at))
                .await
                .unwrap();
            let head = format!(
                "GET /p/{own}/{path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            );
            client.write_all(head.as_bytes()).await.unwrap();
            client.write_all(frame).await.unwrap();
            let end = [&[0x88, 2][..], &code.to_be_bytes()].concat();
            let mut got = Vec::new();
            while !got.ends_with(&end) {
                let byte = timeout(Duration::from_secs(5), client.read_u8()).await;
                got.push(byte.expect(row).expect(row));
            }
        }
    }

    #[tokio::test]
    async fn sizes_wait_for_the_desktops_first_picture() {
        const CURSOR: &str = "3.img,1.1,2.14,2.-1,9.image/png,1.0,1.0;";
        const PICTURE: &str = "4.size,1.0,4.1280,3.800;3.img,1.3,2.14,1.0,9.image/png,1.0,1.0;";
        let (first, last, later) = (
            "4.size,3.735,4.1599;",
            "4.size,4.1599,3.735;",
            "4.size,3.700,4.1500;",
        );
        let inside = format!("3.nop;{first}{last}3.nop;");
        let sizes = [
            first,
            &inside,
            "",
            "4.blob,1.0,4.QUJD;",
            "4.size,1",
            "3.end;",
        ];
        let mut relay = Relay::start().await;
        for (label, path, browser, before, after) in [
            (
                "held, the last one sent",
                TUNNEL,
                &sizes[..],
                &["3.nop;3.nop;", sizes[3], sizes[4], "3.end;"][..],
                &[last, later][..],
            ),
            ("no size", TUNNEL, &["3.nop;"], &["3.nop;"], &[later]),
            (
                "another tunnel",
                "guacamole/other",
                &sizes,
                &sizes,
                &[later],
            ),
        ] {
            let (mut client, mut service) = relay.open(path).await;
            for text in browser {
                client.send(Message::text(*text)).await.unwrap();
            }
            // Bytes are no instructions.
            client.send(Message::binary(first)).await.unwrap();
            for want in before {
                let got = service.recv().await.unwrap().unwrap();
                assert_eq!(got, ws::Message::text(*want), "{label}");
            }
            let got = service.recv().await.unwrap().unwrap();
            assert_eq!(got, ws::Message::Binary(first.into()), "{label}");
            for shown in [
                ws::Message::text(CURSOR),
                ws::Message::Binary(PICTURE.into()),
                ws::Message::text(PICTURE),
            ] {
                if shown == ws::Message::text(PICTURE) {
                    client.send(Message::text("3.nop;")).await.unwrap();
                    let got = service.recv().await.unwrap().unwrap();
                    assert_eq!(
                        got,
                        ws::Message::text("3.nop;"),
                        "{label}: nothing sent before the picture"
                    );
                }
                service.send(shown).await.unwrap();
                client.next().await.unwrap().unwrap();
            }
            if after.len() == 2 {
                let got = service.recv().await.unwrap().unwrap();
                assert_eq!(got, ws::Message::text(after[0]), "{label}");
            }
            client.send(Message::text(later)).await.unwrap();
            let got = service.recv().await.unwrap().unwrap();
            assert_eq!(got, ws::Message::text(later), "{label}");
        }
    }

    const ROUNDS: usize = 2;
    const PACKETS: usize = 20;
    const PACE: Duration = Duration::from_millis(100);

    /// 64 KiB packets at a steady pace, with a sync and a pointer event answered each round.
    async fn guacamole_round_trips(relay: &mut Relay) {
        let path = format!("/p/{}/{TUNNEL}", relay.service);
        let offered = [("sec-websocket-protocol", "guacamole")];
        let (mut phone, protocol) = relay.connect(&path, &offered).await.unwrap();
        let (mut peer, asked) = relay.given.recv().await.unwrap();
        assert_eq!(protocol, "guacamole", "the phone's subprotocol");
        assert_eq!(peer.protocol().unwrap(), "guacamole", "the desktop's");
        assert!(asked.starts_with(&format!("/{TUNNEL} ")), "{asked}");
        let packet = |round: usize, n: usize| {
            let letter = char::from(b'a' + n as u8).to_string();
            format!("{round}:{n}:{}", letter.repeat(64 << 10))
        };
        const WAIT: Duration = Duration::from_secs(2);
        let desktop = async {
            for round in 0..ROUNDS {
                for n in 0..PACKETS {
                    sleep(PACE).await;
                    peer.send(ws::Message::text(packet(round, n)))
                        .await
                        .unwrap();
                }
                let sync = format!("sync:{round}");
                peer.send(ws::Message::text(sync.clone())).await.unwrap();
                for want in [sync, format!("pointer:{round}:73:137")] {
                    let got = timeout(WAIT, peer.recv()).await.expect(&want);
                    assert_eq!(got.unwrap().unwrap(), ws::Message::text(want));
                }
                let ack = ws::Message::text(format!("pointer-ack:{round}"));
                peer.send(ack).await.unwrap();
            }
        };
        let person = async {
            for round in 0..ROUNDS {
                let sync = format!("sync:{round}");
                let mut wanted: Vec<_> = (0..PACKETS).map(|n| packet(round, n)).collect();
                wanted.push(sync.clone());
                for (n, want) in wanted.into_iter().enumerate() {
                    let got = timeout(WAIT, phone.next()).await.expect("a packet");
                    let same = got.unwrap().unwrap() == Message::text(want);
                    assert!(same, "round {round}: packet {n} differs");
                }
                for text in [sync, format!("pointer:{round}:73:137")] {
                    phone.send(Message::text(text)).await.unwrap();
                }
                let ack = timeout(WAIT, phone.next()).await.expect("an ack");
                let want = Message::text(format!("pointer-ack:{round}"));
                assert_eq!(ack.unwrap().unwrap(), want);
            }
        };
        tokio::join!(desktop, person);
        phone.close(bye(1000, "")).await.unwrap();
        assert_eq!(
            service_told(&mut peer, "round trips").await,
            1000,
            "round trips"
        );
    }

    /// The log goes straight to standard output, so the cases run in a process of their own whose output is read here.
    #[test]
    fn websockets_cross_and_end_and_only_the_desktops_are_logged() {
        const CHILD: &str = "MIOS_TEST_PORTAL_PROXY_WS";
        if std::env::var_os(CHILD).is_some() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            return runtime.block_on(websocket_cases());
        }
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("routing::portal_proxy::tests::websockets_cross_and_end_and_only_the_desktops_are_logged")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        let failed = String::from_utf8_lossy(&done.stderr);
        assert!(
            done.status.success() && said.contains("1 passed"),
            "{said}{failed}"
        );
        assert!(
            !said.contains("never-log-this"),
            "a payload or a reason is logged"
        );
        let ended: Vec<&str> = said
            .lines()
            .filter_map(|line| Some(line.split_once("Guacamole tunnel ended: ")?.1))
            .collect();
        let one = SECRET.chars().count();
        // Two rounds of 20 packets, a sync and an acknowledgement down; a sync and a pointer event up.
        let packets = PACKETS * (64 << 10) + 10 * 4 + 10 * 5 + 6 + 13;
        let rows = [
            (
                "round trips",
                "browser status=1000",
                [4, 44, 2 * 22, 2 * packets, 0, 0],
            ),
            ("phone gone", "browser status=1006", [0; 6]),
            ("phone closed", "browser status=4001", [0; 6]),
            (
                "desktop closed",
                "desktop status=1000",
                [0, 1, 0, one, 0, 0],
            ),
            (
                "desktop failed",
                "desktop-read status=1011",
                [0, 1, 0, one, 0, 0],
            ),
            ("phone held it up", "browser status=1005", [0; 6]),
            (
                "frozen picture",
                "browser status=1005",
                [1, 5, 11, 55, 1, 3],
            ),
        ];
        assert_eq!(ended.len(), rows.len(), "{ended:#?}");
        for ((row, first, counts), line) in rows.into_iter().zip(ended) {
            let field = |name: &str| -> f64 {
                let mut words = line.split_whitespace();
                let value = words.find_map(|w| w.strip_prefix(name)?.strip_prefix('='));
                let value = value.unwrap_or_else(|| panic!("{row}: no {name}: {line}"));
                value.trim_end_matches('s').parse().unwrap()
            };
            assert!(
                line.starts_with(&format!("first={first} ")),
                "{row}: {line}"
            );
            let names = [
                "browser_frames",
                "desktop_frames",
                "browser_payload_units",
                "desktop_payload_units",
                "browser_syncs",
                "desktop_syncs",
            ];
            assert_eq!(names.map(field), counts.map(|n| n as f64), "{row}: {line}");
            let held = row == "phone held it up";
            let pending = field("to_browser_pending_ms");
            let waits = (pending >= 10.0, pending == 0.0);
            assert_eq!(waits, (held, !held), "{row}: {line}");
            assert_eq!(field("to_desktop_pending_ms"), 0.0, "{row}: {line}");
            assert!(field("to_browser_max_write_ms") >= 0.0, "{row}: {line}");
            if counts[0] == 0 {
                assert_eq!(field("to_desktop_max_write_ms"), 0.0, "{row}: {line}");
            }
            if row == "round trips" {
                let least = PACE.as_secs_f64() * (ROUNDS * PACKETS) as f64;
                assert!(field("elapsed") >= least, "{row}: {line}");
            }
            for (syncs, idle) in [
                (counts[4], "browser_sync_idle"),
                (counts[5], "desktop_sync_idle"),
            ] {
                // Without a sync the idle time runs from the start.
                let synced = field("elapsed") - field(idle) >= 0.2;
                assert_eq!(synced, syncs > 0, "{row}: {idle}: {line}");
            }
        }
    }
}
