// AI-hint: The dock's pinned apps, one ordered list per person in the login database the machines share; a write names the version it changes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, src/mios-rs/mios-agent-pipe/src/shared_login.rs, usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/mios.toml [shared_login].additions
//! No name, password or token is part of a request: the connection's own Linux account decides whose pins these are, and
//! the login database checks again, in every statement, that it has this person with this user number.
use crate::{account_identity, agent_apps_launch, app::App, auth, dock_catalog, py, shared_login};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header::CACHE_CONTROL, request::Parts, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json,
};
use futures_util::StreamExt;
use mios_runtime::shared::mios_callers;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

pub const PATH: &str = "/portal/dock-pins";
/// What the desktop asks for the person who runs it; `person` checks each of these requests itself.
pub const DESKTOP_PATHS: [&str; 4] = [
    PATH,
    account_identity::PATH,
    dock_catalog::PATH,
    agent_apps_launch::PATH,
];
const MAX_PINS: usize = 64;
const MAX_ID: usize = 128;
/// As in the table.
const MAX_BYTES: usize = 8385;
const MAX_BODY: usize = 65536;
/// The largest number the desktop's JavaScript has exactly.
pub(crate) const MAX_REVISION: i64 = (1 << 53) - 1;

/// The account with the number and the name the kernel gave; every statement checks both again.
macro_rules! identity {
    () => {
        "uid = %(uid)s AND name = %(name)s AND kind = 'user' AND enabled"
    };
}
pub(crate) use identity;

/// The status, and what a 200 (or a 409) brings; `Err` says what was wrong with the request or the stored row.
pub(crate) type Outcome = Result<(u16, Option<Value>), String>;

const READ: &str = concat!(
    "SELECT COALESCE(p.revision, 0) AS revision, p.pins ",
    "FROM account a LEFT JOIN desktop_dock_pins p ON a.name = p.account_name WHERE a.",
    identity!()
);
const CREATE: &str = concat!(
    "INSERT INTO desktop_dock_pins (account_name, revision, pins) ",
    "SELECT name, 1, %(pins)s FROM account WHERE ",
    identity!(),
    " ON CONFLICT (account_name) DO NOTHING RETURNING revision, pins"
);
const UPDATE: &str = concat!(
    "UPDATE desktop_dock_pins SET revision = revision + 1, pins = %(pins)s ",
    "WHERE revision = %(revision)s AND account_name = (SELECT name FROM account WHERE ",
    identity!(),
    ") RETURNING revision, pins"
);

/// The name of a desktop entry without ".desktop". Some have spaces; none is a path. U+FFFD stands for text that was
/// none, as `py::loads` reads a lone surrogate.
pub(crate) fn is_app_id(id: &str) -> bool {
    static PRINTABLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?: |[^\p{C}\p{Z}])+$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    py::len(id) <= MAX_ID
        && PRINTABLE.is_match(id)
        && id == id.trim()
        && !id.contains(['/', '\u{fffd}'])
        && !id.starts_with('.')
        && !id.ends_with(".desktop")
}

/// Refuses a list rather than change it.
fn check_pins(value: &Value) -> Result<(), String> {
    let pins = value.as_array().filter(|pins| pins.len() <= MAX_PINS);
    let pins = pins.ok_or("invalid dock pin list")?;
    let mut seen = HashSet::new();
    for pin in pins {
        let id = pin.as_str().filter(|id| is_app_id(id));
        seen.insert(id.ok_or("invalid dock app ID")?.to_lowercase());
    }
    if seen.len() != pins.len() {
        return Err("duplicate dock app ID".into());
    }
    Ok(())
}

fn user_key((uid, name): &(u32, String)) -> Result<Value, String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z_][a-z0-9_-]{0,30}$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    if *uid < auth::OWNER_UID || !NAME.is_match(name) {
        return Err("unproved native account".into());
    }
    Ok(json!({"uid": uid, "name": name}))
}

