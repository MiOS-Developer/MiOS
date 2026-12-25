// AI-hint: Someone typed a person's password correctly, and one of their other MiOS screens says yes or no: the requests PAM and the Portal open, their answers, and the notices of new connections.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/pam/pam_mios_approve.c, usr/lib/systemd/system/mios-sign-in.socket, usr/share/mios/mios.toml [security.sign_in]
//! A request waits in portal_code, like a device's number, with the two digits the sign-in shows. The person picks the same
//! two out of three on an unlocked desktop of theirs; a wrong pick is a no, so guessing does not work twice. Only a
//! confirmed save counts, and no answer at all is a no. Only root opens requests, and the kernel says who is root.
use crate::{
    app::{App, Part},
    auth::{self, NO_STORE},
    ctx,
    kernel::config::{self, TierDirs},
    py,
    routing::portal_person,
};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, request::Parts},
    response::Response,
    routing::{get, post},
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use mios_runtime::shared::mios_sign_in::{self, Settings};
use rand::Rng;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

mod codes;
mod desktop;
mod step;
#[cfg(test)]
pub(crate) mod testing;

pub use codes::totp_ok;
pub use step::{portal_needs_second_factor, start_step, Need};

/// How long read settings count.
const SETTINGS_FOR: Duration = Duration::from_secs(10);
/// How long a connection notice stays to be seen, in seconds.
const CONNECTION_S: f64 = 86400.0;
const POLL: Duration = Duration::from_secs(1);
/// The most of a posted form that is read.
const FORM_BYTES: usize = 8192;

#[derive(Default)]
pub struct Approvals {
    settings: Mutex<Option<(Instant, Option<Arc<Settings>>)>>,
    codes: Arc<codes::Codes>,
    desktops: desktop::Desktops,
}

impl Part for Approvals {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [security.sign_in] of the vendor and host tiers, checked; None when it does not load or does not say something MiOS can
/// build, which every caller takes as "refuse".
pub async fn sign_in_settings(app: &Arc<App>) -> Option<Arc<Settings>> {
    let part = app.part::<Approvals>();
    if let Some((read, settings)) = &*held(&part.settings) {
        if read.elapsed() < SETTINGS_FOR {
            return settings.clone();
        }
    }
    let tiers = TierDirs::of(app);
    let read = tokio::task::spawn_blocking(move || {
        let base = config::lower_tiers(&tiers).map_err(|why| why.to_string())?;
        let base = toml::Value::try_from(base).map_err(|why| why.to_string())?;
        mios_sign_in::settings(&base).map_err(|why| why.to_string())
    });
    let settings = match read.await.unwrap_or_else(|why| Err(why.to_string())) {
        Ok(settings) => Some(Arc::new(settings)),
        Err(why) => {
            crate::error!(
                "sign-in: [security.sign_in] does not load ({why}); every second factor is refused"
            );
            None
        }
    };
    *held(&part.settings) = Some((Instant::now(), settings.clone()));
    settings
}

/// In a dry run a sign-in without a second factor goes on, and only the log says what would have happened.
pub fn would_refuse(user: &str, why: &str) {
    crate::warning!(
        "sign-in (dry run): this Portal sign-in of {} would have been refused: {why}",
        py::repr_str(user)
    );
}

/// `secrets.token_urlsafe(N)`
fn random_text<const N: usize>() -> String {
    let mut bytes = [0; N];
    rand::rngs::OsRng.fill(&mut bytes[..]);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn text<'a>(row: &'a Value, column: &str) -> &'a str {
    row[column].as_str().unwrap_or_default()
}

/// The posted fields, empty ones too.
async fn form(conn: &Parts, body: Body) -> Result<HashMap<String, String>, Response> {
    let body = auth::whole(conn, body).await?;
    let start = &body[..body.len().min(FORM_BYTES)];
    Ok(auth::fields(&String::from_utf8_lossy(start)))
}

// ---- requests ----------------------------------------------------------------------------------

/// Who asks to sign in, and where.
struct Asked<'a> {
    user: &'a str,
    service: &'a str,
    rhost: &'a str,
    tty: &'a str,
    /// Whether the sign-in can show a number.
    numbers: bool,
}

