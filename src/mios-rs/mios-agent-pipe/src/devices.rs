// AI-hint: Signs a phone or computer in to the Portal without a password, by a number the person enters where they are signed in, and lists their signed-in devices.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/devices.py, src/mios-rs/mios-agent-pipe/src/auth.rs, src/mios-rs/mios-agent-pipe/src/shared_login.rs
//! The number is no secret and opens nothing by itself: only the browser that shows it gets in, with the random text in its
//! cookie, and only after the person allowed it. It waits in portal_code, like the single-use codes of the programs.
use crate::{
    app::App,
    auth,
    host_guard::hostname,
    kernel::config::{self, env_str, Config},
    py,
    routing::portal::{self, Portal},
    shared_login,
};
use axum::{
    extract::{Request, State},
    http::{
        header::{CACHE_CONTROL, HOST, LOCATION, REFRESH, SET_COOKIE},
        request::Parts,
        HeaderValue, Method, StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use mios_runtime::shared::mios_callers;
use rand::Rng;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

/// Holds the number and the secret of a device that waits; `auth::own_cookie` gives its full name.
pub const COOKIE: &str = "mios_device";
/// How long a number can be entered, and how often the device looks, in seconds.
const WAIT_S: u32 = 600;
const AGAIN_S: u16 = 3;
const NOBODY: &str =
    "<p>Open this page with the Linux account of the person who uses this machine.</p>";

macro_rules! waits {
    () => {
        " WHERE code_hash = %(number)s AND resource = 'device' AND expires > %(now)s"
    };
}

/// `html.escape(text)`
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn text<'a>(row: &'a Value, column: &str) -> &'a str {
    row[column].as_str().unwrap_or_default()
}

/// What says that this person allowed this device. Any program can write to this machine's own database, so there it is
/// signed. The shared database opens only with a machine's certificate.
fn allowed_by(app: &Arc<App>, user: &str, waiting: &str) -> String {
    if shared_login::enabled(app) {
        return user.into();
    }
    format!("{user}.{}", auth::signature(app, user, waiting))
}

/// What says that this device got this number: without it, a program could put its own device behind the number.
fn asked_by(app: &Arc<App>, number: &str, device: &str, waiting: &str) -> String {
    if shared_login::enabled(app) {
        return String::new();
    }
    auth::signature(app, &format!("{number}|{device}"), waiting)
}

fn is_name(text: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    NAME.is_match(text)
}

/// Fixed, opt-in https destinations: the page where this device can be allowed in the same tab, or with `back` the page it
/// came from. Query data never supplies an origin or a credential.
fn same_tab_url(app: &Arc<App>, parts: &Parts, back: bool) -> Option<String> {
    let set = |key: &str| env_str(app, key, "").trim().to_lowercase();
    let suffix = set("MIOS_DEVICE_APPROVAL_TAILNET");
    if !suffix.strip_suffix(".ts.net").is_some_and(is_name) {
        return None;
    }
    let scope = auth::scope(parts);
    if scope.scheme != "https" || !scope.tailnet {
        return None;
    }
    // A request in one machine's own database cannot be allowed under a name several machines share. Either one machine is
    // named, or the shared name counts because the login database is shared as well.
    let mut node = set("MIOS_DEVICE_APPROVAL_NODE");
    if node.is_empty() {
        if !shared_login::enabled(app) {
            return None;
        }
        node = "portal".into();
    } else if node == "portal" || node == "open-webui" || !is_name(&node) {
        return None;
    }
    let approval = format!("{node}.{suffix}");
    let host = header(parts, HOST.as_str()).to_lowercase();
    if back {
        let from = auth::query(parts).remove("from");
        return (host == approval && from.as_deref() == Some("open-webui"))
            .then(|| format!("https://open-webui.{suffix}/portal/device"));
    }
    (host == format!("open-webui.{suffix}"))
        .then(|| format!("https://{approval}/portal/devices?from=open-webui"))
}

fn header<'a>(parts: &'a Parts, name: &str) -> &'a str {
    let value = parts.headers.get(name).and_then(|v| v.to_str().ok());
    value.unwrap_or_default()
}

/// The number and the secret in the cookie of a device that waits.
fn request_cookie(parts: &Parts) -> (String, String) {
    let found = auth::cookie(parts, &auth::own_cookie(parts, COOKIE)).unwrap_or_default();
    let (number, secret) = found.split_once('.').unwrap_or((&found, ""));
    (number.into(), secret.into())
}

fn see_other(place: &'static str) -> Response {
    (StatusCode::SEE_OTHER, [(LOCATION, place)]).into_response()
}

fn no_answer() -> Response {
    auth::page(auth::NO_ANSWER, 503)
}

/// Whether this browser already waits with a number that still works; None without an answer. Only it may go on with one,
/// and that never makes it last longer.
async fn pending(app: &Arc<App>, parts: &Parts, number: &str, secret: &str) -> Option<bool> {
    let whole = number.len() == 6 && number.bytes().all(|b| b.is_ascii_digit());
    if !whole || secret.is_empty() || !auth::for_this_device(parts, secret).await {
        return Some(false);
    }
    let values =
        json!({"number": auth::hash(number), "waiting": auth::hash(secret), "now": py::now()});
    let sql = concat!(
        "SELECT 1 FROM portal_code",
        waits!(),
        " AND challenge = %(waiting)s"
    );
    let rows = auth::db(app, sql, Some(&values)).await?;
    Some(!rows.is_empty())
}

/// A device that is not signed in asks for a number. The machine itself knows who is in front of it, so there its person is
/// in: whatever happens to a password or a device, they never lock themselves out.
async fn ask(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let scope = auth::scope(&parts);
    if !scope.tailnet {
        if in_front(&parts).await.is_none() {
            return auth::page(NOBODY, 403);
        }
        let own = app.part::<Portal>();
        let token = portal::portal_make_token(&app, &own.user, None);
        return auth::welcome(&parts, &token, own.session_ttl);
    }
    let (number, secret) = request_cookie(&parts);
    match pending(&app, &parts, &number, &secret).await {
        None => return no_answer(),
        Some(true) => {
            let mut response = see_other("/portal/device");
            let never = HeaderValue::from_static("no-store");
            response.headers_mut().insert(CACHE_CONTROL, never);
            return response;
        }
        Some(false) => {}
    }
    let address = match (scope.peer, scope.server) {
        (peer, Some(here)) => {
            let client = scope.client.clone();
            let counted =
                tokio::task::spawn_blocking(move || mios_callers::counted_as(peer, here, &client));
            counted.await.unwrap_or_else(|_| "unknown".into())
        }
        (Some(peer), None) => peer.ip().to_string(),
        (None, None) => "unknown".into(),
    };
    if auth::too_many_attempts(&app, &address) {
        let minutes = auth::ATTEMPTS_S / 60;
        return auth::page(
            &format!("<p>Too many attempts. Try again in {minutes} minutes.</p>"),
            429,
        );
    }
    let (device, addresses) = auth::device(&app, &address).await;
    let number = format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000));
    let (secret, now) = (auth::random_text(&addresses), py::now());
    let waiting = auth::hash(&secret);
    let old = "DELETE FROM portal_code WHERE expires < %(now)s";
    auth::db(&app, old, Some(&json!({ "now": now }))).await;
    let values = json!({
        "number": auth::hash(&number),
        "asked": asked_by(&app, &number, &device, &waiting),
        "device": device,
        "waiting": waiting,
        "expires": now + f64::from(WAIT_S),
    });
    let sql = "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES \
               (%(number)s, %(asked)s, %(device)s, 'device', %(waiting)s, '', %(expires)s)";
    if auth::db(&app, sql, Some(&values)).await.is_none() {
        return no_answer();
    }
    let secure = if scope.scheme == "https" {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{}={number}.{secret}; HttpOnly; Max-Age={WAIT_S}; Path=/; SameSite=lax{secure}",
        auth::own_cookie(&parts, COOKIE)
    );
    let mut response = see_other("/portal/device");
    match HeaderValue::from_str(&cookie) {
        Ok(cookie) => response.headers_mut().insert(SET_COOKIE, cookie),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    response
}

