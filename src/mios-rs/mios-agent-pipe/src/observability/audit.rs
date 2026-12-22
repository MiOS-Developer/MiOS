// AI-hint: Tamper-evident SHA-256 hash chains over the event and session tables: stamping new rows, seeding from the database, verifying, and the verify route.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/audit.py, usr/libexec/mios/mios-chain-verify
use std::{
    collections::HashMap,
    io::{self, Write},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::get,
    Json,
};
use futures_util::future::BoxFuture;
use mios_runtime::support::float_repr;
use serde::Serialize;
use serde_json::{
    json,
    ser::{Formatter, Serializer},
    Map, Value,
};
use sha2::{Digest, Sha256};

use crate::{
    app::{App, Part},
    kernel::config::{env_set, toml_section},
    memory::pg,
    py,
};

/// Columns verify_chain needs from an event row.
pub const VERIFY_COLS: [&str; 8] = [
    "chain_seq",
    "prev_hash",
    "chain_hash",
    "source",
    "kind",
    "severity",
    "summary",
    "payload",
];
/// Columns verify_session_chain needs from a session row.
pub const SESSION_VERIFY_COLS: [&str; 7] = [
    "chain_seq",
    "prev_hash",
    "chain_hash",
    "id",
    "kind",
    "owui_chat_id",
    "meta",
];

/// The last link of one chain.
pub struct ChainHead {
    pub seq: i64,
    pub hash: String,
}

/// Both chain heads. None until seeded from the database; rows are not chained before that.
pub struct Chains {
    /// server.py's AUDIT_CHAIN_ENABLE.
    pub enabled: bool,
    pub event: Mutex<Option<ChainHead>>,
    pub session: Mutex<Option<ChainHead>>,
}

impl Part for Chains {
    fn build(app: &App) -> Self {
        let chosen = env_set(app, "MIOS_AUDIT_CHAIN_ENABLE")
            .or_else(|| toml_section(app, "audit").get("chain_enable").map(py::str));
        Self {
            enabled: chosen.is_none_or(|text| {
                matches!(text.trim().to_lowercase().as_str(), "1" | "true" | "yes")
            }),
            event: Mutex::default(),
            session: Mutex::default(),
        }
    }
}

/// The hash the first link starts from: that of nothing.
static GENESIS: LazyLock<String> = LazyLock::new(|| hex(&Sha256::digest(b"")));

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Compact JSON with floats as Python writes them. Not `py::json`, which turns integers beyond i64
/// into floats and would so break the chain at rows already stored.
struct PythonFloats;

impl Formatter for PythonFloats {
    fn write_f64<W: Write + ?Sized>(&mut self, out: &mut W, value: f64) -> io::Result<()> {
        out.write_all(float_repr(value).as_bytes())
    }
}

/// What of a row is hashed.
struct Core {
    fields: &'static [&'static str],
    /// The jsonb column. It may be written as JSON text but is always read back parsed, so both
    /// forms must hash alike.
    json: &'static str,
}

const EVENT: Core = Core {
    fields: &["source", "kind", "severity", "summary", "payload"],
    json: "payload",
};
const SESSION: Core = Core {
    fields: &["id", "kind", "owui_chat_id", "meta"],
    json: "meta",
};

impl Core {
    /// The row's hashed fields as sorted compact JSON, without the null ones.
    fn canonical(&self, row: &Map<String, Value>) -> Vec<u8> {
        let mut core: Map<String, Value> = self
            .fields
            .iter()
            .filter_map(|&name| {
                let value = row.get(name).filter(|value| !value.is_null())?;
                let parsed = value
                    .as_str()
                    .filter(|_| name == self.json)
                    .and_then(|text| serde_json::from_str(text).ok());
                Some((name.to_owned(), parsed.unwrap_or_else(|| value.clone())))
            })
            .collect();
        core.sort_keys();
        core.values_mut().for_each(Value::sort_all_objects);
        let mut text = Vec::new();
        // Writing to memory does not fail.
        let _ = core.serialize(&mut Serializer::with_formatter(&mut text, PythonFloats));
        text
    }

    fn link(&self, previous: &str, row: &Map<String, Value>) -> String {
        let mut hash = Sha256::new();
        hash.update(previous);
        hash.update(self.canonical(row));
        hex(&hash.finalize())
    }

    fn stamp(&self, enabled: bool, head: &Mutex<Option<ChainHead>>, mut fields: Value) -> Value {
        let Some(row) = fields.as_object_mut().filter(|_| enabled) else {
            return fields;
        };
        if row.contains_key("chain_hash") {
            return fields;
        }
        // Held while hashing: the next row must link to this one.
        let mut head = head.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(head) = head.as_mut() {
            let hash = self.link(&head.hash, row);
            head.seq += 1;
            row.insert("chain_seq".into(), head.seq.into());
            row.insert(
                "prev_hash".into(),
                std::mem::replace(&mut head.hash, hash.clone()).into(),
            );
            row.insert("chain_hash".into(), hash.into());
        }
        fields
    }

