// AI-hint: The configured long-term memory provider's name, and the optional external memory server that can take over the memory tools.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/memory.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs
use crate::{
    app::{App, Part},
    dbwrite::{db_create, db_fire_post, Create},
    http,
    kernel::config::{env_set, toml_section},
    py,
    server::registries::conv_key,
    warning,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The one provider there is, `memory::pg`, as the health report names it.
pub const PROVIDER: &str = "PgVectorMemoryProvider";

/// Log an error when the configuration names a provider that does not exist; pgvector serves anyway. Call it once at start.
pub fn check_provider(app: &App) {
    let name = env_set(app, "MIOS_MEMORY_PROVIDER")
        .unwrap_or_else(|| py::str_or_empty(&toml_section(app, "pgvector")["memory_provider"]));
    let name = name.trim().to_lowercase();
    if !["", "pgvector"].contains(&name.as_str()) {
        crate::error!("unknown memory provider {name:?} -- falling back to pgvector");
    }
}

/// `LETTA_MEMORY_BACKEND` and `_LETTA_CLIENT`: the client when the external memory server is switched on, else None.
pub struct Letta(pub Option<LettaMemoryClient>);

impl Part for Letta {
    fn build(app: &App) -> Self {
        let agents = toml_section(app, "agents");
        let setting = |env: &str, key: &str, default: &str| {
            env_set(app, env).unwrap_or_else(|| {
                agents["letta"]
                    .get(key)
                    .map_or_else(|| default.to_owned(), py::str)
            })
        };
        let on = setting("MIOS_LETTA_MEMORY_BACKEND", "memory_backend", "false")
            .trim()
            .to_lowercase();
        Letta(["1", "true", "yes"].contains(&on.as_str()).then(|| {
            LettaMemoryClient {
                endpoint: setting("MIOS_LETTA_ENDPOINT", "endpoint", "http://localhost:8283")
                    .trim_end_matches('/')
                    .to_owned(),
            }
        }))
    }
}

/// Its failures are only logged.
#[derive(Clone, Debug)]
pub struct LettaMemoryClient {
    pub endpoint: String,
}

impl LettaMemoryClient {
    async fn call(&self, request: http::Request) -> Result<http::Response, String> {
        let request = request.timeout(15.0);
        request.send().await.map_err(|e| e.to_string())
    }

    /// The server's agent for this session, made when it has none; the session's own name when both fail.
    async fn get_or_create_agent(&self, session_id: &str) -> String {
        let name = if session_id.is_empty() {
            "default"
        } else {
            session_id
        };
        let agents = format!("{}/v1/agents", self.endpoint);
        let known = async {
            let answer = self.call(http::get(&agents)).await?;
            if answer.status != 200 {
                return Ok(None);
            }
            let answer = answer.json().await.map_err(|e| e.to_string())?;
            let agents = answer.as_array().ok_or("the answer is not a list")?;
            let own = agents.iter().find(|agent| agent["name"] == name);
            Ok::<_, String>(own.map(|agent| py::str(&agent["id"])))
        };
        match known.await {
            Ok(Some(id)) => return id,
            Ok(None) => {}
            Err(why) => warning!("Letta client get_agents error: {why}"),
        }
        let blank = json!({"name": name, "memory": {"blocks": [
            {"label": "persona", "value": ""},
            {"label": "human", "value": ""},
        ]}});
        let made = async {
            let answer = self.call(http::post(&agents, &blank)).await?;
            if ![200, 201].contains(&answer.status) {
                return Ok(None);
            }
            let answer = answer.json().await.map_err(|e| e.to_string())?;
            Ok::<_, String>(Some(py::str(&answer["id"])))
        };
        match made.await {
            Ok(Some(id)) => return id,
            Ok(None) => {}
            Err(why) => warning!("Letta client create_agent error: {why}"),
        }
        name.to_owned()
    }

    async fn agent_url(&self, session_id: &str, path: &str) -> String {
        let agent = self.get_or_create_agent(session_id).await;
        format!("{}/v1/agents/{agent}/{path}", self.endpoint)
    }

    async fn append_memory(
        &self,
        session_id: &str,
        label: &Value,
        value: &Value,
    ) -> Result<(), String> {
        let url = self.agent_url(session_id, "memory/blocks").await;
        let block = json!({"label": label, "value": value});
        match self.call(http::post(url, &block)).await?.status {
            200 | 201 => Ok(()),
            _ => Err(REFUSED.into()),
        }
    }

    async fn search_memory(&self, session_id: &str, query: &str) -> Result<Value, String> {
        let url = self.agent_url(session_id, "archival-memory/search").await;
        let url =
            reqwest::Url::parse_with_params(&url, [("query", query)]).map_err(|e| e.to_string())?;
        let answer = self.call(http::get(url)).await?;
        if answer.status != 200 {
            return Err(REFUSED.into());
        }
        let answer = answer.json().await.map_err(|e| e.to_string())?;
        let found = answer.as_array().ok_or("the answer is not a list")?;
        let memories: Vec<Value> = found
            .iter()
            .map(|item| {
                let or = |keys: &[&str], default: &str| {
                    pick(item, keys).unwrap_or_else(|| json!(default))
                };
                json!({
                    "key": or(&["id", "key"], "letta"),
                    "scope": or(&["scope"], "global"),
                    "fact": or(&["text", "fact"], &py::str(item)),
                    "source": "letta",
                })
            })
            .collect();
        Ok(json!({"ok": true, "count": memories.len(), "memories": memories}))
    }

    /// Ask the server to summarize the conversation.
    pub fn trigger_compaction<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let url = self.agent_url(session_id, "messages").await;
            let hint = json!({
                "role": "system",
                "text": "Compaction hint: summarize the conversation.",
            });
            if let Err(why) = self.call(http::post(url, &hint)).await {
                warning!("Letta client compaction error: {why}");
            }
        })
    }

    /// Drop the oldest message from the server's context.
    pub fn flush_oldest<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let url = self
                .agent_url(session_id, "in-context-messages/oldest")
                .await;
            if let Err(why) = self.call(http::Request::new("DELETE", url)).await {
                warning!("Letta client flush oldest error: {why}");
            }
        })
    }

    /// Copy the server's memory blocks to `agent_memory` rows, written in the background.
    pub fn sync_to_pg<'a>(&'a self, app: &'a Arc<App>, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let url = self.agent_url(session_id, "memory").await;
            let memory = async {
                let answer = self.call(http::get(url)).await?;
                if answer.status != 200 {
                    return Ok(Value::Null);
                }
                answer.json().await.map_err(|e| e.to_string())
            };
            let memory = memory.await.unwrap_or_else(|why| {
                warning!("Letta client sync_to_pg error: {why}");
                Value::Null
            });
            for row in block_rows(&memory, session_id) {
                let options = Create {
                    now_fields: &["ts"],
                    ..Create::default()
                };
                db_fire_post(app, db_create(app, "agent_memory", &row, options));
            }
        })
    }
}

