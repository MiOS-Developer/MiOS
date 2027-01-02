// AI-hint: Writes event rows tied to a session, and strips terminal control and text-direction characters from tool output.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py, src/mios-rs/mios-agent-pipe/src/observability/audit.rs
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::Value;

use super::audit;
use crate::{
    app::App,
    dbwrite::{db_create, db_fire_post, pg_mirror, session_literal, Create},
    memory::pg,
};

/// Stamp an `event` row into the audit chain and write it in the background.
pub fn emit_session_event(app: &Arc<App>, fields: Value, session_id: Option<&str>) {
    let fields = audit::stamp(app, pg::redacted(app, "event", &fields));
    let mut row = fields.clone();
    if let Some(row) = row.as_object_mut() {
        row.insert("session_id".into(), session_id.into());
    }
    pg_mirror(app, "event", &row, None);
    let options = Create {
        now_fields: &["ts"],
        mirror: false,
        ..Create::default()
    };
    let sql = db_create(app, "event", &fields, options);
    db_fire_post(app, linked(sql, session_id));
}

/// The statement with the session set as its last field.
fn linked(sql: String, session_id: Option<&str>) -> String {
    match session_id.filter(|id| !id.is_empty()) {
        Some(id) => format!(
            "{}, session = {};",
            sql.trim_end().trim_end_matches(';'),
            session_literal(id)
        ),
        None => sql,
    }
}

