// AI-hint: The Portal's sign-in and the request gates: the tailnet gate around the whole server, logins and tokens in PostgreSQL, the authorization flow for programs, and the credential and usage layers.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/auth.py, src/mios-rs/mios-agent-pipe/src/access/authn.rs, src/mios-rs/mios-agent-pipe/src/devices.rs, src/mios-rs/mios-agent-pipe/src/shared_login.rs
use crate::{
    access::authn::{self, ip_address},
    app::{App, Part},
    approvals::{self, Need},
    context::tokenize,
    dispatch::Without,
    kernel::config::{self, toml_section, Config},
    memory::pg,
    native_sharing::of_tailnet,
    py,
    routing::{
        jsonsalvage::loads_lenient,
        portal::{self, Portal, PORTAL_COOKIE},
        portal_person,
    },
    server::{run::is_websocket, settings::Settings},
    shared_login,
};
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{
        header::{self, HeaderMap, HeaderName, HeaderValue},
        request::Parts,
        Method,
    },
    middleware::Next,
    response::Response,
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::future::BoxFuture;
use hmac::{Hmac, Mac};
use mios_runtime::shared::mios_callers::{self, Caller};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::watch;

mod crypt;
mod gate;
mod oauth;
#[cfg(test)]
mod tests;
mod web;

use crypt::crypt_accepts;
pub use gate::{local_caller, local_callers, tailnet_sign_in};
pub use oauth::router;
pub(crate) use web::unquote;
use web::*;
pub(crate) use web::{
    cookie, escape, fields, forget_cookie, form, header_text, json_answer, query, quote, redirect,
    requested_host, respond, same, set_cookie, whole, Url, NO_STORE,
};
pub use web::{own_page, page, url_hostname};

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
pub const SIGN_IN_PATHS: [&str; 20] = [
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
    "/portal/second-step",
    "/.well-known/oauth-authorization-server",
    "/portal/register",
    "/portal/authorize",
    "/portal/token",
];

/// Passwords that no image has any more and everybody knows.
const RETIRED_PASSWORDS: [&str; 1] = ["mios"];
/// Who may use the unix socket: root, the service and the operator.
const ALLOWED_LOCAL_UIDS: [u32; 3] = [0, 815, 1000];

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
    /// The address as it came, where the request now has the decoded one: `raw_path`.
    pub sent_uri: Option<axum::http::Uri>,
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
    /// `mios_caller`: the account `local_callers` let through.
    pub caller: Option<u32>,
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

/// Changes the request's `Scope`.
fn mark(conn: &mut Parts, change: impl FnOnce(&mut Scope)) {
    let mut marked = scope(conn).clone();
    change(&mut marked);
    conn.extensions.insert(marked);
}

// ---- the credential and usage layers -------------------------------------------------------------------

/// Password attempts by address, the passwords everybody knows, and the turn to check a stored hash.
#[derive(Default)]
pub struct SignIn {
    attempts: Mutex<HashMap<String, Vec<Instant>>>,
    published_passwords: OnceLock<HashSet<String>>,
    /// One check at a time: a yescrypt check takes 16 MB and more, and anybody may ask for one.
    checking: Arc<tokio::sync::Mutex<()>>,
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
    Box::pin(async move {
        let asked = request.uri().path() == "/v1/chat/completions";
        let response = next.run(request).await;
        let kind = header_text(response.headers(), "content-type").unwrap_or_default();
        if !asked || !kind.contains("application/json") {
            return response;
        }
        let (mut head, body) = response.into_parts();
        let body = match axum::body::to_bytes(body, usize::MAX).await {
            Ok(body) => body,
            // The caller must see a broken answer, not a short one.
            Err(why) => {
                let broken = futures_util::stream::iter([Err::<Bytes, _>(why)]);
                return Response::from_parts(head, Body::from_stream(broken));
            }
        };
        let body = with_usage(&app, &body).map_or_else(|| body.into(), Body::from);
        head.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(head, body)
    })
}

/// The completion with what it lacks, None when it lacks nothing or is none.
fn with_usage(app: &Arc<App>, body: &[u8]) -> Option<String> {
    let mut data = loads_lenient(&String::from_utf8_lossy(body))?;
    if data["object"] != "chat.completion" {
        return None;
    }
    let before = data.clone();
    let usage = match &data["usage"] {
        usage if py::truthy(usage) => usage.clone(),
        _ => {
            let answer = &data["choices"][0]["message"]["content"];
            tokenize::usage_estimate(app, "", &py::str_or_empty(answer))
        }
    };
    data["usage"] = tokenize::normalize_usage(&usage);
    if data.get("mios_mode").is_none() {
        data["mios_mode"] = "single-agent".into();
    }
    (data != before).then(|| py::dumps(&data))
}