const REFUSED: &str = "letta error";

/// The `agent_memory` rows of the server's memory blocks that hold text.
fn block_rows(memory: &Value, session_id: &str) -> Vec<Value> {
    let blocks = memory["blocks"].as_array().map_or(&[][..], Vec::as_slice);
    let filled = blocks.iter().filter_map(|block| {
        let value = py::str_or_empty(&block["value"]);
        let label = Some(&block["label"]).filter(|label| py::truthy(label));
        let label = label.map_or_else(|| "core".into(), py::str);
        (!value.trim().is_empty()).then(|| {
            json!({
                "fact": format!("[{label}] {value}"),
                "scope": format!("conversation:{session_id}"),
                "source": "letta",
                "metadata": {"label": label},
                "mem_key": format!("letta-{label}"),
            })
        })
    });
    filled.collect()
}

/// The first of these entries that is set to something.
fn pick(from: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .map(|key| &from[*key])
        .find(|value| py::truthy(value))
        .cloned()
}

/// A name for a fact saved without one: the same fact gets the same name.
fn fact_key(fact: &Value) -> Value {
    let digest = Sha256::digest(py::str(fact));
    let number = digest[..8]
        .iter()
        .fold(0u64, |sum, byte| sum << 8 | u64::from(*byte));
    json!(format!("m{}", number % 10_000_000_000))
}