    fn verify(&self, rows: &[Value]) -> Value {
        let mut previous = GENESIS.as_str();
        let mut checked = 0;
        for row in rows.iter().filter_map(Value::as_object) {
            let expected = self.link(previous, row);
            let stored = row.get("chain_hash").and_then(Value::as_str);
            let follows = row
                .get("prev_hash")
                .is_none_or(|hash| hash.is_null() || hash.as_str() == Some(previous));
            match stored {
                Some(stored) if stored == expected && follows => previous = stored,
                _ => {
                    let broken = row.get("chain_seq").and_then(py::int);
                    return json!({"ok": false, "checked": checked, "first_broken_seq": broken});
                }
            }
            checked += 1;
        }
        json!({"ok": true, "checked": checked, "first_broken_seq": null})
    }
}

/// An event row with its chain columns added and the head advanced; unchanged when chaining is
/// off or unseeded, or when the row is already stamped.
pub fn stamp(app: &Arc<App>, fields: Value) -> Value {
    let chains = app.part::<Chains>();
    EVENT.stamp(chains.enabled, &chains.event, fields)
}

/// `stamp` for a session row.
pub fn stamp_session(app: &Arc<App>, fields: Value) -> Value {
    let chains = app.part::<Chains>();
    SESSION.stamp(chains.enabled, &chains.session, fields)
}

/// `{ok, checked, first_broken_seq}` for event rows in chain_seq order.
pub fn verify_chain(rows: &[Value]) -> Value {
    EVENT.verify(rows)
}

/// `verify_chain` for session rows.
pub fn verify_session_chain(rows: &[Value]) -> Value {
    SESSION.verify(rows)
}

/// Continue from the newest chained row, or from the start in an empty table. A failed query
/// (None) leaves the chain off: restarting it at 1 would collide with the rows already there.
fn seed(head: &Mutex<Option<ChainHead>>, newest: Option<Vec<Value>>) {
    let Some(rows) = newest else { return };
    let row = rows.first().unwrap_or(&Value::Null);
    *head.lock().unwrap_or_else(PoisonError::into_inner) = Some(ChainHead {
        seq: py::int(&row["chain_seq"]).unwrap_or(0),
        hash: row["chain_hash"]
            .as_str()
            .filter(|hash| !hash.is_empty())
            .unwrap_or(&GENESIS)
            .to_owned(),
    });
}

pub fn seed_from_db<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let chains = app.part::<Chains>();
        if chains.enabled {
            let sql = "SELECT chain_seq, chain_hash FROM event \
                       WHERE chain_hash IS NOT NULL ORDER BY chain_seq DESC LIMIT 1";
            seed(&chains.event, pg::execute(app, sql, &Value::Null).await);
        }
    })
}

pub fn seed_session_from_db<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let chains = app.part::<Chains>();
        if chains.enabled {
            let sql = "SELECT chain_seq, chain_hash FROM session \
                       WHERE chain_hash IS NOT NULL ORDER BY chain_seq DESC LIMIT 1";
            seed(&chains.session, pg::execute(app, sql, &Value::Null).await);
        }
    })
}

/// GET /v1/audit/chain/verify
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route("/v1/audit/chain/verify", get(chain_verify))
}

/// `?table=session` checks the session chain, anything else the event chain.
async fn chain_verify(
    State(app): State<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    let table = query.get("table").map_or("event", String::as_str);
    let (core, columns, from) = if table == "session" {
        (SESSION, &SESSION_VERIFY_COLS[..], "session")
    } else {
        (EVENT, &VERIFY_COLS[..], "event")
    };
    let sql = format!(
        "SELECT {} FROM {from} WHERE chain_hash IS NOT NULL ORDER BY chain_seq",
        columns.join(", ")
    );
    let rows = pg::execute(&app, &sql, &Value::Null)
        .await
        .unwrap_or_default();
    // Hashing a long table takes a while.
    let found = tokio::task::spawn_blocking(move || core.verify(&rows))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(report(table, app.part::<Chains>().enabled, found)))
}

