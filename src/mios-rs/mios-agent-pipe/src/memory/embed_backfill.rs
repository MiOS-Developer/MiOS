// AI-hint: One-shot worker that re-embeds database rows whose vector is missing or was made under another embedding identity.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py, usr/lib/systemd/system/mios-embed-backfill.service
use crate::{
    app::App,
    argval, http,
    kernel::config::{env_set, merged},
    memory::pg,
    py,
    routing::{toolsearch, verbcatalog},
};
use futures_util::future::BoxFuture;
use mios_runtime::support::{float_repr, Json};
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

/// Length of every `emb` column.
const DIMENSIONS: usize = 768;
/// Rows of one table per run.
const BATCH: usize = 500;
const MAX_CONSECUTIVE_FAILURES: u32 = 5;
const RUN_BUDGET_S: f64 = 90.0;
const VERSION: &str = "nomic-768-v1";
const PREFIX: &str = "search_document: ";

struct Table {
    name: &'static str,
    key: &'static [&'static str],
    /// What `document` reads, and the key.
    columns: &'static str,
}

const fn table(name: &'static str, key: &'static [&'static str], columns: &'static str) -> Table {
    Table { name, key, columns }
}

/// Every table with an `emb` column that this worker fills (a test below lists the others).
const TABLES: [Table; 11] = [
    table("skill", &["id"], "id, name, description"),
    table(
        "verb",
        &["name"],
        "name, desc_default, examples, model_name",
    ),
    table(
        "tool_call",
        &["id"],
        "id, tool, args::text AS args, result_preview, output",
    ),
    table("directory_entry", &["id"], "id, path, kind, size, summary"),
    table("event", &["id"], "id, act_type, summary"),
    table("session", &["id"], "id, meta"),
    table(
        "config_kv",
        &["id"],
        "id, scope, key, description, value::text AS value",
    ),
    table(
        "account_preference",
        &["account_id", "layer", "key"],
        "account_id, layer, key, value::text AS value",
    ),
    table("feature_set", &["id"], "id, name, description"),
    table("system_logs", &["id"], "id, unit, message"),
    table("threat_events", &["id"], "id, description"),
];

/// A json column's value; one that was stored as JSON text is read again.
fn decoded(value: &Value) -> Value {
    let inner = value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok());
    inner.unwrap_or_else(|| value.clone())
}

