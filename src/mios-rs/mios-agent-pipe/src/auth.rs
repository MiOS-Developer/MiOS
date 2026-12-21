// AI-hint: The Portal's sign-in and the request gates: the tailnet gate around the whole server, logins and tokens in PostgreSQL, the authorization flow for programs, and the credential and usage layers.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, src/mios-rs/mios-agent-pipe/src/access/authn.rs, src/mios-rs/mios-agent-pipe/src/devices.rs, src/mios-rs/mios-agent-pipe/src/shared_login.rs
use crate::app::{App, Part};
use axum::{
    extract::{Request, State},
    http::request::Parts,
    middleware::Next,
    response::Response,
    Router,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::Instant,
};
use tokio::sync::watch;

/// The owner's login on every machine.
pub const OWNER_UID: u32 = 1000;
/// Wrong passwords from one address, and for how long they count.
pub const MAX_ATTEMPTS: usize = 5;
pub const ATTEMPTS_S: u64 = 900;
/// The longest one sign-in check waits for its answer.
pub const ANSWER_S: u64 = 2;
/// `_LOOPBACK`: the host names of a page on the person's own device.
pub const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];
pub const NO_ANSWER: &str =
    "<p>MiOS cannot check your sign-in: its database does not answer. Try again in a minute.</p>";

/// What a browser may load through the tailnet before it is signed in.
pub const SIGN_IN_PATHS: [&str; 19] = [
    "/login",
    "/portal/login",
    "/portal/logout",
    "/portal/device",
    "/portal/devices",
    "/sw.js",
    "/portal/manifest.webmanifest",
    "/portal/icon.svg",
    "/portal/icon-192.png",
    "/portal/icon-512.png",
    "/portal/icon-maskable.svg",
    "/portal/icon-monochrome.svg",
    "/portal/offline",
    "/portal/glass.css",
    "/portal/osk.js",
    "/.well-known/oauth-authorization-server",
    "/portal/register",
    "/portal/authorize",
    "/portal/token",
];

/// What the server knows about a request that no header can say: Python's ASGI scope and its `mios_*` keys.
/// The accept loop puts one in every request's extensions; the gates fill in the rest. Read it with `scope`.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// "http", "https", "ws" or "wss", as the forwarding proxy says.
    pub scheme: String,
    /// The accepted socket's own address; None on a unix socket.
    pub server: Option<SocketAddr>,
    /// `mios_peer`: the other end of the accepted socket.
    pub peer: Option<SocketAddr>,
    /// The caller's address, which X-Forwarded-For may have named; "" when unknown.
    pub client: String,
    pub is_unix_socket: bool,
    /// (pid, uid, gid) of the program on the unix socket.
    pub peercred: Option<(i32, u32, u32)>,
    /// `mios_tailnet`: past the gate for other machines, so a login is always required.
    pub tailnet: bool,
    /// `mios_signed_in`: the gate has signed this request in, as `username`.
    pub signed_in: bool,
    /// `mios_portal_username`
    pub username: Option<String>,
    /// `mios_offer`: HTML the login page adds.
    pub offer: String,
    /// `mios_people`: the login page asks for a name.
    pub people: bool,
    /// `request.state.mios_principal`: an object, or the text of a unix-socket caller.
    pub principal: Option<Value>,
    /// Sending true makes the connection's reads and writes fail; it ends an open websocket whose login ended.
    /// The connection holds the receiver, so `closed()` resolves when the connection is gone.
    pub cut: Option<Arc<watch::Sender<bool>>>,
}

/// The request's `Scope`. A request without one counts as another machine's, so it must sign in.
pub fn scope(conn: &Parts) -> &Scope {
    static UNKNOWN: LazyLock<Scope> = LazyLock::new(|| Scope {
        scheme: "http".into(),
        tailnet: true,
        ..Scope::default()
    });
    conn.extensions.get().unwrap_or(&UNKNOWN)
}

/// Password attempts by address, and the passwords everybody knows.
#[derive(Default)]
pub struct SignIn {
    attempts: Mutex<HashMap<String, Vec<Instant>>>,
    published_passwords: OnceLock<HashSet<String>>,
}

impl Part for SignIn {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// Gives every whole chat completion a `usage` object. For `axum::middleware::from_fn_with_state`.
pub fn usage_completeness_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move { todo!("port") })
}

/// Asks for a credential on /v1/ and /a2a when [security].api_require_auth is on.
pub fn inbound_auth_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move { todo!("port") })
}

/// Admits only known uids on the unix socket. It runs before `inbound_auth_mw`.
pub fn peercred_auth_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move { todo!("port") })
}

/// Python's TailnetSignIn, the outermost layer of the owner's server: a request from another machine needs a Portal
/// session, a caller key or an allowed tailnet identity, and ends within 5 seconds of losing it. It reads the port,
/// the tailnet's networks and the doors of other services from `app`.
pub fn tailnet_sign_in(app: &Arc<App>, inner: Router) -> Router {
    todo!("port")
}

