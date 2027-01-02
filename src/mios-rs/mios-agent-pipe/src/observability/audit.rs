// AI-hint: Tamper-evident SHA-256 hash chains over the event and session tables: stamping new rows, seeding from the database, verifying, and the verify route.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/audit.py, usr/libexec/mios/mios-chain-verify
use std::{
    collections::{BTreeMap, HashMap},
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
use regex::Regex;
use serde_json::{json, Map, Value};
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

/// Whole numbers of more digits than this PostgreSQL does not store.
const NUMERIC_DIGITS: i64 = 131_072;

/// A JSON number as Python prints it once PostgreSQL has stored it. There 1e+20 becomes the integer
/// 100000000000000000000 and -0.0 becomes 0.0, and only a hash over those can be checked later.
fn stored_number(text: &str) -> Option<String> {
    let float = |text: &str| {
        let value: f64 = text.parse().ok()?;
        Some(float_repr(if value == 0.0 { 0.0 } else { value }))
    };
    let Some((mantissa, power)) = text.split_once(['e', 'E']) else {
        return match text {
            "-0" => Some("0".into()),
            text if text.contains('.') => float(text),
            whole => Some(whole.into()),
        };
    };
    let (sign, mantissa) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |rest| ("-", rest));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let zeros = power.parse::<i64>().unwrap_or(i64::MAX) - fraction.len() as i64;
    if !(0..NUMERIC_DIGITS).contains(&zeros) {
        return float(text);
    }
    let digits = format!("{whole}{fraction}{}", "0".repeat(zeros as usize));
    Some(match digits.trim_start_matches('0') {
        "" => "0".into(),
        digits => format!("{sign}{digits}"),
    })
}

/// The text of a JSON string that `text` starts with, and what follows it.
fn string(text: &str) -> Option<(String, &str)> {
    let mut escaped = false;
    let end = text.strip_prefix('"')?.bytes().position(|byte| {
        let ends = byte == b'"' && !escaped;
        escaped = byte == b'\\' && !escaped;
        ends
    })?;
    let (string, rest) = text.split_at(end + 2);
    Some((serde_json::from_str(string).ok()?, rest))
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// `json.dumps(json.loads(text), sort_keys=True, ensure_ascii=False, separators=(",", ":"))`, None where the text is no
/// JSON. It works on the text, because a `Value` holds neither every digit nor every depth that the database does, and
/// without recursion.
fn canonical_json(text: &str) -> Option<String> {
    enum Open {
        List(Vec<String>),
        /// The members so far, and the name of the one being read.
        Dict(BTreeMap<String, String>, String),
    }
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
            .expect("a fixed pattern")
    });
    let space = |text| str::trim_start_matches(text, [' ', '\t', '\n', '\r']);
    let name = |text| {
        let (name, rest) = string(space(text))?;
        Some((name, space(rest).strip_prefix(':')?))
    };
    let mut open: Vec<Open> = Vec::new();
    let mut rest = text;
    loop {
        rest = space(rest);
        let mut done;
        if let Some(inside) = rest.strip_prefix('[') {
            let Some(after) = space(inside).strip_prefix(']') else {
                open.push(Open::List(Vec::new()));
                rest = inside;
                continue;
            };
            (done, rest) = ("[]".to_owned(), after);
        } else if let Some(inside) = rest.strip_prefix('{') {
            let Some(after) = space(inside).strip_prefix('}') else {
                let (first, after) = name(inside)?;
                open.push(Open::Dict(BTreeMap::new(), first));
                rest = after;
                continue;
            };
            (done, rest) = ("{}".to_owned(), after);
        } else if let Some((text, after)) = string(rest) {
            (done, rest) = (quoted(&text), after);
        } else if let Some(number) = NUMBER.find(rest) {
            (done, rest) = (stored_number(number.as_str())?, &rest[number.end()..]);
        } else {
            let words = ["null", "true", "false", "NaN", "Infinity", "-Infinity"];
            let word = words.into_iter().find(|word| rest.starts_with(word))?;
            (done, rest) = (word.to_owned(), &rest[word.len()..]);
        }
        // The value is whole; so may be what holds it.
        loop {
            rest = space(rest);
            let Some(mut holder) = open.pop() else {
                return rest.is_empty().then_some(done);
            };
            let next = rest.strip_prefix(',');
            match &mut holder {
                Open::List(rows) => rows.push(done),
                Open::Dict(rows, name) => _ = rows.insert(std::mem::take(name), done),
            }
            if let Some(next) = next {
                rest = next;
                if let Open::Dict(_, member) = &mut holder {
                    (*member, rest) = name(next)?;
                }
                open.push(holder);
                break;
            }
            (done, rest) = match holder {
                Open::List(rows) => (format!("[{}]", rows.join(",")), rest.strip_prefix(']')?),
                Open::Dict(rows, _) => (members(&rows), rest.strip_prefix('}')?),
            };
        }
    }
}

