// AI-hint: Writes of the agent plane: builds the signed, audit-stamped CREATE statement of a row and mirrors the row to PostgreSQL in the background.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/dbwrite.py, src/mios-rs/mios-agent-pipe/src/db.rs, src/mios-rs/mios-agent-pipe/src/memory/pg.rs
use crate::{
    app::App,
    ctx,
    identity::principal,
    kernel::config::Config,
    memory::pg,
    observability::{
        audit,
        trace::{SpanId, TraceId},
    },
    py,
};
use serde_json::{Map, Value};
use std::{future::Future, sync::Arc};

/// Run a write in the background. Without a running async runtime it is dropped, as in Python.
pub fn db_fire<F>(work: F)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        ctx::spawn(work);
    }
}

/// `_db_fire(_db_post(sql))`
pub fn db_fire_post(app: &Arc<App>, sql: String) {
    let app = app.clone();
    db_fire(async move { crate::db::post(&app, &sql).await });
}

/// Write a row to PostgreSQL in the background, without its null fields.
pub fn pg_mirror(app: &Arc<App>, table: &str, fields: &Value, rls_owner: Option<&str>) {
    if !app.part::<Config>().pg_enabled {
        return;
    }
    let row = Value::Object(set_fields(fields, &[]));
    if !py::truthy(&row) {
        return;
    }
    let (app, table) = (app.clone(), table.to_owned());
    let owner = rls_owner.map(str::to_owned);
    db_fire(async move { pg::insert(&app, &table, &row, owner.as_deref()).await });
}

/// The keyword arguments of `db_create` and `db_write`: `Create { now_fields: &["ts"], ..Create::default() }`.
#[derive(Clone, Copy, Debug)]
pub struct Create<'a> {
    /// Fields the database sets to its own current time.
    pub now_fields: &'a [&'a str],
    /// Text after the SET list, such as `RETURN id`.
    pub extra: &'a str,
    pub passport_sign: bool,
    /// Also write the row to PostgreSQL; `db_write` always does.
    pub mirror: bool,
}

impl Default for Create<'_> {
    fn default() -> Self {
        Create {
            now_fields: &[],
            extra: "",
            passport_sign: true,
            mirror: true,
        }
    }
}

/// The fields with a value, without those in `skip`.
fn set_fields(fields: &Value, skip: &[&str]) -> Map<String, Value> {
    fields
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, value)| !value.is_null() && !skip.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Tie an event to the request it happened in, unless it already names one.
fn trace(fields: &mut Value) {
    let trace_id = ctx::get::<TraceId>().unwrap_or_default().0;
    if let (false, Some(fields)) = (trace_id.is_empty(), fields.as_object_mut()) {
        fields.entry("trace_id").or_insert(trace_id.into());
        let span_id = ctx::get::<SpanId>().unwrap_or_default().0;
        if !span_id.is_empty() {
            fields.entry("span_id").or_insert(span_id.into());
        }
    }
}

/// The row as it is stored: redacted, stamped for the audit and, when `sign`, with a passport over its fields.
fn prepared(app: &Arc<App>, table: &str, fields: &Value, now_fields: &[&str], sign: bool) -> Value {
    let mut fields = fields.clone();
    if table == "event" {
        trace(&mut fields);
    }
    fields = pg::redacted(app, table, &fields);
    if table == "event" {
        fields = audit::stamp(app, fields);
    } else if table == "session" {
        fields = audit::stamp_session(app, fields);
    }
    if sign {
        let mut signed: Map<String, Value> = now_fields
            .iter()
            .map(|name| ((*name).to_owned(), Value::from("time::now()")))
            .collect();
        signed.extend(set_fields(&fields, now_fields));
        if let Some(envelope) = principal::passport_sign(app, table, &Value::Object(signed)) {
            fields["passport"] = envelope;
        }
    }
    fields
}