/// Untrusted tool output without ANSI sequences, bidi overrides and control characters other
/// than tab, newline and carriage return.
pub fn sanitize_tool_text(text: &str) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    ANSI.replace_all(text, "")
        .chars()
        .filter(|&c| {
            (c >= ' ' || matches!(c, '\t' | '\n' | '\r'))
                && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        py,
        routing::{
            agentreg::AgentRegistry,
            swarm::{agent_dag_from_tasks, respond_agent_dag, SwarmTurn},
        },
    };
    use serde_json::json;
    use std::{sync::Mutex, time::Duration};

    #[test]
    fn controls_are_removed_and_the_session_is_the_last_field() {
        for (text, clean) in [
            (
                "\x1b[31;1mred\x1b[0m\ta\u{202e}b\u{feff}\x07\n\x1b\u{feff}[2Jé\x7f\u{200d}",
                "red\tab\n[2Jé\x7f\u{200d}",
            ),
            ("", ""),
            ("Hello\x07\tWorld\r\n", "Hello\tWorld\r\n"),
            ("\u{202a}LeftToRight\u{202c}", "LeftToRight"),
            ("\x1b[31mRed\x1b[0m", "Red"),
        ] {
            assert_eq!(sanitize_tool_text(text), clean, "{text:?}");
        }
        let sql = "CREATE event SET ts = time::now(); \n";
        let with = "CREATE event SET ts = time::now(), session = session:7;";
        let quoted = "CREATE event SET ts = time::now(), session = \"7; REMOVE\";";
        for (session, expected) in [
            (Some("session:7"), with),
            (Some("7; REMOVE"), quoted),
            (Some(""), sql),
            (None, sql),
        ] {
            assert_eq!(linked(sql.to_owned(), session), expected, "{session:?}");
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// Serves one path; `answer` gets each request's text, which is also logged.
    async fn server(
        path: &str,
        answer: impl Fn(&str) -> Value + Clone + Send + Sync + 'static,
    ) -> (String, Log) {
        let log = Log::default();
        let seen = log.clone();
        let handler = move |body: String| {
            seen.lock().unwrap().push(body.clone());
            std::future::ready(axum::Json(answer(&body)))
        };
        let router = axum::Router::new().route(path, axum::routing::post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (url, log)
    }

    const COUNT: &str = r#"SELECT count(*) AS c FROM progress_ledger WHERE session_id = "session-1" AND state = 'stalled'"#;

    /// Research, then local work. The Python takes the store's list of answers for the rows, so it puts "Claim: None"
    /// after each task and never counts a stall. Read rightly, it would count
    /// those of earlier turns too and run a plan that succeeded again.
    #[tokio::test]
    async fn a_task_graph_writes_and_reads_its_sessions_ledgers_and_runs_again_after_three_stalls()
    {
        // The session's stalls before this run and those it adds, the local agent's answer, and how often the graph runs.
        for (old, stalls, done, runs, known) in [
            (Some(0), 3, "changes complete", 2, true),
            (Some(4), 3, "changes complete", 2, true),
            (Some(4), 0, "changes complete", 1, true),
            (None, 3, "changes complete", 1, true),
            (Some(4), 2, "changes complete", 1, true),
            (Some(0), 2, "", 1, true),
            (Some(0), 0, "changes complete", 1, false),
        ] {
            let case = format!("{old:?} + {stalls} stalls, {done:?}, facts {known}");
            let counted = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (db, sql) = server("/sql", move |sql| {
                if sql.contains("SELECT count(*) AS c FROM progress_ledger") {
                    match (counted.swap(true, std::sync::atomic::Ordering::SeqCst), old) {
                        (false, None) => json!([{"result": []}]),
                        (false, old) => json!([{"result": [{"c": old}]}]),
                        (true, old) => json!([{"result": [{"c": old.unwrap_or(0) + stalls}]}]),
                    }
                } else if known && sql.contains("SELECT claim, source FROM fact_ledger") {
                    json!([{"result": [{"claim": "GPU temperature is 72C", "source": "nvidia-smi"}]}])
                } else {
                    json!([{"result": []}])
                }
            })
            .await;
            let (models, asked) = server("/v1/chat/completions", move |body| {
                let body: Value = serde_json::from_str(body).unwrap();
                let content = match body["model"].as_str().unwrap() {
                    "researcher" => r#"[{"claim": "The bridge is 40 m long", "source": "survey"}]"#,
                    "local" => done,
                    _ => "All done.",
                };
                json!({"choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": content}}]})
            })
            .await;
            let models = models + "/v1";
            let app = App::for_test(
                "[ports]\nagent_pipe = 1\nllm_light = 1\npgvector = 1\nllm_heavy = 1\nhermes = 1\n\
                 open_webui = 1\nsearxng = 1\nopencode_gateway = 1\nprefilter = 1\n\
                 [run_template]\nenable = false\n",
                &[
                    ("MIOS_DB_URL", &db),
                    ("MIOS_PG_BACKEND", "other"),
                    ("MIOS_PGVECTOR_ENABLE", "0"),
                    ("MIOS_POLISH_ENDPOINT", &models),
                    ("MIOS_POLISH_MODEL", "writer"),
                    ("MIOS_POLISH_ENABLE", "true"),
                    ("MIOS_VERITY_ENABLE", "0"),
                    ("MIOS_SKILLS_EPISODIC_ENABLED", "false"),
                    ("MIOS_SWARM_DEEPEN", "false"),
                    ("MIOS_DAG_NODE_RETRY", "0"),
                    ("MIOS_DAG_REPLAN_MAX", "1"),
                ],
            );
            for name in ["researcher", "local"] {
                let agent = json!({"endpoint": models, "model": name, "lane": "gpu"});
                app.part::<AgentRegistry>().insert(name, agent);
            }
            let dag = agent_dag_from_tasks(
                &app,
                &[
                    json!({"title": "Find it", "web": true, "target_agent": "researcher"}),
                    json!({"title": "Apply it", "local_state": true, "target_agent": "local"}),
                ],
                None,
                false,
            );
            let tasks = [0, 1].map(|at| dag["nodes"][at]["prompt"].as_str().unwrap().to_owned());
            #[rustfmt::skip]
            assert_eq!(dag["nodes"], json!([
                {"id": "t1", "agent": "researcher", "prompt": tasks[0], "title": "Find it", "deps": [],
                 "local_state": false, "web": true, "inventory_filter": null},
                {"id": "t2", "agent": "local", "prompt": tasks[1], "title": "Apply it", "deps": ["t1"],
                 "local_state": true, "web": false, "inventory_filter": null},
            ]));
            let turn = SwarmTurn {
                streaming: false,
                chat_id: "c".into(),
                model: "m".into(),
                session_id: Some("session-1".into()),
                last_user_text: "hi".into(),
                persona_system: String::new(),
                chat_template_kwargs: None,
            };
            let answer = respond_agent_dag(&app, dag, None, turn).await;
            assert!(answer.is_ok(), "{case}");

            let facts = "\n\n[Grounded Facts from Research]:\n- Claim: GPU temperature is 72C (Source: nvidia-smi)\n";
            let facts = if known { facts } else { "" };
            let mut prompts = Vec::new();
            let mut statements = vec![
                r#"SELECT claim, source FROM fact_ledger WHERE session_id = "session-1""#
                    .to_owned(),
                COUNT.to_owned(),
            ];
            for run in 0..runs {
                // Every run puts the facts after the local task; the row shows it as it was before.
                let local = tasks[1].clone() + &facts.repeat(run);
                prompts.push(("researcher".to_owned(), tasks[0].clone()));
                prompts.push(("local".to_owned(), local.clone() + facts));
                let ended = if done.is_empty() {
                    "stalled"
                } else {
                    "completed"
                };
                for (agent, task, ended) in [
                    ("researcher", &tasks[0], "completed"),
                    ("local", &local, ended),
                ] {
                    for (stamp, state) in [("assigned_at", "assigned"), ("completed_at", ended)] {
                        statements.push(format!(
                            "CREATE progress_ledger SET {stamp} = time::now(), session_id = \"session-1\", \
                             agent = \"agent:{agent}\", task = {}, state = \"{state}\";", json!(task)));
                    }
                }
                statements.extend([
                    r#"CREATE fact_ledger SET ts = time::now(), session_id = "session-1", claim = "The bridge is 40 m long", source = "survey";"#,
                    "SELECT claim, source FROM fact_ledger WHERE session_id = 'session-1'",
                    COUNT,
                ].map(str::to_owned));
            }
            if old.is_none() {
                statements.pop(); // An unreadable count is not asked for again.
            }
            if runs == 2 {
                statements.push(r#"CREATE event SET ts = time::now(), source = "mios-agent-pipe", kind = "replan", severity = "warning", summary = "Progress Ledger stall count is 3 > 2 -> triggering re-plan event", session_id = "session-1";"#.to_owned());
            }
            statements.sort();
            let sent = || {
                let sql = sql.lock().unwrap();
                let sql = sql
                    .iter()
                    .map(|sql| sql.replace("USE NS mios DB mios; ", ""));
                let mut sql: Vec<_> = sql
                    .filter(|sql| sql.contains("_ledger") || sql.contains("CREATE event"))
                    .collect();
                sql.sort();
                sql
            };
            // Rows are written in the background.
            for _ in 0..400 {
                if sent().len() >= statements.len() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(sent(), statements, "{case}");

            let mut requests: Vec<(String, String)> = asked
                .lock()
                .unwrap()
                .iter()
                .map(|body| {
                    let body: Value = serde_json::from_str(body).unwrap();
                    let last = &body["messages"].as_array().unwrap().last().unwrap()["content"];
                    (py::str(&body["model"]), py::str(last))
                })
                .collect();
            let (writer, findings) = requests.pop().unwrap();
            assert_eq!((requests, writer.as_str()), (prompts, "writer"), "{case}");
            let findings = findings.split_once("[agent:researcher]:\n").unwrap().1;
            let findings = findings.split_once("\n\nGROUNDING RULES").unwrap().0;
            let changes = if done.is_empty() {
                ""
            } else {
                "\n\n[agent:local]:\nVerb-Output Schema: changes complete"
            };
            let facts = match known {
                true => "Claims & Sources:\n  * Claim: GPU temperature is 72C [Source: nvidia-smi]",
                false => r#"[{"claim": "The bridge is 40 m long", "source": "survey"}]"#,
            };
            assert_eq!(findings, format!("{facts}{changes}"), "{case}");
        }
    }
}