/// Asks for a credential on `auth_gated_prefixes` when [security].api_require_auth is on.
pub fn inbound_auth_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move {
        let (mut conn, body) = request.into_parts();
        let path = conn.uri.path();
        let decoded = decoded_path(&conn);
        let settings = app.part::<Settings>();
        let gated = |prefix: &&str| path.starts_with(*prefix) || decoded.starts_with(*prefix);
        if scope(&conn).principal.is_none()
            && settings.api_require_auth
            && !settings.auth_open_paths.contains(&path)
            && settings.auth_gated_prefixes.iter().any(gated)
        {
            let token = credential(&conn.headers);
            let Some(principal) = authn::check_inbound_principal(&app, &token) else {
                let error = json!({
                    "message": "unauthorized: a valid credential is required",
                    "type": "invalid_request_error",
                    "code": "unauthorized",
                });
                return json_answer(401, &json!({ "error": error }), &[]);
            };
            mark(&mut conn, |scope| scope.principal = Some(principal));
        }
        next.run(Request::from_parts(conn, body)).await
    })
}

/// Admits only known uids on the unix socket. It runs before `inbound_auth_mw`.
pub fn peercred_auth_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move {
        let (mut conn, body) = request.into_parts();
        if scope(&conn).is_unix_socket {
            let uid = scope(&conn).peercred.map(|(_pid, uid, _gid)| uid);
            // In a person's Portal the accept loop has asked `PeerGuard`.
            let admitted =
                |uid: &u32| ALLOWED_LOCAL_UIDS.contains(uid) || portal_person::person_mode(&app);
            let Some(uid) = uid.filter(admitted) else {
                let uid = uid.map_or_else(|| "unknown".into(), |uid| uid.to_string());
                let error = json!({
                    "message": format!("unauthorized caller: uid {uid} not permitted on unix domain socket"),
                    "type": "peercred_auth_error",
                    "code": 401,
                });
                return json_answer(401, &json!({ "error": error }), &[]);
            };
            let principal = format!("peercred:uid={uid}");
            mark(&mut conn, |scope| scope.principal = Some(principal.into()));
        }
        next.run(Request::from_parts(conn, body)).await
    })
}

// ---- who is signed in --------------------------------------------------------------------------
//
// A token is signed, and PostgreSQL must still have its login (portal_session) and its enabled user: a row without the
// signature, or a signature without the row, signs nobody in. Any program can write to this machine's own database. The
// shared one opens only with a machine's certificate, so there a token is just a random text for every machine.

/// The rows PostgreSQL answers (empty for a statement without any), or None without an answer. `params` is an object
/// that fills the `%(name)s` places. Asks the shared login database once the machines have one.
pub fn db<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: Option<&'a Value>,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    Box::pin(async move {
        #[cfg(test)]
        if let Some(rows) = app.part::<tests::Store>().answer(sql, params).await {
            return rows;
        }
        if shared_login::enabled(app) {
            return shared_login::ask(app, sql, params).await;
        }
        // Not pg::execute: after anyone's failed statement that pauses, which here would sign everybody out.
        let asked = async {
            let conn = pg::conn(app).await?;
            pg::query(&conn, sql, params.unwrap_or(&Value::Null)).await
        };
        match asked.await {
            Ok(rows) => Some(rows),
            Err(_) => {
                crate::warning!("sign-in: PostgreSQL gave no answer");
                None
            }
        }
    })
}

/// The name of a cookie only the Portal itself can have set.
pub fn own_cookie(conn: &Parts, name: &str) -> String {
    match scope(conn).scheme.as_str() {
        "https" | "wss" => format!("__Host-{name}"),
        _ => name.into(),
    }
}

/// SHA-256 in hexadecimal.
pub fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// The Portal's keyed signature of `text` for `host`.
pub fn signature(app: &Arc<App>, text: &str, host: &str) -> String {
    let portal = app.part::<Portal>();
    match Hmac::<Sha256>::new_from_slice(&portal.secret) {
        Ok(mut mac) => {
            mac.update(format!("{text}|{host}").as_bytes());
            format!("{:x}", mac.finalize().into_bytes())
        }
        Err(_) => String::new(), // no key is too long or too short, and "" matches nothing
    }
}

