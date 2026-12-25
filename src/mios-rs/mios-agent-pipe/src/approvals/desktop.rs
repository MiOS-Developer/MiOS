// AI-hint: The desktop's side of a sign-in request: what the dialog of an unlocked desktop shows its own person, their answer, and the remote logins logind reports.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, usr/share/mios/quickshell/ApprovalPrompt.qml, src/mios-rs/mios-agent-pipe/src/approvals.rs
use super::*;
use crate::{dock_pins, host_guard::hostname};
use sha2::{Digest, Sha256};
use std::{process::Stdio, sync::Weak};

/// An unlocked desktop that has not looked for this many seconds cannot answer.
const DESKTOP_S: u64 = 15;
const LOGINCTL: Duration = Duration::from_secs(3);
const LOOK_AGAIN: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct Desktops {
    /// Whether a person's desktop is open, and when this Portal last told the database.
    said: Mutex<HashMap<String, (bool, Instant)>>,
    /// The logind sessions that were looked at.
    seen: Mutex<HashSet<String>>,
    watch: Mutex<Option<ctx::Owned<()>>>,
}

// ---- logind ------------------------------------------------------------------------------------

/// Its output, "" when it fails or takes too long.
async fn loginctl(app: &App, args: &[&str]) -> String {
    let mut command = tokio::process::Command::new("loginctl");
    command
        .args(args)
        .envs(app.env())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(LOGINCTL, command.output()).await {
        Ok(Ok(done)) if done.status.success() => String::from_utf8_lossy(&done.stdout).into(),
        _ => String::new(),
    }
}

