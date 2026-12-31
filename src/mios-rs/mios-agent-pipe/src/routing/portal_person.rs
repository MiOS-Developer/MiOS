// AI-hint: The per-person Portal ([desktop.portal.person]): forwards a signed-in person to the Portal that runs as their own account, and in that process limits callers, pages and terminals to theirs.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_person.py, src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/systemd/system/mios-portal-person@.service, usr/lib/systemd/system/mios-ttyd-person@.service
//! The owner's Portal acts with the owner's rights, so a person who is not an administrator never gets its pages. Each
//! has a Portal of their own: the same program, started as their Linux account. The owner's Portal still checks the
//! sign-in and the device, and only forwards.
use crate::{
    app::App,
    auth, ctx,
    kernel::config::{self, env_str, toml_section},
    py,
    routing::{portal, portal_home},
    server::run::is_websocket,
};
use axum::{
    body::Body,
    extract::Request,
    http::{
        header::{self, HeaderMap, HeaderName, HeaderValue},
        Method, StatusCode, Uri, Version,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use futures_util::{future::BoxFuture, StreamExt};
use hyper::{body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{ready, Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::UnixStream,
    runtime::{Handle, RuntimeFlavor},
    time::{sleep, timeout, Sleep},
};

/// How long a service may take to accept a connection, or to take the next piece of an upload.
const FORWARD_LIMIT: Duration = Duration::from_secs(30);
/// How long a websocket handshake with it may take.
const WEBSOCKET_LIMIT: Duration = Duration::from_secs(10);
/// Headers of one connection (RFC 9110 7.6.1), and those a forwarded websocket handshake sets itself.
const HOP: [HeaderName; 14] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::HOST,
    header::SEC_WEBSOCKET_KEY,
    header::SEC_WEBSOCKET_VERSION,
    header::SEC_WEBSOCKET_EXTENSIONS,
    header::SEC_WEBSOCKET_ACCEPT,
    header::SEC_WEBSOCKET_PROTOCOL,
];

/// Whether this process is a person's Portal (mios-portal-person@.service sets the variable).
pub fn person_mode(app: &App) -> bool {
    env_str(app, "MIOS_PORTAL_PERSON", "") == "1"
}

/// [desktop.portal.person]; empty when it is missing or switched off.
fn settings(app: &App) -> Value {
    let table = &toml_section(app, "desktop")["portal"]["person"];
    if table["enable"] == true {
        table.clone()
    } else {
        json!({})
    }
}

/// The texts of a list setting.
fn names(table: &Value, key: &str) -> HashSet<String> {
    let rows = table[key].as_array();
    rows.into_iter().flatten().map(py::str).collect()
}

/// The name and number of an account. A static binary sees only the file; getent knows the other sources too.
fn account(key: &str, pick: impl Fn(&str, u32) -> bool) -> Option<(String, u32)> {
    let find = |text: &[u8]| {
        String::from_utf8_lossy(text).lines().find_map(|line| {
            let mut fields = line.split(':');
            let (name, uid) = (fields.next()?, fields.nth(1)?.parse().ok()?);
            pick(name, uid).then(|| (name.to_owned(), uid))
        })
    };
    let file = std::fs::read("/etc/passwd").unwrap_or_default();
    find(&file).or_else(|| {
        let ask = || {
            let asked = ["getent", "passwd", "--", key];
            let limit = Duration::from_secs(auth::ANSWER_S);
            mios_runtime::support::run(&asked, Some(b""), Some(limit)).ok()
        };
        // The server's threads hand their other work over while this one waits.
        let on_server = Handle::try_current()
            .is_ok_and(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread);
        let done = if on_server {
            tokio::task::block_in_place(ask)
        } else {
            ask()
        };
        find(&done?.stdout)
    })
}

pub(crate) fn uid_of(login: &str) -> Option<u32> {
    if login.is_empty() {
        return None;
    }
    account(login, |name, _| name == login).map(|(_, uid)| uid)
}

fn own_uid() -> u32 {
    // SAFETY: getuid has no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// The login of the account this process runs as.
fn own_name() -> Option<String> {
    let own = own_uid();
    account(&own.to_string(), |_, uid| uid == own).map(|(name, _)| name)
}

/// The absolute path a setting names for this person, "" when it names none.
fn path_for(template: &Value, user: &str, variant: &str) -> String {
    let path = py::str_or_empty(template)
        .replace("{user}", user)
        .replace("{variant}", variant);
    if path.starts_with('/') && !path.contains('{') && !path.split('/').any(|part| part == "..") {
        path
    } else {
        String::new()
    }
}

fn is_login_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

/// The socket of this signed-in person's own Portal. None when the per-person Portal is off, the person is an
/// administrator or was not given "portal", this machine has no login of that name with that number, or
/// mios-account-sync has not started the socket.
fn socket_for(session: &Value, cfg: &Value) -> Option<PathBuf> {
    let name = session["username"].as_str()?;
    let given = session["meta"]["services"].as_array()?;
    if !py::truthy(cfg)
        || !is_login_name(name)
        || py::truthy(&session["is_admin"])
        || !given.iter().any(|service| service == "portal")
        || session["uid"] != uid_of(name)?
    {
        return None;
    }
    let path = path_for(&cfg["socket"], name, "");
    (!path.is_empty())
        .then(|| PathBuf::from(path))
        .filter(|path| path.exists())
}

/// Hands a request, HTTP or websocket, to the service on a unix socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub path: PathBuf,
    /// What the "not available" page calls the service.
    pub what: String,
}

type Reply = Result<(Response<Incoming>, ctx::Owned<()>), String>;

impl Forward {
    /// The ASGI `__call__`: the service's answer, or 503 when it cannot be reached. The forwarded scheme is the
    /// request's `auth::Scope` one. A sign-out ends an open websocket through `Scope::cut`, not here.
    pub fn call(&self, request: Request) -> BoxFuture<'static, Response> {
        let service = self.clone();
        Box::pin(async move {
            if is_websocket(request.headers()) {
                service.websocket(request).await
            } else {
                service.http(request).await
            }
        })
    }

    /// The service's reply, and the task that drives the connection to it.
    async fn ask(&self, uri: &Uri, method: Method, mut headers: HeaderMap, body: Body) -> Reply {
        let socket = timeout(FORWARD_LIMIT, UnixStream::connect(&self.path))
            .await
            .map_err(|_| "timed out connecting".to_owned())?
            .map_err(|e| e.to_string())?;
        let io = TokioIo::new(Upload {
            socket,
            stuck: None,
        });
        let (mut to, connection) = http1::handshake(io).await.map_err(|e| e.to_string())?;
        let driver = ctx::spawn_owned(async move {
            let _ = connection.with_upgrades().await;
        });
        headers.insert(header::HOST, HeaderValue::from_static("person-portal"));
        let target = uri.path_and_query().map_or("/", |target| target.as_str());
        let mut request = Request::new(body);
        *request.method_mut() = method;
        *request.uri_mut() = target.parse().map_err(|_| "bad path".to_owned())?;
        *request.headers_mut() = headers;
        let reply = to.send_request(request).await.map_err(|e| e.to_string())?;
        Ok((reply, driver))
    }

    async fn http(&self, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let headers = forward_headers(&parts.headers, &auth::scope(&parts).scheme);
        let Ok((reply, driver)) = self
            .ask(sent_uri(&parts), parts.method.clone(), headers, body)
            .await
        else {
            return unavailable(&parts.headers, &self.what);
        };
        let (mut head, body) = reply.into_parts();
        head.version = Version::HTTP_11;
        for name in HOP {
            head.headers.remove(name);
        }
        // The connection lives as long as the body that reads from it.
        let body = Body::new(body).into_data_stream().inspect(move |_| {
            let _held = &driver;
        });
        Response::from_parts(head, Body::from_stream(body))
    }

    /// Passes the browser's own handshake on and then copies bytes, so frames, pings and close codes stay between the
    /// browser and the service.
    async fn websocket(&self, mut request: Request) -> Response {
        let browser = hyper::upgrade::on(&mut request);
        let (parts, _) = request.into_parts();
        let mut headers = forward_headers(&parts.headers, &auth::scope(&parts).scheme);
        headers.remove(header::ORIGIN);
        for name in [
            header::SEC_WEBSOCKET_KEY,
            header::SEC_WEBSOCKET_VERSION,
            header::SEC_WEBSOCKET_PROTOCOL,
        ] {
            if let Some(value) = parts.headers.get(&name) {
                headers.insert(name, value.clone());
            }
        }
        upgrade_headers(&mut headers);
        let opened = timeout(WEBSOCKET_LIMIT, async {
            let ask = self.ask(sent_uri(&parts), Method::GET, headers, Body::empty());
            let (mut reply, _driver) = ask.await?;
            if reply.status() != StatusCode::SWITCHING_PROTOCOLS {
                return Err(format!("the service answered {}", reply.status()));
            }
            let service = hyper::upgrade::on(&mut reply).await;
            Ok((reply, service.map_err(|e| e.to_string())?))
        });
        let (reply, service) = match opened.await.unwrap_or_else(|_| Err("timed out".into())) {
            Ok(opened) => opened,
            Err(why) => {
                crate::warning!("{}: websocket {}: {why}", self.what, parts.uri.path());
                return StatusCode::FORBIDDEN.into_response();
            }
        };
        ctx::spawn(async move {
            let Ok(browser) = browser.await else {
                return;
            };
            let (mut from_browser, mut to_browser) = tokio::io::split(TokioIo::new(browser));
            let (mut from_service, mut to_service) = tokio::io::split(TokioIo::new(service));
            tokio::select! {
                _ = tokio::io::copy(&mut from_browser, &mut to_service) => {}
                _ = tokio::io::copy(&mut from_service, &mut to_browser) => {}
            }
        });
        let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
        upgrade_headers(response.headers_mut());
        for name in [header::SEC_WEBSOCKET_ACCEPT, header::SEC_WEBSOCKET_PROTOCOL] {
            if let Some(value) = reply.headers().get(&name) {
                response.headers_mut().insert(name, value.clone());
            }
        }
        response
    }
}

fn upgrade_headers(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

pub(super) fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().copied().map(char::from).collect()
}

/// The address as the browser sent it: the service decodes it itself.
fn sent_uri(parts: &axum::http::request::Parts) -> &Uri {
    let sent = auth::scope(parts).sent_uri.as_ref();
    sent.unwrap_or(&parts.uri)
}

/// The request's headers without those of its connection, the Portal's login (cookie and bearer: the service never
/// sees the token) and any X-Forwarded-* the browser sent.
fn forward_headers(asked: &HeaderMap, scheme: &str) -> HeaderMap {
    let host_cookie = format!("__Host-{}", portal::PORTAL_COOKIE);
    let mut headers = HeaderMap::new();
    for (name, value) in asked {
        if HOP.contains(name)
            || name == header::AUTHORIZATION
            || name.as_str().starts_with("x-forwarded-")
        {
            continue;
        }
        if name != header::COOKIE {
            headers.append(name, value.clone());
            continue;
        }
        let line = latin1(value);
        let kept: Vec<&str> = line
            .split(';')
            .filter(|cookie| {
                let key = cookie.split('=').next().unwrap_or_default().trim();
                !cookie.trim().is_empty() && key != portal::PORTAL_COOKIE && key != host_cookie
            })
            .collect();
        let kept: Vec<u8> = kept
            .join(";")
            .trim()
            .chars()
            .filter_map(|c| u8::try_from(c).ok())
            .collect();
        if let (false, Ok(value)) = (kept.is_empty(), HeaderValue::from_bytes(&kept)) {
            headers.append(name, value);
        }
    }
    let host = asked.get(header::HOST).cloned();
    let host = host.unwrap_or_else(|| HeaderValue::from_static("localhost"));
    headers.insert("x-forwarded-host", host);
    let scheme = match scheme {
        "wss" => "https",
        "ws" => "http",
        other => other,
    };
    if let Ok(scheme) = HeaderValue::from_str(scheme) {
        headers.insert("x-forwarded-proto", scheme);
    }
    headers
}

/// The service's socket. A write that makes no progress for `FORWARD_LIMIT` fails; a read may wait for ever.
struct Upload {
    socket: UnixStream,
    stuck: Option<Pin<Box<Sleep>>>,
}

impl AsyncRead for Upload {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for Upload {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Poll::Ready(done) = Pin::new(&mut self.socket).poll_write(cx, buf) {
            self.stuck = None;
            return Poll::Ready(done);
        }
        let limit = self
            .stuck
            .get_or_insert_with(|| Box::pin(sleep(FORWARD_LIMIT)));
        ready!(limit.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

/// `html.escape(text)`
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn unavailable(asked: &HeaderMap, what: &str) -> Response {
    let text = format!("{what} is starting or not available; try again in a moment");
    let accept = asked.get(header::ACCEPT).map(latin1).unwrap_or_default();
    let (kind, body) = if accept.contains("text/html") {
        let first = py::head(&text, 1);
        let text = escape(&format!("{}{}", first.to_uppercase(), &text[first.len()..]));
        let page = format!(
            r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><meta http-equiv="refresh" content="5"><title>MiOS</title><p>{text}.</p>"#
        );
        ("text/html; charset=utf-8", page)
    } else {
        ("application/json", py::dumps(&json!({"error": text})))
    };
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::RETRY_AFTER, "2"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (StatusCode::SERVICE_UNAVAILABLE, headers, body).into_response()
}

/// The way to this signed-in person's own Portal, or None: they get `person_home`.
/// While it serves them, the sign-in gate rechecks with `still_signed_in`.
pub fn forward_for(app: &Arc<App>, session: &Value) -> Option<Forward> {
    let path = socket_for(session, &settings(app))?;
    Some(Forward {
        path,
        what: "your Portal".into(),
    })
}

/// Whether a fresh sign-in check (`again`: None without an answer, an empty object when signed out) still finds the
/// login `session`; None without an answer. This is the `still` that Python's forward_for returns.
pub fn still_signed_in(session: &Value, again: Option<&Value>) -> Option<bool> {
    again.map(|now| py::truthy(now) && now.get("id") == session.get("id"))
}

/// In a person's Portal, the socket of their own web terminal, never the owner's; elsewhere "".
pub fn terminal_socket(app: &Arc<App>, variant: &str) -> String {
    if !person_mode(app) {
        return String::new();
    }
    let template = &settings(app)["terminal_socket"];
    own_name()
        .map(|name| path_for(template, &name, variant))
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/nonexistent".into())
}

/// The apps and terminals a person's Portal shows and proxies; elsewhere the list as it is.
/// It takes `&App` because `portal::PortalServices` calls it while it is built.
pub fn visible(app: &App, mut services: Vec<Value>) -> Vec<Value> {
    if !person_mode(app) {
        return services;
    }
    let cfg = settings(app);
    let apps = names(&cfg, "apps");
    let ports = config::section(&config::merged(app), "ports");
    let terminals: HashSet<i64> = names(&cfg, "terminals")
        .iter()
        .filter_map(|variant| py::int(ports.get(format!("ttyd_{variant}"))?))
        .collect();
    services.retain(|service| {
        if service["kind"] == "terminal" {
            py::int(&service["port"]).is_some_and(|port| terminals.contains(&port))
        } else {
            let container = service["container_name"].as_str();
            container.is_some_and(|name| apps.contains(name))
        }
    });
    services
}

/// The sidebar pages of a person's Portal, each with only the services they may open; elsewhere the list as it is.
pub fn nav(app: &Arc<App>, mut pages: Vec<Value>) -> Vec<Value> {
    if !person_mode(app) {
        return pages;
    }
    let cfg = settings(app);
    let (keep, open) = (names(&cfg, "nav"), names(&cfg, "services"));
    pages.retain(|page| page["id"].as_str().is_some_and(|id| keep.contains(id)));
    for page in &mut pages {
        let listed = page["services"].as_array().into_iter().flatten();
        let listed: Vec<Value> = listed
            .filter(|service| service.as_str().is_some_and(|name| open.contains(name)))
            .cloned()
            .collect();
        page["cockpit"] = "".into();
        page["services"] = listed.into();
    }
    pages
}

/// The default pins without a service the person may not open; elsewhere the list as it is.
pub fn pins(app: &Arc<App>, mut keys: Vec<String>) -> Vec<String> {
    if person_mode(app) {
        let open = names(&settings(app), "services");
        keys.retain(|key| open.contains(key));
    }
    keys
}

/// Local port to service, for services without a login of their own that the sign-in gate guards (the IDE).
pub fn doors(app: &Arc<App>) -> HashMap<u16, Forward> {
    let ide = toml_section(app, "ide");
    let port = Some(env_str(app, "MIOS_PORTS_CODE_SERVER", ""))
        .filter(|port| !port.is_empty())
        .unwrap_or_else(|| py::str_or_empty(&toml_section(app, "ports")["code_server"]));
    let dir = py::str_or_empty(&ide["web_dir"]);
    match port.parse() {
        Ok(port) if ide["enabled"] == true && dir.starts_with('/') => {
            let service = Forward {
                path: PathBuf::from(dir).join("code-server.sock"),
                what: "the IDE".into(),
            };
            HashMap::from([(port, service)])
        }
        _ => HashMap::new(),
    }
}

/// Python's PersonGate, the outermost layer of a person's Portal: refuses TCP (`auth::Scope::server` is set, or the
/// request has no `Scope`), answers /portal/session and signs every other request in as this process's own account by
/// setting `tailnet`, `signed_in` and `username` in its `Scope`.
pub fn person_gate(inner: Router) -> Router {
    let Some(name) = own_name() else {
        crate::error!(
            "a person's Portal needs a login for its own account; every request is refused"
        );
        return Router::new().fallback(|| async { StatusCode::FORBIDDEN });
    };
    inner.layer(middleware::from_fn(move |request: Request, next: Next| {
        admit(name.clone(), request, next)
    }))
}

async fn admit(name: String, mut request: Request, next: Next) -> Response {
    let http = !is_websocket(request.headers());
    let own_page = http && request.uri().path() == "/portal/session";
    match request.extensions_mut().get_mut::<auth::Scope>() {
        Some(scope) if scope.server.is_none() => {
            scope.tailnet = true;
            scope.signed_in = true;
            scope.username = Some(name.clone());
        }
        _ => return StatusCode::FORBIDDEN.into_response(),
    }
    if own_page {
        let headers = [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ];
        let body = py::dumps(&json!({"signed_in": true, "user": name, "admin": false}));
        return (headers, body).into_response();
    }
    next.run(request).await
}

/// Who may connect to a person's Portal: this account and the owner's Portal process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerGuard {
    pub allowed_uids: HashSet<u32>,
}

/// Built once at start; the server asks `admits` for each accepted connection and closes a refused one unread.
pub fn guard_protocol(app: &Arc<App>) -> PeerGuard {
    let front = uid_of(&py::str_or_empty(&settings(app)["front_user"]));
    PeerGuard {
        allowed_uids: front.into_iter().chain([own_uid()]).collect(),
    }
}

impl PeerGuard {
    /// By SO_PEERCRED; a peer whose uid cannot be read is refused.
    pub fn admits(&self, connection: &UnixStream) -> bool {
        connection
            .peer_cred()
            .is_ok_and(|peer| self.allowed_uids.contains(&peer.uid()))
    }
}

/// The page of a signed-in person without a Portal of their own here: the services they were given.
pub fn person_home(app: &Arc<App>, session: &Value, host_header: &str, status: u16) -> Response {
    let suffixes = portal_home::mesh_suffixes(app, host_header);
    let suffix = suffixes.iter().find(|suffix| !suffix.starts_with('='));
    let suffix = suffix.map(String::as_str).unwrap_or_default();
    auth::page(&home_html(app, session, suffix), status)
}

/// Each service at `<name>.<suffix>`, as [desktop.portal.person_home] words it.
fn home_html(app: &App, session: &Value, suffix: &str) -> String {
    let cfg = &toml_section(app, "desktop")["portal"]["person_home"];
    let user = py::str_or_empty(&session["username"]);
    let text = |key: &str| escape(&py::str_or_empty(&cfg[key]).replace("{user}", &user));
    let or = |value: &Value, default: &str| {
        Some(py::str_or_empty(value))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    let skip = names(cfg, "skip");
    let mut rows = String::new();
    let given = session["meta"]["services"].as_array();
    for name in given.into_iter().flatten().map(py::str) {
        if skip.contains(&name) {
            continue;
        }
        let way = &cfg["services"][&name];
        let label = escape(&or(&way["label"], &name));
        let https = or(&way["scheme"], "https") == "https";
        rows += &if suffix.is_empty() {
            format!("<li>{label}: <code>{}</code></li>", escape(&name))
        } else {
            let address = escape(&format!("{name}.{suffix}"));
            if https {
                format!(r#"<li><a href="https://{address}/">{label}</a></li>"#)
            } else {
                format!("<li>{label}: <code>{address}</code></li>")
            }
        };
    }
    let body = if rows.is_empty() {
        format!("<p>{}</p>", text("none"))
    } else {
        format!("<p>{}</p><ul>{rows}</ul>", text("intro"))
    };
    format!(
        r#"<h1>{}</h1>{body}<p>{}</p><p><a href="/portal/logout">{}</a></p>"#,
        text("title"),
        text("note"),
        text("sign_out")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::ws::{Message, WebSocketUpgrade},
        routing::{any, get},
    };
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
    use tower::ServiceExt;

    const TOML: &str = r#"
        [ports]
        ttyd_bash = 8310
        ttyd_powershell = 8320
        code_server = 8900
        [ide]
        enabled = true
        web_dir = "/run/mios-ide"
        [desktop.portal.person]
        enable = true
        socket = "/run/p/{user}.sock"
        terminal_socket = "/run/t/{user}/{variant}.sock"
        terminals = ["bash"]
        apps = ["mios-forge"]
        nav = ["home"]
        services = ["forge_http"]
        front_user = "daemon"
        [desktop.portal.person_home]
        title = "<MiOS> for {user}"
        intro = "Your services:"
        none = "None yet."
        note = "Try again."
        sign_out = "Sign out"
        skip = ["portal"]
        services.forge = { label = "Forge", scheme = "https" }
        services.rdp = { label = "Desktop", scheme = "rdp" }
    "#;
    const PERSON: &[(&str, &str)] = &[("MIOS_PORTAL_PERSON", "1")];

    #[track_caller]
    fn same<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(label: &str, got: A, want: B) {
        assert!(got == want, "{label}: {got:?}, not {want:?}");
    }

    fn rows(table: &Value) -> impl Iterator<Item = (&String, &Value)> {
        table.as_object().unwrap().iter()
    }

    #[test]
    fn a_person_gets_only_what_is_theirs() {
        let dir = tempfile::tempdir().unwrap();
        let (name, uid) = (own_name().unwrap(), own_uid());
        let at = dir.path().join(format!("{name}.sock"));
        std::fs::write(&at, "").unwrap();
        let cfg = json!({"enable": true, "socket": dir.path().join("{user}.sock").to_str()});
        let find = |row: &Value, cfg: &Value| {
            socket_for(
                &json!({"username": row[0], "uid": row[1], "is_admin": row[2], "meta": {"services": [row[3]]}}),
                cfg,
            )
        };
        let theirs = json!([name, uid, false, "portal"]);
        same("their socket", find(&theirs, &cfg), Some(at.clone()));
        for (label, who) in rows(&json!({
            "an administrator": [name, uid, true, "portal"],
            "portal not given": [name, uid, false, "forge"],
            "another number here": [name, uid + 7, false, "portal"],
            "no login here": ["nobody-here-x", 2000, false, "portal"],
            "no login name": ["../etc", uid, false, "portal"],
        })) {
            same(label, find(who, &cfg), None);
        }
        same("switched off", find(&theirs, &json!({})), None);
        let climbs = json!({"socket": "/a/../{user}"});
        same("a path that climbs", find(&theirs, &climbs), None);
        std::fs::remove_file(at).unwrap();
        same("not running", find(&theirs, &cfg), None);

        let (person, owner) = (App::for_test(TOML, PERSON), App::for_test(TOML, &[]));
        let unset = App::for_test("", PERSON);
        same("nothing set", forward_for(&unset, &theirs), None);
        let services = json!([
            {"port": 8310, "kind": "terminal", "container_name": ""},
            {"port": 8320, "kind": "terminal", "container_name": ""},
            {"port": 8900, "kind": "", "container_name": ""},
            {"port": 8300, "kind": "", "container_name": "mios-forge"},
        ]);
        let services = services.as_array().unwrap();
        let shown = [services[0].clone(), services[3].clone()];
        same("their services", visible(&person, services.clone()), shown);
        same("the owner's", &visible(&owner, services.clone()), services);
        let pages = vec![
            json!({"id": "home", "cockpit": "/x", "services": ["cockpit", "forge_http"]}),
            json!({"id": "storage", "cockpit": "/y"}),
        ];
        let shown = [json!({"id": "home", "cockpit": "", "services": ["forge_http"]})];
        same("their pages", nav(&person, pages.clone()), shown);
        same("the owner's pages", nav(&owner, pages.clone()), pages);
        let keys = ["code_server", "forge_http"].map(String::from).to_vec();
        same("their pins", pins(&person, keys.clone()), ["forge_http"]);
        same("the owner's pins", pins(&owner, keys.clone()), keys);
        let own = format!("/run/t/{name}/bash.sock");
        same("their terminal", terminal_socket(&person, "bash"), own);
        same("the owner's terminal", terminal_socket(&owner, "bash"), "");
        let none = terminal_socket(&unset, "bash");
        same("a terminal without its setting", none, "/nonexistent");

        let door = |toml: &str, env: &[(&str, &str)]| doors(&App::for_test(toml, env));
        let ide = Forward {
            path: "/run/mios-ide/code-server.sock".into(),
            what: "the IDE".into(),
        };
        same("the IDE", door(TOML, &[]), [(8900, ide.clone())].into());
        let moved = door(TOML, &[("MIOS_PORTS_CODE_SERVER", "18900")]);
        same("a moved IDE", moved, [(18900, ide)].into());
        let off = TOML.replace("enabled = true", "enabled = false");
        same("no IDE", door(&off, &[]), HashMap::new());

        let mut asked = HeaderMap::new();
        for line in [
            b"host: p.t".as_slice(),
            b"cookie: theme=d\xe9rk; __Host-mios_portal=S; mios_portal=S2; b=2",
            b"cookie: mios_portal=S",
            b"authorization: B S3",
            b"x-forwarded-for: 6.6",
            b"connection: keep-alive",
            b"te: x",
            b"accept: a",
        ] {
            let end = line.iter().position(|b| *b == b':').unwrap();
            let name = HeaderName::from_bytes(&line[..end]).unwrap();
            asked.append(name, HeaderValue::from_bytes(&line[end + 2..]).unwrap());
        }
        for (scheme, proto) in [("wss", "https"), ("https", "https"), ("ws", "http")] {
            let sent = forward_headers(&asked, scheme);
            let sent = sent
                .iter()
                .map(|(name, value)| format!("{name}: {}", latin1(value)));
            let mut sent: Vec<_> = sent.collect();
            sent.sort();
            let proto = format!("x-forwarded-proto: {proto}");
            let want = [
                "accept: a",
                "cookie: theme=d\u{e9}rk; b=2",
                "x-forwarded-host: p.t",
                &proto,
            ];
            same("headers without the login", sent, want);
        }

        let session =
            json!({"username": "o'x", "meta": {"services": ["portal", "forge", "rdp", "a&b"]}});
        let end = r#"<p>Try again.</p><p><a href="/portal/logout">Sign out</a></p>"#;
        let page = home_html(&owner, &session, "t.ts.net");
        let want = format!(
            "<h1>&lt;MiOS&gt; for o&#x27;x</h1><p>Your services:</p><ul>\
             <li><a href=\"https://forge.t.ts.net/\">Forge</a></li>\
             <li>Desktop: <code>rdp.t.ts.net</code></li>\
             <li><a href=\"https://a&amp;b.t.ts.net/\">a&amp;b</a></li></ul>{end}"
        );
        same("the list page", page, want);
        let page = home_html(&owner, &session, "");
        let named = page.contains("<li>Forge: <code>forge</code></li>");
        assert!(named, "the list page without a suffix: {page}");
        let page = home_html(&owner, &json!({"username": "x"}), "t.ts.net");
        let want = format!("<h1>&lt;MiOS&gt; for x</h1><p>None yet.</p>{end}");
        same("the list page of nothing", page, want);

        shipped_settings_and_units_keep_a_person_apart();
    }

    fn shipped_settings_and_units_keep_a_person_apart() {
        let read = |path: &str| {
            let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
            std::fs::read_to_string(format!("{root}/{path}")).unwrap()
        };
        let mut table: toml::Table = read("usr/share/mios/mios.toml").parse().unwrap();
        table.retain(|name, _| ["accounts", "desktop", "portal", "ports"].contains(&name));
        let app = App::for_test(&table.to_string(), PERSON);
        let (vendor, cfg) = (app.test_toml().unwrap(), settings(&app));
        same("shipped: on", &cfg["enable"], true);
        let (ports, home) = (&vendor["ports"], &vendor["portal"]["home"]);
        let services = json!([
            {"port": ports["ttyd_bash"], "kind": "terminal", "container_name": ""},
            {"port": ports["ttyd_powershell"], "kind": "terminal", "container_name": ""},
            {"port": ports["code_server"], "kind": "", "container_name": ""},
            {"port": ports["cockpit"], "kind": "", "container_name": ""},
            {"port": ports["open_webui"], "kind": "", "container_name": "mios-open-webui"},
            {"port": 8220, "kind": "", "container_name": "mios-guacamole"},
        ]);
        let services = services.as_array().unwrap();
        let shown = [services[0].clone(), services[4].clone()];
        same("shipped: services", visible(&app, services.clone()), shown);
        let admin = names(&vendor["accounts"]["people"], "admin_services");
        assert!(!admin.is_empty(), "shipped: admin_services");
        for app in names(&cfg, "apps") {
            let service = app.trim_start_matches("mios-").replace('_', "-");
            assert!(!admin.contains(&service), "shipped: admin app {app}");
        }
        let pages = home["nav"].as_array().unwrap().clone();
        let id = |page: &Value| py::str(&page["id"]);
        let (keep, open) = (names(&cfg, "nav"), names(&cfg, "services"));
        let theirs = pages.iter().map(id).filter(|id| keep.contains(id));
        let theirs: Vec<_> = theirs.collect();
        same("shipped: nav names pages", theirs.len(), keep.len());
        for key in open {
            assert!(!ports[&key].is_null(), "shipped: {key} is no port");
        }
        let shown = nav(&app, pages);
        let got: Vec<_> = shown.iter().map(id).collect();
        same("shipped: pages", &got, &theirs);
        for owners in ["overview", "services", "storage", "accounts", "updates"] {
            assert!(!theirs.contains(&owners.into()), "shipped: page {owners}");
        }
        for page in &shown {
            same("shipped: a Cockpit link", &page["cockpit"], "");
            for owners in [
                "code_server",
                "cockpit",
                "guacamole_web",
                "hermes_dashboard",
            ] {
                let listed = names(page, "services").contains(owners);
                assert!(!listed, "shipped: {owners} on {page}");
            }
        }
        let default: Vec<_> = home["pins"]
            .as_array()
            .unwrap()
            .iter()
            .map(py::str)
            .collect();
        let kept = pins(&app, default.clone());
        for (key, stays) in [("code_server", false), ("forge_http", true)] {
            let found = (default.contains(&key.into()), kept.contains(&key.into()));
            same(key, found, (true, stays));
        }

        let path = |key: &str| py::str(&cfg[key]).replace("{user}", "%i");
        let terminal = path("terminal_socket").replace("/run/", "");
        for (unit, wanted) in rows(&json!({
            "mios-agent-pipe.service": {"User": [cfg["front_user"]]},
            "mios-portal-person@.socket": {"ListenStream": [path("socket")], "SocketUser": ["%i"],
                "SocketGroup": [cfg["front_user"]], "SocketMode": ["0660"]},
            "mios-portal-person@.service": {"User": ["%i"], "Environment": ["MIOS_PORTAL_PERSON=1"],
                "EnvironmentFile": ["-/etc/mios/install.env"], // never the owner's agent-pipe.env
                "ImportCredential": [], "OpenFile": [], "SupplementaryGroups": []},
            "mios-ttyd-person@.service": {"User": ["%i"], "Environment": ["MIOS_TTYD_PERSON=1"],
                "RuntimeDirectory": [terminal.rsplit_once('/').unwrap().0]},
        })) {
            let unit_text = read(&format!("usr/lib/systemd/system/{unit}"));
            for (key, values) in rows(wanted) {
                let lines = unit_text.lines().filter_map(|line| line.split_once('='));
                let found: Vec<_> = lines
                    .filter(|(have, _)| have == key)
                    .map(|set| set.1)
                    .collect();
                same(&format!("{unit} {key}"), json!(found), values.clone());
            }
        }
    }

    async fn text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20);
        String::from_utf8(bytes.await.unwrap().to_vec()).unwrap()
    }

    /// The service on a unix socket, and a Portal on TCP that forwards everything to it.
    async fn portal(dir: &std::path::Path) -> (String, tokio::task::JoinHandle<()>) {
        let echo = any(|request: Request| async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1 << 24).await.unwrap();
            let (method, uri, headers) = (parts.method, parts.uri, parts.headers);
            let seen = format!("{method} {uri} {} {headers:?}", body.len());
            let answer = [("x-theirs", "1"), ("te", "x")];
            (StatusCode::IM_A_TEAPOT, answer, seen)
        });
        let ws = any(|upgrade: WebSocketUpgrade, headers: HeaderMap| async move {
            let origin = headers.contains_key("origin");
            let upgrade = upgrade.protocols(["tty"]);
            upgrade.on_upgrade(move |mut ws| async move {
                let _ = ws.send(format!("origin={origin}").into()).await;
                while let Some(Ok(Message::Text(got))) = ws.recv().await {
                    let _ = ws.send(format!("ide:{got}").into()).await;
                }
            })
        });
        let service = Router::new().route("/echo", echo).route("/ws", ws);
        let path = dir.join("s.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let forward = Forward {
            path,
            what: "the IDE".into(),
        };
        let front = Router::new().fallback(move |mut request: Request| {
            if request.uri().path() == "/decoded" {
                let scope = auth::Scope {
                    sent_uri: Some(Uri::from_static("/echo?a%2Fb")),
                    ..Default::default()
                };
                request.extensions_mut().insert(scope);
            }
            forward.call(request)
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, front).await });
        (at, serving)
    }

    #[tokio::test]
    async fn a_persons_portal_is_reached_through_its_gates() {
        let who = get(|request: Request| async move {
            let scope = request.extensions().get::<auth::Scope>().unwrap();
            format!("{:?} {} {}", scope.username, scope.tailnet, scope.signed_in)
        });
        let gate = person_gate(Router::new().route("/who", who));
        let ask = |path: &str, scope: Option<auth::Scope>| {
            let mut request = Request::get(path).body(Body::empty()).unwrap();
            scope.map(|scope| request.extensions_mut().insert(scope));
            gate.clone().oneshot(request)
        };
        let unix = || Some(auth::Scope::default());
        let name = own_name().unwrap();
        let who = text(ask("/who", unix()).await.unwrap()).await;
        same("signed in", who, format!("Some({name:?}) true true"));
        let session = ask("/portal/session", unix()).await.unwrap();
        same(
            "their session",
            &session.headers()["cache-control"],
            "no-store",
        );
        let want = format!(r#"{{"signed_in": true, "user": "{name}", "admin": false}}"#);
        same("their session", text(session).await, want);
        let tcp = Some(auth::Scope {
            server: "127.0.0.1:8700".parse().ok(),
            ..auth::Scope::default()
        });
        for (label, scope) in [("over TCP", tcp), ("without a scope", None)] {
            let refused = ask("/portal/session", scope).await.unwrap();
            same(label, refused.status(), StatusCode::FORBIDDEN);
        }

        let guard = guard_protocol(&App::for_test(TOML, PERSON));
        let accounts = [own_uid(), uid_of("daemon").unwrap()].into();
        same("the person and front_user", &guard.allowed_uids, &accounts);
        let (near, _far) = UnixStream::pair().unwrap();
        same("their own process", guard.admits(&near), true);
        let others = PeerGuard {
            allowed_uids: [own_uid() + 1].into(),
        };
        same("another account", others.admits(&near), false);

        let dir = tempfile::tempdir().unwrap();
        let (at, serving) = portal(dir.path()).await;
        let open = |path: &str| {
            let mut request = format!("ws://{at}{path}").into_client_request().unwrap();
            for (name, value) in [("origin", "https://a.b"), ("sec-websocket-protocol", "tty")] {
                let value = HeaderValue::from_static(value);
                request.headers_mut().insert(name, value);
            }
            tokio_tungstenite::connect_async(request)
        };
        let (mut ws, reply) = open("/ws").await.unwrap();
        same("a websocket", reply.status(), 101);
        let protocol = &reply.headers()["sec-websocket-protocol"];
        same("a websocket's protocol", protocol, "tty");
        ws.send("hello".into()).await.unwrap();
        for expected in ["origin=false", "ide:hello"] {
            let got = ws.next().await.unwrap().unwrap();
            same("a websocket's text", got.to_text().unwrap(), expected);
        }
        // Anything but text ends the service's side; the browser then sees its connection end.
        let binary = tungstenite::Message::Binary(vec![1].into());
        ws.send(binary).await.unwrap();
        let end = timeout(Duration::from_secs(10), ws.next()).await.unwrap();
        let more = matches!(end, Some(Ok(tungstenite::Message::Text(_))));
        assert!(!more, "a websocket's end: {end:?}");
        match open("/none").await {
            Err(tungstenite::Error::Http(reply)) => same("no websocket", reply.status(), 403),
            other => panic!("no websocket: {other:?}"),
        }

        let mut upload = crate::http::Request::new("PUT", format!("http://{at}/echo?a=%20b&c"));
        upload = upload.header("cookie", "mios_portal=SECRET");
        upload.body = vec![7; 3 << 20].into();
        let reply = upload.send().await.unwrap();
        let got = (reply.status, reply.header("x-theirs"), reply.header("te"));
        same("an upload", got, (418, Some("1"), None));
        let seen = reply.text().await.unwrap();
        assert!(
            seen.starts_with("PUT /echo?a=%20b&c 3145728 "),
            "an upload: {seen}"
        );
        assert!(
            seen.contains(r#""host": "person-portal""#),
            "an upload: {seen}"
        );
        assert!(!seen.contains("SECRET"), "an upload: {seen}");
        let decoded = crate::http::get(format!("http://{at}/decoded"));
        let seen = decoded.send().await.unwrap().text().await.unwrap();
        assert!(
            seen.starts_with("GET /echo?a%2Fb 0 "),
            "the sent address: {seen}"
        );

        serving.abort();
        std::fs::remove_file(dir.path().join("s.sock")).unwrap();
        let away = " is starting or not available; try again in a moment";
        for (accept, want) in [
            (
                "text/html,*/*",
                format!("<title>MiOS</title><p>The IDE{away}.</p>"),
            ),
            ("*/*", format!(r#"{{"error": "the IDE{away}"}}"#)),
        ] {
            let request = crate::http::get(format!("http://{at}/")).header("accept", accept);
            let reply = request.send().await.unwrap();
            let got = (reply.status, reply.header("retry-after"));
            same("away", got, (503, Some("2")));
            let page = reply.text().await.unwrap();
            assert!(page.ends_with(&want), "away: {page}");
        }
    }
}