/// The login a token belongs to: one made for exactly this service (its address without https://), or the Portal's own
/// without it. An empty object when it does not count (any more), None when PostgreSQL gives no answer.
async fn session(app: &Arc<App>, token: &str, host: &str) -> Option<Value> {
    let nobody = Some(json!({}));
    let (text, signed) = token.split_once('.').unwrap_or((token, ""));
    let genuine = || match host {
        "" => portal::portal_token_ok(app, Some(token)),
        host => same(signed, &signature(app, text, host)),
    };
    if token.is_empty() || !token.is_ascii() || !(shared_login::enabled(app) || genuine()) {
        return nobody;
    }
    // The machine's own login names its user. A browser gives that cookie to every program on localhost, so it opens
    // nothing else.
    if host.is_empty() && login_text(app, token) == app.part::<Portal>().user {
        return nobody;
    }
    let id = json!({ "id": hash(token) });
    let rows = db(
        app,
        "SELECT l.id, l.username, l.password, t.expires, t.host, a.uid, a.is_admin, a.meta, a.password_hash\
         \x20FROM portal_session t JOIN portal_session l ON l.id = t.login JOIN account a ON a.name = l.username\
         \x20WHERE t.id = %(id)s AND a.kind = 'user' AND a.enabled AND a.password_hash IS NOT NULL",
        Some(&id),
    )
    .await?;
    let service = Some(host.split('.').next().unwrap_or_default()).filter(|name| !name.is_empty());
    let counts = |row: &Value| {
        row["host"] == host
            && row["expires"].as_f64().is_some_and(|end| end > py::now())
            && row["password"] == hash(row["password_hash"].as_str().unwrap_or_default())
            && may_use(row, service.unwrap_or("portal"))
    };
    rows.into_iter().next().filter(counts).or(nobody)
}

/// The text a login of the Portal was made with.
fn login_text(app: &Arc<App>, token: &str) -> String {
    if shared_login::enabled(app) {
        return token.into();
    }
    let body = token.split('.').next().unwrap_or_default();
    let bytes = URL_SAFE_NO_PAD
        .decode(body.trim_end_matches('='))
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    text.split('|').next().unwrap_or_default().into()
}

/// The owner, or someone PostgreSQL gives this [tailscale.services] name.
pub(crate) fn may_use(person: &Value, service: &str) -> bool {
    let services = person["meta"]["services"].as_array();
    person["uid"] == OWNER_UID || services.is_some_and(|names| names.iter().any(|n| n == service))
}

/// Whether this person may use the Portal itself: its settings, terminals and tools all have the owner's rights.
fn operates(session: &Value) -> bool {
    session["uid"] == OWNER_UID || py::truthy(&session["is_admin"])
}

/// A random text that only the device with these addresses can use.
pub fn random_text(addresses: &[String]) -> String {
    // A browser gives the Portal's cookie to every service under the same name, whatever its port.
    let codes = addresses
        .iter()
        .map(|address| format!("~{}", device_code(address)));
    random_token() + &codes.collect::<String>()
}

fn device_code(address: &str) -> String {
    hash(address)[..12].into()
}

/// `secrets.token_urlsafe(32)`
fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

/// Whether the device behind a request may use this text.
pub fn for_this_device<'a>(conn: &'a Parts, text: &'a str) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let mut codes = text.split('~').skip(1).peekable();
        if codes.peek().is_none() {
            return true; // Tailscale did not know the device
        }
        let scope = scope(conn);
        let caller = match (scope.peer, scope.server) {
            (Some(peer), Some(here)) => owner(peer, here).await,
            _ => None,
        };
        // Only root forwards for Tailscale: anyone else who connects here speaks for nobody, whatever they claim.
        caller.is_none_or(|(uid, _)| uid == 0)
            && codes.any(|code| code == device_code(&scope.client))
    })
}

/// The Portal tokens a request carries: its cookies, then the bearer.
pub fn tokens(conn: &Parts) -> Vec<String> {
    let mut names = vec![format!("__Host-{PORTAL_COOKIE}")];
    let own = own_cookie(conn, PORTAL_COOKIE);
    if own != names[0] {
        names.push(own);
    }
    names
        .iter()
        .filter_map(|name| cookie(conn, name))
        .chain([bearer(&conn.headers)])
        .filter(|token| !token.is_empty())
        .collect()
}