fn members(rows: &BTreeMap<String, String>) -> String {
    let rows = rows.iter();
    let rows: Vec<_> = rows
        .map(|(name, value)| format!("{}:{value}", quoted(name)))
        .collect();
    format!("{{{}}}", rows.join(","))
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
    fn canonical(&self, row: &Map<String, Value>) -> String {
        let fields = self.fields.iter().filter_map(|&name| {
            let text = match row.get(name)? {
                Value::Null => return None,
                Value::String(text) if name == self.json => canonical_json(text),
                Value::String(_) => None,
                // The text that is written to the database.
                value => canonical_json(&py::dumps(value)),
            };
            let text = text.unwrap_or_else(|| quoted(&py::str(&row[name])));
            Some((name.to_owned(), text))
        });
        members(&fields.collect())
    }

    /// The columns to read for `verify`: the jsonb one as its text, which `Value` might not hold.
    fn columns(&self, names: &[&str]) -> String {
        let names = names.iter().map(|&name| {
            if name == self.json {
                format!("{name}::text AS {name}")
            } else {
                name.to_owned()
            }
        });
        names.collect::<Vec<_>>().join(", ")
    }

    /// A row read with `columns`, as Python has it: a jsonb column that holds a text gives that text, which may be JSON
    /// itself.
    fn read(&self, row: &mut Value) {
        if let Some(value) = row.get_mut(self.json) {
            let Value::String(column) = value else { return };
            if column == "null" {
                *value = Value::Null;
            } else if let Some((text, "")) = string(column) {
                *column = text;
            }
        }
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
        core.columns(columns)
    );
    let mut rows = pg::execute(&app, &sql, &Value::Null)
        .await
        .unwrap_or_default();
    // Hashing a long table takes a while.
    let found = tokio::task::spawn_blocking(move || {
        rows.iter_mut().for_each(|row| core.read(row));
        core.verify(&rows)
    });
    let found = found.await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(report(table, app.part::<Chains>().enabled, found)))
}

fn report(table: &str, enabled: bool, found: Value) -> Value {
    let mut report = json!({"object": format!("mios.audit.{table}.chain"), "enabled": enabled});
    if let (Some(report), Value::Object(found)) = (report.as_object_mut(), found) {
        report.extend(found);
    }
    report
}

// ---- the command line --------------------------------------------------------------------------

const USAGE: &str = "usage: mios-chain-verify [-h] [--table {event,session}]";

/// `mios-chain-verify [--table {event,session}]`: check the chain with the database client a confined account can use.
/// Returns 0 for a whole chain, 1 for a broken one and 2 when it cannot be read.
pub fn main(args: &[String]) -> i32 {
    let table = match table(args) {
        Ok(Some(table)) => table,
        Ok(None) => {
            println!("{USAGE}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}\nmios-chain-verify: error: {why}");
            return 2;
        }
    };
    let client = std::env::var("MIOS_PG_QUERY").unwrap_or_default();
    let client = match client.as_str() {
        "" => "/usr/libexec/mios/mios-pg-query",
        client => client,
    };
    let (report, status) = told(table, stored_rows(client, table));
    println!("{report}");
    status
}

/// The table `args` names; None asks for the usage. Other arguments are ignored.
fn table(args: &[String]) -> Result<Option<&'static str>, String> {
    let mut table = "event";
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let name = match arg {
            "-h" | "--help" => return Ok(None),
            "--table" => args
                .next()
                .filter(|name| !name.starts_with('-'))
                .ok_or("argument --table: expected one argument")?,
            _ => match arg.strip_prefix("--table=") {
                Some(name) => name,
                None => continue,
            },
        };
        let known = ["event", "session"]
            .into_iter()
            .find(|known| *known == name);
        table = known.ok_or_else(|| {
            format!("argument --table: invalid choice: '{name}' (choose from event, session)")
        })?;
    }
    Ok(Some(table))
}