/// Append an event to PostgreSQL and wait for it: whether the row was committed. The database sets `ts`.
pub async fn persist_event(app: &Arc<App>, fields: &Value) -> bool {
    app.part::<Config>().pg_enabled
        && pg::append(app, "event", &prepared(app, "event", fields, &["ts"], true)).await
}

/// The CREATE statement for `db::post`, ending in ";". It already mirrors the row unless told not to.
pub fn db_create(app: &Arc<App>, table: &str, fields: &Value, options: Create<'_>) -> String {
    let fields = prepared(
        app,
        table,
        fields,
        options.now_fields,
        options.passport_sign,
    );
    let now = options
        .now_fields
        .iter()
        .map(|name| format!("{name} = time::now()"));
    let given = set_fields(&fields, options.now_fields)
        .into_iter()
        .map(|(name, value)| format!("{name} = {}", py::dumps(&value)));
    let mut sql = format!(
        "CREATE {table} SET {}",
        now.chain(given).collect::<Vec<_>>().join(", ")
    );
    if !options.extra.is_empty() {
        sql = format!("{sql} {}", options.extra);
    }
    if options.mirror {
        pg_mirror(app, table, &fields, None);
    }
    sql + ";"
}

/// A conversation key names one chat of one front end ("openwebui:<chat id>"). It also becomes the session of the taint
/// and approval checks, so it carries no other characters.
pub fn is_session_key(key: &str) -> bool {
    (1..=200).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

/// The session for a statement of `db::post`: as it is when it can only be a name, else as a string.
pub fn session_literal(session: &str) -> String {
    match is_session_key(session) {
        true => session.to_owned(),
        false => py::dumps(&session.into()),
    }
}

/// `db_create` for one tool's run, tied to the session it ran in ("" for none), where the firewall looks for taints.
pub fn tool_call_sql(app: &Arc<App>, row: &Value, session_id: &str) -> String {
    let session = session_id.trim();
    let mut row = row.clone();
    if !session.is_empty() {
        row["session_id"] = session.into();
    }
    let now_ts = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    link_session(db_create(app, "tool_call", &row, now_ts), session)
}

/// The statement with its row linked to the session.
fn link_session(sql: String, session: &str) -> String {
    // The link becomes part of the statement, so only a conversation key's own characters may be in it. PostgreSQL
    // gets the id as a parameter, whatever it holds.
    if !is_session_key(session) {
        return sql;
    }
    let open = sql.trim_end().trim_end_matches(';');
    format!("{open}, session = {session};")
}

/// Store a row in the background.
pub fn db_write(app: &Arc<App>, table: &str, fields: &Value, options: Create<'_>) {
    let sql = db_create(
        app,
        table,
        fields,
        Create {
            mirror: true,
            ..options
        },
    );
    if !app.part::<Config>().pg_primary {
        db_fire_post(app, sql);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The history of a run is only worth something if it says when a step was not kept.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn an_event_is_persisted_or_said_not_to_be() {
        let database = pg::testing::Database::with_schema("persist").await;
        let (_dir, keyed) = principal::tests::keyed_app();
        let keys = keyed.env()["MIOS_PASSPORT_KEY_DIR"].clone();
        let app = database.app("", &[("MIOS_PASSPORT_KEY_DIR", &keys)]);
        let step = json!({
            "source": "mios-agent-pipe", "kind": "swarm_run", "severity": "info", "session_id": null,
            "summary": "key sk-mios-sentinel-private-token-778899aabbcc", "payload": {"run_seq": 1},
        });
        let kept = ctx::scope(async {
            ctx::set(TraceId("t1".into()));
            persist_event(&app, &step).await
        });
        assert!(kept.await);
        let rows = database
            .rows("SELECT summary, payload, trace_id, passport, ts IS NOT NULL dated FROM event")
            .await;
        let [row] = &rows[..] else {
            panic!("one row: {rows:?}");
        };
        assert_eq!(row["summary"], "key [REDACTED_API_KEY]");
        assert_eq!(
            [&row["payload"]["run_seq"], &row["trace_id"], &row["dated"]],
            [&json!(1), &json!("t1"), &json!(true)]
        );
        assert_eq!(row["passport"]["agent"], "agent-pipe");

        let mut other = step.clone();
        other["no_such_column"] = json!(1);
        assert!(!persist_event(&app, &other).await, "a column is missing");
        let rows = database.rows("SELECT count(*) n FROM event").await;
        assert_eq!(rows[0]["n"], 1, "nothing half kept");
        let off = database.app("", &[("MIOS_PGVECTOR_ENABLE", "false")]);
        assert!(!persist_event(&off, &step).await, "switched off");
    }

    #[tokio::test]
    async fn rows_become_the_statements_python_builds() {
        let off = ("MIOS_PGVECTOR_ENABLE", "0");
        let app = App::for_test("", &[off, ("MIOS_DB_URL", "http://127.0.0.1:9")]);
        let row = json!({"b": "é\"x", "none": null, "ts": 5, "n": 1.0, "o": {"k": [true]}});
        for (now_fields, extra, sql) in [
            (
                &["ts"][..],
                "RETURN id",
                r#"CREATE note SET ts = time::now(), b = "\u00e9\"x", n = 1.0, o = {"k": [true]} RETURN id;"#,
            ),
            (
                &[],
                "",
                r#"CREATE note SET b = "\u00e9\"x", ts = 5, n = 1.0, o = {"k": [true]};"#,
            ),
        ] {
            let options = Create {
                now_fields,
                extra,
                passport_sign: false,
                mirror: true,
            };
            assert_eq!(db_create(&app, "note", &row, options), sql, "{options:?}");
        }

        // Only a conversation key is spliced into the statement; the row names any session. Elsewhere another key is a
        // string.
        let long = "a".repeat(201);
        for (session, stored, linked) in [
            ("a:b.c-1_", "a:b.c-1_", true),
            (" chat-1 ", "chat-1", true),
            (&long[1..], &long[1..], true),
            (&long, &long, false),
            ("a;b", "a;b", false),
            ("é", "\\u00e9", false),
            ("a b", "a b", false),
            ("a\nb", "a\\nb", false),
            ("x\" OR true", "x\\\" OR true", false),
            ("", "", false),
        ] {
            let literal = match linked {
                true => stored.to_owned(),
                false => format!("\"{stored}\""),
            };
            assert_eq!(session_literal(session.trim()), literal, "{session:?}");
            let mut sql = "CREATE tool_call SET ts = time::now(), a = 1".to_owned();
            if !stored.is_empty() {
                sql += &format!(", session_id = \"{stored}\"");
            }
            if linked {
                sql += &format!(", session = {stored}");
            }
            assert_eq!(
                tool_call_sql(&app, &json!({"a": 1}), session),
                sql + ";",
                "{session:?}"
            );
        }

        // An event takes the trace of its request unless it has one.
        let own = json!({"trace_id": "own"});
        let bare = json!({"kind": "k"});
        #[rustfmt::skip]
        let traces = [
            ("", "s", &own, own.clone()),
            ("", "s", &bare, bare.clone()),
            ("t", "s", &own, json!({"trace_id": "own", "span_id": "s"})),
            ("t", "s", &bare, json!({"kind": "k", "trace_id": "t", "span_id": "s"})),
            ("t", "", &bare, json!({"kind": "k", "trace_id": "t"})),
        ];
        for (trace_id, span_id, given, want) in traces {
            ctx::scope(async {
                if !trace_id.is_empty() {
                    ctx::set(TraceId(trace_id.into()));
                }
                ctx::set(SpanId(span_id.into()));
                let mut row = given.clone();
                trace(&mut row);
                assert_eq!(row, want, "{given} in {trace_id:?} {span_id:?}");
            })
            .await;
        }
    }
}