/// The login behind a request (`id`, `username`, `uid`, `is_admin`, `meta`, `expires`...), an empty object for nobody,
/// None when PostgreSQL gives no answer in time.
pub fn signed_in<'a>(app: &'a Arc<App>, conn: &'a Parts) -> BoxFuture<'a, Option<Value>> {
    let first = async move {
        for token in tokens(conn) {
            let session = session(app, &token, "").await?;
            if py::truthy(&session)
                && (!scope(conn).tailnet || for_this_device(conn, &login_text(app, &token)).await)
            {
                return Some(session);
            }
        }
        Some(json!({}))
    };
    Box::pin(async move {
        let limit = Duration::from_secs(ANSWER_S);
        tokio::time::timeout(limit, first).await.ok().flatten()
    })
}

/// End the login, and with it every token that was made under it, even while the user is disabled. False when
/// PostgreSQL gives no answer.
async fn log_out(app: &Arc<App>, conn: &Parts) -> bool {
    for token in tokens(conn) {
        let id = json!({ "id": hash(&token) });
        let sql = "DELETE FROM portal_session WHERE id = %(id)s";
        if db(app, sql, Some(&id)).await.is_none() {
            return false;
        }
    }
    true
}

// ---- passwords ---------------------------------------------------------------------------------

/// The passwords everybody can read in the image. Reads the shipped settings once.
fn is_published(app: &App, password: &str) -> bool {
    let part = app.part::<SignIn>();
    let published = part.published_passwords.get_or_init(|| {
        let tiers = config::TierDirs::of(app);
        let shipped = config::TierDirs {
            user: tiers.vendor.clone(),
            user_d: tiers.vendor_d.clone(),
            ..tiers
        };
        let shipped = config::merge_layers(shipped.own());
        let defaults = [
            &shipped["identity"]["default_password"],
            &shipped["portal"]["password"],
        ];
        let defaults = defaults.map(py::str_or_empty).into_iter();
        let retired = RETIRED_PASSWORDS.map(str::to_owned);
        defaults.chain(retired).collect()
    });
    published.contains(password)
}

/// Whether `[accounts].apply` names "portal": a list, but text that contains it and a table with that key count too.
/// None for a value that cannot name anything.
fn names_portal(apply: &Value) -> Option<bool> {
    match apply {
        Value::Array(names) => Some(names.iter().any(|name| name == "portal")),
        Value::String(names) => Some(names.contains("portal")),
        Value::Object(names) => Some(names.contains_key("portal")),
        other => (!py::truthy(other)).then_some(false),
    }
}

/// The operator's own password, or, once [accounts].apply names "portal", the one PostgreSQL has for the user. Any
/// program on the machine can write to a database that asks for no password, so that is the owner's decision. In the
/// shared database one machine's password would open every machine, so there it is always the person's own.
async fn password_ok(app: &Arc<App>, user: &str, password: &str, stored: &Value) -> bool {
    let (here, user, typed) = (app.clone(), user.to_owned(), password.to_owned());
    // None when the stored hash decides.
    let settled = move || {
        if typed.is_empty() || is_published(&here, &typed) {
            return Some(false);
        }
        if shared_login::enabled(&here) {
            return None;
        }
        match names_portal(&toml_section(&here, "accounts")["apply"]) {
            Some(true) => None,
            Some(false) => {
                let portal = here.part::<Portal>();
                Some(user == portal.user && same(&typed, &portal.password))
            }
            None => {
                crate::warning!(
                    "sign-in: [accounts].apply is not a list, so no password is accepted"
                );
                Some(false)
            }
        }
    };
    match blocking(settled).await {
        Some(None) => {}
        settled => return settled.flatten().unwrap_or(false),
    }
    let (password, stored) = (
        password.to_owned(),
        stored.as_str().unwrap_or_default().to_owned(),
    );
    let turn = app.part::<SignIn>().checking.clone().lock_owned().await;
    let check = move || {
        let _turn = turn; // the check goes on when its caller is gone, and so does its turn
        crypt_accepts(&password, &stored)
    };
    blocking(check).await.unwrap_or(false)
}

/// Counts an attempt from this address; true when it has used up its attempts.
pub fn too_many_attempts(app: &Arc<App>, address: &str) -> bool {
    let part = app.part::<SignIn>();
    let mut attempts = part.attempts.lock().unwrap_or_else(PoisonError::into_inner);
    attempts.retain(|_, tries| {
        tries.retain(|tried| tried.elapsed() < Duration::from_secs(ATTEMPTS_S));
        !tries.is_empty()
    });
    let tries = attempts.entry(address.to_owned()).or_default();
    let spent = tries.len() >= MAX_ATTEMPTS;
    if !spent {
        tries.push(Instant::now()); // before the password is checked: attempts at once count too
    }
    spent
}

