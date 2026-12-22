// AI-hint: One-shot worker that re-embeds database rows whose vector is missing or was made under another embedding identity.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py, usr/lib/systemd/system/mios-embed-backfill.service
use crate::{
    app::App,
    http,
    kernel::config::env_set,
    memory::pg,
    py,
    routing::{toolsearch, verbcatalog},
};
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::{
    sync::Arc,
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
        "id, tool, args, result_preview, output",
    ),
    table("directory_entry", &["id"], "id, path, kind, size, summary"),
    table("event", &["id"], "id, act_type, summary"),
    table("session", &["id"], "id, meta"),
    table("config_kv", &["id"], "id, scope, key, description, value"),
    table(
        "account_preference",
        &["account_id", "layer", "key"],
        "account_id, layer, key, value",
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
    let value = || match &row["value"] {
        Value::Null => String::new(),
        value => py::dumps(value),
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
                examples.retain(|example| !example.trim().is_empty());
                text.push_str("\nExample requests: ");
                text.push_str(&examples.join(" | "));
            }
            text
        }
        "tool_call" => {
            let args = Some(&row["args"]).filter(|args| py::truthy(args));
            format!(
                "Tool Call: {}\nArguments: {}\nResult: {}",
                field("tool"),
                py::dumps(&args.map_or_else(|| json!({}), decoded)),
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
    text.trim().to_owned()
}

struct Lane {
    url: String,
    model: String,
}

impl Lane {
    fn of(app: &App) -> Lane {
        let url = env_set(app, "MIOS_VERB_EMBED_URL").unwrap_or_else(|| {
            let port = env_set(app, "MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|| "8500".into());
            format!("http://localhost:{port}/v1/embeddings")
        });
        Lane {
            url,
            model: env_set(app, "MIOS_AI_EMBED_MODEL").unwrap_or_else(|| "nomic-embed-text".into()),
        }
    }

    async fn ready(&self) -> bool {
        let Ok(mut probe) = reqwest::Url::parse(&self.url) else {
            crate::warning!("The embeddings URL cannot be read; skipping backfill.");
            return false;
        };
        probe.set_path("/v1/models");
        probe.set_query(None);
        probe.set_fragment(None);
        match http::get(probe.as_str()).timeout(5.0).send().await {
            Ok(answer) if answer.status == 200 => return true,
            Ok(answer) => crate::warning!(
                "Embeddings readiness probe {probe} returned HTTP {}; skipping backfill.",
                answer.status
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
        let raised = |why: http::Error| format!("raised exception: {why}");
        let answer = http::post(&self.url, body)
            .timeout(10.0)
            .send()
            .await
            .map_err(raised)?;
        let status = answer.status;
        if status == 200 {
            let data = answer.json().await.map_err(raised)?;
            let vector = Some(&data["embedding"])
                .filter(|vector| !vector.is_null())
                .unwrap_or(&data["data"][0]["embedding"]);
            if let Some(vector) = vector.as_array().filter(|vector| !vector.is_empty()) {
                let vector: Option<Vec<f64>> = vector.iter().map(py::float).collect();
                return vector.ok_or_else(|| "answered with a vector that is not numbers".into());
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
            let id: Value = key.iter().map(|k| row[*k].clone()).collect();
            let vector = lane.embed(&text).await;
            if vector.is_none() {
                crate::warning!("Failed to embed text for {name} row {}", py::repr(&id));
            }
            let usable = vector.filter(|vector| {
                let usable = vector.len() == DIMENSIONS && vector.iter().all(|x| x.is_finite());
                if !usable {
                    crate::warning!(
                        "Rejecting embedding for {name} row {}: expected {DIMENSIONS} finite dimensions, got {}",
                        py::repr(&id),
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
    use axum::{routing::get, Json, Router};
    use std::{
        collections::BTreeSet,
        sync::atomic::{AtomicUsize, Ordering},
    };

    async fn lane(
        answers: Vec<(u16, Value)>,
    ) -> (Lane, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let reply = move |body: String| async move {
            assert_eq!(body, r#"{"model":"m","input":"search_document: hi"}"#);
            let (status, answer) = answers[count.fetch_add(1, Ordering::SeqCst)].clone();
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                Json(answer),
            )
        };
        let router = Router::new().route("/v1/embeddings", axum::routing::post(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (
            Lane {
                url,
                model: "m".into(),
            },
            asked,
            server,
        )
    }

    /// Each text is what the Python sent to the embedding lane for the same row.
    #[test]
    fn rows_become_the_same_texts_as_before() {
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
                json!({"tool": "t", "args": {"b": 2, "n": 1.5, "q": "é"}, "result_preview": null, "output": "out"}),
                "Tool Call: t\nArguments: {\"b\": 2, \"n\": 1.5, \"q\": \"\\u00e9\"}\nResult: out",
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
                json!({"scope": "ai", "key": "model", "description": "desc", "value": {"a": [1, null]}}),
                "Config [ai.model]: desc\nValue: {\"a\": [1, null]}",
            ),
            (
                "config_kv",
                json!({"scope": "ai", "key": "x", "description": null, "value": null}),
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
        ] {
            assert_eq!(document(table, &row), text);
        }
    }

    /// A new table with an `emb` column is backfilled here, or listed below as not this worker's.
    #[test]
    fn every_embeddable_table_is_accounted_for() {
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
        assert_eq!(found, known);
    }

    #[tokio::test]
    async fn a_lane_is_asked_again_and_both_answer_shapes_are_read() {
        let (first, asked, server) = lane(vec![
            (503, json!({})),
            (200, json!({"data": [{"embedding": [0.5, 1]}]})),
            (200, json!({"embedding": [2.0]})),
        ])
        .await;
        assert_eq!(first.embed("hi").await, Some(vec![0.5, 1.0]));
        assert_eq!(first.embed("search_document: hi").await, Some(vec![2.0]));
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        server.abort();
        let (none, asked, server) = lane(vec![(200, json!({"data": []})); 3]).await;
        assert_eq!(none.embed("hi").await, None);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn an_unready_lane_leaves_the_database_alone() {
        let (lane, _, server) = lane(vec![]).await;
        // This server has no /v1/models.
        let app = App::for_test("", &[("MIOS_VERB_EMBED_URL", &lane.url)]);
        assert_eq!(run_backfill(&app).await, Ok(Map::new()));
        server.abort();
        assert_eq!(run_backfill(&app).await, Ok(Map::new()));
    }

    #[tokio::test]
    async fn a_budget_that_is_not_a_number_stops_the_run() {
        let router = Router::new().route("/v1/models", get(|| async { "{}" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/embeddings?x=1",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let env = [
            ("MIOS_VERB_EMBED_URL", url.as_str()),
            ("MIOS_EMBED_BACKFILL_BUDGET_S", "soon"),
        ];
        assert!(run_backfill(&App::for_test("", &env)).await.is_err());
        server.abort();
    }
}
