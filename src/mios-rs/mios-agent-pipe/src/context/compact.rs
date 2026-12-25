// AI-hint: Decides which messages of an over-long conversation are summarised and which are kept word for word.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/compact.py
use crate::{app::App, context::tokenize, py};
use serde_json::Value;
use std::sync::Arc;

pub struct CompactionPlan {
    /// Oldest messages, to be folded into a summary.
    pub to_summarize: Vec<Value>,
    pub to_keep: Vec<Value>,
    /// False when the history already fits or nothing can be evicted.
    pub needed: bool,
}

/// System and developer messages are always kept (`keep_system=True`, the only form callers use).
pub fn plan_compaction(
    app: &Arc<App>,
    messages: &[Value],
    budget: i64,
    keep_recent: usize,
) -> CompactionPlan {
    let messages: Vec<&Value> = messages.iter().filter(|m| m.is_object()).collect();
    let owned: Vec<Value> = messages.iter().copied().cloned().collect();
    let total = tokenize::count_messages(app, &owned, None);
    split(&messages, budget, keep_recent, total, |text| {
        tokenize::count_text(app, text)
    })
}

/// The latest messages stay whatever they cost; older ones are taken newest first while they fit.
fn split(
    messages: &[&Value],
    budget: i64,
    keep_recent: usize,
    total: i64,
    count: impl Fn(&str) -> i64,
) -> CompactionPlan {
    if total <= budget.max(0) {
        return CompactionPlan {
            to_summarize: Vec::new(),
            to_keep: messages.iter().copied().cloned().collect(),
            needed: false,
        };
    }
    let mut keep: Vec<bool> = messages
        .iter()
        .map(|m| matches!(m["role"].as_str(), Some("system" | "developer")))
        .collect();
    let mut older: Vec<usize> = (0..messages.len()).filter(|i| !keep[*i]).collect();
    for i in older.split_off(older.len().saturating_sub(keep_recent)) {
        keep[i] = true;
    }
    let cost = |i: usize| count(&py::str_or_empty(&messages[i]["content"]));
    let mut used: i64 = (0..messages.len()).filter(|i| keep[*i]).map(cost).sum();
    for i in older.into_iter().rev() {
        let tokens = cost(i);
        if used + tokens <= budget {
            keep[i] = true;
            used += tokens;
        }
    }
    let part = |kept: bool| -> Vec<Value> {
        let rows = messages.iter().zip(&keep).filter(|(_, k)| **k == kept);
        rows.map(|(m, _)| (*m).clone()).collect()
    };
    let to_summarize = part(false);
    CompactionPlan {
        needed: !to_summarize.is_empty(),
        to_summarize,
        to_keep: part(true),
    }
}

/// What the tests of this folder ask instead of a model or a database.
#[cfg(test)]
pub(crate) mod testing {
    use axum::{
        http::{StatusCode, Uri},
        Router,
    };
    use std::sync::{Arc, Mutex};

    /// A loopback server that answers with `reply(path, body)` and keeps what it was asked.
    pub(crate) struct Server {
        pub url: String,
        asked: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl Server {
        pub(crate) async fn start(
            reply: impl Fn(&str, &str) -> (u16, String) + Clone + Send + Sync + 'static,
        ) -> Server {
            let asked: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
            let seen = asked.clone();
            let routes = Router::new().fallback(move |uri: Uri, body: String| {
                let (status, text) = reply(uri.path(), &body);
                seen.lock().unwrap().push((uri.path().to_owned(), body));
                async move { (StatusCode::from_u16(status).unwrap(), text) }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, routes).await });
            Server { url, asked }
        }

        /// The bodies sent to `path` so far.
        pub(crate) fn asked(&self, path: &str) -> Vec<String> {
            let asked = self.asked.lock().unwrap();
            let there = asked.iter().filter(|(at, _)| at == path);
            there.map(|(_, body)| body.clone()).collect()
        }