pub(crate) fn forgive_attempts(app: &App, address: &str) {
    let part = app.part::<SignIn>();
    let mut attempts = part.attempts.lock().unwrap_or_else(PoisonError::into_inner);
    attempts.remove(address);
}

/// An administrator's own password on this machine's own address: the user name, "" for a refusal, None when
/// PostgreSQL gives no answer.
pub fn local_admin_login<'a>(
    app: &'a Arc<App>,
    user: &'a str,
    password: &'a str,
) -> BoxFuture<'a, Option<String>> {
    // Every program here connects from the same address.
    const PLACE: &str = "local-sign-in";
    Box::pin(async move {
        if !shared_login::enabled(app) || too_many_attempts(app, PLACE) {
            return Some(String::new());
        }
        let rows = db(
            app,
            "SELECT uid, is_admin, meta, password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled\
             \x20AND password_hash IS NOT NULL",
            Some(&json!({ "user": user })),
        )
        .await?;
        let person = rows
            .first()
            .filter(|row| operates(row) && may_use(row, "portal"));
        let Some(person) = person else {
            return Some(String::new());
        };
        if !password_ok(app, user, password, &person["password_hash"]).await {
            return Some(String::new());
        }
        forgive_attempts(app, PLACE);
        Some(user.to_owned())
    })
}

/// The address a caller's attempts are counted under.
pub(crate) async fn counted_address(conn: &Parts) -> String {
    let scope = scope(conn);
    let (peer, here, client) = (scope.peer, scope.server, scope.client.clone());
    let counted = blocking(move || match here {
        Some(here) => mios_callers::counted_as(peer, here, &client),
        None => "unknown".into(),
    });
    counted.await.unwrap_or_else(|| "unknown".into())
}

/// The Portal login for a request from the tailnet: a user PostgreSQL has, with their password.
async fn tailnet_login(app: &Arc<App>, conn: &Parts, body: Body) -> Response {
    let accept = header_text(&conn.headers, "accept").unwrap_or_default();
    let wants_json = accept.contains("application/json");
    let address = counted_address(conn).await;
    let no_answer = || match wants_json {
        true => refuse("temporarily_unavailable", 503),
        false => page(NO_ANSWER, 503),
    };
    if too_many_attempts(app, &address) {
        let minutes = ATTEMPTS_S / 60;
        let text = format!("<p>Too many attempts. Try again in {minutes} minutes.</p>");
        return match wants_json {
            true => refuse("too_many_attempts", 429),
            false => page(&text, 429),
        };
    }
    let form = match form(conn, body).await {
        Ok(form) => form,
        Err(refused) => return refused,
    };
    let portal = app.part::<Portal>();
    let user = form.get("username").unwrap_or(&portal.user);
    let password = form.get("password").map_or("", String::as_str);
    let name = json!({ "user": user });
    let rows = db(
        app,
        "SELECT uid, meta, password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled\
         \x20AND password_hash IS NOT NULL",
        Some(&name),
    );
    let Some(rows) = rows.await else {
        return no_answer();
    };
    let stored = match rows.first().filter(|row| may_use(row, "portal")) {
        Some(row) if password_ok(app, user, password, &row["password_hash"]).await => {
            row["password_hash"].as_str().unwrap_or_default()
        }
        _ if wants_json => return refuse("incorrect password", 401),
        _ => return redirect("/login?e=1"),
    };
    let (place, addresses) = device(app, &address).await;
    // Where the Portal asks for a second factor, a browser goes on to its page, and a program sends `code` as well.
    match approvals::portal_needs_second_factor(app).await {
        Need::No => {}
        Need::Unknown if wants_json => return no_answer(),
        Need::Unknown => {
            return page(
                "<p>MiOS cannot check your sign-in: the sign-in settings of this machine do not load.</p>",
                503,
            )
        }
        Need::Yes(_) if !wants_json => {
            return approvals::start_step(app, conn, (user, stored), &place, &address).await
        }
        Need::Yes(settings) => {
            let code = form.get("code").map_or("", String::as_str);
            if !approvals::totp_ok(app, user, code).await {
                if settings.mode != "dry-run" {
                    let why =
                        "second_factor_required: send the code of your app as `code` with the password";
                    return refuse(why, 401);
                }
                approvals::would_refuse(user, "no right code");
            }
        }
    }
    let ttl = portal.session_ttl;
    let Some(token) = log_in(app, user, stored, &place, &addresses, ttl).await else {
        return no_answer();
    };
    forgive_attempts(app, &address);
    approvals::connected(app, user, "portal", "", "", &place).await;
    match wants_json {
        true => {
            let answer = json!({"token": token, "user": user, "expires_in": ttl});
            json_answer(200, &answer, &[NO_STORE])
        }
        false => welcome(conn, &token, ttl),
    }
}