/// `json.dumps` of a jsonb column that was selected as text: PostgreSQL writes the same but for non-ASCII characters
/// and fractions. A number of any size and any depth of nesting stay as they are.
fn dumped(text: &str) -> String {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:[^"\\]|\\.)*"|-?\d+\.\d+"#)
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let python = |token: &Captures| {
        let token = &token[0];
        match (serde_json::from_str::<String>(token), token.parse()) {
            (Ok(text), _) => py::dumps(&text.into()),
            (_, Ok(number)) => float_repr(number),
            _ => token.to_owned(),
        }
    };
    TOKEN.replace_all(text, python).into_owned()
}

/// `row.get(a) or row.get(b) or ""`
fn first(row: &Value, names: [&str; 2]) -> String {
    let set = names.into_iter().map(|name| &row[name]);
    set.map(py::str_or_empty)
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

/// The text a row is embedded by; empty when it has none.
fn document(table: &str, row: &Value) -> String {
    let field = |name: &str| py::str_or_empty(&row[name]);
    let value = || match row["value"].as_str() {
        None | Some("null") => String::new(),
        Some(value) => dumped(value),
    };
    let text = match table {
        "skill" => format!(
            "Skill: {}\nDescription: {}",
            field("name"),
            field("description")
        ),
        "verb" => {
            let mut text = format!(
                "{}: {}",
                first(row, ["model_name", "name"]),
                field("desc_default")
            );
            let stored = Some(&row["examples"]).filter(|examples| py::truthy(examples));
            if let Some(Value::Array(examples)) = stored.map(decoded) {
                let mut examples: Vec<_> = examples.iter().map(py::str).collect();
                examples.retain(|example| !argval::strip(example).is_empty());
                text.push_str("\nExample requests: ");
                text.push_str(&examples.join(" | "));
            }
            text
        }
        "tool_call" => {
            let args = match row["args"].as_str() {
                None => "{}".into(),
                Some(text) => match serde_json::from_str::<Value>(text) {
                    Ok(args) if !py::truthy(&args) => "{}".into(),
                    Ok(Value::String(inner)) => match serde_json::from_str(&inner) {
                        Ok(args) => py::dumps(&args),
                        // What only Python's reader takes, such as NaN.
                        Err(_) => Json::parse(&inner)
                            .map_or_else(|_| dumped(text), |args| args.dumps(false, true)),
                    },
                    _ => dumped(text),
                },
            };
            format!(
                "Tool Call: {}\nArguments: {}\nResult: {}",
                field("tool"),
                args,
                first(row, ["result_preview", "output"])
            )
        }
        "directory_entry" => format!(
            "File: {}\nKind: {}\nSize: {} bytes\nSummary: {}",
            field("path"),
            field("kind"),
            row["size"].as_i64().unwrap_or(0),
            field("summary")
        ),
        "event" => format!(
            "Event: {}\nSummary: {}",
            field("act_type"),
            field("summary")
        ),
        "session" => {
            let meta = decoded(&row["meta"]);
            format!(
                "Session Title: {}\nPrompt: {}",
                py::str_or_empty(&meta["title"]),
                first(&meta, ["first_prompt", "first_user_text"])
            )
        }
        "config_kv" => format!(
            "Config [{}.{}]: {}\nValue: {}",
            field("scope"),
            field("key"),
            field("description"),
            value()
        ),
        "account_preference" => format!("Preference {}: {}", field("key"), value()),
        "feature_set" => {
            format!(
                "Feature: {}\nDescription: {}",
                field("name"),
                field("description")
            )
        }
        // The same text the log streamer embeds when it writes a row, so both land in the same place.
        "system_logs" => format!("[{}] {}", field("unit"), field("message")),
        _ => field("description"),
    };
    argval::strip(&text).to_owned()
}

/// `float(value)`, or None where Python raises.
fn float(value: &Json) -> Option<f64> {
    match value {
        Json::Float(number) => Some(*number),
        Json::Int(number) => Some(*number as f64),
        Json::Bool(yes) => Some(f64::from(u8::from(*yes))),
        Json::Str(text) => py::float(&text.as_str().into()),
        _ => None,
    }
}

/// The status and the body; an answer that breaks off is a failure whatever its status.
async fn whole(request: http::Request) -> Result<(u16, Vec<u8>), http::Error> {
    let answer = request.send().await?;
    Ok((answer.status, answer.bytes().await?))
}

struct Lane {
    url: String,
    model: String,
}

impl Lane {
    fn of(app: &App) -> Lane {
        let url = env_set(app, "MIOS_VERB_EMBED_URL").unwrap_or_else(|| {
            let port = env_set(app, "MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|| "8500".into());
            // `int()` takes spaces around the number; the client below does not.
            let port = Some(port.trim())
                .filter(|port| !port.is_empty())
                .unwrap_or(&port);
            format!("http://localhost:{port}/v1/embeddings")
        });
        Lane {
            url,
            model: env_set(app, "MIOS_AI_EMBED_MODEL").unwrap_or_else(|| "nomic-embed-text".into()),
        }
    }

    /// `/v1/models` of the same server; without a server in the URL the path alone, which cannot be asked.
    fn probe(&self) -> String {
        let url = self.url.trim_start_matches(|c| c <= ' ');
        let server = url.split_once("://").filter(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        });
        let server = server.map(|(scheme, rest)| {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            format!("{}://{}", scheme.to_lowercase(), &rest[..end])
        });
        server.unwrap_or_default() + "/v1/models"
    }

    async fn ready(&self) -> bool {
        let probe = self.probe();
        match whole(http::get(&probe).timeout(5.0)).await {
            Ok((200, _)) => return true,
            Ok((status, _)) => crate::warning!(
                "Embeddings readiness probe {probe} returned HTTP {status}; skipping backfill."
            ),
            Err(why) => crate::warning!(
                "Embeddings readiness probe {probe} failed ({why}); skipping backfill."
            ),
        }
        false
    }

    async fn embed(&self, text: &str) -> Option<Vec<f64>> {
        let prefix = if text.starts_with(PREFIX) { "" } else { PREFIX };
        let body = json!({"model": self.model, "input": format!("{prefix}{text}")});
        for attempt in 1..=3 {
            match self.ask(&body).await {
                Ok(vector) => return Some(vector),
                Err(why) => crate::warning!("Embedding attempt {attempt} {why}"),
            }
            if attempt < 3 {
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
        }
        None
    }

    async fn ask(&self, body: &Value) -> Result<Vec<f64>, String> {
        // The client below would trim these and ask an address the Python never did.
        if self.url.starts_with(' ') || self.url.contains(|c: char| c.is_ascii_control()) {
            return Err("raised exception: the URL has white space around it".into());
        }
        let path = self.url.trim_end_matches(' ');
        let url = path.to_owned() + &"%20".repeat(self.url.len() - path.len());
        let (status, body) = whole(http::post(&url, body).timeout(10.0))
            .await
            .map_err(|why| format!("raised exception: {why}"))?;
        if status == 200 {
            let body = py::json_text(&body).map_err(|why| format!("raised exception: {why}"))?;
            // Not serde: it refuses the whole answer for one NaN, and asking again would not change it.
            let data = Json::parse(&body).map_err(|why| format!("raised exception: {why}"))?;
            let item = match data.get("data") {
                Some(Json::List(items)) => items.first(),
                _ => None,
            };
            let vector = data
                .get("embedding")
                .filter(|vector| **vector != Json::Null)
                .or_else(|| item?.get("embedding"));
            if let Some(Json::List(numbers)) = vector.filter(|v| **v != Json::List(Vec::new())) {
                let numbers: Option<Vec<f64>> = numbers.iter().map(float).collect();
                return numbers.ok_or_else(|| "answered with a vector that is not numbers".into());
            }
        }
        Err(format!("failed with status {status}"))
    }
}

/// Rows written per table; empty when the embedding lane is not ready.
pub(super) async fn run_backfill(app: &Arc<App>) -> Result<Map<String, Value>, String> {
    let lane = Lane::of(app);
    let mut results = Map::new();
    if !lane.ready().await {
        return Ok(results);
    }
    let budget_s = match env_set(app, "MIOS_EMBED_BACKFILL_BUDGET_S") {
        None => RUN_BUDGET_S,
        Some(text) => py::float(&Value::from(text))
            .ok_or("MIOS_EMBED_BACKFILL_BUDGET_S is not a number of seconds")?,
    };
    // The first setting and the first login read all the files; as in the Python that is not part of the budget.
    let settings = app.clone();
    let read = move || (merged(&settings), pg::dsn(&settings).is_ok());
    let _ = tokio::task::spawn_blocking(read).await;
    let started = Instant::now();
    let mut failures = 0;

    for Table { name, key, columns } in TABLES {
        let version = match name {
            "verb" => verb_version(app).await.unwrap_or_else(|| VERSION.into()),
            _ => VERSION.into(),
        };
        let select = format!(
            "SELECT {columns} FROM {name} \
             WHERE emb IS NULL OR (emb_version IS DISTINCT FROM %(ver)s) \
             ORDER BY {} LIMIT {BATCH}",
            key.join(", ")
        );
        let matches: Vec<_> = key.iter().map(|k| format!("{k} = %({k})s")).collect();
        let update = format!(
            "UPDATE {name} \
             SET emb = %(emb)s::vector, emb_model = %(model)s, emb_version = %(ver)s \
             WHERE {}",
            matches.join(" AND ")
        );
        let rows = pg::execute(app, &select, &json!({"ver": version}))
            .await
            .unwrap_or_default();
        let mut written = 0;
        for row in &rows {
            if budget_s > 0.0 && started.elapsed().as_secs_f64() >= budget_s {
                crate::info!("Embedding backfill time budget ({budget_s:.1}s) reached; exiting cleanly until next run.");
                results.insert(name.into(), written.into());
                return Ok(results);
            }
            let text = document(name, row);
            if text.is_empty() {
                continue;
            }
            let id = match key {
                [one] => py::str(&row[*one]),
                _ => {
                    let values: Vec<_> = key.iter().map(|k| py::repr(&row[*k])).collect();
                    format!("({})", values.join(", "))
                }
            };
            let vector = lane.embed(&text).await;
            if vector.is_none() {
                crate::warning!("Failed to embed text for {name} row {id}");
            }
            let usable = vector.filter(|vector| {
                let usable = vector.len() == DIMENSIONS && vector.iter().all(|x| x.is_finite());
                if !usable {
                    crate::warning!(
                        "Rejecting embedding for {name} row {id}: expected {DIMENSIONS} finite dimensions, got {}",
                        vector.len()
                    );
                }
                usable
            });
            let Some(vector) = usable else {
                failures += 1;
                if failures >= MAX_CONSECUTIVE_FAILURES {
                    crate::warning!(
                        "Aborting embedding backfill cleanly after {failures} consecutive failures"
                    );
                    results.insert(name.into(), written.into());
                    return Ok(results);
                }
                continue;
            };
            failures = 0;
            let mut params = json!({"emb": vector, "model": lane.model, "ver": version});
            for k in key {
                params[*k] = row[*k].clone();
            }
            if pg::execute(app, &update, &params).await.is_some() {
                written += 1;
            }
        }
        results.insert(name.into(), written.into());
        if !rows.is_empty() {
            crate::info!("Completed embedding backfill for table {name}: {written} rows updated");
        }
    }
    Ok(results)
}

/// Verbs carry the fingerprint of the whole catalog; None when the catalog cannot be read.
async fn verb_version(app: &Arc<App>) -> Option<String> {
    let app = app.clone();
    let load = move || verbcatalog::load_verb_catalog(&app);
    let verbs = tokio::task::spawn_blocking(load).await.ok()?.ok()?;
    Some(toolsearch::fingerprint(&verbs))
}

/// `python -m mios_pipe.memory.embed_backfill`: one bounded pass over every embeddable table. It ends the process with
/// status 1 when a setting cannot be read, so the service shows as failed.
pub fn main<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        crate::info!("Starting embedding backfill worker...");
        match run_backfill(app).await {
            Ok(results) => crate::info!(
                "Backfill completed. Results: {}",
                py::repr(&Value::Object(results))
            ),
            Err(why) => {
                crate::error!("{why}");
                std::process::exit(1);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::pg::testing::Database;
    use axum::http::{Method, StatusCode, Uri};
    use futures_util::future::join_all;
    use std::{collections::BTreeSet, sync::Mutex};

    /// An embedding server: what it was sent, and the answer it gives next. An answer of several texts gives one each,
    /// an empty text is always a 503.
    #[derive(Clone, Default)]
    struct Server(Arc<Mutex<State>>);

    #[derive(Default)]
    struct State {
        asked: Vec<String>,
        status: u16,
        bodies: Vec<Vec<u8>>,
    }

    impl Server {
        /// Its `/v1/models` answers with status `probe`.
        async fn start(probe: u16) -> (Server, String) {
            let server = Server::default();
            let held = server.clone();
            let answer = move |method: Method, uri: Uri, body: String| async move {
                let mut held = held.0.lock().unwrap();
                let path = uri.path();
                let (status, said) = match (method, path) {
                    (Method::GET, "/v1/models") => (probe, Vec::new()),
                    (Method::POST, "/v1/embeddings") => {
                        let nth = held.asked.len() % held.bodies.len();
                        held.asked.push(body);
                        let body = held.bodies[nth].clone();
                        (if body.is_empty() { 503 } else { held.status }, body)
                    }
                    _ => (404, Vec::new()),
                };
                (StatusCode::from_u16(status).unwrap(), said)
            };
            let router = axum::Router::new().fallback(answer);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await });
            (server, url)
        }

        fn answers(&self, status: u16, bodies: &[impl AsRef<[u8]>]) {
            let bodies = bodies.iter().map(|body| body.as_ref().to_vec()).collect();
            let asked = Vec::new();
            *self.0.lock().unwrap() = State {
                asked,
                status,
                bodies,
            };
        }

        fn asked(&self) -> Vec<String> {
            self.0.lock().unwrap().asked.clone()
        }
    }

    fn lane(url: &str) -> Lane {
        let (url, model) = (url.into(), "m".into());
        Lane { url, model }
    }

    /// Each text is what the Python sent to the embedding lane for the same row.
    #[test]
    fn rows_tables_and_addresses_are_the_pythons() {
        for (table, row, text) in [
            (
                "skill",
                json!({"name": null, "description": null}),
                "Skill: \nDescription:",
            ),
            (
                "verb",
                json!({"name": "web_search", "desc_default": "search the web", "model_name": null,
                       "examples": ["find news", " ", "look"]}),
                "web_search: search the web\nExample requests: find news | look",
            ),
            (
                "verb",
                json!({"name": "read_file", "desc_default": "read a file", "model_name": "open_file",
                       "examples": null}),
                "open_file: read a file",
            ),
            (
                "tool_call",
                json!({"tool": "t", "args": r#"{"b": 2, "n": 1.50, "q": "é 1.50", "big": 12345678901234567890123, "low": 0.0000001}"#,
                       "result_preview": null, "output": "out"}),
                "Tool Call: t\nArguments: {\"b\": 2, \"n\": 1.5, \"q\": \"\\u00e9 1.50\", \
                 \"big\": 12345678901234567890123, \"low\": 1e-07}\nResult: out",
            ),
            (
                "tool_call",
                json!({"tool": "t", "args": r#""{\"b\":1}""#, "output": "\u{1c}\u{1f}"}),
                "Tool Call: t\nArguments: {\"b\": 1}\nResult:",
            ),
            (
                "tool_call",
                json!({"tool": "t", "args": r#""{\"b\": NaN}""#}),
                "Tool Call: t\nArguments: {\"b\": NaN}\nResult:",
            ),
            (
                "tool_call",
                json!({"tool": "t", "args": "\"ü 1.50\""}),
                "Tool Call: t\nArguments: \"\\u00fc 1.50\"\nResult:",
            ),
            (
                "tool_call",
                json!({"tool": "t", "args": "0.00"}),
                "Tool Call: t\nArguments: {}\nResult:",
            ),
            (
                "tool_call",
                json!({"tool": "t2", "args": null, "result_preview": "", "output": ""}),
                "Tool Call: t2\nArguments: {}\nResult:",
            ),
            (
                "directory_entry",
                json!({"path": "/p", "kind": "file", "size": 10, "summary": "s"}),
                "File: /p\nKind: file\nSize: 10 bytes\nSummary: s",
            ),
            (
                "event",
                json!({"act_type": null, "summary": "ev"}),
                "Event: \nSummary: ev",
            ),
            (
                "session",
                json!({"meta": "{\"title\":\"T\"}"}),
                "Session Title: T\nPrompt:",
            ),
            (
                "session",
                json!({"meta": {"first_user_text": "hi"}}),
                "Session Title: \nPrompt: hi",
            ),
            (
                "config_kv",
                json!({"scope": "ai", "key": "model", "description": "desc", "value": r#"{"a": [1, null]}"#}),
                "Config [ai.model]: desc\nValue: {\"a\": [1, null]}",
            ),
            (
                "config_kv",
                json!({"scope": "ai", "key": "x", "description": null, "value": "null"}),
                "Config [ai.x]: \nValue:",
            ),
            (
                "feature_set",
                json!({"name": "f", "description": "fd"}),
                "Feature: f\nDescription: fd",
            ),
            ("system_logs", json!({"unit": "u", "message": "m"}), "[u] m"),
            (
                "threat_events",
                json!({"description": " Flow odd "}),
                "Flow odd",
            ),
            ("threat_events", json!({"description": "  "}), ""),
            (
                "skill",
                json!({"name": "TestSkill", "description": "Doing cool things"}),
                "Skill: TestSkill\nDescription: Doing cool things",
            ),
            (
                "verb",
                json!({"name": "test_verb", "desc_default": "A description of a verb", "model_name": "TestVerb",
                       "examples": ["test standard usage", "another test"]}),
                "TestVerb: A description of a verb\nExample requests: test standard usage | another test",
            ),
            (
                "tool_call",
                json!({"tool": "web_search", "args": r#"{"query": "hello"}"#, "result_preview": "some search results"}),
                "Tool Call: web_search\nArguments: {\"query\": \"hello\"}\nResult: some search results",
            ),
            (
                "directory_entry",
                json!({"path": "/etc/hosts", "kind": "file", "size": 128, "summary": "Local DNS mappings"}),
                "File: /etc/hosts\nKind: file\nSize: 128 bytes\nSummary: Local DNS mappings",
            ),
            (
                "event",
                json!({"act_type": "critic", "summary": "Critic rejected action"}),
                "Event: critic\nSummary: Critic rejected action",
            ),
            (
                "session",
                json!({"meta": {"title": "My Session", "first_prompt": "Hello AI"}}),
                "Session Title: My Session\nPrompt: Hello AI",
            ),
            ("session", json!({"meta": "[1, 2]"}), "Session Title: \nPrompt:"),
        ] {
            assert_eq!(document(table, &row), text, "{table} {row}");
        }

        // A new table with an `emb` column is backfilled here, or listed below as not this worker's.
        let elsewhere = [
            "agent_memory",
            "appx_removal",
            "build_phase",
            "build_recipe",
            "capability_removal",
            "component_removal",
            "debloat_policy",
            "debloat_profile",
            "feature_removal",
            "knowledge",
            "lsfs_entries",
            "manifest_leaf",
            "manifest_node",
            "mios_identity.account_preferences",
            "mios_rag",
            "package_set",
            "person_pref",
            "preset",
            "xbox_feature",
        ];
        let schema = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/postgres/schema-init.sql"
        );
        let schema = std::fs::read_to_string(schema).unwrap();
        let named =
            regex::Regex::new(r"(?i)^(?:CREATE|ALTER) TABLE (?:IF NOT EXISTS )?([\w.]+)").unwrap();
        let mut current = "";
        let mut found = BTreeSet::new();
        for line in schema.lines() {
            if let Some(name) = named.captures(line) {
                current = name.get(1).unwrap().as_str();
            }
            let words: Vec<_> = line.split_whitespace().collect();
            if words
                .windows(2)
                .any(|w| w[0] == "emb" && w[1].starts_with("vector("))
            {
                found.insert(current);
            }
        }
        let known: BTreeSet<_> = TABLES.iter().map(|t| t.name).chain(elsewhere).collect();
        assert_eq!(found, known, "tables with an emb column");

        for (url, probe) in [
            ("http://h:1/x/embeddings?a=1#b", "http://h:1/v1/models"),
            (" HTTPS://u:p@[::1]:1", "https://u:p@[::1]:1/v1/models"),
            ("http://h:word?x", "http://h:word/v1/models"),
            ("h:1/v1/embeddings", "/v1/models"),
            ("\u{a0}http://h:1/v1/embeddings", "/v1/models"),
        ] {
            assert_eq!(lane(url).probe(), probe, "{url:?}");
        }
        for (port, url) in [
            (" 8501 ", "http://localhost:8501/v1/embeddings"),
            (" ", "http://localhost: /v1/embeddings"),
        ] {
            let app = App::for_test("", &[("MIOS_PORTS_LLM_LIGHT", port)]);
            assert_eq!(Lane::of(&app).url, url, "{port:?}");
        }
    }

    #[tokio::test]
    async fn the_lane_is_asked_as_before_and_a_fault_ends_the_run_cleanly() {
        // Side by side, because a failed attempt is followed by a pause.
        let texts = [
            (
                200,
                vec![r#"{"data": [{"embedding": [0.5, 1]}]}"#],
                "hi",
                Some(vec![0.5, 1.0]),
                1,
            ),
            (
                200,
                vec!["{}", r#"{"data": [{"embedding": [0.5]}]}"#],
                "hi",
                Some(vec![0.5]),
                2,
            ),
            (
                200,
                vec![r#"{"embedding": [2.0]}"#],
                "search_document: hi",
                Some(vec![2.0]),
                1,
            ),
            (
                200,
                vec!["", r#"{"data": [{"embedding": [0.5, 1]}]}"#],
                "hi",
                Some(vec![0.5, 1.0]),
                2,
            ),
            (200, vec![r#"{"data": []}"#], "hi", None, 3),
            (503, vec!["{}"], "hi", None, 3),
        ];
        join_all(texts.map(|(status, bodies, text, want, asked)| async move {
            let (server, url) = Server::start(200).await;
            server.answers(status, &bodies);
            let sent = r#"{"model":"m","input":"search_document: hi"}"#;
            assert_eq!(lane(&url).embed(text).await, want, "{status} {bodies:?}");
            assert_eq!(server.asked(), vec![sent; asked], "{status} {bodies:?}");
        }))
        .await;

        // Python's json reads NaN and 1e999, so such a vector is an answer to reject, not one to ask for again.
        let (server, url) = Server::start(200).await;
        server.answers(200, &[r#"{"data": [{"embedding": [NaN, 1e999, "1.5"]}]}"#]);
        let vector = lane(&url).ask(&json!({})).await.unwrap();
        assert!(
            vector[0].is_nan() && vector[1..] == [f64::INFINITY, 1.5],
            "{vector:?}"
        );
        // An answer may carry a byte order mark.
        let text = r#"{"embedding": [0.5]}"#;
        let utf16 = "\u{feff}".encode_utf16().chain(text.encode_utf16());
        for body in [
            format!("\u{feff}{text}").into_bytes(),
            utf16.flat_map(u16::to_le_bytes).collect(),
        ] {
            server.answers(200, &[&body]);
            assert_eq!(lane(&url).ask(&json!({})).await, Ok(vec![0.5]), "{body:?}");
        }
        // A space behind the URL is part of the path, which this server does not have; one before it is refused.
        let refused = lane(&format!("{url} ")).ask(&json!({})).await;
        assert_eq!(refused, Err("failed with status 404".into()));
        assert!(lane(&format!(" {url} ")).ask(&json!({})).await.is_err());

        let cut = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let breaks_off = format!("http://{}/", cut.local_addr().unwrap());
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut peer, _) = cut.accept().await.unwrap();
            let _ = peer.read(&mut [0; 4096]).await;
            let part = b"HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n{";
            peer.write_all(part).await.unwrap();
        });
        assert!(!lane(&breaks_off).ready().await);
        server.await.unwrap();

        // There is no database here: a lane that is not ready is not asked and no table is looked at; a ready one
        // finds no rows in any table.
        let empty: Map<_, _> = TABLES.iter().map(|t| (t.name.into(), 0.into())).collect();
        let gone = "http://127.0.0.1:1/v1/embeddings".to_owned();
        for (label, probe, budget, want) in [
            ("no model list", 404, "", Ok(Map::new())),
            ("not ready", 503, "", Ok(Map::new())),
            ("nobody there", 0, "", Ok(Map::new())),
            ("no database", 200, "", Ok(empty)),
            (
                "no budget",
                200,
                "soon",
                Err("MIOS_EMBED_BACKFILL_BUDGET_S is not a number of seconds".into()),
            ),
        ] {
            let (server, url) = Server::start(probe).await;
            let url = if probe == 0 { &gone } else { &url };
            let mut env = vec![
                ("MIOS_VERB_EMBED_URL", url.as_str()),
                ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
                ("MIOS_PORTS_PGVECTOR", "1"),
            ];
            if !budget.is_empty() {
                env.push(("MIOS_EMBED_BACKFILL_BUDGET_S", budget));
            }
            assert_eq!(
                run_backfill(&App::for_test("", &env)).await,
                want,
                "{label}"
            );
            assert_eq!(server.asked(), Vec::<String>::new(), "{label}");
        }
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn stale_rows_are_filled_and_a_bad_vector_is_never_written() {
        let numbers = |length: usize| format!(r#"{{"embedding": {:?}}}"#, vec![0.5; length]);
        let first = |number: &str| numbers(DIMENSIONS).replacen("0.5", number, 1);
        let good = [first("0.1"), first("0.2")];

        let database = Database::with_schema("backfill").await;
        let (server, url) = Server::start(200).await;
        let run = async |more: &[(&str, &str)]| {
            let env = [&[("MIOS_VERB_EMBED_URL", url.as_str())], more].concat();
            run_backfill(&database.app("", &env)).await.unwrap()
        };
        let sql = async |sql: &str| database.client.batch_execute(sql).await.expect(sql);
        // Only the rows of `threat_events` count from the second run on.
        let results = |threats: i64| -> Map<String, Value> {
            let count = |t: &Table| {
                if t.name == "threat_events" {
                    threats
                } else {
                    0
                }
            };
            TABLES
                .iter()
                .map(|t| (t.name.into(), count(t).into()))
                .collect()
        };

        sql("INSERT INTO account (name) VALUES ('u1');
             INSERT INTO skill (name, description) VALUES ('skill_1', 'desc_1');
             INSERT INTO verb (name, sig, desc_default) VALUES ('verb_1', '', 'desc_1');
             INSERT INTO tool_call (tool, args, result_preview) VALUES ('tc_1', '{}', 'res');
             INSERT INTO directory_entry (path, kind, size, summary) VALUES ('p_1', 'file', 10, 'sum_1');
             INSERT INTO event (act_type, summary) VALUES ('critic', 'Critic check');
             INSERT INTO session (id, meta) VALUES ('s', '{\"title\": \"Sess\", \"first_prompt\": \"Hello\"}');
             INSERT INTO config_kv (scope, key, value, description) VALUES ('ai', 'model', '[1]', 'd');
             INSERT INTO account_preference SELECT id, 1, 'size', '7' FROM account;
             INSERT INTO account_preference SELECT id, 1, 'theme', '\"dark\"' FROM account;
             INSERT INTO feature_set (name, description) VALUES ('f', 'fd');
             INSERT INTO system_logs (unit, priority, message) VALUES ('u', 6, 'm');
             INSERT INTO threat_events (event_type, divergence, description)
                 VALUES ('t', 1, 'Network flow anomaly'), ('t', 1, ' ')")
        .await;
        server.answers(200, &good);
        let mut each: Map<_, _> = TABLES.iter().map(|t| (t.name.into(), 1.into())).collect();
        each["account_preference"] = 2.into();
        // The shipped table has no emb_model column, so its rows are asked for but never written, as in the Python.
        each["system_logs"] = 0.into();
        assert_eq!(run(&[]).await, each, "a row in every table");
        let sent: Vec<String> = server
            .asked()
            .iter()
            .map(|body| {
                let body: Value = serde_json::from_str(body).unwrap();
                assert_eq!(body["model"], "nomic-embed-text");
                body["input"]
                    .as_str()
                    .unwrap()
                    .strip_prefix(PREFIX)
                    .unwrap()
                    .into()
            })
            .collect();
        assert_eq!(
            sent,
            [
                "Skill: skill_1\nDescription: desc_1",
                "verb_1: desc_1",
                "Tool Call: tc_1\nArguments: {}\nResult: res",
                "File: p_1\nKind: file\nSize: 10 bytes\nSummary: sum_1",
                "Event: critic\nSummary: Critic check",
                "Session Title: Sess\nPrompt: Hello",
                "Config [ai.model]: d\nValue: [1]",
                "Preference size: 7",
                "Preference theme: \"dark\"",
                "Feature: f\nDescription: fd",
                "[u] m",
                "Network flow anomaly",
            ],
            "the texts sent"
        );
        let verbs = verb_version(&database.app("", &[])).await.unwrap();
        for Table { name, .. } in TABLES.iter().filter(|t| t.name != "system_logs") {
            let version = if *name == "verb" { &verbs } else { VERSION };
            let stamped = format!(
                "SELECT count(*) AS n FROM {name} WHERE vector_dims(emb) = {DIMENSIONS}
                 AND emb_model = 'nomic-embed-text' AND emb_version = '{version}'"
            );
            assert_eq!(database.rows(&stamped).await[0]["n"], each[*name], "{name}");
        }
        sql("DELETE FROM system_logs").await;
        // A key of several columns names one row.
        let own =
            "SELECT key, split_part(emb::text, ',', 1) AS x FROM account_preference ORDER BY key";
        let want = [
            json!({"key": "size", "x": "[0.2"}),
            json!({"key": "theme", "x": "[0.1"}),
        ];
        assert_eq!(database.rows(own).await, want, "a key of several columns");

        for (label, change, written) in [
            ("same version", "emb_version = emb_version", 0),
            ("older version", "emb_version = 'nomic-768-v0'", 1),
            ("no version", "emb_version = NULL", 1),
            ("no vector", "emb = NULL", 1),
        ] {
            sql(&format!(
                "UPDATE threat_events SET {change} WHERE description <> ' '"
            ))
            .await;
            server.answers(200, &good);
            assert_eq!(run(&[]).await, results(written), "{label}");
            assert_eq!(server.asked().len() as i64, written, "{label}");
        }

        sql("UPDATE threat_events SET emb_version = 'old'").await;
        let kept = "SELECT emb::text, emb_version FROM threat_events ORDER BY id";
        let before = database.rows(kept).await;
        for (label, status, body, asked) in [
            ("one number short", 200, numbers(DIMENSIONS - 1), 1),
            ("one number more", 200, numbers(DIMENSIONS + 1), 1),
            ("not a number", 200, first("NaN"), 1),
            ("infinite", 200, first("Infinity"), 1),
            ("lane fails", 503, String::new(), 3),
        ] {
            server.answers(status, &[body]);
            assert_eq!(run(&[]).await, results(0), "{label}");
            assert_eq!(server.asked().len(), asked, "{label}");
            assert_eq!(database.rows(kept).await, before, "{label}");
        }

        // A run ends after five rows in a row failed, at its time limit, and after its share of rows.
        let limit = BATCH as i64;
        let rows = |count: i64| {
            format!("DELETE FROM threat_events; INSERT INTO threat_events (event_type, divergence, description)
                     SELECT 't', 1, 'row ' || n FROM generate_series(1, {count}) n")
        };
        let long = || numbers(DIMENSIONS + 1);
        let mut now_and_then = vec![long(); 4];
        now_and_then.push(good[0].clone());
        for (label, count, bodies, budget, asked, written) in [
            ("failures", 8, vec![long()], "0", 5, 0),
            // PostgreSQL refuses these too, so only the early end shows that they were not sent to it.
            (
                "failures, too short",
                8,
                vec![numbers(DIMENSIONS - 1)],
                "0",
                5,
                0,
            ),
            ("failures of another kind", 8, vec![first("NaN")], "0", 5, 0),
            ("never five in a row", 11, now_and_then, "0", 11, 2),
            ("budget", 8, vec![good[0].clone()], "0.000001", 0, 0),
            ("batch", limit + 1, vec![good[0].clone()], "", limit, limit),
        ] {
            sql(&rows(count)).await;
            server.answers(200, &bodies);
            let budget = [("MIOS_EMBED_BACKFILL_BUDGET_S", budget)];
            let more = if label == "batch" { &[] } else { &budget[..] };
            assert_eq!(run(more).await, results(written), "{label}");
            assert_eq!(server.asked().len() as i64, asked, "{label}");
            let left = "SELECT count(*) AS n FROM threat_events WHERE emb IS NULL";
            assert_eq!(
                database.rows(left).await[0]["n"],
                count - written,
                "{label}"
            );
        }
    }
}