async fn properties(app: &App, session: &str, names: &[&str]) -> HashMap<String, String> {
    let mut args = vec!["show-session", session];
    args.extend(names.iter().flat_map(|name| ["-p", name]));
    let text = loginctl(app, &args).await;
    let pairs = text.lines().filter_map(|line| line.split_once('='));
    pairs
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// Whether this person has a desktop on this machine that is open and not locked: only there a request is shown.
pub(super) async fn unlocked(app: &App, uid: u32) -> bool {
    let uid = uid.to_string();
    for line in loginctl(app, &["list-sessions", "--no-legend"])
        .await
        .lines()
    {
        let mut parts = line.split_whitespace();
        let (Some(session), Some(owner)) = (parts.next(), parts.next()) else {
            continue;
        };
        if owner != uid {
            continue;
        }
        let found = properties(app, session, &["LockedHint", "Active", "Type", "Remote"]).await;
        let is = |name: &str, value: &str| found.get(name).is_some_and(|have| have == value);
        if (is("Type", "wayland") || is("Type", "x11"))
            && is("Remote", "no")
            && is("Active", "yes")
            && is("LockedHint", "no")
        {
            return true;
        }
    }
    false
}

/// SSH, whose public keys pass no PAM of MiOS, and other remote logins are seen through logind.
fn watch_sessions(app: &Arc<App>) {
    let part = app.part::<Approvals>();
    let mut watch = held(&part.desktops.watch);
    if watch.as_ref().is_some_and(|watch| !watch.is_finished()) {
        return;
    }
    let app: Weak<App> = Arc::downgrade(app); // the App holds this task
    *watch = Some(ctx::spawn_owned(async move {
        let mut first = true;
        while let Some(app) = app.upgrade() {
            watch_once(&app, first).await;
            drop(app);
            first = false;
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }));
}

/// Notes every remote session that appeared since the last look. The first look only learns what is there.
pub(super) async fn watch_once(app: &Arc<App>, first: bool) {
    let part = app.part::<Approvals>();
    for line in loginctl(app, &["list-sessions", "--no-legend"])
        .await
        .lines()
    {
        let Some(session) = line.split_whitespace().next() else {
            continue;
        };
        if !held(&part.desktops.seen).insert(session.to_owned()) || first {
            continue;
        }
        let found = properties(app, session, &["Remote", "Service", "Name", "RemoteHost"]).await;
        let of = |name: &str| found.get(name).map_or("", String::as_str);
        if of("Remote") == "yes" {
            let service = found.get("Service").map_or("remote", String::as_str);
            connected(app, of("Name"), service, of("RemoteHost"), "", "").await;
        }
    }
}

// ---- the dialog --------------------------------------------------------------------------------

/// User number and name of the account whose desktop on this machine asks about its own person. The kernel says who.
async fn person(conn: &Parts) -> Option<(u32, String)> {
    let scope = auth::scope(conn);
    // A website can give its own name this machine's address, and the person's browser would then answer for them. The
    // dialog asks 127.0.0.1 itself, and no website's page may ask at all.
    let sent = |name: &str| auth::header_text(&conn.headers, name).unwrap_or_default();
    let ours = |host: Option<String>| host.is_some_and(|h| auth::LOOPBACK.contains(&h.as_str()));
    let origin = sent("origin");
    let from = auth::Url::of(&origin);
    let a_page = !origin.is_empty() && ["", "http", "https"].contains(&from.scheme.as_str());
    if scope.tailnet
        || !ours(auth::url_hostname(&format!("//{}", sent("host"))))
        || a_page && !ours(from.hostname())
    {
        return None;
    }
    let scope = scope.clone();
    let found = tokio::task::spawn_blocking(move || dock_pins::account(&scope));
    found.await.ok()?
}

/// Tells the database whether a desktop of this person here can answer: when that changes, and while it can every few
/// seconds. Requests are only opened while one can.
async fn here(app: &Arc<App>, user: &str, open: bool) {
    let part = app.part::<Approvals>();
    let machine = hostname();
    let id = auth::hash(&format!("desktop|{machine}|{user}"));
    let now = Instant::now();
    let said = held(&part.desktops.said).get(&id).copied();
    let fresh = |at: Instant| now - at < Duration::from_secs(DESKTOP_S) / 3;
    if said.is_some_and(|(was, at)| was == open && (!open || fresh(at))) {
        return;
    }
    let sql = match open {
        true => "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES\
                 \x20(%(id)s, %(machine)s, '', 'desktop', '', %(user)s, %(expires)s) ON CONFLICT (code_hash)\
                 \x20DO UPDATE SET expires = excluded.expires",
        false => "DELETE FROM portal_code WHERE code_hash = %(id)s AND resource = 'desktop'",
    };
    let values = json!({"id": id, "machine": machine, "user": user, "expires": py::now() + DESKTOP_S as f64});
    if auth::db(app, sql, Some(&values)).await.is_some() {
        held(&part.desktops.said).insert(id, (open, now));
    }
}

/// The three numbers the dialog offers, the same each time: the right one, and two from the same range, so that none gives
/// itself away. They follow from this Portal's secret: the dialog knows the id, and must not find the right one with it.
pub(super) fn choices(app: &Arc<App>, id: &str, number: &str) -> Vec<String> {
    let seed = Sha256::digest(auth::signature(app, "decoys", id));
    let mut found = vec![number.to_owned()];
    let others = (0..).map(|i: usize| 10 + (usize::from(seed[i % 32]) + 7 * i) % 90);
    for other in others {
        let other = other.to_string();
        if !found.contains(&other) {
            found.push(other);
        }
        if found.len() == 3 {
            break;
        }
    }
    let mut order = [0, 1, 2];
    order.sort_by_key(|&at| seed[20 + at]);
    order.map(|at| found[at].clone()).into()
}

/// The person's waiting requests and recent connections, or only a count when their desktop is locked. None without an
/// answer from the database.
async fn pending(app: &Arc<App>, uid: u32, user: &str, since: f64) -> Option<Value> {
    let now = py::now();
    let values = json!({"user": user, "now": now});
    let sql = "SELECT code_hash, redirect_uri, challenge, expires FROM portal_code WHERE login = '' AND resource = 'approval'\
               \x20AND expires > %(now)s";
    let requests = auth::db(app, sql, Some(&values)).await?;
    let sql = "SELECT code_hash, redirect_uri FROM portal_code WHERE resource = 'connection' AND login = %(user)s\
               \x20AND expires > %(now)s";
    let connections = auth::db(app, sql, Some(&values)).await?;
    // What a damaged row does not say is not made up: it is left out.
    let detail = |row: &Value| {
        let detail = py::loads(text(row, "redirect_uri")).ok()?;
        let mut names = ["user", "service", "machine", "device", "at"].iter();
        names
            .all(|name| detail.get(name).is_some())
            .then_some(detail)
    };
    let by_time = |a: &Value, b: &Value| {
        let at = |row: &Value| row["at"].as_f64().unwrap_or_default();
        at(a).total_cmp(&at(b))
    };
    let mut mine: Vec<Value> = requests
        .iter()
        .filter_map(|row| Some((row, detail(row).filter(|detail| detail["user"] == user)?)))
        .map(|(row, detail)| {
            let (id, number) = (text(row, "code_hash"), text(row, "challenge"));
            let offered = match number {
                "" => vec![],
                number => choices(app, id, number),
            };
            let left = row["expires"].as_f64().unwrap_or_default() - now;
            json!({"id": id, "service": detail["service"], "machine": detail["machine"], "device": detail["device"],
                   "at": detail["at"], "who": user, "numbers": !number.is_empty(), "choices": offered,
                   "left_s": left.max(0.0) as i64})
        })
        .collect();
    mine.sort_by(by_time);
    let open = unlocked(app, uid).await;
    here(app, user, open).await;
    if !open {
        return Some(
            json!({"locked": true, "count": mine.len(), "requests": [], "connections": []}),
        );
    }
    let settings = sign_in_settings(app).await;
    let settings = settings.as_deref();
    let mut notices: Vec<Value> = connections
        .iter()
        .filter(|_| settings.is_some_and(|settings| settings.notify_connections))
        .filter_map(|row| Some((row, detail(row)?)))
        .filter(|(_, detail)| detail["at"].as_f64().is_some_and(|at| at > since))
        .map(|(row, detail)| {
            json!({"id": row["code_hash"], "user": detail["user"], "service": detail["service"],
                   "machine": detail["machine"], "device": detail["device"], "at": detail["at"]})
        })
        .collect();
    notices.sort_by(by_time);
    Some(
        json!({"locked": false, "count": mine.len(), "requests": mine, "connections": notices,
               "without_number": settings.is_some_and(|settings| settings.approval_without_number)}),
    )
}

fn not_yours() -> Response {
    let why = json!({"error": "a person's own desktop on this machine only"});
    auth::json_answer(403, &why, &[])
}

pub(super) async fn list(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, _) = request.into_parts();
    let Some((uid, user)) = person(&conn).await else {
        return not_yours();
    };
    let settings = sign_in_settings(&app).await;
    if settings.is_some_and(|settings| settings.mode == "off") {
        // Nothing is asked: no question to the database, no watch.
        let off =
            json!({"off": true, "locked": false, "count": 0, "requests": [], "connections": []});
        return auth::json_answer(200, &off, &[NO_STORE]);
    }
    watch_sessions(&app);
    let since = auth::query(&conn).remove("since");
    let since = since.and_then(|since| since.trim().parse().ok());
    match pending(&app, uid, &user, since.unwrap_or(0.0)).await {
        Some(found) => auth::json_answer(200, &found, &[NO_STORE]),
        None => {
            let why = json!({"error": "the login database does not answer"});
            auth::json_answer(503, &why, &[NO_STORE])
        }
    }
}

/// Saves the person's answer to a request of theirs: "allowed", "denied", "gone" or "locked", None without an answer from
/// the database. Allow needs the right number, or "none" for a request without one where that is allowed; a wrong number
/// is saved as a no.
async fn save(
    app: &Arc<App>,
    uid: u32,
    user: &str,
    form: &HashMap<String, String>,
) -> Option<&'static str> {
    if !unlocked(app, uid).await {
        return Some("locked");
    }
    let settings = sign_in_settings(app).await?;
    let mut values = json!({"id": field(form, "id"), "now": py::now()});
    let sql = "SELECT redirect_uri, challenge FROM portal_code WHERE code_hash = %(id)s AND resource = 'approval'\
               \x20AND login = '' AND expires > %(now)s";
    let rows = auth::db(app, sql, Some(&values)).await?;
    let theirs = |row: &&Value| {
        py::loads(text(row, "redirect_uri")).is_ok_and(|detail| detail["user"] == user)
    };
    let Some(row) = rows.first().filter(theirs) else {
        return Some("gone");
    };
    let number = field(form, "number");
    let right = match text(row, "challenge") {
        "" => number == "none" && settings.approval_without_number,
        right => auth::same(number, right),
    };
    let allowed = right && field(form, "answer") == "allow";
    values["said"] = format!("{}:{}", if allowed { "allow" } else { "deny" }, hostname()).into();
    let sql = "UPDATE portal_code SET login = %(said)s WHERE code_hash = %(id)s AND resource = 'approval' AND login = ''\
               \x20RETURNING code_hash";
    let saved = auth::db(app, sql, Some(&values)).await?;
    Some(match (saved.is_empty(), allowed) {
        (true, _) => "gone",
        (_, true) => "allowed",
        (_, false) => "denied",
    })
}

pub(super) async fn answer(
    State(app): State<Arc<App>>,
    request: Request,
) -> Result<Response, Response> {
    let (conn, body) = request.into_parts();
    let Some((uid, user)) = person(&conn).await else {
        return Err(not_yours());
    };
    let form = form(&conn, body).await?;
    Ok(match save(&app, uid, &user, &form).await {
        Some(said) => auth::json_answer(200, &json!({ "result": said }), &[NO_STORE]),
        None => {
            let why = json!({"error": "the login database does not answer: nothing was allowed"});
            auth::json_answer(503, &why, &[])
        }
    })
}
