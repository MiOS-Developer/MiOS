// AI-hint: The second step of the Portal's own sign-in, after the password: the code of the person's app, or a yes from one of their other MiOS screens.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, src/mios-rs/mios-agent-pipe/src/auth.rs, src/mios-rs/mios-agent-pipe/src/approvals.rs
use super::*;
use crate::routing::portal::Portal;
use axum::http::Method;

/// Holds the text of a sign-in whose password was right; `auth::own_cookie` gives its full name.
const COOKIE: &str = "mios_step";
/// How long the second step waits for the person, in seconds.
const STEP_S: u32 = 300;
const ENDED: &str = r#"<p>This sign-in ended. <a href="/login">Sign in again</a></p>"#;
const CHANGED: &str = r#"<p>Your password changed. <a href="/login">Sign in again</a></p>"#;

pub enum Need {
    /// The settings do not load: refuse.
    Unknown,
    /// The password alone signs in to the Portal.
    No,
    Yes(Arc<Settings>),
}

pub async fn portal_needs_second_factor(app: &Arc<App>) -> Need {
    match sign_in_settings(app).await {
        None => Need::Unknown,
        Some(settings)
            if settings.mode != "off" && settings.services.iter().any(|s| s == "portal") =>
        {
            Need::Yes(settings)
        }
        Some(_) => Need::No,
    }
}

fn no_answer() -> Response {
    auth::page(auth::NO_ANSWER, 503)
}

/// Sends a browser whose password was right on to its second step. `address` is the one its attempts are counted under;
/// the step continues only there, and while the password whose hash is `stored` is the person's.
pub async fn start_step(
    app: &Arc<App>,
    conn: &Parts,
    (user, stored): (&str, &str),
    place: &str,
    address: &str,
) -> Response {
    let token = random_text::<32>();
    let detail = json!({
        "where": place,
        "addresses": [auth::hash(address)],
        "approval": "",
        "password": auth::hash(stored),
    });
    let step = json!({
        "id": auth::hash(&token),
        "detail": py::dumps(&detail),
        "user": user,
        "expires": py::now() + f64::from(STEP_S),
    });
    let sql = "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES\
               \x20(%(id)s, '', %(detail)s, 'second-step', '', %(user)s, %(expires)s)";
    if auth::db(app, sql, Some(&step)).await.is_none() {
        return no_answer();
    }
    let mut response = auth::redirect("/portal/second-step");
    let name = auth::own_cookie(conn, COOKIE);
    let start = format!("{name}={token}; HttpOnly; Max-Age={STEP_S}");
    // A browser drops a __Host- cookie with any other path.
    auth::set_cookie(&mut response, conn, &start, "/", "strict");
    response
}

struct Step {
    /// The hash of its text.
    id: String,
    user: String,
    /// "where", "addresses", "password", and once other screens were asked "approval" and "number".
    detail: Value,
}

/// The step this browser is in: Some(None) when there is none (any more), None without an answer from the database.
async fn step_of(app: &Arc<App>, token: &str) -> Option<Option<Step>> {
    let id = auth::hash(token);
    let sql = "SELECT login, redirect_uri FROM portal_code WHERE code_hash = %(id)s AND resource = 'second-step'\
               \x20AND expires > %(now)s";
    let rows = auth::db(app, sql, Some(&json!({"id": id, "now": py::now()}))).await?;
    let read = |row: &Value| {
        Some(Step {
            id,
            user: text(row, "login").to_owned(),
            detail: py::loads(text(row, "redirect_uri")).ok()?,
        })
    };
    Some(rows.first().and_then(read))
}

async fn end(app: &Arc<App>, step: &Step) {
    let sql = "DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'second-step'";
    auth::db(app, sql, Some(&json!({ "id": step.id }))).await;
}

/// Logs the person in; `why` says what a dry run let pass.
async fn finish(app: &Arc<App>, conn: &Parts, step: &Step, address: &str, why: &str) -> Response {
    if !why.is_empty() {
        would_refuse(&step.user, why);
    }
    let sql =
        "SELECT password_hash FROM account WHERE name = %(user)s AND kind = 'user' AND enabled\
               \x20AND password_hash IS NOT NULL";
    let rows = auth::db(app, sql, Some(&json!({ "user": step.user }))).await;
    let Some(rows) = rows else {
        return no_answer();
    };
    let password = rows.first().map(|person| text(person, "password_hash"));
    let same = |password: &&str| step.detail["password"] == auth::hash(password);
    let Some(password) = password.filter(same) else {
        end(app, step).await;
        return auth::page(CHANGED, 403);
    };
    // As after the password alone, the login works on this device only.
    let (_, addresses) = auth::device(app, address).await;
    let (place, ttl) = (
        text(&step.detail, "where"),
        app.part::<Portal>().session_ttl,
    );
    let Some(token) = auth::log_in(app, &step.user, password, place, &addresses, ttl).await else {
        return no_answer();
    };
    end(app, step).await;
    connected(app, &step.user, "portal", "", "", place).await;
    let mut response = auth::welcome(conn, &token, ttl);
    auth::forget_cookie(&mut response, conn, COOKIE);
    response
}

