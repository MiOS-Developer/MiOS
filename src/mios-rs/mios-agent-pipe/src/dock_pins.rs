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
    use crate::{
        devices::testing::login_database,
        memory::pg,
        shared_login::fake::{self, Does},
    };
    use axum::http::Method;
    use tower::ServiceExt;

    fn owner() -> (u32, String) {
        (1000, "owner".into())
    }

    /// The account every machine has that is a person's by its number.
    fn nobody() -> auth::Scope {
        auth::Scope {
            peercred: Some((1, 65534, 65534)),
            ..Default::default()
        }
    }

    /// Through the gate for this machine's accounts, which leaves the answer to these pages.
    async fn send(
        app: &Arc<App>,
        scope: &auth::Scope,
        method: &Method,
        path: &str,
        body: &str,
    ) -> (u16, Value) {
        let all = router()
            .merge(account_identity::router())
            .merge(dock_catalog::router())
            .merge(agent_apps_launch::router());
        let all = auth::local_callers(all.with_state(app.clone()));
        let request = Request::builder().uri(path).method(method);
        let request = request.extension(scope.clone()).header("x-uid", "2000");
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let answer = all.oneshot(request).await.unwrap();
        assert_eq!(answer.headers()[CACHE_CONTROL], "no-store");
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), 9999)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[test]
    fn lists_accounts_and_stored_rows_are_checked() {
        const LIST: &str = "invalid dock pin list";
        const ID: &str = "invalid dock app ID";
        let many: Vec<_> = (0..65).map(|n| n.to_string()).collect();
        for (value, want) in [
            (
                json!([
                    "org.example.Z",
                    "Some App",
                    "it's",
                    "Příklad",
                    "é".repeat(128)
                ]),
                Ok(()),
            ),
            (json!(many[..64]), Ok(())),
            (json!(many), Err(LIST)),
            (json!("firefox"), Err(LIST)),
            (json!(["../bad"]), Err(ID)),
            (json!([".hidden"]), Err(ID)),
            (json!(["A", "a"]), Err("duplicate dock app ID")),
            (json!(["x.desktop"]), Err(ID)),
            (json!([2]), Err(ID)),
            (json!([""]), Err(ID)),
            (json!([" x"]), Err(ID)),
            (json!(["a\nb"]), Err(ID)),
            (json!(["a\u{a0}b"]), Err(ID)),
            (json!(["a\u{200b}b"]), Err(ID)),
            (json!(["z".repeat(129)]), Err(ID)),
        ] {
            assert_eq!(check_pins(&value), want.map_err(String::from), "{value}");
        }
        let refused = Err("unproved native account".to_owned());
        for (uid, name, want) in [
            (1000, "owner", Ok(json!({"uid": 1000, "name": "owner"}))),
            (999, "owner", refused.clone()),
            (1000, "Owner", refused.clone()),
            (1000, "a\n", refused),
        ] {
            assert_eq!(user_key(&(uid, name.into())), want, "{uid} {name:?}");
        }
        assert_eq!(account(&nobody()), Some((65534, "nobody".into())));
        let (revision, row) = (
            Err("invalid revision from authority"),
            Err("invalid dock snapshot"),
        );
        for (number, pins, want) in [
            (
                json!(0),
                Value::Null,
                Ok(json!({"revision": 0, "pins": null})),
            ),
            (
                json!(3),
                json!(r#"["a"]"#),
                Ok(json!({"revision": 3, "pins": ["a"]})),
            ),
            (json!(0), json!("[]"), row.clone()),
            (json!(1), Value::Null, row),
            (json!(-1), json!("[]"), revision.clone()),
            (json!(true), json!("[]"), revision.clone()),
            (json!(1i64 << 53), json!("[]"), revision),
            (json!(1), json!("[2]"), Err(ID)),
        ] {
            let got = snapshot(&json!({"revision": number, "pins": pins}));
            assert_eq!(got, want.map_err(String::from), "{number} {pins}");
        }
    }

    #[tokio::test]
    async fn requests_get_the_answer_of_the_database_or_reach_none() {
        // (what the server does, the row it has, the change, its statement and how often it was saved, the answer)
        let newer = json!({"revision": 2, "pins": "[\"new\"]"});
        for (what, does, row, change, verb, saved, want) in [
            (
                "an older version gets the newer one back",
                Does::SayYes,
                Some(newer),
                json!({"revision": 1, "pins": ["é"]}),
                "UPDATE",
                2,
                (409, Some(json!({"revision": 2, "pins": ["new"]}))),
            ),
            // Nobody knows whether it was saved: it is said, and not tried again.
            (
                "an outage",
                Does::LoseTheAnswer,
                None,
                json!({"revision": 0, "pins": []}),
                "INSERT",
                1,
                (503, None),
            ),
            (
                "an outage later",
                Does::LoseTheAnswer,
                None,
                json!({"revision": 1, "pins": ["x"]}),
                "UPDATE",
                1,
                (503, None),
            ),
            (
                "an unknown person",
                Does::SayYes,
                None,
                json!({"revision": 0, "pins": []}),
                "INSERT",
                2,
                (403, None),
            ),
        ] {
            let rows = move |sql: &str| {
                row.clone()
                    .filter(|_| sql.starts_with("SELECT"))
                    .into_iter()
                    .collect()
            };
            let server = fake::server(&[does], rows).await;
            let app = fake::app(&[&server]);
            assert_eq!(write(&app, &owner(), &change).await, Ok(want), "{what}");
            let asked = server.asked.lock().unwrap().clone();
            let asked: Vec<_> = asked
                .iter()
                .map(|sql| sql.split(' ').next().unwrap())
                .collect();
            let mut expected = vec!["BEGIN", verb, "SELECT", "COMMIT"];
            if saved == 2 {
                expected.extend(["BEGIN", "SELECT", "SELECT", "COMMIT"]);
            }
            assert_eq!(asked, expected, "{what}");
            assert_eq!(server.saved.lock().unwrap().len(), saved, "{what}");
        }

        let server = fake::server(&[Does::SayYes], |_| {
            vec![json!({"revision": 3, "pins": "[\"a\"]"})]
        })
        .await;
        let (shared, alone) = (fake::app(&[&server]), App::for_test("", &[]));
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
            let got = send(&shared, &nobody(), &Method::PUT, PATH, body).await;
            assert_eq!(
                got,
                (400, json!({ "error": why })),
                "{}",
                py::head(body, 40)
            );
        }
        let nothing = auth::Scope::default();
        let tailnet = auth::Scope {
            tailnet: true,
            ..nobody()
        };
        // An account every machine has, so its number is what refuses it.
        let service = auth::Scope {
            peercred: Some((1, 1, 1)),
            ..nobody()
        };
        let unshared = "the machines do not share a login database";
        for (app, scope, method, paths, status, why) in [
            (
                &shared,
                &tailnet,
                Method::GET,
                &DESKTOP_PATHS[..],
                404,
                "this machine only",
            ),
            (&alone, &nothing, Method::GET, &DESKTOP_PATHS, 503, unshared),
            (
                &alone,
                &nobody(),
                Method::GET,
                &DESKTOP_PATHS,
                503,
                unshared,
            ),
            (
                &shared,
                &service,
                Method::PUT,
                &[PATH],
                403,
                "no person of this machine",
            ),
            (
                &shared,
                &service,
                Method::GET,
                &DESKTOP_PATHS,
                403,
                "no person of this machine",
            ),
            (
                &shared,
                &nothing,
                Method::GET,
                &DESKTOP_PATHS,
                403,
                "no person of this machine",
            ),
        ] {
            for path in paths {
                let got = send(app, scope, &method, path, "").await;
                assert_eq!(
                    got,
                    (status, json!({ "error": why })),
                    "{method} {path} {scope:?}"
                );
            }
        }
        assert!(server.asked.lock().unwrap().is_empty());
        let got = send(&shared, &nobody(), &Method::GET, PATH, "").await;
        assert_eq!(got, (200, json!({"revision": 3, "pins": ["a"]})));
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn each_person_has_one_list_on_all_machines_and_no_version_is_lost() {
        let database = login_database("dock_pins").await;
        let run = |sql: &'static str| database.client.batch_execute(sql);
        run("DROP ROLE IF EXISTS mios_test_blade; CREATE ROLE mios_test_blade LOGIN IN ROLE portal;
             INSERT INTO account (name, uid, is_admin, password_hash) VALUES ('owner', 1000, true, '$y$j9T$x'),
             ('member', 2000, false, NULL), ('nobody', 65534, false, NULL)").await.unwrap();
        // As one of the machines, with no more rights than it has.
        let app = database.app("", &[("MIOS_PGVECTOR_USER", "mios_test_blade")]);
        let servers = vec![pg::dsn(&app).unwrap()].into();
        app.preset(shared_login::SharedLogin { servers });
        let list =
            |revision: i64, pins: Value| (200, Some(json!({"revision": revision, "pins": pins})));
        let wanted = json!(["org.example.Z", "Some App", "it's", "org.example.A"]);
        let longest: Vec<_> = (0..MAX_PINS)
            .map(|n| format!("{n:02}{}", "a".repeat(MAX_ID - 2)))
            .collect();
        let (none, longest) = ((403, None), json!(longest));
        let newer = |revision, pins| (409, list(revision, pins).1);
        const FRESH: &str = "DELETE FROM desktop_dock_pins";
        // (first, who, the version and the pins of a change, or None to read, the answer)
        for (what, first, uid, name, change, want) in [
            ("nothing yet", "", 1000, "owner", None, list(0, Value::Null)),
            (
                "the first list",
                "",
                1000,
                "owner",
                Some((0, wanted.clone())),
                list(1, wanted.clone()),
            ),
            (
                "in its order",
                "",
                1000,
                "owner",
                None,
                list(1, wanted.clone()),
            ),
            (
                "another person's own",
                "",
                2000,
                "member",
                Some((0, json!([]))),
                list(1, json!([])),
            ),
            (
                "another number",
                "",
                2000,
                "owner",
                Some((1, json!(["wrong"]))),
                none.clone(),
            ),
            ("another name", "", 1000, "member", None, none.clone()),
            ("unchanged", "", 1000, "owner", None, list(1, wanted)),
            (
                "first",
                FRESH,
                1000,
                "owner",
                Some((0, json!(["first"]))),
                list(1, json!(["first"])),
            ),
            (
                "also first",
                "",
                1000,
                "owner",
                Some((0, json!(["also-first"]))),
                newer(1, json!(["first"])),
            ),
            (
                "the next version",
                "",
                1000,
                "owner",
                Some((1, json!(["new"]))),
                list(2, json!(["new"])),
            ),
            (
                "a stale one",
                "",
                1000,
                "owner",
                Some((1, json!(["stale"]))),
                newer(2, json!(["new"])),
            ),
            (
                "switched on",
                FRESH,
                2000,
                "member",
                Some((0, json!(["x"]))),
                list(1, json!(["x"])),
            ),
            (
                "switched off",
                "UPDATE account SET enabled = false WHERE uid = 2000",
                2000,
                "member",
                None,
                none.clone(),
            ),
            (
                "and changing",
                "",
                2000,
                "member",
                Some((1, json!(["y"]))),
                none,
            ),
            (
                "the longest",
                FRESH,
                1000,
                "owner",
                Some((0, longest.clone())),
                list(1, longest),
            ),
        ] {
            run(first).await.unwrap();
            let who = (uid, name.to_owned());
            let got = match change {
                None => read(&app, &who).await,
                Some((revision, pins)) => {
                    write(&app, &who, &json!({"revision": revision, "pins": pins})).await
                }
            };
            assert_eq!(got, Ok(want), "{what}");
        }

        // The account comes from the connection, whatever the request says.
        run("DELETE FROM desktop_dock_pins; UPDATE account SET enabled = true")
            .await
            .unwrap();
        let body = json!({"revision": 0, "pins": ["a"], "uid": 2000, "name": "member"}).to_string();
        for (method, body) in [(Method::PUT, &*body), (Method::GET, "")] {
            let got = send(&app, &nobody(), &method, PATH, body).await;
            assert_eq!(
                got,
                (200, json!({"revision": 1, "pins": ["a"]})),
                "{method}"
            );
        }
        let rows = database
            .rows("SELECT account_name, revision, pins FROM desktop_dock_pins")
            .await;
        assert_eq!(
            rows,
            [json!({"account_name": "nobody", "revision": 1, "pins": "[\"a\"]"})]
        );
    }
}