/// What a person reads about the device at this address, and all its addresses. It opens nothing.
pub fn device<'a>(app: &'a Arc<App>, address: &'a str) -> BoxFuture<'a, (String, Vec<String>)> {
    Box::pin(async move {
        if address.starts_with("uid ") {
            // counted_as: it did not come through Tailscale, whatever it says.
            return (format!("A program on this machine ({address})"), vec![]);
        }
        // The owner's Tailscale login is also on cloud machines, and their own computers are tagged, so they belong to
        // nobody there.
        let known = async {
            ip_address(address)?;
            let mut whois = tokio::process::Command::new("tailscale");
            whois
                .args(["whois", "--json", address])
                .envs(app.env())
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let limit = Duration::from_secs(ANSWER_S);
            let asked = tokio::time::timeout(limit, whois.output()).await;
            let found: Value = serde_json::from_slice(&asked.ok()?.ok()?.stdout).ok()?;
            let node = found.get("Node")?;
            let system = node.get("Hostinfo")?.get("OS")?;
            let mut name = format!(
                "{} ({})",
                py::str(node.get("ComputedName")?),
                py::str(system)
            );
            if !node.get("Tags").is_some_and(py::truthy) {
                let login = found.get("UserProfile")?.get("LoginName")?;
                name = format!("{name}, {}", py::str(login));
            }
            let own = |each: &Value| {
                let text = each.as_str()?;
                let (ip, bits) = text.split_once('/').unwrap_or((text, "0"));
                let ip = ip_address(ip)?;
                let most = if ip.is_ipv4() { 32 } else { 128 };
                bits.parse::<u8>()
                    .is_ok_and(|bits| bits <= most)
                    .then(|| ip.to_string())
            };
            let addresses = node.get("Addresses")?.as_array()?;
            Some((name, addresses.iter().map(own).collect::<Option<_>>()?))
        };
        // A tailnet address names one device by itself.
        let itself = || ip_address(address).filter(|ip| of_tailnet(*ip));
        known.await.unwrap_or_else(|| {
            let itself = itself().map(|ip| ip.to_string());
            (address.to_owned(), itself.into_iter().collect())
        })
    })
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
    Box::pin(async move {
        let text = random_text(addresses);
        let token = match shared_login::enabled(app) {
            true => text,
            false => portal::portal_make_token(app, &text, Some(ttl)),
        };
        let now = py::now();
        let old = json!({ "now": now });
        db(
            app,
            "DELETE FROM portal_session WHERE expires < %(now)s",
            Some(&old),
        )
        .await;
        let login = json!({
            "id": hash(&token),
            "user": user,
            "password": hash(password_hash),
            "expires": now + ttl as f64,
            "device": place,
        });
        db(
            app,
            "INSERT INTO portal_session (id, login, host, username, password, expires, device) VALUES\
             \x20(%(id)s, %(id)s, '', %(user)s, %(password)s, %(expires)s, %(device)s)",
            Some(&login),
        )
        .await?;
        Some(token)
    })
}

/// Sends a browser that just signed in to the page it came for, with its login cookie.
pub fn welcome(conn: &Parts, token: &str, ttl: i64) -> Response {
    let next = cookie(conn, "mios_next").filter(|page| page.starts_with("/portal/authorize?"));
    let mut response = redirect(next.as_deref().unwrap_or("/"));
    let name = own_cookie(conn, PORTAL_COOKIE);
    let start = format!("{name}={}; HttpOnly; Max-Age={ttl}", quote_cookie(token));
    set_cookie(&mut response, conn, &start, "/", "lax");
    response
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

async fn owner(peer: SocketAddr, here: SocketAddr) -> Option<Caller> {
    blocking(move || mios_callers::owner(peer, here)).await?
}
