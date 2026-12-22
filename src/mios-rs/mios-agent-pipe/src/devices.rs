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
        header::{CACHE_CONTROL, COOKIE as COOKIE_HEADER, HOST, LOCATION, REFRESH, SET_COOKIE},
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

/// The fields of a query or a form; the last one of a name counts, and an empty one is left out.
fn fields(text: &str) -> HashMap<String, String> {
    let Ok(mut url) = reqwest::Url::parse("http://localhost/") else {
        return HashMap::new();
    };
    url.set_query(Some(text));
    url.query_pairs()
        .into_owned()
        .filter(|(_, value)| !value.is_empty())
        .collect()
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
        let from = fields(parts.uri.query().unwrap_or_default()).remove("from");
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
    let name = auth::own_cookie(parts, COOKIE);
    let headers = parts.headers.get_all(COOKIE_HEADER).iter();
    let found = headers
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|part| part.split_once('='))
        .rfind(|(key, _)| key.trim() == name)
        .map(|(_, value)| value.trim())
        .unwrap_or_default();
    let (number, secret) = found.split_once('.').unwrap_or((found, ""));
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
    if !whole || secret.is_empty() || !auth::for_this_device(app, parts, secret).await {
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
        if in_front(&app, &parts).await.is_none() {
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
    let rows = if auth::for_this_device(&app, &parts, &secret).await {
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
async fn in_front(app: &Arc<App>, parts: &Parts) -> Option<u32> {
    // A website can give its own name this machine's address. The browser then takes that site for the Portal.
    let host = auth::url_hostname(&format!("//{}", header(parts, HOST.as_str())))?;
    if !auth::LOOPBACK.contains(&host.as_str()) || !auth::own_page(parts) {
        return None;
    }
    let (found, allowed) = auth::local_caller(app, parts).await;
    let (uid, _) = found.filter(|_| allowed == Some(true))?;
    (uid >= auth::OWNER_UID).then_some(uid)
}

/// Whose devices these are: the name of the person who signed in, or of the one in front of this machine, who needs no
/// password. "" for nobody, None when PostgreSQL gives no answer.
async fn person(app: &Arc<App>, parts: &Parts) -> Option<String> {
    let found = if auth::scope(parts).tailnet {
        auth::signed_in(app, parts).await?
    } else {
        let Some(uid) = in_front(app, parts).await else {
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
        let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        fields(&String::from_utf8_lossy(&body))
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
mod tests {
    use super::*;

    // The pages are what the Python module makes from the same values.
    #[test]
    fn the_pages_escape_what_others_wrote() {
        let page = number_page(
            "012345",
            "https://portal.t.ts.net/",
            "bl&de",
            8700,
            Some("https://blade.t.ts.net/portal/devices?from=open-webui"),
        );
        assert_eq!(
            page,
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
        let page = list_page("o'neil", "<phone> is signed in.", "", &rows, &["b".into()]);
        assert_eq!(
            page,
            r#"<h1>Devices of o&#x27;neil</h1><p>&lt;phone&gt; is signed in.</p><form method="post"><label>Number on the new device: <input name="number" inputmode="numeric" autocomplete="off" required></label> <button>Continue</button></form><h2>Signed in</h2><ul><li><form method="post">A device without a name, until 15 January 2027 <button name="end" value="a">Sign out</button></form></li><li><form method="post">P&amp;C (this device), until 14 November 2023 <button name="end" value="b">Sign out</button></form></li></ul><p><a href="/">Back to the Portal</a></p>"#
        );
        assert!(list_page("a", "", "", &[], &[]).contains("<ul><li>None</li></ul>"));
    }

    fn request(host: &str, path: &str, cookie: &str) -> Parts {
        let scope = auth::Scope {
            scheme: "https".into(),
            tailnet: true,
            ..auth::Scope::default()
        };
        let request = Request::builder()
            .uri(path)
            .header(HOST, host)
            .header(COOKIE_HEADER, cookie)
            .extension(scope);
        request
            .body(axum::body::Body::empty())
            .unwrap()
            .into_parts()
            .0
    }

    #[test]
    fn the_same_tab_only_goes_to_configured_places() {
        let app = |tailnet: &str, node: &str| {
            let env = [
                ("MIOS_DEVICE_APPROVAL_TAILNET", tailnet),
                ("MIOS_DEVICE_APPROVAL_NODE", node),
            ];
            App::for_test("", &env)
        };
        let owui = request("Open-WebUI.t.ts.net", "/portal/device", "");
        let back = request(
            "blade.t.ts.net",
            "/portal/devices?from=x&from=open-webui",
            "",
        );
        let good = app(" T.ts.net ", "blade");
        assert_eq!(
            same_tab_url(&good, &owui, false).as_deref(),
            Some("https://blade.t.ts.net/portal/devices?from=open-webui")
        );
        assert_eq!(
            same_tab_url(&good, &back, true).as_deref(),
            Some("https://open-webui.t.ts.net/portal/device")
        );
        assert_eq!(same_tab_url(&good, &back, false), None);
        assert_eq!(same_tab_url(&good, &owui, true), None);
        let elsewhere = request("blade.t.ts.net", "/portal/devices?from=https://evil", "");
        assert_eq!(same_tab_url(&good, &elsewhere, true), None);
        // The shared name only counts with a shared login database.
        for (tailnet, node) in [
            ("", "blade"),
            ("t.example", "blade"),
            ("a.b.ts.net", "blade"),
            ("t.ts.net", ""),
            ("t.ts.net", "portal"),
            ("t.ts.net", "open-webui"),
            ("t.ts.net", "-x"),
        ] {
            assert_eq!(
                same_tab_url(&app(tailnet, node), &owui, false),
                None,
                "{tailnet} {node}"
            );
        }
        let mut plain = request("open-webui.t.ts.net", "/portal/device", "");
        plain.extensions.insert(auth::Scope {
            scheme: "http".into(),
            tailnet: true,
            ..auth::Scope::default()
        });
        assert_eq!(same_tab_url(&good, &plain, false), None);
    }

    #[test]
    fn the_cookie_and_the_form_are_read_as_browsers_write_them() {
        let cookie = |text| request_cookie(&request("h", "/", text));
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            cookie("a=b; __Host-mios_device=012345.s~1.2; c=d"),
            pair("012345", "s~1.2")
        );
        assert_eq!(cookie("mios_device=012345.s"), pair("", ""));
        let form = fields("number=012+345&number=1%262&allow=&end=%C3%A9#x");
        assert_eq!(
            (form["number"].as_str(), form["end"].as_str()),
            ("1&2", "é#x")
        );
        assert!(!form.contains_key("allow"));
    }

    /// Run it with a new, empty database: it makes the tables of mios.toml there.
    #[tokio::test]
    #[ignore = "needs a PostgreSQL superuser in MIOS_TEST_PG (host=... port=... user=... dbname=...)"]
    async fn a_device_gets_in_once_and_only_after_the_person_allowed_it() {
        use axum::body::Body;
        use tower::ServiceExt;
        let url = std::env::var("MIOS_TEST_PG").unwrap();
        let (sql, link) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(link);
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let toml: toml::Table = std::fs::read_to_string(file).unwrap().parse().unwrap();
        for part in ["tables", "additions"] {
            sql.batch_execute(toml["shared_login"][part].as_str().unwrap())
                .await
                .unwrap();
        }
        let owner = "INSERT INTO account (name, uid, is_admin, password_hash) VALUES ('owner', 1000, true, '$y$x')";
        sql.batch_execute(owner).await.unwrap();
        let config: tokio_postgres::Config = url.parse().unwrap();
        let tokio_postgres::config::Host::Tcp(host) = &config.get_hosts()[0] else {
            panic!("a TCP address")
        };
        let port = config.get_ports()[0].to_string();
        let env = [
            ("MIOS_PGVECTOR_HOST", host.as_str()),
            ("MIOS_PORTS_PGVECTOR", port.as_str()),
            ("MIOS_PGVECTOR_USER", config.get_user().unwrap()),
            ("MIOS_PGVECTOR_DB", config.get_dbname().unwrap()),
        ];
        for shared in [true, false] {
            let app = App::for_test("[portal]\ndevice_ttl = 7776000", &env);
            let servers = if shared {
                vec![url.clone()]
            } else {
                Vec::new()
            };
            app.preset(shared_login::SharedLogin {
                servers: servers.into(),
            });
            let send = |method: &str, path: &str, cookie: &str, body: &str| {
                let mut request = request("portal.t.ts.net", path, cookie);
                request.method = method.parse().unwrap();
                let origin = HeaderValue::from_static("https://portal.t.ts.net");
                request.headers.insert("origin", origin);
                let scope: &mut auth::Scope = request.extensions.get_mut().unwrap();
                scope.client = "100.64.3.1".into();
                scope.server = Some(([127, 0, 0, 1], 1).into());
                scope.peer = Some(([127, 0, 0, 1], 2).into());
                let request = Request::from_parts(request, Body::from(body.to_owned()));
                let answer = router().with_state(app.clone()).oneshot(request);
                async {
                    let (parts, body) = answer.await.unwrap().into_parts();
                    let body = axum::body::to_bytes(body, 99999).await.unwrap();
                    let cookie = parts.headers.get(SET_COOKIE).map(|c| c.to_str().unwrap());
                    let cookie = cookie.unwrap_or_default().split(';').next().unwrap();
                    let body = String::from_utf8(body.to_vec()).unwrap();
                    (parts.status.as_u16(), cookie.to_owned(), body)
                }
            };
            let laptop = auth::log_in(&app, "owner", "$y$x", "laptop", &[], 3600)
                .await
                .unwrap();
            let laptop = format!("__Host-mios_portal={laptop}");
            let enter =
                |body: String| send("POST", "/portal/devices", &laptop, Box::leak(body.into()));

            let (status, phone, _) = send("POST", "/portal/device", "", "").await;
            assert_eq!(status, 303);
            let number = phone.split_once('=').unwrap().1.split_once('.').unwrap().0;
            let (status, cookie, _) = send("POST", "/portal/device", &phone, "").await;
            assert_eq!(
                (status, cookie.as_str()),
                (303, ""),
                "it goes on with its number"
            );
            let (status, _, page) = send("GET", "/portal/device", &phone, "").await;
            assert_eq!(status, 200);
            assert!(page.contains(&format!("{} {}", &number[..3], &number[3..])));

            let page = enter(format!("number={number}")).await.2;
            assert!(page.contains("Sign in this device?"), "{page}");
            assert_eq!(
                send("GET", "/portal/device", &phone, "").await.0,
                200,
                "not allowed yet"
            );
            let waiting = auth::hash(phone.split_once('.').unwrap().1);
            let page = enter(format!("number={number}&allow={}", auth::hash("another")))
                .await
                .2;
            assert!(page.contains("No device shows this number"));
            let page = enter(format!("number={number}&allow={waiting}")).await.2;
            assert!(page.contains("127.0.0.1 is signed in."), "{page}");
            let other = format!("__Host-{COOKIE}={number}.other");
            assert_eq!(send("GET", "/portal/device", &other, "").await.0, 403);
            let (status, session, _) = send("GET", "/portal/device", &phone, "").await;
            assert_eq!(status, 303);
            assert_eq!(
                send("GET", "/portal/device", &phone, "").await.0,
                403,
                "a number works once"
            );
            let late = request("portal.t.ts.net", "/portal/device", &phone);
            let late = Request::from_parts(late, Body::empty());
            let late = router()
                .with_state(app.clone())
                .oneshot(late)
                .await
                .unwrap();
            assert!(!late.headers().contains_key(REFRESH), "it stops looking");

            let page = send("GET", "/portal/devices", &session, "").await.2;
            assert_eq!(page.matches("Sign out").count(), 2, "{page}");
            assert_eq!(page.matches("(this device)").count(), 1);
            let lost = auth::hash(session.split_once('=').unwrap().1);
            assert!(enter(format!("end={lost}"))
                .await
                .2
                .contains("The device is signed out."));
            assert_eq!(send("GET", "/portal/devices", &session, "").await.0, 303);

            // Any program can write to this machine's own database, but not sign.
            let (_, phone, _) = send("POST", "/portal/device", "", "").await;
            let forged = "UPDATE portal_code SET login = 'owner'";
            sql.batch_execute(forged).await.unwrap();
            let want = if shared { 303 } else { 403 };
            assert_eq!(send("GET", "/portal/device", &phone, "").await.0, want);
            let many = futures_util::future::join_all(
                (0..4).map(|_| send("POST", "/portal/device", "", "")),
            );
            let refused = many.await.iter().filter(|answer| answer.0 == 429).count();
            assert_eq!(refused, 1, "one address gets five numbers");
            sql.batch_execute("DELETE FROM portal_session; DELETE FROM portal_code")
                .await
                .unwrap();
        }
    }
}
