// AI-hint: Stores each planned DAG as a run template and reads the newest ones back for replay.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/run_template.py, src/mios-rs/mios-agent-pipe/src/routing/replay.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{json, Value};

use super::{dag_exec::run_template_enable, planner::node_deps, replay};
use crate::{
    app::App,
    db,
    dbwrite::{db_create, db_fire_post, pg_mirror, session_literal, Create},
    kernel::config::Config,
    py,
};

/// A constant: the older endpoint takes no parameters, so no caller's value may reach this text.
const LOAD: &str = "SELECT intent, intent_key, dag, class, ts FROM run_template \
    WHERE intent_key IS NOT NULL AND intent_key <> '' \
    ORDER BY ts DESC LIMIT 500";

/// The newest `limit` templates (1 to 500); empty when capture is off or the read fails.
pub fn load_run_templates<'a>(app: &'a Arc<App>, limit: i64) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        if !run_template_enable(app) {
            return Vec::new();
        }
        let limit = if limit == 0 { 50 } else { limit.max(1) };
        let reply = db::read(app, &format!("{LOAD};"), Some(LOAD), &Value::Null).await;
        let Some(Value::Array(statements)) = reply else {
            return Vec::new();
        };
        let rows = statements.into_iter().find_map(|mut statement| {
            match statement.get_mut("result")?.take() {
                Value::Array(rows) => Some(rows),
                _ => None,
            }
        });
        let mut rows = rows.unwrap_or_default();
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        rows
    })
}

/// The same tools, agents and number of edges give the same class, whatever the wording.
fn template_class(nodes: &[Value]) -> String {
    let mut names: Vec<String> = nodes
        .iter()
        .map(|node| {
            [&node["tool"], &node["agent"]]
                .into_iter()
                .find(|name| py::truthy(name))
                .map_or_else(|| "?".to_owned(), py::str)
        })
        .collect();
    names.sort();
    let edges: usize = nodes.iter().map(|node| node_deps(node).len()).sum();
    replay::short_hash(&format!("{}#e{edges}", names.join("|")))
}

/// The row for a DAG, or None when it has no usable nodes.
fn template_row(dag: &Value) -> Option<Value> {
    let nodes = dag["nodes"].as_array()?;
    if nodes.is_empty() || !nodes.iter().all(Value::is_object) {
        return None;
    }
    let intent = py::str_or_empty(&dag["intent"]);
    let intent = py::head(&intent, 2000);
    Some(json!({
        "class": template_class(nodes),
        "summary": py::head(&py::str_or_empty(&dag["summary"]), 500),
        "node_count": nodes.len(),
        "dag": dag,
        "intent": intent,
        "intent_key": replay::intent_key(intent),
    }))
}

/// Store a DAG in the background; a failure never reaches the run.
pub fn capture_run_template(app: &Arc<App>, dag: &Value, session_id: Option<&str>) {
    if !run_template_enable(app) {
        return;
    }
    let Some(row) = template_row(dag) else {
        return;
    };
    let mut mirrored = row.clone();
    mirrored["session_id"] = json!(session_id);
    pg_mirror(app, "run_template", &mirrored, None);
    if app.part::<Config>().pg_primary {
        return;
    }
    let options = Create {
        now_fields: &["ts"],
        mirror: false,
        ..Create::default()
    };
    let mut sql = db_create(app, "run_template", &row, options);
    if let Some(session) = session_id.filter(|id| !id.is_empty()) {
        sql = format!(
            "{}, session = {};",
            sql.trim_end().trim_end_matches(';'),
            session_literal(session)
        );
    }
    db_fire_post(app, sql);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Mutex, time::Duration};

    #[test]
    fn a_dag_becomes_a_row_its_own_request_finds_again() {
        let intent = "search the web for the latest linux kernel CVEs and summarise the top three";
        let dag = json!({"summary": "s", "intent": intent, "nodes": [
            {"id": "n1", "tool": "b", "deps": []},
            {"id": "n2", "agent": "a", "deps": ["n1"]},
            {"id": "n3"},
        ]});
        let row = template_row(&dag).unwrap();
        assert_eq!(
            row,
            json!({"class": "ab863bbfd5000637", "summary": "s", "node_count": 3, "dag": dag,
                "intent": intent, "intent_key": "7ab9c6f6115a49fc"})
        );
        assert_eq!(replay::match_template(intent, &[row], 0.85).1, 1.0);
        assert_eq!(template_row(&json!({"nodes": []})), None);
        assert_eq!(template_row(&json!({"nodes": ["n1"]})), None);
    }

    #[tokio::test]
    async fn switched_off_it_neither_reads_nor_writes() {
        let stored = json!([{"result": [{"intent": "a"}, {"intent": "b"}, {"intent": "c"}]}]);
        for on in [true, false] {
            let asked: Arc<Mutex<Vec<String>>> = Arc::default();
            let (log, answer) = (asked.clone(), stored.to_string());
            let database = axum::Router::new().fallback(move |sql: String| async move {
                log.lock().unwrap().push(sql);
                answer
            });
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", server.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(server, database).await });
            let env = [("MIOS_DB_URL", &*url), ("MIOS_PGVECTOR_ENABLE", "false")];
            let app = App::for_test(&format!("[run_template]\nenable = {on}"), &env);

            for (limit, given) in [(2, 2), (5, 3), (0, 3), (-1, 1)] {
                let rows = load_run_templates(&app, limit).await;
                let wanted = &stored[0]["result"].as_array().unwrap()[..given * usize::from(on)];
                assert_eq!(rows, wanted, "on: {on}, limit {limit}");
            }
            let reads = std::mem::take(&mut *asked.lock().unwrap());
            assert_eq!(reads.len(), 4 * usize::from(on), "on: {on}: {reads:?}");
            for sql in reads {
                assert!(sql.ends_with(&format!("; {LOAD};")), "{sql}");
            }

            let dag = json!({"intent": "find x", "nodes": [{"id": "n1", "tool": "b"}]});
            capture_run_template(&app, &json!({"nodes": []}), Some("s0"));
            capture_run_template(&app, &dag, Some("s1"));
            // What was sent before this arrives with it or shortly after.
            db_fire_post(&app, "LAST".into());
            let arrived = || asked.lock().unwrap().len() > usize::from(on);
            for _ in 0..500 {
                if arrived() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(arrived(), "on: {on}");
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut wrote = std::mem::take(&mut *asked.lock().unwrap());
            wrote.retain(|sql| !sql.contains("LAST"));
            assert_eq!(wrote.len(), usize::from(on), "on: {on}: {wrote:?}");
            for sql in wrote {
                let key = replay::intent_key("find x");
                assert!(
                    sql.contains("CREATE run_template") && sql.contains(&key),
                    "{sql}"
                );
                assert!(sql.ends_with(", session = s1;"), "{sql}");
            }
        }
    }
}