fn snapshot(row: &Value) -> Result<Value, String> {
    let revision = row["revision"].as_i64();
    let revision = revision.filter(|n| (0..=MAX_REVISION).contains(n));
    let revision = revision.ok_or("invalid revision from authority")?;
    match (revision, &row["pins"]) {
        (0, Value::Null) => Ok(json!({"revision": 0, "pins": null})),
        (1.., Value::String(text)) => {
            let pins = py::loads(text)?;
            check_pins(&pins)?;
            Ok(json!({"revision": revision, "pins": pins}))
        }
        _ => Err("invalid dock snapshot".into()),
    }
}

/// The person's row, or the status that says why there is none; it never falls back to another database.
pub(crate) async fn row_of(app: &Arc<App>, sql: &str, who: &(u32, String)) -> Outcome {
    let rows = shared_login::ask(app, sql, Some(&user_key(who)?)).await;
    Ok(match rows.map(|rows| rows.into_iter().next()) {
        None => (503, None),
        Some(None) => (403, None),
        Some(row) => (200, row),
    })
}

/// The status and the pins.
async fn read(app: &Arc<App>, who: &(u32, String)) -> Outcome {
    let (status, row) = row_of(app, READ, who).await?;
    Ok((status, row.map(|row| snapshot(&row)).transpose()?))
}

/// A client that saw version N can write only N+1. A write nobody confirmed is never repeated.
async fn write(app: &Arc<App>, who: &(u32, String), asked: &Value) -> Outcome {
    let field = |name: &str| asked.get(name).ok_or(format!("'{name}'"));
    let (revision, pins) = (field("revision")?, field("pins")?);
    let revision = revision.as_i64().filter(|n| (0..MAX_REVISION).contains(n));
    let revision = revision.ok_or("invalid expected revision")?;
    check_pins(pins)?;
    let text = py::json(pins).compact(false, true);
    if text.len() > MAX_BYTES {
        return Err("dock pin list too long".into());
    }
    let mut params = user_key(who)?;
    params["revision"] = revision.into();
    params["pins"] = text.into();
    let sql = if revision == 0 { CREATE } else { UPDATE };
    match shared_login::ask(app, sql, Some(&params)).await.as_deref() {
        None => Ok((503, None)),
        Some([row, ..]) => Ok((200, Some(snapshot(row)?))),
        Some([]) => Ok(match read(app, who).await? {
            (200, newer) => (409, newer),
            other => other,
        }),
    }
}

/// (uid, name) of the account on this machine that opened the connection. No header can set it. It may block.
pub(crate) fn account(scope: &auth::Scope) -> Option<(u32, String)> {
    let uid = match (scope.server, scope.peer) {
        (Some(here), Some(peer)) => mios_callers::owner(peer, here)?.0,
        _ => scope.peercred?.1,
    };
    if uid < auth::OWNER_UID {
        return None;
    }
    let key = uid.to_string();
    let find = |table: &[u8]| {
        String::from_utf8_lossy(table).lines().find_map(|line| {
            let fields: Vec<_> = line.split(':').collect();
            let record = fields.len() >= 4 && !line.starts_with(['#', '+', '-']);
            (record && fields[2] == key).then(|| fields[0].to_owned())
        })
    };
    // A static binary sees only the file; getent also knows the accounts of other sources.
    let name = find(&std::fs::read("/etc/passwd").unwrap_or_default()).or_else(|| {
        let ask = ["getent", "passwd", "--", &key];
        let done = mios_runtime::support::run(&ask, None, Some(mios_callers::ANSWER)).ok()?;
        find(&done.stdout)
    })?;
    Some((uid, name))
}

fn reply(status: u16, content: Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(CACHE_CONTROL, "no-store")], Json(content)).into_response()
}

fn refuse(status: u16, why: &str) -> Response {
    reply(status, json!({ "error": why }))
}

/// The person behind a request, or the refusal.
pub(crate) async fn person(app: &Arc<App>, parts: &Parts) -> Result<(u32, String), Response> {
    let scope = auth::scope(parts);
    if scope.tailnet {
        return Err(refuse(404, "this machine only"));
    }
    if !shared_login::enabled(app) {
        return Err(refuse(503, "the machines do not share a login database"));
    }
    let scope = scope.clone();
    let found = tokio::task::spawn_blocking(move || account(&scope)).await;
    let found = found.ok().flatten();
    found.ok_or_else(|| refuse(403, "no person of this machine"))
}