fn report(table: &str, enabled: bool, found: Value) -> Value {
    let mut report = json!({"object": format!("mios.audit.{table}.chain"), "enabled": enabled});
    if let (Some(report), Value::Object(found)) = (report.as_object_mut(), found) {
        report.extend(found);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded(toml: &str) -> Arc<App> {
        let app = App::for_test(toml, &[]);
        seed(&app.part::<Chains>().event, Some(vec![]));
        app
    }

    fn events() -> Vec<Value> {
        let text = r#"{"z": [1, 2.50, {"é": "x\u007fy\n"}], "a": 1e20}"#;
        vec![
            json!({"source": "agentpipe", "kind": "dispatch", "payload": "a plain string payload"}),
            json!({"source": "agentpipe", "kind": "tool_call", "severity": "info", "payload": 42, "ignored": 1}),
            json!({"source": "swarm", "kind": "node_done", "summary": null, "payload": text}),
            json!({"source": "agentpipe", "kind": "synthesis", "summary": "done é",
                   "payload": {"nested": {"b": 2, "a": 1e-7}}}),
        ]
    }

    #[test]
    fn hashes_equal_those_already_in_the_database() {
        let app = seeded("");
        let rows: Vec<Value> = events().into_iter().map(|e| stamp(&app, e)).collect();
        let hashes: Vec<&str> = rows
            .iter()
            .filter_map(|r| r["chain_hash"].as_str())
            .collect();
        assert_eq!(
            hashes,
            [
                "12017e8195423e1785d3a698de3d856fc3fd453c7741906b6451f36e48123dfe",
                "3744b07a7d187fd723c671d48a8fe5386b3324c3de4539b454c693fae448aeb8",
                "5565902be596f71a49fc3ed1683bd33758b75460f135b6b0522fd268eeb707c6",
                "14fe5472a20bc4663f5cd09d07d17e9e452f593ec50852e13c8bf415956d331e",
            ]
        );
        assert_eq!(
            (&rows[2]["chain_seq"], rows[2]["prev_hash"].as_str()),
            (&json!(3), Some(hashes[1]))
        );

        let chains = app.part::<Chains>();
        seed(
            &chains.session,
            Some(vec![
                json!({"chain_seq": 41, "chain_hash": "ab".repeat(32)}),
            ]),
        );
        let session = stamp_session(
            &app,
            json!({"id": "session:1", "kind": "llm_io", "owui_chat_id": "chat1",
                   "meta": {"prompt": "p1", "completion": "c1"}}),
        );
        assert_eq!(session["chain_seq"], 42);
        assert_eq!(
            session["chain_hash"],
            "c96633cece0fe47f524b3dbdaed195c4277688481bd81610226bbef00aa9aedf"
        );
    }

    #[test]
    fn edits_and_deletions_are_found() {
        let app = seeded("");
        let rows: Vec<Value> = events().into_iter().map(|e| stamp(&app, e)).collect();
        let ok = json!({"ok": true, "checked": 4, "first_broken_seq": null});
        assert_eq!(verify_chain(&rows), ok);

        // The database gives the parsed payload back.
        let mut read_back = rows.clone();
        read_back[2]["payload"] =
            serde_json::from_str(rows[2]["payload"].as_str().unwrap()).unwrap();
        assert_eq!(verify_chain(&read_back), ok);

        let mut edited = rows.clone();
        edited[1]["payload"] = json!(43);
        assert_eq!(
            verify_chain(&edited),
            json!({"ok": false, "checked": 1, "first_broken_seq": 2})
        );
        let mut rehashed = rows.clone();
        rehashed[2]["chain_hash"] = json!("0".repeat(64));
        assert_eq!(verify_chain(&rehashed)["first_broken_seq"], 3);
        let mut relinked = rows.clone();
        relinked[3]["prev_hash"] = json!("0".repeat(64));
        assert_eq!(verify_chain(&relinked)["first_broken_seq"], 4);
        let mut deleted = rows;
        deleted.remove(1);
        assert_eq!(verify_chain(&deleted)["first_broken_seq"], 3);
    }

    #[test]
    fn numbers_keep_every_digit() {
        // As the database gives it back; each number changes when read or written carelessly.
        let row = r#"{"source":"s","kind":"k","payload":{"score":0.24225444595267198,"id":18446744073709551615,"tie":1341093126255369.25}}"#;
        let app = seeded("");
        assert_eq!(
            stamp(&app, serde_json::from_str(row).unwrap())["chain_hash"],
            "412e94ed5e92b727730c8bc2bb03dd282387c473130c5ce3cc13bde1ce2dab4e"
        );
    }

    #[test]
    fn a_row_is_stamped_once_and_only_on_a_running_chain() {
        let row = || json!({"source": "s", "kind": "k"});
        let app = seeded("");
        let first = stamp(&app, row());
        assert_eq!(stamp(&app, first.clone()), first);
        let next = stamp(&app, row());
        assert_eq!(
            (&next["chain_seq"], &next["prev_hash"]),
            (&json!(2), &first["chain_hash"])
        );

        let unseeded = App::for_test("", &[]);
        seed(&unseeded.part::<Chains>().event, None);
        assert_eq!(stamp(&unseeded, row()), row());
        let off = seeded("[audit]\nchain_enable = false");
        assert_eq!(stamp(&off, row()), row());
        // Unlike most switches this one does not take "on".
        assert!(
            !App::for_test("", &[("MIOS_AUDIT_CHAIN_ENABLE", "on")])
                .part::<Chains>()
                .enabled
        );
    }

    #[test]
    fn the_report_names_the_table() {
        assert_eq!(
            report("session", true, verify_session_chain(&[])).to_string(),
            r#"{"object":"mios.audit.session.chain","enabled":true,"ok":true,"checked":0,"first_broken_seq":null}"#
        );
    }
}