/// The page with the number. It looks again by itself and is signed in once the person allowed it.
async fn wait(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let (number, secret) = request_cookie(&parts);
    let values =
        json!({"number": auth::hash(&number), "waiting": auth::hash(&secret), "now": py::now()});
    let rows = if auth::for_this_device(&parts, &secret).await {
        let sql = concat!(
            "SELECT login FROM portal_code",
            waits!(),
            " AND challenge = %(waiting)s"
        );
        auth::db(&app, sql, Some(&values)).await
    } else {
        Some(Vec::new())
    };
    let mut response = match rows.as_deref() {
        None => no_answer(),
        Some([row, ..]) if text(row, "login").is_empty() => {
            let home =
                config::section(&config::merged(&app), "desktop.portal.gecko")["home_url"].take();
            let page = number_page(
                &number,
                &py::str_or_empty(&home),
                &hostname(),
                app.part::<Config>().port,
                same_tab_url(&app, &parts, false).as_deref(),
            );
            auth::page(&page, 200)
        }
        Some(rows) => {
            if !rows.is_empty() {
                if let Some((token, ttl)) = sign_in(&app, &parts, &values).await {
                    return auth::welcome(&parts, &token, ttl);
                }
            }
            // This one does not look again: nothing can change any more.
            return auth::page(
                "<p>This number does not work any more.</p><p><a href=\"/login\">Try again</a></p>",
                403,
            );
        }
    };
    response
        .headers_mut()
        .insert(REFRESH, HeaderValue::from(AGAIN_S));
    response
}

/// Use up a number that was allowed, and log its device in: the token and its seconds, or None when it does not count.
async fn sign_in(app: &Arc<App>, parts: &Parts, values: &Value) -> Option<(String, i64)> {
    // One statement takes it out, so it works once.
    let sql = concat!(
        "DELETE FROM portal_code",
        waits!(),
        " AND challenge = %(waiting)s RETURNING login, redirect_uri"
    );
    let rows = auth::db(app, sql, Some(values)).await?;
    let row = rows.first()?;
    let login = text(row, "login");
    let user = if shared_login::enabled(app) {
        login
    } else {
        login.rsplit_once('.')?.0
    };
    if user.is_empty() || !portal::cteq(login, &allowed_by(app, user, text(values, "waiting"))) {
        return None;
    }
    let sql =
        "SELECT password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled \
               AND password_hash IS NOT NULL";
    let people = auth::db(app, sql, Some(&json!({ "user": user }))).await?;
    let password_hash = text(people.first()?, "password_hash");
    let ttl = portal::pcfg(app, "portal", "device_ttl").filter(py::truthy);
    let ttl = ttl
        .and_then(|ttl| py::int(&ttl))
        .unwrap_or_else(|| app.part::<Portal>().session_ttl);
    let (_, addresses) = auth::device(app, &auth::scope(parts).client).await;
    let place = text(row, "redirect_uri");
    let token = auth::log_in(app, user, password_hash, place, &addresses, ttl).await?;
    Some((token, ttl))
}

/// `home` is the Portal every device of the tailnet opens; `jump` the page that allows this device in the same tab.
fn number_page(number: &str, home: &str, host: &str, port: u16, jump: Option<&str>) -> String {
    let anywhere = if home.starts_with("https://") {
        let place = format!("{}/portal/devices", home.trim_end_matches('/'));
        let place = escape(&place);
        format!("<li>on any of your devices: open <b>{place}</b>, or</li>")
    } else {
        String::new()
    };
    let handoff = jump.map_or_else(String::new, |jump| {
        format!(
            "<p>Note the number, then <a rel=\"noreferrer\" href=\"{}\">open Portal Devices in this tab</a>. \
             The Portal will offer a link back after approval.</p>",
            escape(jump)
        )
    });
    format!(
        "<h1 style=\"font-size:4em\">{} {}</h1><p>Enter this number:</p><ul><li>where you are already signed \
         in: open the menu with your name and choose <b>Devices</b>, or</li>\
         {anywhere}<li>on the machine {} itself: open <b>http://localhost:{port}/portal/devices</b></li></ul>\
         <p>On iPhone, use two Safari tabs if you need to approve on this phone. Leave this page in the first tab \
         and open the signed-in Portal in the other. If you return to the same sign-in page in this browser, \
         choose <b>Resume device sign-in</b> instead of starting again.</p>\
         {handoff}<p>This page then continues by itself.</p>",
        py::head(number, 3),
        number.get(3..).unwrap_or_default(),
        escape(host),
    )
}

/// The user number of the person in front of this machine, whose account owns the caller's connection.
async fn in_front(parts: &Parts) -> Option<u32> {
    // A website can give its own name this machine's address. The browser then takes that site for the Portal.
    let host = auth::url_hostname(&format!("//{}", header(parts, HOST.as_str())))?;
    if !auth::LOOPBACK.contains(&host.as_str()) || !auth::own_page(parts) {
        return None;
    }
    let (found, allowed) = auth::local_caller(parts).await;
    let (uid, _) = found.filter(|_| allowed == Some(true))?;
    (uid >= auth::OWNER_UID).then_some(uid)
}

/// Whose devices these are: the name of the person who signed in, or of the one in front of this machine, who needs no
/// password. "" for nobody, None when PostgreSQL gives no answer.
pub(crate) async fn person(app: &Arc<App>, parts: &Parts) -> Option<String> {
    let found = if auth::scope(parts).tailnet {
        auth::signed_in(app, parts).await?
    } else {
        let Some(uid) = in_front(parts).await else {
            return Some(String::new());
        };
        let sql = "SELECT name AS username FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled \
                   AND password_hash IS NOT NULL";
        let rows = auth::db(app, sql, Some(&json!({ "uid": uid }))).await?;
        rows.into_iter().next().unwrap_or_default()
    };
    Some(text(&found, "username").to_owned())
}

/// The person's signed-in devices: let another one in with its number, or sign one out.
async fn devices(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let user = match person(&app, &parts).await {
        None => return no_answer(),
        Some(user) => user,
    };
    if user.is_empty() {
        return if auth::scope(&parts).tailnet {
            see_other("/login")
        } else {
            auth::page(NOBODY, 403)
        };
    }
    let form = if parts.method == Method::POST {
        match auth::form(&parts, body).await {
            Ok(form) => form,
            Err(refused) => return refused,
        }
    } else {
        HashMap::new()
    };
    let (mut told, mut return_link) = (String::new(), String::new());
    if let Some(id) = form.get("end") {
        let sql = "DELETE FROM portal_session WHERE id = %(id)s AND username = %(user)s";
        let values = json!({"id": id, "user": user});
        if auth::db(&app, sql, Some(&values)).await.is_none() {
            return no_answer();
        }
        told = "The device is signed out.".into();
    } else if let Some(number) = form.get("number") {
        let allow = form.get("allow").map(String::as_str);
        match enter(&app, &user, number, allow).await {
            None => return no_answer(),
            Some(Entered::Unknown) => {
                told = "No device shows this number. It works for 10 minutes.".into();
            }
            Some(Entered::Confirm(page)) => return auth::page(&page, 200),
            Some(Entered::Allowed(device)) => {
                told = format!("{device} is signed in.");
                if let Some(jump) = same_tab_url(&app, &parts, true) {
                    let jump = escape(&jump);
                    return_link = format!(
                        "<p><a rel=\"noreferrer\" href=\"{jump}\">Return to Open WebUI</a></p>"
                    );
                }
            }
        }
    }
    let sql =
        "SELECT id, device, expires FROM portal_session WHERE username = %(user)s AND id = login \
               AND expires > %(now)s ORDER BY expires DESC";
    let values = json!({"user": user, "now": py::now()});
    let Some(rows) = auth::db(&app, sql, Some(&values)).await else {
        return no_answer();
    };
    let tokens = auth::tokens(&parts);
    let mine: Vec<_> = tokens.iter().map(|token| auth::hash(token)).collect();
    auth::page(&list_page(&user, &told, &return_link, &rows, &mine), 200)
}

enum Entered {
    Unknown,
    /// The page that asks whether this is the person's device.
    Confirm(String),
    /// The device that is allowed now.
    Allowed(String),
}