/// The chained rows as the JSON text the database client prints.
fn stored_rows(client: &str, table: &str) -> Result<String, String> {
    let columns = match table {
        "session" => SESSION_VERIFY_COLS.join(", "),
        _ => VERIFY_COLS.join(", "),
    };
    let sql = format!(
        "SELECT coalesce(json_agg(row_to_json(t) ORDER BY t.chain_seq), '[]') \
         FROM (SELECT {columns} FROM {table} WHERE chain_hash IS NOT NULL) t;"
    );
    let ask = json!({"sql": sql, "params": []}).to_string();
    let limit = std::time::Duration::from_secs(60);
    let argv = [client, "--exec-json"];
    let done = mios_runtime::support::run(&argv, Some(ask.as_bytes()), Some(limit))
        .map_err(|why| format!("pg query failed to launch: {why}"))?;
    if done.timed_out {
        return Err("pg query failed to launch: no answer in 60 seconds".into());
    }
    if done.code != 0 {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!("pg read failed: {}", why.trim()));
    }
    String::from_utf8(done.stdout).map_err(|why| format!("pg query failed to launch: {why}"))
}

/// The report on the rows and the exit status; why they could not be read goes to stderr.
fn told(table: &str, stored: Result<String, String>) -> (String, i32) {
    let rows = stored.and_then(|text| match text.trim() {
        "" => Ok(Value::Null),
        text => {
            serde_json::from_str(text).map_err(|why| format!("could not parse pg output: {why}"))
        }
    });
    let found = match rows {
        Ok(rows) => {
            let core = if table == "session" { SESSION } else { EVENT };
            core.verify(rows.as_array().map_or(&[][..], Vec::as_slice))
        }
        Err(why) => {
            eprintln!("mios-chain-verify: {why}");
            json!({"ok": false, "error": "read_failed"})
        }
    };
    let status = match (&found["ok"], found.get("error")) {
        (_, Some(_)) => 2,
        (ok, None) => i32::from(*ok != true),
    };
    let mut report = json!({"object": format!("mios.audit.{table}.chain")});
    if let (Some(report), Value::Object(found)) = (report.as_object_mut(), found) {
        report.extend(found);
    }
    (py::dumps(&report), status)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Stamp = fn(&Arc<App>, Value) -> Value;
    type Verify = fn(&[Value]) -> Value;
    type Env<'a> = &'a [(&'a str, &'a str)];
    const EVENTS: (Stamp, Verify) = (stamp, verify_chain);
    const SESSIONS: (Stamp, Verify) = (stamp_session, verify_session_chain);

    /// An app whose two chains were seeded with the newest row of the table.
    fn seeded(toml: &str, env: Env, newest: Option<Vec<Value>>) -> Arc<App> {
        let app = App::for_test(toml, env);
        let chains = app.part::<Chains>();
        seed(&chains.event, newest.clone());
        seed(&chains.session, newest);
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
            json!({"source": "swarm", "kind": "node_done", "payload": [1, 2, {"k": "v"}]}),
        ]
    }

    fn sessions() -> Vec<Value> {
        let row = |id: &str, kind: &str, meta| json!({"id": id, "kind": kind, "owui_chat_id": "chat1", "meta": meta});
        vec![
            row(
                "session:1",
                "llm_io",
                json!({"prompt": "p1", "completion": "c1"}),
            ),
            row(
                "session:2",
                "tool_io",
                json!({"tool": "t1", "args": {}, "output": "o1"}),
            ),
            row(
                "session:3",
                "llm_io",
                json!({"prompt": "p2", "completion": "c2"}),
            ),
        ]
    }

    fn report_of(ok: bool, checked: usize, broken: Option<i64>) -> Value {
        json!({"ok": ok, "checked": checked, "first_broken_seq": broken})
    }

    #[test]
    fn rows_are_linked_and_every_change_is_found() {
        let event = |payload| json!({"source": "s", "kind": "k", "payload": payload});
        let nested = json!({"b": 2, "a": 1, "nested": [3, {"z": 9}]});
        let nested_hash = "965fe94f3a107bc7b6e3b77927357d578652e666a279753fcb29299ae95f30e6";
        let ab = "ab".repeat(32);
        // Each number changes when read or written carelessly.
        let digits =
            r#"{"score":0.24225444595267198,"id":18446744073709551615,"tie":1341093126255369.25}"#;
        let digits = serde_json::from_str(digits).unwrap();
        // The newest row found, the rows then stamped and their hashes in the database.
        #[rustfmt::skip]
        let chains: [(&str, _, _, _, &[&str]); 8] = [
            ("events", EVENTS, vec![], events(), &[
                "12017e8195423e1785d3a698de3d856fc3fd453c7741906b6451f36e48123dfe",
                "3744b07a7d187fd723c671d48a8fe5386b3324c3de4539b454c693fae448aeb8",
                "80f1510debe38a0dd708adfebad2dcbcc6e519c920f9616699013c9edfb8a76d",
                "2a96e7ac90fc54f7eb7941edbbf1df016c68f11ad0753b1fa35461ce1fd78898",
                "58a69730b380b5d5e5064846b44ab0849357765071c4073ec640f9fbd6d7e5ac"]),
            ("a payload as JSON text", EVENTS, vec![json!({})], vec![event(nested.to_string().into())], &[nested_hash]),
            ("the same payload parsed", EVENTS, vec![json!({"chain_seq": 0, "chain_hash": ""})], vec![event(nested)], &[nested_hash]),
            ("a payload of free text", EVENTS, vec![], vec![event("hello world".into())],
                &["72f8f23ef66bc2017a24c2cf110c84711a6365e95a17199c7faf4f4af6d69a70"]),
            ("numbers with every digit", EVENTS, vec![], vec![event(digits)],
                &["412e94ed5e92b727730c8bc2bb03dd282387c473130c5ce3cc13bde1ce2dab4e"]),
            ("events after others", EVENTS, vec![json!({"chain_seq": 4, "chain_hash": ab})],
                vec![json!({"source": "x", "kind": "k", "severity": "info", "summary": "s", "payload": {"a": 1}, "id": 7})],
                &["cd8c0b6e7621c2e588ab0de1b868394f903432ada4f7cd2ff862ad0d76f58f1d"]),
            ("sessions", SESSIONS, vec![], sessions(), &[
                "1522394aa199cfa34aabfe5165a3136b702fd89394fa146c07b3c73bf1056c83",
                "941e2f0829a29855f130b7c49637715e688d5cac72cce9683232f7e46f12e53a",
                "91955ebd6e7e71755df088d260378f4d0e6b91d77699683f63b903cc78df256d"]),
            ("sessions after others", SESSIONS, vec![json!({"chain_seq": 41, "chain_hash": ab})],
                sessions()[..1].to_vec(), &["c96633cece0fe47f524b3dbdaed195c4277688481bd81610226bbef00aa9aedf"]),
        ];
        for (case, (stamp, verify), newest, rows, hashes) in chains {
            let head = newest.first().cloned().unwrap_or_default();
            let mut seq = head["chain_seq"].as_i64().unwrap_or(0);
            let start = head["chain_hash"].as_str().filter(|hash| !hash.is_empty());
            let mut previous = start.unwrap_or(&GENESIS).to_owned();
            let app = seeded("", &[], Some(newest));
            let mut stamped = Vec::new();
            assert_eq!(rows.len(), hashes.len(), "{case}");
            for (row, hash) in rows.into_iter().zip(hashes) {
                seq += 1;
                // The columns come last, in this order.
                let columns = json!({"chain_seq": seq, "prev_hash": previous, "chain_hash": hash});
                let mut expected = row.clone();
                let columns = columns.as_object().unwrap().clone();
                expected.as_object_mut().unwrap().extend(columns);
                let row = stamp(&app, row);
                assert_eq!(row.to_string(), expected.to_string(), "{case}");
                // Stamping again changes neither the row nor, as the next one shows, the chain.
                assert_eq!(stamp(&app, row.clone()), row, "{case}, again");
                stamped.push(row);
                previous = (*hash).to_owned();
            }
            let whole = match start {
                None => report_of(true, hashes.len(), None),
                // Without the rows before it the first link is broken.
                Some(_) => report_of(false, 0, Some(seq)),
            };
            assert_eq!(verify(&stamped), whole, "{case}");
        }

        type Edit = fn(&mut Vec<Value>);
        #[rustfmt::skip]
        let edits: [(&str, _, Edit, Value); 9] = [
            ("the payload parsed, as the database gives it", EVENTS, |rows| {
                rows[2]["payload"] = serde_json::from_str(rows[2]["payload"].as_str().unwrap()).unwrap();
            }, report_of(true, 5, None)),
            ("no rows", EVENTS, Vec::clear, report_of(true, 0, None)),
            ("first payload", EVENTS, |rows| rows[0]["payload"] = "A PLAIN STRING PAYLOAD".into(), report_of(false, 0, Some(1))),
            ("second payload", EVENTS, |rows| rows[1]["payload"] = 43.into(), report_of(false, 1, Some(2))),
            ("hash", EVENTS, |rows| rows[2]["chain_hash"] = "0".repeat(64).into(), report_of(false, 2, Some(3))),
            ("link", EVENTS, |rows| rows[3]["prev_hash"] = "0".repeat(64).into(), report_of(false, 3, Some(4))),
            ("deleted row", EVENTS, |rows| _ = rows.remove(1), report_of(false, 1, Some(3))),
            ("no sessions", SESSIONS, Vec::clear, report_of(true, 0, None)),
            ("session meta", SESSIONS, |rows| rows[1]["meta"]["output"] = "altered output".into(), report_of(false, 1, Some(2))),
        ];
        for (case, (stamp, verify), edit, expected) in edits {
            let app = seeded("", &[], Some(vec![]));
            let rows = if case.contains("session") {
                sessions()
            } else {
                events()
            };
            let mut rows: Vec<Value> = rows.into_iter().map(|row| stamp(&app, row)).collect();
            edit(&mut rows);
            assert_eq!(verify(&rows), expected, "{case}");
        }

        // A NUL is hashed as it is stored, also with redaction off for the table.
        for toml in ["", "[security.redact]\ntables = ['verb']"] {
            let app = seeded(toml, &[], Some(vec![]));
            let sent = json!({"kind": "k", "payload": {"a\0": "\0", "b": ["x\0"]}});
            let row = stamp(&app, pg::redacted(&app, "event", &sent));
            let stored = json!({"a\u{fffd}": "\u{fffd}", "b": ["x\u{fffd}"]});
            assert_eq!(row["payload"], stored, "{toml}");
            assert_eq!(verify_chain(&[row]), report_of(true, 1, None), "{toml}");
        }

        // Whether rows are chained: the switch is on and the newest row could be read.
        let off = "[audit]\nchain_enable = false";
        let switch = "MIOS_AUDIT_CHAIN_ENABLE";
        #[rustfmt::skip]
        let switches: [(&str, Env, bool, bool); 7] = [
            ("", &[], true, true),
            ("", &[], false, true),
            (off, &[], true, false),
            (off, &[(switch, " Yes ")], true, true),
            ("", &[(switch, "0")], true, false),
            // Unlike most switches this one does not take "on".
            ("", &[(switch, "on")], true, false),
            (off, &[(switch, "")], true, false),
        ];
        for (toml, env, read, enabled) in switches {
            let app = seeded(toml, env, read.then(Vec::new));
            assert_eq!(app.part::<Chains>().enabled, enabled, "{toml} {env:?}");
            for (stamp, _) in [EVENTS, SESSIONS] {
                let row = json!({"id": "i", "source": "s", "kind": "k"});
                let stamped = stamp(&app, row.clone());
                let unchanged = stamped == row;
                assert_eq!(unchanged, !(read && enabled), "{toml} {env:?} {read}");
            }
        }
    }

    #[test]
    fn json_is_read_as_the_database_and_python_have_it() {
        #[rustfmt::skip]
        let texts = [
            ("[-0, -0.0, 1e2, 1.5E+3, 12e-1, 1e+20, 0e9]", Some("[0,0.0,100,1500,1.2,100000000000000000000,0]")),
            (r#" {"b":1 , "a":"\u00e9\"\\","b":[2]} "#, Some(r#"{"a":"é\"\\","b":[2]}"#)),
            ("[[], {}, [[null,true]]]", Some("[[],{},[[null,true]]]")),
            ("", None), ("[1,]", None), ("{\"a\"}", None), ("[1", None), ("1 2", None),
            ("01", None), ("{1:2}", None), ("\"\\\"", None), ("]", None), ("[1}", None),
        ];
        for (text, read) in texts {
            assert_eq!(canonical_json(text).as_deref(), read, "{text}");
        }
        for (column, read) in [
            ("null", Value::Null),
            (r#""{\"a\":1}""#, json!("{\"a\":1}")),
        ] {
            let mut row = json!({"payload": column});
            EVENT.read(&mut row);
            assert_eq!(row, json!({"payload": read}), "{column}");
        }

        // A row the other server wrote verifies however deep or large it is.
        let (deep, up) = ("[".repeat(200), "]".repeat(200));
        let huge = format!("1{}", "0".repeat(400));
        let payload = format!(
            r#"{{"b": [123456789012345678901234567890, -9223372036854775809, {{}}], "a": {deep}{up}, "z": {huge}, "f": 1.50}}"#
        );
        for (payload, expected) in [
            (payload.clone(), report_of(true, 1, None)),
            (
                payload.replace("1.50", "1.51"),
                report_of(false, 0, Some(1)),
            ),
        ] {
            let mut row = json!({"chain_seq": 1, "source": "s", "kind": "k", "payload": payload,
                "chain_hash": "7b956a3c43483d9a11d59b5d56178b727575dd466ff046121028b1852d5a99c8"});
            EVENT.read(&mut row);
            assert_eq!(EVENT.verify(&[row]), expected);
        }
        assert_eq!(
            report("session", true, verify_session_chain(&[])).to_string(),
            r#"{"object":"mios.audit.session.chain","enabled":true,"ok":true,"checked":0,"first_broken_seq":null}"#
        );
    }

    #[test]
    fn the_command_tells_a_whole_a_broken_and_an_unread_chain_apart() {
        let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        #[rustfmt::skip]
        let asked = [
            ("", Ok(Some("event"))),
            ("--quiet --table session x", Ok(Some("session"))),
            ("--table=session --table=event", Ok(Some("event"))),
            ("--table other --help", Err("argument --table: invalid choice: 'other' (choose from event, session)")),
            ("--table", Err("argument --table: expected one argument")),
            ("--table --help", Err("argument --table: expected one argument")),
            ("--table session -h", Ok(None)),
        ];
        for (args, want) in asked {
            assert_eq!(table(&words(args)), want.map_err(String::from), "{args}");
        }

        let app = seeded("", &[], Some(vec![]));
        let chain: Vec<_> = events().into_iter().map(|row| stamp(&app, row)).collect();
        let whole = Value::from(chain).to_string();
        let broken = whole.replacen("a plain string", "another string", 1);
        let failed = r#""ok": false, "error": "read_failed""#;
        #[rustfmt::skip]
        let told_of = [
            ("event", Ok(whole.clone()), r#""ok": true, "checked": 5, "first_broken_seq": null"#, 0),
            ("event", Ok(broken), r#""ok": false, "checked": 0, "first_broken_seq": 1"#, 1),
            ("session", Ok("[]\n".into()), r#""ok": true, "checked": 0, "first_broken_seq": null"#, 0),
            ("event", Ok("not JSON".into()), failed, 2),
            // Real programs in place of the database client: one says nothing, one fails, one is missing.
            ("event", stored_rows("true", "event"), r#""ok": true, "checked": 0, "first_broken_seq": null"#, 0),
            ("event", stored_rows("false", "event"), failed, 2),
            ("session", stored_rows("/nonexistent/client", "session"), failed, 2),
        ];
        for (table, stored, want, status) in told_of {
            let want = format!(r#"{{"object": "mios.audit.{table}.chain", {want}}}"#);
            assert_eq!(told(table, stored), (want, status));
        }
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_row_with_a_nul_is_hashed_as_it_is_stored() {
        use crate::dbwrite::{db_create, Create};
        let database = pg::testing::Database::with_schema("audit_nul").await;
        let app = database.app("", &[]);
        seed_from_db(&app).await;
        let row = json!({"source": "s", "kind": "k\0", "summary": "a\0b",
                         "payload": {"args": {"p\0": ["/a\0b"]}}});
        db_create(&app, "event", &row, Create::default());
        database.until("SELECT count(*) FROM event", 1).await;
        let Ok(Json(found)) = chain_verify(State(app), Query(HashMap::new())).await else {
            panic!("no report");
        };
        assert_eq!((&found["ok"], &found["checked"]), (&json!(true), &json!(1)));
        let stored = database.rows("SELECT summary, payload FROM event").await;
        let payload = json!({"args": {"p\u{fffd}": ["/a\u{fffd}b"]}});
        assert_eq!(
            stored,
            [json!({"summary": "a\u{fffd}b", "payload": payload})]
        );
    }
}