/// The id and number of a new request, or why there is none: "unavailable" or "refused ...".
async fn open_request(app: &Arc<App>, asked: Asked<'_>) -> Result<(String, String), String> {
    let refused = |why: &str| Err(format!("refused {why}"));
    let unavailable = || "unavailable".to_owned();
    let Asked {
        user,
        service,
        rhost,
        tty,
        numbers,
    } = asked;
    let Some(settings) = sign_in_settings(app).await else {
        return refused("the sign-in settings do not load");
    };
    if settings.mode == "off" {
        return refused("the second factor is off on this machine ([security.sign_in].mode)");
    }
    if !settings.methods.contains(&"approval") {
        return refused("approval is not a method here");
    }
    if !numbers && !settings.approval_without_number {
        return refused(
            "a sign-in that cannot show a number is not asked (approval_without_number = false)",
        );
    }
    let name = user.to_owned();
    let uid = tokio::task::spawn_blocking(move || portal_person::uid_of(&name)).await;
    // A person of the login database may have no account on this machine.
    if uid
        .map_err(|_| unavailable())?
        .is_some_and(|uid| uid < auth::OWNER_UID)
    {
        return refused("not a person's account");
    }
    let sql = "SELECT client_id FROM portal_code WHERE resource = 'desktop' AND login = %(user)s AND expires > %(now)s";
    let screens = json!({"user": user, "now": py::now()});
    let screens = auth::db(app, sql, Some(&screens)).await;
    // Nobody could answer: say so at once instead of waiting for the time to run out.
    if screens.ok_or_else(unavailable)?.is_empty() {
        return refused("no MiOS screen of yours is open and unlocked");
    }
    let device = place(app, service, rhost, tty).await;
    let id = random_text::<24>();
    let number = match numbers {
        true => rand::rngs::OsRng.gen_range(10..100).to_string(),
        false => String::new(),
    };
    let (machine, now) = (crate::host_guard::hostname(), py::now());
    let source = match rhost {
        "" => format!("{machine}:{service}:{tty}"),
        rhost => rhost.to_owned(),
    };
    let detail = json!({"user": user, "service": service, "machine": machine, "device": device, "at": now,
                        "numbers": numbers});
    let old = "DELETE FROM portal_code WHERE expires < %(now)s";
    auth::db(app, old, Some(&json!({ "now": now }))).await;
    let request = json!({
        "id": auth::hash(&id),
        "source": source,
        "detail": py::dumps(&detail),
        "number": number,
        "now": now,
        "expires": now + settings.approval_timeout_s as f64,
        "most": settings.approval_max_pending,
    });
    let made = auth::db(
        app,
        "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires)\
         \x20SELECT %(id)s, %(source)s, %(detail)s, 'approval', %(number)s, '', %(expires)s\
         \x20WHERE (SELECT count(*) FROM portal_code WHERE resource = 'approval' AND client_id = %(source)s AND login = ''\
         \x20AND expires > %(now)s) < %(most)s RETURNING code_hash",
        Some(&request),
    );
    match made.await.ok_or_else(unavailable)?.is_empty() {
        true => refused("too many sign-ins are waiting from this source"),
        false => Ok((id, number)),
    }
}

/// What a person reads about where a sign-in comes from.
async fn place(app: &Arc<App>, service: &str, rhost: &str, tty: &str) -> String {
    match (rhost, tty) {
        ("", "") => format!("this machine ({service})"),
        ("", tty) => format!("this machine ({tty})"),
        (rhost, _) => auth::device(app, rhost).await.0,
    }
}

/// "allow", "deny", "timeout", "" while it waits, or None without an answer from the database. A request that ended takes
/// itself out.
async fn answer_of(app: &Arc<App>, id: &str) -> Option<&'static str> {
    let this = json!({ "id": auth::hash(id) });
    let sql = "SELECT login, expires, redirect_uri FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval'";
    let rows = auth::db(app, sql, Some(&this)).await?;
    let Some(row) = rows.first() else {
        return Some("deny");
    };
    let said = match text(row, "login").split(':').next() {
        Some("allow") => "allow",
        Some("deny") => "deny",
        _ if row["expires"].as_f64().is_some_and(|end| end > py::now()) => return Some(""),
        _ => "timeout",
    };
    let sql = "DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval' RETURNING code_hash";
    if auth::db(app, sql, Some(&this)).await?.is_empty() {
        return Some("deny"); // someone else took this answer: one yes lets one sign-in in
    }
    if said == "allow" {
        // RDP and VNC have no session phase of their own in PAM, so their allowed sign-in is their connection notice.
        let detail = py::loads(text(row, "redirect_uri")).unwrap_or_default();
        let said = ["user", "service", "device"].map(|name| detail[name].as_str());
        if let [Some(user), Some(service), Some(device)] = said {
            let mut known = mios_sign_in::PAM_SERVICES.iter();
            if known.any(|known| known.name == service && known.one_field) {
                connected(app, user, service, "", "", device).await;
            }
        }
    }
    Some(said)
}