/// Asks for the code of the person's app, or asks their other screens and shows the number to choose there. In a dry run
/// a no lets in too, and the log says so.
pub(super) async fn second_step(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, body) = request.into_parts();
    let token = auth::cookie(&conn, &auth::own_cookie(&conn, COOKIE)).unwrap_or_default();
    let need = portal_needs_second_factor(&app).await;
    let step = match token.as_str() {
        "" => Some(None),
        token => step_of(&app, token).await,
    };
    let (dry, needed) = match &need {
        Need::Unknown => return no_answer(),
        Need::No => (false, false),
        Need::Yes(settings) => (settings.mode == "dry-run", true),
    };
    let Some(step) = step else {
        return no_answer();
    };
    let address = auth::counted_address(&conn).await;
    let from = Value::from(auth::hash(&address));
    let here = |step: &Step| {
        let addresses = step.detail["addresses"].as_array();
        addresses.is_some_and(|addresses| addresses.contains(&from))
    };
    let Some(mut step) = step.filter(here) else {
        return auth::page(ENDED, 403);
    };
    let form = match conn.method {
        Method::POST if !auth::own_page(&conn) => {
            return auth::page("<p>Another page may not answer for you.</p>", 403);
        }
        Method::POST => match auth::form(&conn, body).await {
            Ok(form) => form,
            Err(refused) => return refused,
        },
        _ => HashMap::new(),
    };
    if !needed {
        return finish(&app, &conn, &step, &address, "").await;
    }
    let mut told = String::new();
    if let Some(code) = form.get("code") {
        if auth::too_many_attempts(&app, &address) {
            return too_many();
        }
        if totp_ok(&app, &step.user, code).await {
            auth::forgive_attempts(&app, &address);
            return finish(&app, &conn, &step, &address, "").await;
        }
        if dry {
            return finish(&app, &conn, &step, &address, "a wrong code").await;
        }
        told = "<p><b>That code is not right.</b></p>".into();
    } else if form.contains_key("ask") && text(&step.detail, "approval").is_empty() {
        let asked = Asked {
            user: &step.user,
            service: "portal",
            rhost: &address, // the kernel's word: a program here may claim to be any device
            tty: "",
            numbers: true,
        };
        match open_request(&app, asked).await {
            Ok((id, number)) => {
                step.detail["approval"] = id.into();
                step.detail["number"] = number.into();
                let values = json!({"id": step.id, "detail": py::dumps(&step.detail)});
                let sql =
                    "UPDATE portal_code SET redirect_uri = %(detail)s WHERE code_hash = %(id)s\
                           \x20AND resource = 'second-step'";
                if auth::db(&app, sql, Some(&values)).await.is_none() {
                    return no_answer();
                }
            }
            Err(why) if dry => return finish(&app, &conn, &step, &address, &why).await,
            Err(why) => {
                let why = auth::escape(why.strip_prefix("refused ").unwrap_or(&why));
                told = format!("<p><b>Your other screens cannot be asked now: {why}</b></p>");
            }
        }
    } else if form.contains_key("skip") && dry {
        return finish(&app, &conn, &step, &address, "no second factor was given").await;
    }
    let approval = text(&step.detail, "approval");
    if approval.is_empty() {
        return auth::page(&choose_page(&told, dry), 200);
    }
    match answer_of(&app, approval).await {
        None => no_answer(),
        Some("allow") => finish(&app, &conn, &step, &address, "").await,
        Some("") => {
            let mut response = auth::page(&number_page(text(&step.detail, "number")), 200);
            let again = header::HeaderValue::from_static("3");
            response.headers_mut().insert(header::REFRESH, again);
            response
        }
        Some(said) if dry => {
            let why = format!("the other screen said {said}");
            finish(&app, &conn, &step, &address, &why).await
        }
        Some(_) => {
            end(&app, &step).await;
            auth::page(
                r#"<p>Your other screen did not allow this sign-in. <a href="/login">Sign in again</a></p>"#,
                403,
            )
        }
    }
}

pub(super) fn too_many() -> Response {
    let minutes = auth::ATTEMPTS_S / 60;
    let text = format!("<p>Too many attempts. Try again in {minutes} minutes.</p>");
    auth::page(&text, 429)
}

fn choose_page(told: &str, dry: bool) -> String {
    let skip = match dry {
        true => {
            r#"<form method="post"><button name="skip" value="1">Continue without (dry run: this would be refused)</button></form>"#
        }
        false => "",
    };
    format!(
        "<h1>One more step</h1><p>Your password was right. Now one of these:</p>{told}\
         <form method=\"post\"><label>The code of your app: <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\"\
         \x20autofocus></label> <button>Sign in</button></form>\
         <form method=\"post\"><button name=\"ask\" value=\"1\">Ask my other MiOS screens instead</button></form>{skip}\
         <p>A FIDO2 key works at the machine it is plugged into, not here.</p>"
    )
}

fn number_page(number: &str) -> String {
    let number = auth::escape(number);
    format!(
        "<h1 style=\"font-size:4em\">{number}</h1><p>Someone typed your password correctly: you. Choose \
         <b>{number}</b> on another MiOS screen of yours, where you are signed in. This page then \
         continues by itself.</p>"
    )
}