/// A memory tool's result from the external server; None when that is off or `tool` is not a memory tool.
/// Without a `session_id` it uses `server::registries::conv_key`.
pub fn letta_dispatch_handler<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let letta = app.part::<Letta>();
        let client = letta.0.as_ref()?;
        let session = session_id
            .filter(|id| !id.is_empty())
            .map_or_else(conv_key, str::to_owned);
        let session = if session.is_empty() {
            "default"
        } else {
            &session
        };
        let text = || pick(args, &["fact", "text", "memory", "content"]).unwrap_or(json!(""));
        let key = pick(args, &["key", "id", "name"]);
        let labelled = || key.clone().or_else(|| pick(args, &["label"]));

        // What to write under which key, and the answer when the server took it.
        let write = match tool {
            "remember" | "memory_append" => {
                let fact = text();
                let key = labelled().unwrap_or_else(|| fact_key(&fact));
                let scope = pick(args, &["scope"]).unwrap_or(json!("global"));
                let done =
                    json!({"ok": true, "op": "add", "key": key, "scope": scope, "stored": true});
                Some((key, fact, done))
            }
            "memory_update" | "memory_replace" => {
                let key = labelled().unwrap_or(json!(""));
                let done =
                    json!({"ok": true, "op": "update", "key": key, "updated": 1, "matched": true});
                Some((key, text(), done))
            }
            "memory_forget" => {
                let key = key.unwrap_or(json!(""));
                let done = json!({"ok": true, "op": "forget", "key": key});
                Some((key, json!(""), done))
            }
            "recall" | "memory_search" => None,
            _ => return None,
        };
        let outcome = match write {
            Some((key, fact, done)) => {
                let stored = client.append_memory(session, &key, &fact).await;
                if stored.is_ok() {
                    client.sync_to_pg(app, session).await;
                }
                stored.map(|()| done)
            }
            None => {
                let query = pick(args, &["query", "fact", "scope"]);
                let query = query.as_ref().map(py::str).unwrap_or_default();
                client.search_memory(session, &query).await
            }
        };
        let (output, stderr) = match &outcome {
            Ok(done) => (py::dumps(done), ""),
            Err(why) => (String::new(), why.as_str()),
        };
        Some(json!({
            "success": outcome.is_ok(), "tool": tool, "args": args,
            "output": output, "stderr": stderr, "exit_code": i32::from(outcome.is_err()),
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ctx, redact::redact, server::registries::ConvKey};
    use std::{sync::Mutex, time::Duration};

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    /// A server that knows the agent of session "s" and keeps what it is asked; appending the label "bad" fails.
    /// It is the older store too, so rows written there are seen as well.
    async fn server() -> (String, Seen) {
        let seen = Seen::default();
        let log = seen.clone();
        let app = axum::Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri, body: String| {
                let log = log.clone();
                async move {
                    let body = serde_json::from_str(&body).unwrap_or(Value::String(body));
                    let refused = body["label"] == "bad";
                    log.lock().unwrap().push((format!("{method} {uri}"), body));
                    let (status, answer) = match (method.as_str(), uri.path()) {
                        ("GET", "/v1/agents") => (200, json!([{"name": "s", "id": "agent-1"}])),
                        ("POST", "/v1/agents") => (201, json!({"id": "agent-2"})),
                        ("GET", "/v1/agents/agent-1/memory") => (
                            200,
                            json!({"blocks": [{"label": "persona", "value": "prefers dark mode"}]}),
                        ),
                        ("GET", "/v1/agents/agent-1/archival-memory/search") => (
                            200,
                            json!([{"id": "i1", "text": "dark mode"}, {"key": "k", "fact": "é", "scope": "dev"}]),
                        ),
                        ("POST", _) if !refused => (200, json!({})),
                        ("DELETE", _) => (200, json!({})),
                        _ => (500, json!({})),
                    };
                    let status = axum::http::StatusCode::from_u16(status).unwrap();
                    (status, axum::Json(answer))
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, seen)
    }

    fn app(url: &str) -> Arc<App> {
        let toml = format!(
            "[agents.letta]\nmemory_backend = true\nendpoint = '{url}'\n[pgvector]\nenable = false\n"
        );
        App::for_test(&toml, &[("MIOS_DB_URL", url.trim_end_matches('/'))])
    }

    #[tokio::test]
    async fn memory_tools_go_to_the_external_server_only_when_it_is_on() {
        let (url, seen) = server().await;
        let on = app(&url);
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unreachable = app(&format!("http://{}", gone.local_addr().unwrap()));
        drop(gone);
        let off = App::for_test("", &[]);

        let agents = || ("GET /v1/agents".to_owned(), json!(""));
        let block = |label: &str, value: &str| {
            let block = json!({"label": label, "value": value});
            ("POST /v1/agents/agent-1/memory/blocks".to_owned(), block)
        };
        let copy = || ("GET /v1/agents/agent-1/memory".to_owned(), json!(""));
        let search = "GET /v1/agents/agent-1/archival-memory/search?query=dark+mode+%26+more";
        let stored =
            r#"{"ok": true, "op": "add", "key": "persona", "scope": "global", "stored": true}"#;
        let found = "{\"ok\": true, \"count\": 2, \"memories\": [\
             {\"key\": \"i1\", \"scope\": \"global\", \"fact\": \"dark mode\", \"source\": \"letta\"}, \
             {\"key\": \"k\", \"scope\": \"dev\", \"fact\": \"\\u00e9\", \"source\": \"letta\"}]}";
        let fact = "I prefer dark mode";
        // The result is its output, or the error behind Err; None is no memory tool. Then what the server was asked.
        for (case, app, tool, args, want, asked) in [
            (
                "append",
                &on,
                "memory_append",
                json!({"content": fact, "label": "persona"}),
                Some(Ok(stored)),
                vec![agents(), block("persona", fact), agents(), copy()],
            ),
            (
                "remember",
                &on,
                "remember",
                json!({"fact": fact, "scope": "global", "key": "persona"}),
                Some(Ok(stored)),
                vec![agents(), block("persona", fact), agents(), copy()],
            ),
            (
                "search",
                &on,
                "recall",
                json!({"query": "dark mode & more"}),
                Some(Ok(found)),
                vec![agents(), (search.to_owned(), json!(""))],
            ),
            (
                "refused",
                &on,
                "memory_forget",
                json!({"key": "bad"}),
                Some(Err("letta error")),
                vec![agents(), block("bad", "")],
            ),
            ("another tool", &on, "open_app", json!({}), None, vec![]),
            ("switched off", &off, "recall", json!({}), None, vec![]),
            (
                "unreachable",
                &unreachable,
                "recall",
                json!({}),
                Some(Err("")),
                vec![],
            ),
        ] {
            // A recall names no session here, so it is the one of the request.
            let session = (tool != "recall").then_some("s");
            let mut done = ctx::scope(async {
                ctx::set(ConvKey("s".into()));
                letta_dispatch_handler(app, tool, &args, session).await
            })
            .await;
            if case == "unreachable" {
                let why = done.as_mut().unwrap()["stderr"].take();
                assert_ne!(why, "", "{case}");
                done.as_mut().unwrap()["stderr"] = "".into();
            }
            let want = want.map(|want| {
                json!({
                    "success": want.is_ok(), "tool": tool, "args": args, "output": want.unwrap_or(""),
                    "stderr": want.err().unwrap_or(""), "exit_code": i32::from(want.is_err()),
                })
            });
            assert_eq!(done, want, "{case}");
            let mut requests = std::mem::take(&mut *seen.lock().unwrap());
            if case == "remember" {
                // The copy in the local store is written in the background.
                for _ in 0..1000 {
                    requests.append(&mut seen.lock().unwrap());
                    if requests.iter().any(|(at, _)| at == "POST /sql") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let row = "fact = \"[persona] prefers dark mode\", scope = \"conversation:s\", \
                           source = \"letta\", metadata = {\"label\": \"persona\"}, mem_key = \"letta-persona\"";
                let written = requests.iter().find(|(at, _)| at == "POST /sql");
                let sql = written.unwrap().1.as_str().unwrap();
                assert!(
                    sql.contains("CREATE agent_memory SET ts = time::now(), ") && sql.contains(row),
                    "{sql}"
                );
            }
            requests.retain(|(at, _)| at != "POST /sql");
            assert_eq!(requests, asked, "{case}");
        }

        let client = on.part::<Letta>().0.clone().unwrap();
        client.trigger_compaction("").await;
        client.flush_oldest("s").await;
        let blank = json!({"name": "default", "memory": {"blocks": [
            {"label": "persona", "value": ""}, {"label": "human", "value": ""}]}});
        let hint =
            json!({"role": "system", "text": "Compaction hint: summarize the conversation."});
        let oldest = "DELETE /v1/agents/agent-1/in-context-messages/oldest";
        let mut requests = seen.lock().unwrap().clone();
        requests.retain(|(at, _)| at != "POST /sql");
        assert_eq!(
            requests,
            [
                agents(),
                ("POST /v1/agents".into(), blank),
                ("POST /v1/agents/agent-2/messages".into(), hint),
                agents(),
                (oldest.into(), json!("")),
            ],
            "a new session gets an agent, a known one keeps its own"
        );

        let memory = json!({"blocks": [
            {"label": "persona", "value": "prefers dark mode"},
            {"label": "human", "value": " "},
            {"value": "x"},
            {"label": "", "value": "y"},
            {"label": null, "value": "z"},
            {"label": "fact", "value": "f"},
        ]});
        assert_eq!(
            block_rows(&memory, "s"),
            [
                ("persona", "prefers dark mode"),
                ("core", "x"),
                ("core", "y"),
                ("core", "z"),
                ("fact", "f"),
            ]
            .map(|(label, text)| json!({
                "fact": format!("[{label}] {text}"), "scope": "conversation:s", "source": "letta",
                "metadata": {"label": label}, "mem_key": format!("letta-{label}"),
            })),
            "blocks without text are no rows"
        );

        // What is remembered may hold a key or an address with a password.
        for (case, text, clean) in [
            (
                "a key",
                "Stored memory with token sk-mios-sentinel-private-token-778899aabbcc",
                "Stored memory with token [REDACTED_API_KEY]",
            ),
            (
                "a password",
                "Connecting to postgresql://mios:SENTINEL_MIOS_SECRET_PASS_998877@127.0.0.1:8600/mios",
                "Connecting to postgresql://mios:[REDACTED_SECRET]@127.0.0.1:8600/mios",
            ),
        ] {
            assert_eq!(redact(text), (clean.to_owned(), true), "{case}");
        }
    }

    /// The report goes to the log, so the names are checked in a process of their own.
    #[test]
    fn only_an_unknown_provider_is_reported() {
        const CHILD: &str = "MIOS_TEST_PROVIDER";
        if let Ok(name) = std::env::var(CHILD) {
            let file = format!("[pgvector]\nmemory_provider = '{name}'\n");
            check_provider(&App::for_test(&file, &[]));
            check_provider(&App::for_test("", &[("MIOS_MEMORY_PROVIDER", &name)]));
            return;
        }
        for (name, reports) in [
            ("pgvector", 0),
            ("", 0),
            (" PgVector ", 0),
            ("redis-vectors", 2),
        ] {
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "memory::memory::tests::only_an_unknown_provider_is_reported",
                ])
                .env(CHILD, name)
                .output()
                .unwrap();
            let log = String::from_utf8(done.stdout).unwrap();
            assert!(
                done.status.success() && log.contains("1 passed"),
                "{name}: {log}"
            );
            let line =
                "ERROR unknown memory provider \"redis-vectors\" -- falling back to pgvector";
            assert_eq!(log.matches(line).count(), reports, "{name}: {log}");
            assert_eq!(
                log.matches("unknown memory provider").count(),
                reports,
                "{name}: {log}"
            );
        }
    }
}