        /// The first body sent to `path` that holds `part`; background writes take a moment.
        pub(crate) async fn until(&self, path: &str, part: &str) -> String {
            for _ in 0..400 {
                if let Some(body) = self.asked(path).into_iter().find(|b| b.contains(part)) {
                    return body;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            panic!("{path} was never sent {part:?}: {:?}", self.asked(path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Server;
    use super::*;
    use crate::{
        context::scratchpad::scratchpad_render,
        ctx,
        routing::{
            chat,
            chat_history::*,
            owui::is_owui_task_prompt,
            turn::strip_think_tags,
            vision_context::{
                effective_tool_ctx, parse_ctx_overflow_error, prune_request_to_context_budget,
                record_backend_ctx,
            },
        },
        server::registries::ConvKey,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    /// Five turns, the third with eight tool calls, and 38 tools.
    fn long_tool_loop() -> Value {
        let tool = |i: usize| {
            let text = |words: &str| json!({"type": "string", "description": words.repeat(20)});
            json!({"type": "function", "function": {
                "name": format!("mios_tool_{i}"),
                "description": format!("Execute MiOS action {i}. {}", "Detailed usage guidance. ".repeat(25)),
                "parameters": {"type": "object", "properties": {
                    "target": text("Long parameter documentation "),
                    "options": text("Extra options documentation ")}, "required": ["target"]}}})
        };
        let says = |role: &str, content: &str| json!({"role": role, "content": content});
        let mut messages = vec![
            says(
                "system",
                &format!("You are MiOS AI. {}", "System rules. ".repeat(250)),
            ),
            says("user", "Turn 1: how are you?"),
            says("assistant", "I am MiOS AI, running locally."),
            says("user", "Turn 2: what are you and your tasks?"),
            says("assistant", "I am MiOS, an Apache-2.0 local agentic AI OS."),
            says("user", "Turn 3: launch a web browser"),
        ];
        for step in 0..8 {
            let (id, name) = (format!("t3_call_{step}"), format!("mios_tool_{step}"));
            let arguments = format!("{{\"target\": \"{}\"}}", "arg_payload_".repeat(40));
            let output = format!("Step {step} output: {}", "stdout_line ".repeat(300));
            messages.extend([
                json!({"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function",
                    "function": {"name": name, "arguments": arguments}}]}),
                json!({"role": "tool", "tool_call_id": id, "name": name, "content": output}),
            ]);
        }
        messages.extend([
            says("assistant", "Browser launched on desktop."),
            says("user", "Turn 4: open notepad and type a secret message"),
            says("assistant", "Notepad opened and message typed."),
            says("user", "Turn 5: search the web and write a python snippet"),
        ]);
        let tools: Vec<Value> = (0..38).map(tool).collect();
        json!({"messages": messages, "tools": tools, "max_tokens": 2048})
    }

    /// Expected values from the Python, on the chats its tests used and some more.
    #[test]
    fn a_long_chat_is_cut_as_the_python_did() {
        let app = App::for_test("", &[("MIOS_TOKENIZER_BACKEND", "heuristic")]);
        let says = |role: &str, content: &str| json!({"role": role, "content": content});
        #[rustfmt::skip]
        let mixed = [
            ("system", 80), ("user", 40), ("tool", 400), ("user", 40), ("developer", 8),
            ("assistant", 80), ("user", 200),
        ];
        let mut instructed = vec![("system", 200)];
        instructed.extend([("user", 40); 6]);
        #[rustfmt::skip]
        let plans = [
            ("all fits", &mixed[..], 212, 4, "0123456", "", false),
            ("one cut", &mixed, 120, 2, "013456", "2", true),
            ("two cut", &mixed, 102, 2, "03456", "12", true),
            ("only the forced ones", &mixed, -5, 1, "046", "1235", true),
            ("none forced", &mixed, 40, 0, "034", "1256", true),
            ("nothing can be evicted", &mixed, 1, 9, "0123456", "", false),
            ("a short chat", &[("user", 20), ("assistant", 20)], 1000, 4, "01", "", false),
            ("ten turns", &[("user", 39); 10], 40, 2, "6789", "012345", true),
            ("a long system prompt", &instructed, 30, 1, "06", "12345", true),
            ("eight turns", &[("user", 40); 8], 25, 2, "67", "012345", true),
        ];
        for (label, sizes, budget, keep_recent, keep, cut, needed) in plans {
            let rows = sizes.iter().enumerate();
            let chat: Vec<Value> = rows
                .map(|(i, (role, n))| json!({"role": role, "content": "x".repeat(*n), "id": i}))
                .collect();
            let plan = plan_compaction(&app, &chat, budget, keep_recent);
            let ids = |rows: &[Value]| rows.iter().map(|m| py::str(&m["id"])).collect::<String>();
            assert_eq!(
                (&*ids(&plan.to_keep), &*ids(&plan.to_summarize), plan.needed),
                (keep, cut, needed),
                "{label}"
            );
        }

        // The parts a turn is shortened with, on the chats the Python tests used.
        let result = |role: &str, content: &str| json!({"role": role, "content": content, "id": 1});
        let short = "{\"ok\": true, \"items\": [1, 2, 3]}";
        let ends = |xs: usize, middle: &str, ys: usize| {
            format!(
                "HEAD_MARKER_{}{middle}{}_TAIL_MARKER",
                "X".repeat(xs),
                "X".repeat(ys)
            )
        };
        let gone = "\n[... truncated 42024 chars to preserve context window ...]\n";
        #[rustfmt::skip]
        let results = [
            ("a huge tool result", "tool", ends(50000, "", 0), ends(5988, gone, 1988)),
            ("a long question", "user", "U".repeat(20000), "U".repeat(20000)),
            ("a short tool result", "tool", short.into(), short.into()),
        ];
        for (label, role, text, left) in results {
            let cut = cap_tool_outputs(vec![result(role, &text)], TOOL_OUTPUT_MAX_CHARS);
            assert_eq!(cut, [result(role, &left)], "{label}");
        }
        #[rustfmt::skip]
        let loops = [
            "user", "assistant", "user", "assistant", "tool", "assistant", "tool", "assistant", "tool",
        ];
        let loops = loops.map(|role| says(role, "x"));
        assert_eq!(safe_keep_recent(&loops, 4), 7, "the last question is kept");
        assert_eq!(safe_keep_recent(&loops[..1], 4), 4, "a single turn");

        for (text, task) in [
            ("Summarize the conversation history into a concise checkpoint so the assistant can \
              continue seamlessly.", true),
            ("hey hey :) what's new in the world today?", false),
            ("Search the web for today's top news headlines", false),
        ] {
            assert_eq!(is_owui_task_prompt(text), task, "{text}");
        }
        #[rustfmt::skip]
        let thoughts = [
            ("clean string with no think tags", "clean string with no think tags"),
            ("<think>only think</think>", ""),
            ("Answer prefix <think>pondering</think> Answer suffix", "Answer prefix Answer suffix"),
        ];
        for (text, answer) in thoughts {
            assert_eq!(strip_think_tags(text), answer, "{text}");
        }

        let request = long_tool_loop();
        let rows = |request: &Value| request["messages"].as_array().unwrap().clone();
        let tokens = |r: &Value| tokenize::count_messages(&app, &rows(r), Some(&r["tools"]));
        assert_eq!(tokens(&request), 28758, "more than the backend's 24576");
        let pruned = prune_request_to_context_budget(&app, request, 24576, 0).unwrap();
        let roles: Vec<String> = rows(&pruned).iter().map(|m| py::str(&m["role"])).collect();
        assert_eq!(
            roles.concat(),
            "systemuserassistantuserassistantuserassistantuserassistantuser"
        );
        assert_eq!(
            pruned["tools"].as_array().unwrap().len(),
            38,
            "every tool stays"
        );
        let sum = format!("{:x}", Sha256::digest(py::dumps(&pruned)));
        assert_eq!(&sum[..16], "035ac4843de7ba3e", "{} tokens", tokens(&pruned));
        for (text, sizes) in [
            (
                "error: request (25892 tokens) exceeds the available context size (24576 tokens)",
                Some((25892, 24576)),
            ),
            ("unrelated bad request", None),
        ] {
            assert_eq!(parse_ctx_overflow_error(text), sizes, "{text}");
        }
        let lane = "http://127.0.0.1:8520/v1";
        record_backend_ctx(&app, lane, 24576);
        assert_eq!(effective_tool_ctx(&app, lane), 24576);
    }

    #[tokio::test]
    async fn a_long_chat_is_warned_about_and_then_summarised() {
        let summary = "Evicted turns summary";
        let server = Server::start(move |path, _| {
            let reply = match path {
                "/v1/embeddings" => json!({"data": [{"embedding": vec![0.1; 768]}]}),
                "/sql" => json!([{"result": []}]),
                _ => json!({"choices": [{"message": {"role": "assistant", "content": summary}}]}),
            };
            (200, reply.to_string())
        })
        .await;
        let app = App::for_test(
            "[memory]\nn_ctx = 100\ncompaction_threshold_pct = 100\n[ports]\nagent_pipe = 8640\n",
            &[
                ("MIOS_TOKENIZER_BACKEND", "heuristic"),
                ("MIOS_PGVECTOR_ENABLE", "0"),
                ("MIOS_DB_URL", &server.url),
                ("MIOS_AGENT_PIPE_VISION_ENDPOINT", &server.url),
                ("MIOS_AGENT_PIPE_VISION_MODEL", "seer"),
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &server.url),
                ("MIOS_AGENT_PIPE_ROUTER_MODEL", "small"),
                (
                    "MIOS_VERB_EMBED_URL",
                    &format!("{}/v1/embeddings", server.url),
                ),
            ],
        );
        let says = |role: &str, content: &str| json!({"role": role, "content": content});
        // A turn with a picture goes straight to one model, which so gets the shortened chat.
        let shown = |text: String| {
            json!({"role": "user", "content": [{"type": "text", "text": text},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}]})
        };
        let turn = async |session: &str, messages: &[Value]| -> Vec<Value> {
            let body = json!({"messages": messages, "metadata": {"chat_id": session}});
            let request = axum::http::Request::post("/v1/chat/completions")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            let service = chat::router().with_state(app.clone());
            let reply = ctx::scope(service.oneshot(request)).await.unwrap();
            assert_eq!(reply.status(), 200, "{session}");
            let sent = server.asked("/v1/chat/completions");
            let sent: Value = serde_json::from_str(sent.last().unwrap()).unwrap();
            assert_eq!(sent["model"], "seer", "{session}");
            sent["messages"].as_array().unwrap().clone()
        };
        let system = says("system", "You are an assistant.");

        // At least 8000 tokens are reckoned with, whatever [memory].n_ctx says.
        let full = [
            system.clone(),
            says("user", "Hello"),
            shown("Hello ".repeat(4000)),
        ];
        let mut sent = turn("warned", &full).await;
        let warning = py::str(&sent.pop().unwrap()["content"]);
        assert!(
            warning.starts_with("WARNING: Conversation context is at 75% capacity (60"),
            "{warning}"
        );
        assert_eq!(sent, full, "warned");
        let event = server.until("/sql", "CREATE event").await;
        assert!(event.contains("kind = \"context_warning\""), "{event}");

        let (asks, answers) = ("Hello ".repeat(2000), "Hi ".repeat(2000));
        let mut over = vec![system.clone()];
        for _ in 0..3 {
            over.extend([says("user", &asks), says("assistant", &answers)]);
        }
        over.push(shown(asks));
        let sent = turn("evicted", &over).await;
        let checkpoint =
            "System checkpoint -- recursive summary of evicted conversation history:\n";
        let mut rebuilt = vec![system, says("system", &format!("{checkpoint}{summary}"))];
        rebuilt.extend_from_slice(&over[4..]);
        assert_eq!(sent, rebuilt, "evicted");
        let note = format!("Recursive summary of evicted conversation history: {summary}");
        let row = server.until("/sql", "CREATE scratch").await;
        for part in ["agent = \"system-summary\"", &format!("note = \"{note}\"")] {
            assert!(row.contains(part), "{part} is not in {row}");
        }
        let row = server.until("/sql", "CREATE agent_memory").await;
        let fact = format!("fact = \"Summary of evicted conversation history: {summary}\"");
        assert!(row.contains(&fact), "{fact} is not in {row}");
        assert!(
            row.contains(&format!("emb = {}", py::dumps(&json!(vec![0.1; 768])))),
            "{row}"
        );
        let block = ctx::scope(async {
            ctx::set(ConvKey("evicted".into()));
            scratchpad_render(&app)
        });
        let block = block.await;
        assert!(
            block.contains("\n  - [system-summary, ") && block.ends_with(&note),
            "{block}"
        );

        // No database: the turn goes on without its history.
        let app = App::for_test(
            "",
            &[
                ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
                ("MIOS_PORTS_PGVECTOR", "1"),
            ],
        );
        save_gateway_session(&app, "s1", &[says("user", "hi")]).await;
        assert!(get_gateway_session(&app, "s1").await.is_empty());
    }
}