/// Look a number up, or with `allow` (what the first page said about the device) let its device in. None without an answer.
async fn enter(app: &Arc<App>, user: &str, number: &str, allow: Option<&str>) -> Option<Entered> {
    static NO_DIGIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\D").unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let number = NO_DIGIT.replace_all(number, "");
    let mut values = json!({"number": auth::hash(&number), "now": py::now()});
    if let Some(waiting) = allow {
        // Exactly the device whose name was on the page, not another one with the same number.
        let sql = concat!(
            "UPDATE portal_code SET login = %(login)s",
            waits!(),
            " AND challenge = %(waiting)s AND login = '' RETURNING redirect_uri"
        );
        values["waiting"] = waiting.into();
        values["login"] = allowed_by(app, user, waiting).into();
        let rows = auth::db(app, sql, Some(&values)).await?;
        return Some(rows.first().map_or(Entered::Unknown, |row| {
            Entered::Allowed(text(row, "redirect_uri").into())
        }));
    }
    let sql = concat!(
        "SELECT client_id, redirect_uri, challenge FROM portal_code",
        waits!(),
        " AND login = ''"
    );
    let rows = auth::db(app, sql, Some(&values)).await?;
    let Some(row) = rows.first() else {
        return Some(Entered::Unknown);
    };
    let (device, waiting) = (text(row, "redirect_uri"), text(row, "challenge"));
    let asked = asked_by(app, &number, device, waiting);
    Some(if portal::cteq(text(row, "client_id"), &asked) {
        Entered::Confirm(confirm_page(user, device, &number, waiting))
    } else {
        Entered::Unknown
    })
}

fn confirm_page(user: &str, device: &str, number: &str, waiting: &str) -> String {
    format!(
        "<h1>Sign in this device?</h1><p><b>{}</b> wants to use MiOS as <b>{}</b>.</p>\
         <form method=\"post\"><input type=\"hidden\" name=\"number\" value=\"{number}\">\
         <button name=\"allow\" value=\"{}\">Sign in</button></form>\
         <p>If this is not your device, or someone asked you to enter the number, close this page.</p>",
        escape(device),
        escape(user),
        escape(waiting)
    )
}

/// `mine` are the logins of the browser that asks.
fn list_page(user: &str, told: &str, return_link: &str, rows: &[Value], mine: &[String]) -> String {
    let item = |row: &Value| {
        let (id, device) = (text(row, "id"), text(row, "device"));
        let device = if device.is_empty() {
            "A device without a name"
        } else {
            device
        };
        let this = if mine.iter().any(|one| one == id) {
            " (this device)"
        } else {
            ""
        };
        let until = row["expires"].as_f64().unwrap_or_default() as i64;
        let until = chrono::DateTime::from_timestamp(until, 0).unwrap_or_default();
        format!(
            "<li><form method=\"post\">{}{this}, until {} <button name=\"end\" value=\"{}\">Sign out</button></form></li>",
            escape(device),
            until.with_timezone(&chrono::Local).format("%d %B %Y"),
            escape(id)
        )
    };
    let listed = if rows.is_empty() {
        "<li>None</li>".into()
    } else {
        rows.iter().map(item).collect::<String>()
    };
    format!(
        "<h1>Devices of {}</h1><p>{}</p>{return_link}\
         <form method=\"post\"><label>Number on the new device: <input name=\"number\" inputmode=\"numeric\" autocomplete=\"off\" required>\
         </label> <button>Continue</button></form><h2>Signed in</h2><ul>{listed}</ul>\
         <p><a href=\"/\">Back to the Portal</a></p>",
        escape(user),
        escape(told)
    )
}

/// Python's `device_router`: /portal/device and /portal/devices.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/portal/device", post(ask).get(wait))
        .route("/portal/devices", get(devices).post(devices))
}

#[cfg(test)]
pub(crate) mod testing {
    use crate::memory::pg::testing::Database;

    /// A new database with the login tables of mios.toml. The role in them belongs to the server, so it may exist.
    pub(crate) async fn login_database(test: &str) -> Database {
        let database = Database::empty(test).await;
        let new = "CREATE ROLE portal NOLOGIN;";
        let kept = "EXCEPTION WHEN duplicate_object OR unique_violation THEN END";
        let login = &shipped()["shared_login"];
        let tables = login["tables"].as_str().unwrap();
        assert!(tables.contains(new));
        let tables = tables.replace(new, &format!("DO $$BEGIN {new} {kept}$$;"));
        let additions = login["additions"].as_str().unwrap();
        // The server in charge runs the additions at every start.
        for sql in [&tables, additions, additions] {
            database.client.batch_execute(sql).await.unwrap();
        }
        database
    }

    pub(super) fn shipped() -> toml::Table {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let file = std::fs::read_to_string(format!("{root}/usr/share/mios/mios.toml"));
        file.unwrap().parse().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::authn,
        memory::pg,
        routing::{portal_assets::PORTAL_SW, portal_proxy},
    };
    use axum::{body::Body, routing::any, Router};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use std::{any::Any, net::TcpListener, os::unix::process::CommandExt, process::Command};
    use tower::ServiceExt;

    /// Another machine at `address`, through the tailnet's listener.
    fn far(address: &str) -> auth::Scope {
        let peer: std::net::IpAddr = address.parse().unwrap();
        auth::Scope {
            scheme: "https".into(),
            tailnet: true,
            client: address.into(),
            server: Some(([127, 0, 0, 1], 8730).into()),
            peer: Some((peer, 2).into()),
            ..Default::default()
        }
    }

    /// An account of this machine.
    fn local(uid: u32) -> auth::Scope {
        auth::Scope {
            scheme: "http".into(),
            peercred: Some((1, uid, 0)),
            ..Default::default()
        }
    }

    /// `call` is "METHOD path". `headers` are lines of "name: value"; without them it is a page of the Portal itself.
    fn request(from: &auth::Scope, call: &str, headers: &str, body: &str) -> Request {
        let (method, path) = call.split_once(' ').unwrap();
        let own = match from.scheme.as_str() {
            "https" => "host: portal.t.ts.net\norigin: https://portal.t.ts.net",
            _ => "host: localhost:8700\norigin: http://localhost:8700",
        };
        let usual = own.lines().take(1 + usize::from(method == "POST"));
        let read = |line: &'static str| line.split_once(": ").unwrap();
        let headers: Vec<_> = headers
            .lines()
            .filter_map(|line| line.split_once(": "))
            .collect();
        let given = |name: &str| headers.iter().any(|(have, _)| *have == name);
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in usual
            .map(read)
            .filter(|(name, _)| !given(name))
            .chain(headers.clone())
        {
            request = request.header(name, value.as_bytes());
        }
        let request = request.extension(from.clone());
        request.body(Body::from(body.to_owned())).unwrap()
    }

    fn parts(from: &auth::Scope, path: &str, headers: &str) -> Parts {
        request(from, &format!("GET {path}"), headers, "")
            .into_parts()
            .0
    }