/// A connection notice for the person's other screens; without `device` it is found from the rest. False when there is
/// none, or it was not saved.
pub async fn connected(
    app: &Arc<App>,
    user: &str,
    service: &str,
    rhost: &str,
    tty: &str,
    device: &str,
) -> bool {
    let settings = sign_in_settings(app).await;
    if !settings.is_some_and(|settings| settings.mode != "off" && settings.notify_connections) {
        return false;
    }
    let device = match device {
        "" => place(app, service, rhost, tty).await,
        device => device.to_owned(),
    };
    let (machine, now) = (crate::host_guard::hostname(), py::now());
    let detail =
        json!({"user": user, "service": service, "machine": machine, "device": device, "at": now});
    let notice = json!({
        "id": auth::hash(&random_text::<24>()),
        "machine": machine,
        "detail": py::dumps(&detail),
        "user": user,
        "expires": now + CONNECTION_S,
    });
    let sql = "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES\
               \x20(%(id)s, %(machine)s, %(detail)s, 'connection', '', %(user)s, %(expires)s)";
    auth::db(app, sql, Some(&notice)).await.is_some()
}

// ---- PAM's side --------------------------------------------------------------------------------

fn plain(text: &str, status: u16) -> Response {
    let kind = (header::CONTENT_TYPE, "text/plain; charset=utf-8");
    auth::respond(status, &[kind, NO_STORE], format!("{text}\n"))
}

/// The form of a request on a unix socket whose peer the kernel says is root; never one from the tailnet.
async fn roots_form(request: Request) -> Result<HashMap<String, String>, Response> {
    let (conn, body) = request.into_parts();
    let scope = auth::scope(&conn);
    let root = scope.peercred.is_some_and(|(_pid, uid, _gid)| uid == 0);
    if scope.tailnet || !scope.is_unix_socket || !root {
        return Err(plain("refused root only", 403));
    }
    form(&conn, body).await
}

fn field<'a>(form: &'a HashMap<String, String>, name: &str) -> &'a str {
    form.get(name).map_or("", String::as_str)
}

async fn pam_open(State(app): State<Arc<App>>, request: Request) -> Result<Response, Response> {
    let form = roots_form(request).await?;
    let asked = Asked {
        user: field(&form, "user"),
        service: field(&form, "service"),
        rhost: field(&form, "rhost"),
        tty: field(&form, "tty"),
        numbers: field(&form, "numbers") != "0",
    };
    let answer = match open_request(&app, asked).await {
        Ok((id, number)) if number.is_empty() => format!("ok {id} -"),
        Ok((id, number)) => format!("ok {id} {number}"),
        Err(why) if why.starts_with("refused") => why,
        Err(_) => "refused the login database does not answer".into(),
    };
    Ok(plain(&answer, 200))
}

async fn pam_wait(State(app): State<Arc<App>>, request: Request) -> Result<Response, Response> {
    let form = roots_form(request).await?;
    let wait = sign_in_settings(&app).await;
    let wait = wait.map_or(0, |settings| settings.approval_timeout_s.unsigned_abs()) + 2;
    let end = Instant::now() + Duration::from_secs(wait);
    while Instant::now() < end {
        match answer_of(&app, field(&form, "id")).await {
            None => return Ok(plain("unavailable", 200)),
            Some("") => tokio::time::sleep(POLL).await,
            Some(said) => return Ok(plain(said, 200)),
        }
    }
    Ok(plain("timeout", 200))
}

async fn pam_connected(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Response, Response> {
    let form = roots_form(request).await?;
    let [user, service, rhost, tty] =
        ["user", "service", "rhost", "tty"].map(|name| field(&form, name));
    connected(&app, user, service, rhost, tty, "").await;
    Ok(plain("ok", 200))
}

/// Python's `approval_router`, and /portal/second-step.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/portal/approvals", get(desktop::list))
        .route("/portal/approvals/open", post(pam_open))
        .route("/portal/approvals/wait", post(pam_wait))
        .route("/portal/approvals/connected", post(pam_connected))
        .route("/portal/approvals/answer", post(desktop::answer))
        .route("/portal/sign-in/second-factor", post(codes::sync))
        .route("/portal/second-factor", get(codes::page).post(codes::page))
        .route(
            "/portal/second-step",
            get(step::second_step).post(step::second_step),
        )
}