/// `LocalCallers`, the layer between `tailnet_sign_in` and the routes: only an account of this machine that may use the
/// MiOS tools gets through, and an MCP session stays with its account. Requests `tailnet_sign_in` admitted, /portal/session
/// and `dock_pins::PATH` pass unchecked. Decisions and refusals are `mios_callers::admit` and `refusal`.
pub fn local_callers(app: &Arc<App>, inner: Router) -> Router {
    todo!("port")
}

/// `LocalCallers.caller`: the user number and control group behind a request's socket, None when the kernel names nobody,
/// and whether that account may use the MiOS tools, None when PostgreSQL gives no answer.
pub fn local_caller<'a>(
    app: &'a Arc<App>,
    conn: &'a Parts,
) -> BoxFuture<'a, (Option<(u32, u64)>, Option<bool>)> {
    Box::pin(async move { todo!("port") })
}

/// The rows PostgreSQL answers (empty for a statement without any), or None without an answer. `params` is an object
/// that fills the `%(name)s` places. Asks the shared login database once the machines have one.
pub fn db<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: Option<&'a Value>,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    Box::pin(async move { todo!("port") })
}

/// Python's `_url(text).hostname`: lower case, without the brackets of an IPv6 address; None for a bad address.
pub fn url_hostname(text: &str) -> Option<String> {
    todo!("port")
}

/// Whether the request was not sent by another site's page.
pub fn own_page(conn: &Parts) -> bool {
    todo!("port")
}

/// The name of a cookie only the Portal itself can have set.
pub fn own_cookie(conn: &Parts, name: &str) -> String {
    match scope(conn).scheme.as_str() {
        "https" | "wss" => format!("__Host-{name}"),
        _ => name.into(),
    }
}

/// A plain page around this HTML, never cached.
pub fn page(html: &str, status: u16) -> Response {
    todo!("port")
}

/// SHA-256 in hexadecimal.
pub fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// The Portal's keyed signature of `text` for `host`.
pub fn signature(app: &Arc<App>, text: &str, host: &str) -> String {
    todo!("port")
}

/// A random text that only the device with these addresses can use.
pub fn random_text(addresses: &[String]) -> String {
    todo!("port")
}

/// Whether the device behind a request may use this text.
pub fn for_this_device<'a>(
    app: &'a Arc<App>,
    conn: &'a Parts,
    text: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// The Portal tokens a request carries: its cookies, then the bearer.
pub fn tokens(conn: &Parts) -> Vec<String> {
    todo!("port")
}

/// The login behind a request (`id`, `username`, `uid`, `is_admin`, `meta`, `expires`...), an empty object for nobody,
/// None when PostgreSQL gives no answer in time.
pub fn signed_in<'a>(app: &'a Arc<App>, conn: &'a Parts) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Counts an attempt from this address; true when it has used up its attempts.
pub fn too_many_attempts(app: &Arc<App>, address: &str) -> bool {
    todo!("port")
}

/// An administrator's own password on this machine's own address: the user name, "" for a refusal, None when
/// PostgreSQL gives no answer.
pub fn local_admin_login<'a>(
    app: &'a Arc<App>,
    user: &'a str,
    password: &'a str,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move { todo!("port") })
}

/// What a person reads about the device at this address, and all its addresses. It opens nothing.
pub fn device<'a>(app: &'a Arc<App>, address: &'a str) -> BoxFuture<'a, (String, Vec<String>)> {
    Box::pin(async move { todo!("port") })
}

/// The token of a new login on the device `place`, for `ttl` seconds, or None when PostgreSQL did not save it.
pub fn log_in<'a>(
    app: &'a Arc<App>,
    user: &'a str,
    password_hash: &'a str,
    place: &'a str,
    addresses: &'a [String],
    ttl: i64,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move { todo!("port") })
}

/// Sends a browser that just signed in to the page it came for, with its login cookie.
pub fn welcome(conn: &Parts, token: &str, ttl: i64) -> Response {
    todo!("port")
}

/// Python's `signin_router`: /portal/session, /portal/administrator and the authorization flow for programs.
pub fn router() -> Router<Arc<App>> {
    todo!("port")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::middleware::from_fn_with_state;

    #[test]
    fn the_gates_fit_as_layers() {
        let app = App::for_test("", &[]);
        let _: Router = Router::new()
            .layer(from_fn_with_state(app.clone(), usage_completeness_mw))
            .layer(from_fn_with_state(app.clone(), inbound_auth_mw))
            .layer(from_fn_with_state(app, peercred_auth_mw));
    }

    #[test]
    fn a_request_the_server_did_not_mark_must_sign_in() {
        let (parts, ()) = axum::http::Request::new(()).into_parts();
        assert!(scope(&parts).tailnet && !scope(&parts).signed_in);
    }
}