    /// A connection to this process that this process holds, or when it is root and `other` another account.
    fn connection(other: bool) -> (Box<dyn Any>, auth::Scope, u32) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let here = listener.local_addr().unwrap();
        // SAFETY: geteuid has no failure mode.
        let me = unsafe { libc::geteuid() };
        let (held, uid): (Box<dyn Any>, _) = if me == 0 && other {
            // It ends with this end of the connection.
            let open = format!("exec 3<>/dev/tcp/127.0.0.1/{}; read -r -u 3", here.port());
            let mut other = Command::new("bash");
            other.args(["-c", &open]).uid(65534).gid(65534);
            (Box::new(other.spawn().unwrap()), 65534)
        } else {
            (Box::new(std::net::TcpStream::connect(here).unwrap()), me)
        };
        let (accepted, peer) = listener.accept().unwrap();
        let mut scope = far("127.0.0.1");
        (scope.server, scope.peer) = (Some(here), Some(peer));
        (Box::new((held, accepted)), scope, uid)
    }

    /// Whether this process has the rules below for the accounts of this machine. They are read once in a process, so
    /// without them this one test runs again in a process that has them.
    fn has_rules(test: &str) -> bool {
        if std::env::var_os("MIOS_TEST_RULES").is_some() {
            return true;
        }
        let id = |ask: &str, uid: &str| {
            let found = Command::new("id").args([ask, uid]).output().unwrap();
            let name = String::from_utf8(found.stdout).unwrap();
            found.status.success().then(|| name.trim().to_owned())
        };
        let listed = ["0", "850", "1007", "1234"];
        let mut listed = listed
            .map(|uid| id("-un", uid).unwrap_or(uid.into()))
            .to_vec();
        // Where the machine has an owner, their group lets them in, though no database confirms it.
        let group = id("-gn", "1000").unwrap_or_else(|| {
            listed.push("1000".into());
            "none".into()
        });
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("usr/share/mios");
        std::fs::create_dir_all(&folder).unwrap();
        let rules = format!(
            "network.loopback = '127.0.0.1'\nports.agent_pipe = 8700\nshared_login.machines = {{}}\naccounts.keep = []\n\
             [security.local_callers]\naccounts = {listed:?}\nforwarders = []\ngroup = '{group}'\n"
        );
        std::fs::write(folder.join("mios.toml"), rules).unwrap();
        let test = format!("devices::tests::{test}");
        let again = Command::new(std::env::current_exe().unwrap())
            .args(["--include-ignored", "--exact", &test])
            .env("MIOS_TOML_ROOT", root.path())
            .env("MIOS_PG_QUERY_BIN", "/nonexistent")
            .env("MIOS_TEST_RULES", "1")
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&again.stdout) + String::from_utf8_lossy(&again.stderr);
        assert!(told.contains(" 1 passed"), "{told}");
        false
    }

    #[tokio::test]
    async fn pages_links_cookies_and_forms_are_exact() {
        // The pages are what the Python module makes from the same values, with what others wrote escaped.
        let jump = "https://blade.t.ts.net/portal/devices?from=open-webui";
        let home = "https://portal.t.ts.net/";
        assert_eq!(
            number_page("012345", home, "bl&de", 8700, Some(jump)),
            r#"<h1 style="font-size:4em">012 345</h1><p>Enter this number:</p><ul><li>where you are already signed in: open the menu with your name and choose <b>Devices</b>, or</li><li>on any of your devices: open <b>https://portal.t.ts.net/portal/devices</b>, or</li><li>on the machine bl&amp;de itself: open <b>http://localhost:8700/portal/devices</b></li></ul><p>On iPhone, use two Safari tabs if you need to approve on this phone. Leave this page in the first tab and open the signed-in Portal in the other. If you return to the same sign-in page in this browser, choose <b>Resume device sign-in</b> instead of starting again.</p><p>Note the number, then <a rel="noreferrer" href="https://blade.t.ts.net/portal/devices?from=open-webui">open Portal Devices in this tab</a>. The Portal will offer a link back after approval.</p><p>This page then continues by itself.</p>"#
        );
        assert_eq!(
            confirm_page("o'neil", "<phone>", "012345", "c\"h"),
            r#"<h1>Sign in this device?</h1><p><b>&lt;phone&gt;</b> wants to use MiOS as <b>o&#x27;neil</b>.</p><form method="post"><input type="hidden" name="number" value="012345"><button name="allow" value="c&quot;h">Sign in</button></form><p>If this is not your device, or someone asked you to enter the number, close this page.</p>"#
        );
        let rows = [
            json!({"id": "a", "device": null, "expires": 1800000000.5}),
            json!({"id": "b", "device": "P&C", "expires": 1700000000.0}),
        ];
        let told = "<phone> is signed in.";
        assert_eq!(
            list_page("o'neil", told, "", &rows, &["b".into()]),
            r#"<h1>Devices of o&#x27;neil</h1><p>&lt;phone&gt; is signed in.</p><form method="post"><label>Number on the new device: <input name="number" inputmode="numeric" autocomplete="off" required></label> <button>Continue</button></form><h2>Signed in</h2><ul><li><form method="post">A device without a name, until 15 January 2027 <button name="end" value="a">Sign out</button></form></li><li><form method="post">P&amp;C (this device), until 14 November 2023 <button name="end" value="b">Sign out</button></form></li></ul><p><a href="/">Back to the Portal</a></p>"#
        );
        assert!(list_page("a", "", "", &[], &[]).contains("<ul><li>None</li></ul>"));

        // The page to go on to: the setting for the tailnet and the node, whether the login is shared, the scheme ("here"
        // is https that did not come through the tailnet), the address, and the link. "back" asks for the way back.
        for row in [
            "' T.ts.net ' blade       alone  https Open-WebUI.t.ts.net/ > blade.t.ts.net/portal/devices?from=open-webui",
            "' T.ts.net ' blade       alone  https blade.t.ts.net/?from=x&from=open-webui back > open-webui.t.ts.net/portal/device",
            "' T.ts.net ' blade       alone  https blade.t.ts.net/?from=open-webui >",
            "' T.ts.net ' blade       alone  https Open-WebUI.t.ts.net/ back >",
            "' T.ts.net ' blade       alone  https blade.t.ts.net/?from=https://evil back >",
            "' T.ts.net ' blade       alone  http  open-webui.t.ts.net/ >",
            "' T.ts.net ' blade       alone  here  open-webui.t.ts.net/ >",
            "'t.ts.net'   mios-b550   alone  https open-webui.t.ts.net/ > mios-b550.t.ts.net/portal/devices?from=open-webui",
            "'t.ts.net'   mios-b550   alone  https mios-b550.t.ts.net/?from=open-webui back > open-webui.t.ts.net/portal/device",
            "'t.ts.net'   mios-b550   alone  https portal.t.ts.net/?from=open-webui back >",
            // The shared name only counts with a shared login database.
            "'t.ts.net'   ''          shared https open-webui.t.ts.net/ > portal.t.ts.net/portal/devices?from=open-webui",
            "'t.ts.net'   ''          shared https portal.t.ts.net/?from=open-webui&next=https://outside.invalid back > open-webui.t.ts.net/portal/device",
            "'t.ts.net'   ''          shared https portal.t.ts.net/ back >",
            "'t.ts.net'   ''          shared https example.invalid/ >",
            "'t.ts.net'   ''          shared http  open-webui.t.ts.net/ >",
            "'t.ts.net'   ''          shared here  open-webui.t.ts.net/ >",
            "'t.ts.net'   ''          alone  https open-webui.t.ts.net/ >",
            "''           blade       alone  https open-webui.t.ts.net/ >",
            "'t.example'  blade       alone  https open-webui.t.example/ >",
            "'t.example'  blade       alone  https open-webui.t.ts.net/ >",
            "'a.b.ts.net' blade       alone  https open-webui.a.b.ts.net/ >",
            "'a.b.ts.net' blade       alone  https open-webui.t.ts.net/ >",
            "'t.ts.net'   portal      alone  https open-webui.t.ts.net/ >",
            "'t.ts.net'   open-webui  alone  https open-webui.t.ts.net/ >",
            "'t.ts.net'   -x          alone  https open-webui.t.ts.net/ >",
            "'t.ts.net'   node:123    alone  https open-webui.t.ts.net/ >",
            "'t.ts.net'   mios-b550.attacker.invalid alone https open-webui.t.ts.net/ >",
            "'outside.invalid/?token=bad' '' shared https open-webui.outside.invalid/ >",
        ] {
            let (_, set) = row.split_once('\'').unwrap();
            let (tailnet, set) = set.split_once('\'').unwrap();
            let (set, want) = set.split_once('>').unwrap();
            let set: Vec<_> = set.split_whitespace().collect();
            let node = set[0].trim_matches('\'');
            let env = [("MIOS_DEVICE_APPROVAL_TAILNET", tailnet), ("MIOS_DEVICE_APPROVAL_NODE", node)];
            let app = App::for_test("", &env);
            let servers = vec!["one".to_owned(); usize::from(set[1] == "shared")].into();
            app.preset(shared_login::SharedLogin { servers });
            let mut from = far("100.64.0.9");
            from.tailnet = set[2] != "here";
            from.scheme = set[2].replace("here", "https");
            let (host, query) = set[3].split_once('/').unwrap();
            let conn = parts(&from, &format!("/{query}"), &format!("host: {host}"));
            let got = same_tab_url(&app, &conn, set.len() == 5).unwrap_or_default();
            let want = want.trim();
            assert_eq!(got.strip_prefix("https://").unwrap_or(&got), want, "{row}");
        }

        for (sent, number, secret) in [
            (
                "a=b; __Host-mios_device=012345.s~1.2; c=d",
                "012345",
                "s~1.2",
            ),
            ("mios_device=012345.s", "", ""),
            // Another program's cookie may hold bytes that are no ASCII, and a value may be quoted.
            ("x=é; __Host-mios_device=\"012345.s\"", "012345", "s"),
        ] {
            let conn = parts(&far("100.64.0.9"), "/", &format!("cookie: {sent}"));
            assert_eq!(
                request_cookie(&conn),
                (number.into(), secret.into()),
                "{sent}"
            );
        }

        // Everybody can compute a key from a published password, so such a machine signs with another.
        let hex = |key: &[u8]| -> String { key.iter().map(|byte| format!("{byte:02x}")).collect() };
        for (password, computed, used) in [
            (
                "mios",
                "703784c29f6e30d6325c02b96aa33d3c1bb18dd711e6feaf764ad0a56a56e7f4",
                false,
            ),
            (
                "a password of the owner",
                "ce21598efb00506bb1e385e6cb6aeb96fd0b2e9dcaf07b3353604a995e57feed",
                true,
            ),
        ] {
            let env = [
                ("MIOS_PORTAL_USER", "owner"),
                ("MIOS_PORTAL_PASSWORD", password),
            ];
            let key = hex(&App::for_test("", &env).part::<Portal>().secret);
            assert_eq!(
                (key.len(), key == computed),
                (64, used),
                "the key for {password:?}"
            );
        }

        // A lost phone keeps no copy of what the Portal showed: the service worker stores one of these.
        let run = r#"
            const handlers = {}, put = [];
            const page = {status: 200, redirected: false, clone() { return this; }};
            require('vm').runInNewContext(process.env.WORKER, {URL, location: {origin: 'https://portal.invalid'},
              self: {addEventListener: (type, fn) => { handlers[type] = fn; }, skipWaiting() {}, clients: {claim() {}}},
              caches: {open: async () => ({put: to => put.push(new URL(to.url).pathname), addAll: async () => {}}),
                       match: async () => null, keys: async () => [], delete: async () => {}}, fetch: async () => page});
            for (const path of ['/portal/home.json', '/portal/config', '/v1/models', '/portal/icon.svg'])
              handlers.fetch({request: {method: 'GET', mode: 'cors', url: 'https://portal.invalid' + path}, respondWith() {}});
            setTimeout(() => console.log(put.join()), 50);"#;
        let mut node = Command::new("node");
        match node.args(["-e", run]).env("WORKER", PORTAL_SW).output() {
            Err(_) => eprintln!("skipped: node is not installed"),
            Ok(ran) => assert_eq!(
                String::from_utf8_lossy(&ran.stdout),
                "/portal/icon.svg\n",
                "a lost phone: {}",
                String::from_utf8_lossy(&ran.stderr)
            ),
        }

        let conn = parts(&far("100.64.0.9"), "/", "");
        let sent = Body::from("number=012+345&number=1%262&allow=&end=%C3%A9#x\t");
        let form = auth::form(&conn, sent).await.unwrap();
        let read = ["number", "end", "allow"].map(|name| form.get(name).map(String::as_str));
        assert_eq!(read, [Some("1&2"), Some("é#x\t"), None], "a form");
    }

    #[tokio::test]
    async fn who_is_in_front_and_who_speaks_for_a_device() {
        if !has_rules("who_is_in_front_and_who_speaks_for_a_device") {
            return;
        }
        let own = "origin: http://localhost:8700";
        let evil = "host: evil.example\norigin: http://evil.example";
        for (what, uid, headers, want) in [
            ("the owner, whom no database confirms", 1000, own, true),
            ("a person the rules name", 1007, own, true),
            ("a program of theirs", 1007, "", true),
            ("a service", 850, own, false),
            ("root, for whoever is at its forwarder", 0, own, false),
            ("one who may not use the tools", 1001, own, false),
            (
                "another page here",
                1000,
                "origin: http://localhost:3000",
                false,
            ),
            ("a website with this address", 1000, evil, false),
            ("a program asking for it", 1000, "host: evil.example", false),
        ] {
            let got = in_front(&parts(&local(uid), "/", headers)).await;
            assert_eq!(got, want.then_some(uid), "{what}");
        }

        // A text for two addresses, from connections the kernel says nothing about and from another account's.
        let theirs = ["100.64.6.1", "fd7a:115c:a1e0::61"];
        let text = auth::random_text(&theirs.map(String::from));
        let (_held, mut stranger, uid) = connection(true);
        // Tailscale's forwarder is root, so only root can test with a connection like its own.
        let (_forwards, mut forwarder, forwards) = connection(false);
        (stranger.client, forwarder.client) = (theirs[0].into(), theirs[0].into());
        for (what, from, want) in [
            ("the device", &far(theirs[0]), true),
            ("its other address", &far(theirs[1]), true),
            ("another machine", &far("100.64.6.2"), false),
            ("an account here that claims it", &stranger, false),
            ("root's forwarder for it", &forwarder, forwards == 0),
        ] {
            let got = auth::for_this_device(&parts(from, "/", ""), &text).await;
            assert_eq!(got, want, "{what}");
        }
        let counted = mios_callers::counted_as(stranger.peer, stranger.server.unwrap(), theirs[0]);
        assert_eq!(counted, format!("uid {uid}"), "whose attempts count");

        // The gate of the whole server, on [ports].agent_pipe.
        let settings = "ports.agent_pipe = 8700\nsecurity.allowlist_hosts = ['localhost']\n\
                        remote.rdp.tailscale_cidrs = ['100.64.0.0/10']";
        let app = App::for_test(settings, &[]);
        let port = app.part::<Config>().port;
        let gate = auth::tailnet_sign_in(&app, Router::new().fallback(any(|| async { "in" })));
        let ask = |from: &auth::Scope, call: &str, headers: &str| {
            let sent = request(from, call, headers, "{}");
            let gate = gate.clone();
            async move { gate.oneshot(sent).await.unwrap().status().as_u16() }
        };
        let mut here = far("127.0.0.1");
        (here.scheme, here.tailnet) = ("http".into(), false);
        here.server = Some(([127, 0, 0, 1], port).into());
        // ME is this machine's name of now; a "link" comes from the page of a service on its own port.
        for (host, origin, path, want) in [
            ("localhost:PORT", "http://localhost:PORT", "/v1", 200),
            ("localhost", "", "/v1", 200),
            ("192.168.1.40:PORT", "", "/v1", 200),
            ("ME:PORT", "", "/v1", 200),
            ("localhost:PORT", "link", "/v1", 200),
            ("localhost:PORT", "link", "/portal/proxy/3000/", 403),
            ("localhost:PORT", "link", "/portal/search?q=x", 403),
            ("localhost:PORT", "https://evil.example", "/v1", 403),
            ("localhost:PORT", "null", "/v1", 403),
            ("localhost:PORT", "http://localhost:3000", "/v1", 403),
            ("evil.example:PORT", "", "/v1", 403),
            ("evil.example:PORT", "http://evil.example:PORT", "/v1", 403),
        ] {
            let mut headers = format!("host: {host}\n");
            headers += &match origin {
                "" => String::new(),
                "link" => "sec-fetch-site: same-site\nsec-fetch-mode: navigate\n".into(),
                origin => format!("origin: {origin}\n"),
            };
            let headers = headers.replace("PORT", &port.to_string());
            let headers = headers.replace("ME", &authn::machine_name());
            let websocket = format!("{headers}connection: Upgrade\nupgrade: websocket");
            for (method, headers) in [("GET", &headers), ("GET", &websocket), ("POST", &headers)] {
                if method == "GET" || headers.contains("origin") {
                    let got = ask(&here, &format!("{method} {path}"), headers).await;
                    assert_eq!(got, want, "{method} {path} {headers}");
                }
            }
        }
        let mut lan = here;
        lan.server = Some(([192, 168, 1, 2], port).into());
        lan.peer = Some(([192, 168, 1, 9], 40000).into());
        let claims = format!("host: localhost:{port}\nx-forwarded-for: 127.0.0.1");
        for path in
            "/ /v1 /login /portal/login /portal/device /portal/devices /portal/config".split(' ')
        {
            for headers in ["", &claims] {
                let got = ask(&lan, &format!("POST {path}"), headers).await;
                assert_eq!(got, 401, "the home network: {path} {headers}");
            }
        }

        // A service behind the Portal can neither take it over for good nor sign the person out.
        let own = ["x-theirs", "service-worker-allowed", "clear-site-data"];
        let page = move || async move {
            (
                axum::response::AppendHeaders(own.map(|name| (name, "/"))),
                "",
            )
        };
        let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = service.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(service, Router::new().fallback(any(page))).await });
        let known = [json!({"port": port, "local": format!("http://127.0.0.1:{port}/")})];
        let sent = Request::default();
        let answer = portal_proxy::proxy_http(&app, sent, port.into(), "", &known).await;
        let passed = own.map(|name| answer.headers().contains_key(name));
        assert_eq!(passed, [true, false, false], "headers of a service");
    }

    struct Answer {
        status: u16,
        /// Set-Cookie, and the "name=value" of it.
        set: String,
        cookie: String,
        place: String,
        /// The browser is to look again.
        again: bool,
        body: String,
    }

    /// Someone who asks the server.
    #[derive(Clone)]
    struct Client {
        router: Router,
        from: auth::Scope,
        cookie: String,
        /// More header lines.
        headers: &'static str,
    }

    impl Client {
        fn new(router: &Router, from: auth::Scope) -> Client {
            let (router, cookie) = (router.clone(), String::new());
            Client {
                router,
                from,
                cookie,
                headers: "",
            }
        }

        fn with(&self, cookie: &str) -> Client {
            Client {
                cookie: cookie.into(),
                ..self.clone()
            }
        }

        fn sending(&self, headers: &'static str) -> Client {
            Client {
                headers,
                ..self.clone()
            }
        }

        async fn send(&self, call: &str, body: &str) -> Answer {
            let headers = format!("{}\ncookie: {}", self.headers, self.cookie);
            let sent = request(&self.from, call, &headers, body);
            let answer = self.router.clone().oneshot(sent).await.unwrap();
            let (parts, body) = answer.into_parts();
            let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            let set = header_of(&parts.headers, SET_COOKIE);
            Answer {
                status: parts.status.as_u16(),
                cookie: set.split(';').next().unwrap().into(),
                set,
                place: header_of(&parts.headers, LOCATION),
                again: parts.headers.contains_key(REFRESH),
                body: String::from_utf8(body.to_vec()).unwrap(),
            }
        }

        async fn get(&self, path: &str) -> Answer {
            self.send(&format!("GET {path}"), "").await
        }

        async fn enter(&self, form: &str) -> Answer {
            self.send("POST /portal/devices", form).await
        }

        async fn status(&self) -> u16 {
            self.get("/opens").await.status
        }

        /// Asks for a number and keeps it as a cookie.
        async fn asks(mut self) -> (Client, Answer) {
            let answer = self.send("POST /portal/device", "").await;
            self.cookie = answer.cookie.clone();
            (self, answer)
        }

        fn number(&self) -> &str {
            self.held().0
        }

        fn held(&self) -> (&str, &str) {
            let held = self.cookie.split_once('=').unwrap().1;
            held.split_once('.').unwrap()
        }

        /// The status, and the session or "", when the page with the number looks again.
        async fn look(&self) -> (u16, String) {
            let got = self.get("/portal/device").await;
            assert_eq!(
                got.again,
                [200, 503].contains(&got.status),
                "{}",
                got.status
            );
            (got.status, got.cookie)
        }

        /// Enters the phone's number and presses the button: the status and what the last page says.
        async fn allow(&self, phone: &Client) -> (u16, String) {
            let number = format!("number={}", phone.number());
            let page = self.enter(&number).await;
            let button = page.body.split_once("name=\"allow\" value=\"");
            let Some((question, button)) = button else {
                let asked = !page.body.contains("is signed in");
                assert!(asked, "signed in without a question: {}", page.body);
                return (page.status, page.body);
            };
            assert!(question.contains("Sign in this device?"));
            let waiting = button.split('"').next().unwrap();
            let page = self.enter(&format!("{number}&allow={waiting}")).await;
            (page.status, page.body)
        }
    }

    fn header_of(headers: &axum::http::HeaderMap, name: axum::http::HeaderName) -> String {
        let value = headers.get(name).map(|value| value.to_str().unwrap());
        value.unwrap_or_default().into()
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_device_gets_in_once_and_only_after_the_person_allowed_it() {
        if !has_rules("a_device_gets_in_once_and_only_after_the_person_allowed_it") {
            return;
        }
        let database = &testing::login_database("devices").await;
        let run =
            |sql: String| async move { database.client.batch_execute(&sql).await.expect(&sql) };
        // Until every program proves who it is to PostgreSQL, any program can write to this machine's own database, also
        // what the shared one refuses.
        for check in [
            "account_uid_check",
            "account_name_check",
            "the_owner_can_sign_in",
        ] {
            run(format!("ALTER TABLE account DROP CONSTRAINT {check}")).await;
        }
        for (name, uid) in [
            ("owner", 1000),
            ("service", 850),
            ("root", 0),
            ("other", 1001),
            ("anna.b", 1007),
        ] {
            let person = format!("'{name}', {uid}, {}, '$y$x'", uid != 1007);
            run(format!(
                "INSERT INTO account (name, uid, is_admin, password_hash) VALUES ({person})"
            ))
            .await;
        }
        // How many seconds this row still counts, and whose it is.
        let left = |table: &'static str, key: &str| {
            let sql = format!(
                "SELECT * FROM {table} WHERE '{}' IN ({})",
                auth::hash(key),
                match table {
                    "portal_code" => "code_hash",
                    _ => "id",
                }
            );
            async move {
                let Some(row) = database.rows(&sql).await.pop() else {
                    return (0, format!("no such row in {table}"));
                };
                let left = row["expires"].as_f64().unwrap() - py::now();
                (
                    (left / 10.0).round() as i64 * 10,
                    text(&row, "username").to_owned(),
                )
            }
        };

        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let portal = "https://portal.t.ts.net";
        let known = json!({"host": "ai.t.ts.net", "sign_in": portal, "backends": {"/mcp": ""}});
        let known = file("mcp-gateway.json", &known.to_string());
        let vendor = file(
            "mios.toml",
            &crate::approvals::testing::settings("off", true),
        );
        // Tailscale knows one device, by two addresses.
        let node = json!({"ComputedName": "phone", "Hostinfo": {"OS": "iOS"}, "Tags": ["tag:x"],
                          "Addresses": ["100.64.6.1/32", "fd7a:115c:a1e0::61/128"]});
        let node = json!({ "Node": node });
        // Those at 100.64.3.x are held to no device, so that one of them can try what another one has.
        let loose = r#"{"Node": {"ComputedName": "'$3'", "Hostinfo": {"OS": "-"}, "Tags": ["x"], "Addresses": []}}"#;
        let node = format!(
            "case \"$3\" in 100.64.6.1|fd7a:115c:a1e0::61) echo '{node}';; 100.64.3.*) echo '{loose}';; esac"
        );
        let program = file("tailscale", &format!("#!/bin/sh\n{node}\n"));
        assert!(Command::new("chmod")
            .args(["755", &program])
            .status()
            .unwrap()
            .success());
        let device_ttl = testing::shipped()["portal"]["device_ttl"]
            .as_integer()
            .unwrap();
        let toml =
            format!("[ports]\nagent_pipe = 8700\n[portal]\ndevice_ttl = {device_ttl}\n[mcp.gateway]\nsettings = {known:?}");

        for shared in [true, false] {
            println!("shared login: {shared}"); // a failure shows the last of these
                                                // The server with all its gates, or one whose database does not answer.
            let server = |more: &[(&str, &str)]| {
                let env = [
                    ("MIOS_PORTAL_USER", "owner"),
                    ("MIOS_PORTAL_PASSWORD", "planted login"),
                    ("MIOS_PORTAL_SECRET", "the key of this test"),
                    ("MIOS_VENDOR_TOML", &vendor),
                    ("PATH", folder.path().to_str().unwrap()),
                ];
                let app = database.app(&toml, &[&env[..], more].concat());
                let servers = vec![pg::dsn(&app).unwrap(); shared.into()].into();
                app.preset(shared_login::SharedLogin { servers });
                let page = any(|State(app): State<Arc<App>>, request: Request| async move {
                    let signed_in = portal::portal_authed(&app, &request.into_parts().0);
                    [StatusCode::UNAUTHORIZED, StatusCode::OK][usize::from(signed_in)]
                });
                let all = router().merge(portal::router()).merge(auth::router());
                let all = all.route("/opens", page).with_state(app.clone());
                (auth::tailnet_sign_in(&app, auth::local_callers(all)), app)
            };
            let (all, app) = server(&[]);
            let (down, _) = server(&[("MIOS_PORTS_PGVECTOR", "1")]);
            let at = |address: &str| Client::new(&all, far(address));
            let (owner, remote) = (Client::new(&all, local(1000)), at("100.64.3.9"));
            let nothing = |status| (status, String::new());

            // The machine's own person gets in without a password and without the database, and only there.
            for (uid, status, works) in [(1000, 303, 200), (850, 403, 401)] {
                let (person, got) = Client::new(&down, local(uid)).asks().await;
                assert_eq!(got.status, status, "without a database: {uid}");
                let there = [&owner, &remote].map(|there| there.with(&person.cookie));
                let got = [there[0].status().await, there[1].status().await];
                assert_eq!(got, [works, 401], "that cookie here and elsewhere: {uid}");
            }
            for page in [owner.get("/login").await, remote.get("/login").await] {
                let offered = page.body.contains(r#"formaction="/portal/device""#);
                assert!(offered, "sign-in with a device: {}", page.body);
            }

            let (phone, asked) = at("100.64.3.1").asks().await;
            let (other, _) = at("100.64.3.2").asks().await;
            // To a browser the whole tailnet is one site: only the Portal itself can set such a cookie.
            let kept = "HttpOnly; Max-Age=600; Path=/; SameSite=lax; Secure";
            assert_eq!(
                (asked.status, asked.set),
                (303, format!("{}; {kept}", phone.cookie)),
                "the cookie with the number"
            );
            assert!(
                phone.cookie.starts_with("__Host-mios_device="),
                "{}",
                phone.cookie
            );
            assert_eq!(phone.number().len(), 6, "digits of a number");
            assert_eq!(
                left("portal_code", phone.number()).await.0,
                600,
                "seconds of a number"
            );
            assert_eq!(
                phone.look().await,
                nothing(200),
                "a number lets nobody in by itself"
            );

            let shown = format!("{} {}", &phone.number()[..3], &phone.number()[3..]);
            let resume = "Resume device sign-in";
            let page = phone.with("").get("/login").await.body;
            assert!(!page.contains(resume), "no number to go on with: {page}");
            let page = phone.get("/login").await.body;
            assert!(
                page.contains(resume) && !page.contains(&shown),
                "to go on: {page}"
            );
            let again = phone.send("POST /portal/device", "").await;
            let again = (again.status, again.place.as_str(), again.set.as_str());
            assert_eq!(
                again,
                (303, "/portal/device", ""),
                "it goes on with its number"
            );
            let page = phone.get("/portal/device").await.body;
            assert!(page.contains(&shown), "{shown}: {page}");

            let number = format!("number={}", phone.number());
            let page = owner.enter(&number).await.body;
            assert!(page.contains("Sign in this device?"), "no question: {page}");
            let looks = phone.look().await;
            assert_eq!(looks, nothing(200), "only the question was shown");
            let unknown = "No device shows this number. It works for 10 minutes.";
            let wrong = format!("number={}&allow={}", phone.number(), auth::hash("another"));
            let page = owner.enter(&wrong).await.body;
            assert!(page.contains(unknown), "a wrong confirmation: {page}");
            assert_eq!(phone.look().await, nothing(200), "not allowed yet");
            let page = owner.allow(&phone).await.1;
            assert!(
                page.contains("100.64.3.1 (-) is signed in."),
                "the allowed device: {page}"
            );
            let of = |number: &Client, secret: &Client| {
                format!("__Host-{COOKIE}={}.{}", number.number(), secret.held().1)
            };
            let stolen = other.with(&of(&phone, &other)).look().await;
            assert_eq!(stolen, nothing(403), "another browser");
            let (status, session) = phone.look().await;
            assert!(session.starts_with("__Host-mios_portal="), "{session}");
            let signed_in = remote.with(&session);
            assert_eq!(
                (status, signed_in.status().await),
                (303, 200),
                "the allowed device"
            );
            assert_eq!(phone.look().await, nothing(403), "a number works once");

            let token = session.split_once('=').unwrap().1;
            let stays = left("portal_session", token).await;
            assert_eq!(
                stays,
                (device_ttl, "owner".into()),
                "[portal].device_ttl and the login"
            );
            if !shared {
                let body = token.split_once('.').unwrap().0;
                let body = URL_SAFE_NO_PAD.decode(body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let end: f64 = body.rsplit_once('|').unwrap().1.parse().unwrap();
                assert!(
                    (end - py::now() - device_ttl as f64).abs() < 9.0,
                    "its signature: {end}"
                );
            }

            // A program it allows still has to ask again after [portal].session_ttl.
            let back = "http://127.0.0.1:5999/callback";
            let made = json!({ "redirect_uris": [back] }).to_string();
            let made = remote.send("POST /portal/register", &made).await.body;
            let made: Value = serde_json::from_str(&made).unwrap();
            let who = format!("client_id={}&redirect_uri={back}", text(&made, "client_id"));
            let who = format!("{who}&resource=https://ai.t.ts.net/mcp");
            // The proof is the SHA-256 of 43 times "v".
            let proof = "S256&code_challenge=7w_YNF9DSfIdPf_pRjSq646_kPr-2-o9NAl16JGghdM";
            let page =
                format!("/portal/authorize?response_type=code&code_challenge_method={proof}&{who}");
            let code = signed_in.send(&format!("POST {page}"), "").await.place;
            let code = code.split(['=', '&']).nth(1).unwrap();
            let form = format!(
                "grant_type=authorization_code&code={code}&code_verifier={}&{who}",
                "v".repeat(43)
            );
            let made = remote.send("POST /portal/token", &form).await.body;
            let made: Value = serde_json::from_str(&made).unwrap();
            let program = text(&made, "access_token");
            let session_ttl = app.part::<Portal>().session_ttl;
            let stays = left("portal_session", program).await.0;
            assert_eq!(stays, session_ttl, "[portal].session_ttl for a program");
            let bearer: &'static str = format!("authorization: Bearer {program}").leak();
            for (end, want) in [("expires", 200), ("1", 401)] {
                let row = format!("WHERE id = '{}'", auth::hash(program));
                run(format!("UPDATE portal_session SET expires = {end} {row}")).await;
                let asks = owner.sending(bearer);
                let got = asks
                    .get("/portal/session?host=ai.t.ts.net/mcp")
                    .await
                    .status;
                let got = (got, signed_in.status().await);
                assert_eq!(got, (want, 200), "a program and its phone, expires = {end}");
            }

            let page = signed_in.allow(&other).await.1;
            assert!(
                page.contains("100.64.3.2 (-) is signed in."),
                "a second device: {page}"
            );
            let laptop = remote.with(&other.look().await.1);
            let page = laptop.get("/portal/devices").await.body;
            let counts =
                ["100.64.3.", "(this device)", "Sign out"].map(|text| page.matches(text).count());
            assert_eq!(counts, [2, 1, 2], "the list of devices: {page}");
            let page = laptop
                .enter(&format!("end={}", auth::hash(token)))
                .await
                .body;
            assert!(
                page.contains("The device is signed out."),
                "a lost phone: {page}"
            );
            assert_eq!(
                [signed_in.status().await, laptop.status().await],
                [401, 200],
                "a lost phone"
            );
            let locked = signed_in.get("/portal/devices").await;
            assert_eq!(
                (locked.status, locked.place.as_str()),
                (303, "/login"),
                "its list"
            );
            let annas = auth::hash("annas");
            let row = format!("'{annas}', '{annas}', '', 'anna.b', 'x', 9e9, 'a tablet'");
            run(format!("INSERT INTO portal_session VALUES ({row})")).await;
            let page = laptop.enter(&format!("end={annas}")).await.body;
            assert!(!page.contains("a tablet"), "another person's: {page}");
            assert_eq!(
                left("portal_session", "annas").await.1,
                "anna.b",
                "it stays"
            );

            let (waiting, _) = at("100.64.3.3").asks().await;
            let here = |uid| Client::new(&all, local(uid));
            for (what, by, want) in [
                ("nobody signed in", &remote, 303),
                (
                    "another machine's page",
                    &laptop.sending("origin: https://other.t.ts.net"),
                    401,
                ),
                ("a service", &here(850), 403),
                ("one who may not use the tools", &here(1001), 401),
                ("root, for whoever is at its forwarder", &here(0), 403),
                ("one PostgreSQL does not know", &here(1234), 403),
                (
                    "a website with this address",
                    &owner.sending("host: evil.example\norigin: http://evil.example"),
                    403,
                ),
                (
                    "another page here",
                    &owner.sending("origin: http://localhost:3000"),
                    403,
                ),
            ] {
                let (status, page) = by.allow(&waiting).await;
                assert_eq!(
                    (status, page.contains("is signed in")),
                    (want, false),
                    "{what}"
                );
                assert_eq!(waiting.look().await, nothing(200), "{what}");
            }
            // A program can write to this machine's own database, but not sign. What the shared one says counts.
            let zeros = format!("owner.{:032}", 0);
            for (login, want) in [("owner", if shared { 303 } else { 403 }), (&zeros, 403)] {
                let (planted, _) = at("100.64.3.12").asks().await;
                run(format!("UPDATE portal_code SET login = '{login}'")).await;
                assert_eq!(planted.look().await.0, want, "written, not signed: {login}");
            }

            let (asked, _) = at("100.64.3.4").asks().await;
            let (forged, _) = at("100.64.3.5").asks().await;
            let confirmed = auth::hash(asked.held().1);
            laptop
                .enter(&format!("number={}&allow={confirmed}", forged.number()))
                .await;
            assert_eq!(
                forged.look().await,
                nothing(200),
                "not the one that was confirmed"
            );
            let spent = remote
                .send("POST /portal/token", &format!("code={}", asked.number()))
                .await;
            assert_eq!(
                (spent.status, asked.look().await.0),
                (400, 200),
                "a number is no code"
            );
            run("UPDATE portal_code SET expires = expires - 601".into()).await;
            let page = laptop.allow(&asked).await.1;
            assert!(page.contains(unknown), "a number that ended: {page}");
            assert_eq!(asked.look().await, nothing(403), "it ends after 10 minutes");

            let mut many = vec![];
            for _ in 0..6 {
                many.push(at("100.64.3.6").asks().await.1.status);
            }
            assert_eq!(
                many,
                [303, 303, 303, 303, 303, 429],
                "one address gets five numbers"
            );
            let public = "tailscale-funnel-request: ?1";
            let websocket = "tailscale-funnel-request: ?1\nconnection: Upgrade\nupgrade: websocket";
            for (path, headers) in [
                ("/", public),
                ("/login", public),
                ("/v1", public),
                ("/v1/events/ws", websocket),
            ] {
                let got = laptop.sending(headers).get(path).await.status;
                assert_eq!(got, 403, "from the internet: {path}");
            }

            // The owner's browser has a page of another machine open, or a cookie from there.
            let request = "accept: text/html\norigin: https://other.t.ts.net";
            let picture = "accept: text/html\nsec-fetch-site: same-site\nsec-fetch-mode: no-cors";
            let session = &laptop.cookie;
            for (what, client, want) in [
                ("a request", laptop.sending(request), 401),
                ("a picture", laptop.sending(picture), 401),
                (
                    "a cookie more",
                    laptop.with(&format!("{session}; mios_portal=theirs")),
                    200,
                ),
                (
                    "only that one",
                    laptop.with(session.trim_start_matches("__Host-")),
                    401,
                ),
            ] {
                let got = client.get("/opens").await;
                assert_eq!((got.status, got.set.as_str()), (want, ""), "{what}");
            }

            // A copied cookie works on no other machine, before and after the sign-in.
            let (bound, _) = at("100.64.6.1").asks().await;
            let thief = at("100.64.6.2");
            let page = owner.allow(&bound).await.1;
            assert!(
                page.contains("phone (iOS) is signed in."),
                "a device with two addresses: {page}"
            );
            let got = thief.with(&bound.cookie).look().await;
            assert_eq!(
                got,
                nothing(403),
                "another machine with the cookie of a waiting device"
            );
            let mut sessions = vec![bound.look().await.1];
            if !shared {
                let form = "username=owner&password=planted+login";
                sessions.push(
                    at("100.64.6.1")
                        .send("POST /portal/login", form)
                        .await
                        .cookie,
                );
            }
            for session in &sessions {
                let own = [at("100.64.6.1"), at("fd7a:115c:a1e0::61")].map(|own| own.with(session));
                let got = [
                    own[0].status().await,
                    own[1].status().await,
                    thief.with(session).status().await,
                ];
                assert_eq!(
                    got,
                    [200, 200, 401],
                    "both addresses and a thief: {session}"
                );
            }

            // A program here that wrote the owner's address into the header itself.
            let (_held, program, uid) = connection(true);
            let claims = "x-forwarded-for: 100.64.4.6\nx-forwarded-proto: https";
            let (program, _) = Client::new(&all, program).sending(claims).asks().await;
            let page = owner
                .enter(&format!("number={}", program.number()))
                .await
                .body;
            let named = format!("<b>A program on this machine (uid {uid})</b>");
            let own = page.contains(&named) && !page.contains("100.64.4.6");
            assert!(own, "a program here with a forged address: {page}");

            let (anna, _) = at("100.64.3.7").asks().await;
            here(1007).allow(&anna).await;
            assert_eq!(anna.look().await.0, 303, "a person with a dot in the name");

            if !shared {
                // A program puts its own device behind the number on the owner's phone.
                let (victim, _) = at("100.64.3.8").asks().await;
                let (thief, _) = at("100.64.3.10").asks().await;
                let [number, secret] = [victim.number(), thief.held().1].map(auth::hash);
                let row = format!("WHERE code_hash = '{number}'");
                run(format!(
                    "UPDATE portal_code SET challenge = '{secret}' {row}"
                ))
                .await;
                let page = owner.allow(&victim).await.1;
                assert!(page.contains(unknown), "a thief behind the number: {page}");
                let got = thief.with(&of(&victim, &thief)).look().await;
                assert_eq!(got, nothing(200), "a thief behind the number");
                // What the key signs for a device is no login, though a lax decoder reads one.
                let read = "gHw5OTk5OTk5OTk5OTk5!!!";
                let signed = format!("anna|{read}.{}", &auth::signature(&app, "anna", read)[..32]);
                assert!(!portal::portal_token_ok(&app, Some(&signed)), "{signed}");
                // Every program on localhost gets the machine's own cookie from the browser, and can write its row.
                let copied = owner.clone().asks().await.0.cookie;
                let id = auth::hash(copied.split_once('=').unwrap().1);
                let row = format!("'{id}', '{id}', '', 'owner', '{}', 9e9", auth::hash("$y$x"));
                run(format!("INSERT INTO portal_session VALUES ({row})")).await;
                for cookie in [&copied, &format!("__Host-{copied}")] {
                    let got = remote.with(cookie).status().await;
                    assert_eq!(got, 401, "a planted row for {cookie}");
                }
            }

            for (enabled, want) in [(false, 401), (true, 200)] {
                run(format!(
                    "UPDATE account SET enabled = {enabled} WHERE name = 'owner'"
                ))
                .await;
                assert_eq!(laptop.status().await, want, "switched on: {enabled}");
            }
            // No answer from PostgreSQL lets nobody in.
            let silent = |client: &Client| Client {
                router: down.clone(),
                ..client.clone()
            };
            let got = [
                silent(&at("100.64.3.11")).asks().await.1.status,
                silent(&laptop).get("/portal/devices").await.status,
            ];
            assert_eq!(got, [503, 503], "no database: a number, the list");
            assert_eq!(
                silent(&phone).look().await,
                nothing(503),
                "no database: a look"
            );
            run("DELETE FROM portal_session; DELETE FROM portal_code".into()).await;
        }
    }
}