pub(crate) fn answer(outcome: Outcome) -> Response {
    match outcome {
        Err(why) => refuse(400, &why),
        Ok((status, Some(content))) => reply(status, content),
        Ok((403, None)) => refuse(403, "the login database does not know this person"),
        Ok((status, None)) => refuse(status, "temporarily_unavailable"),
    }
}

async fn dock_pins(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    match person(&app, &parts).await {
        Ok(who) => answer(read(&app, &who).await),
        Err(refusal) => refusal,
    }
}

/// `{"revision": the version this changes (0: there is none yet), "pins": [...]}`. 409 comes with the newer version.
async fn save_dock_pins(State(app): State<Arc<App>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let who = match person(&app, &parts).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let saved = async {
        let asked = object_in(body).await?;
        write(&app, &who, &asked).await
    };
    answer(saved.await)
}

async fn object_in(body: Body) -> Result<Value, String> {
    let (mut text, mut parts) = (Vec::new(), body.into_data_stream());
    while let Some(part) = parts.next().await {
        text.extend_from_slice(&part.map_err(|_| "the request ended early")?);
        if text.len() > MAX_BODY {
            return Err("too long".into());
        }
    }
    let asked = py::loads_bytes(&text)?;
    if asked.is_object() {
        Ok(asked)
    } else {
        Err("invalid request".into())
    }
}

pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route(PATH, get(dock_pins).put(save_dock_pins))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_login::fake::{self, Does};
    use axum::http::Method;
    use tower::ServiceExt;

    fn owner() -> (u32, String) {
        (1000, "owner".into())
    }

    #[test]
    fn what_is_no_pin_list() {
        let many: Vec<_> = (0..65).map(|n| n.to_string()).collect();
        for value in [
            json!("firefox"),
            json!(["../bad"]),
            json!([".hidden"]),
            json!(["A", "a"]),
            json!(["x.desktop"]),
            json!([2]),
            json!([""]),
            json!([" x"]),
            json!(["a\nb"]),
            json!(["a\u{a0}b"]),
            json!(["a\u{200b}b"]),
            json!(["z".repeat(129)]),
            json!(many),
        ] {
            assert!(check_pins(&value).is_err(), "{value}");
        }
        let good = json!([
            "org.example.Z",
            "Some App",
            "it's",
            "Příklad",
            "é".repeat(128)
        ]);
        assert_eq!(check_pins(&good), Ok(()));
        assert!(user_key(&(999, "owner".into())).is_err());
        assert!(
            user_key(&(1000, "Owner".into())).is_err() && user_key(&(1000, "a\n".into())).is_err()
        );
    }

    #[test]
    fn what_the_authority_says_is_checked() {
        let row =
            |revision: Value, pins: Value| snapshot(&json!({"revision": revision, "pins": pins}));
        assert_eq!(
            row(0.into(), Value::Null),
            Ok(json!({"revision": 0, "pins": null}))
        );
        assert_eq!(
            row(3.into(), r#"["a"]"#.into()),
            Ok(json!({"revision": 3, "pins": ["a"]}))
        );
        for (revision, pins) in [
            (json!(0), json!("[]")),
            (json!(1), Value::Null),
            (json!(-1), json!("[]")),
            (json!(true), json!("[]")),
            (json!(1i64 << 53), json!("[]")),
            (json!(1), json!("[2]")),
        ] {
            assert!(row(revision, pins).is_err());
        }
    }

    #[tokio::test]
    async fn an_older_version_gets_the_newer_one_back() {
        let newer = || json!({"revision": 2, "pins": "[\"new\"]"});
        let rows = move |sql: &str| {
            let reads = sql.starts_with("SELECT");
            if reads {
                vec![newer()]
            } else {
                Vec::new()
            }
        };
        let server = fake::server(&[Does::SayYes], rows).await;
        let app = fake::app(&[&server]);
        let got = write(&app, &owner(), &json!({"revision": 1, "pins": ["é"]})).await;
        assert_eq!(
            got,
            Ok((409, Some(json!({"revision": 2, "pins": ["new"]}))))
        );
        let asked = server.asked.lock().unwrap().clone();
        assert!(asked[1].starts_with("UPDATE") && asked[5].starts_with("SELECT"));

        // Nobody knows whether it was saved: it is said, and not tried again.
        let server = fake::server(&[Does::LoseTheAnswer], |_| Vec::new()).await;
        let app = fake::app(&[&server]);
        let got = write(&app, &owner(), &json!({"revision": 0, "pins": []})).await;
        assert_eq!(got, Ok((503, None)));
        assert_eq!(server.saved.lock().unwrap().len(), 1);

        let server = fake::server(&[Does::SayYes], |_| Vec::new()).await;
        let app = fake::app(&[&server]);
        let got = write(&app, &owner(), &json!({"revision": 0, "pins": []})).await;
        assert_eq!(got, Ok((403, None)));
    }

    #[tokio::test]
    async fn a_broken_change_reaches_no_database() {
        let server = fake::server(&[Does::SayYes], |_| Vec::new()).await;
        let app = fake::app(&[&server]);
        let long = " ".repeat(MAX_BODY + 1);
        for (body, why) in [
            ("", "Expecting value: line 1 column 1 (char 0)"),
            ("[]", "invalid request"),
            ("{}", "'revision'"),
            (r#"{"revision": 0}"#, "'pins'"),
            (
                r#"{"revision": -1, "pins": []}"#,
                "invalid expected revision",
            ),
            (
                r#"{"revision": true, "pins": []}"#,
                "invalid expected revision",
            ),
            (
                r#"{"revision": 0.0, "pins": []}"#,
                "invalid expected revision",
            ),
            (
                r#"{"revision": 0, "pins": ["/etc"]}"#,
                "invalid dock app ID",
            ),
            (
                r#"{"revision": 0, "pins": ["\ud800"]}"#,
                "invalid dock app ID",
            ),
            (&long, "too long"),
        ] {
            let refused = match object_in(Body::from(body.to_owned())).await {
                Ok(asked) => write(&app, &owner(), &asked).await,
                Err(why) => Err(why),
            };
            assert_eq!(refused, Err(why.into()), "{}", py::head(body, 40));
        }
        assert!(server.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn who_gets_nothing() {
        let server = fake::server(&[Does::SayYes], |_| Vec::new()).await;
        let (shared, alone) = (fake::app(&[&server]), App::for_test("", &[]));
        let local = auth::Scope::default;
        let tailnet = auth::Scope {
            tailnet: true,
            ..local()
        };
        let service = auth::Scope {
            peercred: Some((1, 815, 815)),
            ..local()
        };
        for (app, scope, method, status, why) in [
            (&shared, tailnet, Method::GET, 404, "this machine only"),
            (
                &alone,
                local(),
                Method::GET,
                503,
                "the machines do not share a login database",
            ),
            (
                &shared,
                service,
                Method::PUT,
                403,
                "no person of this machine",
            ),
            (
                &shared,
                local(),
                Method::GET,
                403,
                "no person of this machine",
            ),
        ] {
            let all = router()
                .merge(account_identity::router())
                .merge(dock_catalog::router())
                .merge(agent_apps_launch::router());
            // The gate for this machine's accounts leaves the answer to these pages.
            let all = auth::local_callers(all.with_state(app.clone()));
            let paths = if method == Method::GET {
                &DESKTOP_PATHS[..]
            } else {
                &[PATH]
            };
            for path in paths {
                let request = Request::builder()
                    .uri(*path)
                    .method(&method)
                    .extension(scope.clone());
                let request = request.header("x-uid", "2000").body(Body::empty()).unwrap();
                let answer = all.clone().oneshot(request).await.unwrap();
                assert_eq!(answer.status(), status);
                assert_eq!(answer.headers()[CACHE_CONTROL], "no-store");
                let body = axum::body::to_bytes(answer.into_body(), 9999)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    json!({ "error": why })
                );
            }
        }
        assert!(server.asked.lock().unwrap().is_empty());
    }
}
