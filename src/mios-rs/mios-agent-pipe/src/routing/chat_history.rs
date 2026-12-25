// AI-hint: Conversation history: the stored gateway sessions, dropping and shortening old tool results, and summarising evicted turns.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat_history.py
use crate::{
    app::App,
    argval::strip,
    http,
    kernel::{config::Config, httpclient},
    memory::pg,
    py, warning,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::Arc;

/// `cap_tool_outputs`'s default `max_chars`.
pub const TOOL_OUTPUT_MAX_CHARS: usize = 8000;

/// Drops tool results that more than `ttl_turns` assistant messages follow.
pub fn drop_stale_tool_results(messages: Vec<Value>, ttl_turns: i64) -> Vec<Value> {
    let mut turns = 0;
    let mut kept: Vec<Value> = messages
        .into_iter()
        .rev()
        .filter(|message| {
            turns += i64::from(message["role"] == "assistant");
            !is_tool_result(message) || turns <= ttl_turns
        })
        .collect();
    kept.reverse();
    kept
}

fn is_tool_result(message: &Value) -> bool {
    matches!(message["role"].as_str(), Some("tool" | "function"))
}

/// Gives a fixed placeholder text when the model cannot be reached.
pub fn summarize_evicted_messages<'a>(
    app: &'a Arc<App>,
    evicted_messages: &'a [Value],
) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let request = summary_request(&app.part::<Config>(), evicted_messages);
        match summary_in(httpclient::post(app, request).await).await {
            Ok(Some(summary)) => return summary,
            Ok(None) => {}
            Err(why) => warning!("Failed to summarize evicted messages: {why}"),
        }
        "Archive of oldest conversation history turns.".into()
    })
}

fn summary_request(config: &Config, evicted: &[Value]) -> http::Request {
    const INSTRUCTIONS: &str = "You are a precise summarization assistant. Summarize the key facts, tasks, preferences, and details from the following conversation history in a concise, bulleted format. Keep the summary under 200 words. Focus strictly on facts and decisions made, omitting conversational filler.";
    let turn = |message: &Value| {
        let role = py::str_or_empty(&message["role"]).to_uppercase();
        let content = py::str_or_empty(&message["content"]);
        format!("{role}: {}\n", strip(&content))
    };
    let history: String = evicted.iter().map(turn).collect();
    let payload = json!({
        "model": config.router_model,
        "messages": [
            {"role": "system", "content": INSTRUCTIONS},
            {"role": "user", "content": history},
        ],
        "temperature": 0.0,
        "max_tokens": 300,
        "stream": false,
    });
    let url = format!("{}/v1/chat/completions", config.planner_endpoint);
    http::post(url, &payload).timeout(config.planner_timeout_s as f64)
}

/// The model's text, empty when it gave none; None for any status but 200.
async fn summary_in(
    reply: Result<http::Response, http::Error>,
) -> Result<Option<String>, http::Error> {
    let reply = reply?;
    if reply.status != 200 {
        return Ok(None);
    }
    let data = reply.json().await?;
    let odd = || http::Error::Other("the reply is not a chat completion".into());
    if !data.is_object() {
        return Err(odd());
    }
    let choices = &data["choices"];
    if !py::truthy(choices) {
        return Ok(Some(String::new()));
    }
    let choice = choices[0].as_object().ok_or_else(odd)?;
    let content = match choice.get("message") {
        None => &Value::Null,
        Some(Value::Object(message)) => message.get("content").unwrap_or(&Value::Null),
        Some(_) => return Err(odd()),
    };
    match content {
        Value::String(text) => Ok(Some(strip(text).to_owned())),
        other if py::truthy(other) => Err(odd()),
        _ => Ok(Some(String::new())),
    }
}

/// Empty when the session is unknown or the database fails.
pub fn get_gateway_session<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        let sql = "SELECT messages FROM gateway_sessions WHERE session_id = %(session_id)s";
        let rows = pg::execute(app, sql, &json!({"session_id": session_id})).await;
        let Some(row) = rows.and_then(|rows| rows.into_iter().next()) else {
            return Vec::new();
        };
        stored_messages(&row["messages"]).unwrap_or_else(|why| {
            warning!("Database error fetching gateway session {session_id}: {why}");
            Vec::new()
        })
    })
}

/// The column holds the list itself or, in older rows, its JSON text.
fn stored_messages(column: &Value) -> Result<Vec<Value>, String> {
    match column {
        Value::String(text) => serde_json::from_str(text).map_err(|e| e.to_string()),
        Value::Array(messages) => Ok(messages.clone()),
        other if py::truthy(other) => Err("the stored messages are not a list".into()),
        _ => Ok(Vec::new()),
    }
}

/// A database failure is logged, not returned.
pub fn save_gateway_session<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
    messages: &'a [Value],
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let sql = "INSERT INTO gateway_sessions (session_id, messages, updated_at) \
                   VALUES (%(session_id)s, %(messages)s, CURRENT_TIMESTAMP) \
                   ON CONFLICT (session_id) \
                   DO UPDATE SET messages = EXCLUDED.messages, updated_at = CURRENT_TIMESTAMP";
        let messages = py::dumps(&Value::from(messages.to_vec()));
        // `execute` logs its own failure.
        pg::execute(
            app,
            sql,
            &json!({"session_id": session_id, "messages": messages}),
        )
        .await;
    })
}

/// Cuts the middle out of tool results longer than `max_chars` characters.
pub fn cap_tool_outputs(messages: Vec<Value>, max_chars: usize) -> Vec<Value> {
    if max_chars == 0 {
        return messages;
    }
    let head = max_chars * 3 / 4;
    let tail = (max_chars - head).max(200);
    let shorten = |mut message: Value| {
        if let (true, Some(text)) = (is_tool_result(&message), message["content"].as_str()) {
            let len = py::len(text);
            if len > max_chars {
                // Below 0 when the ends overlap, which a small `max_chars` allows.
                let dropped = len as i64 - (head + tail) as i64;
                message["content"] = Value::from(format!(
                    "{}\n[... truncated {dropped} chars to preserve context window ...]\n{}",
                    py::head(text, head),
                    py::tail(text, tail)
                ));
            }
        }
        message
    };
    messages.into_iter().map(shorten).collect()
}

/// How many recent messages compaction must keep so the last user message and its tool calls survive; at least `min_keep`.
pub fn safe_keep_recent(messages: &[Value], min_keep: usize) -> usize {
    let after_last_user = messages
        .iter()
        .rev()
        .filter(|m| m.is_object() && !matches!(m["role"].as_str(), Some("system" | "developer")))
        .position(|m| m["role"] == "user");
    after_last_user.map_or(min_keep, |after| min_keep.max(after + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, routing::post, Router};

    fn chat(roles: &str) -> Vec<Value> {
        let role = |c| match c {
            's' => "system",
            'd' => "developer",
            'u' => "user",
            'a' => "assistant",
            't' => "tool",
            _ => "function",
        };
        let rows = roles.chars().enumerate();
        rows.map(|(i, c)| json!({"role": role(c), "content": i.to_string()}))
            .collect()
    }

    #[test]
    fn a_history_is_shortened_and_read_as_in_python() {
        // How many assistant turns a tool result outlives, and which messages stay.
        for (turns, left) in [(1, "0123678"), (2, "012345678")] {
            let kept = drop_stale_tool_results(chat("uauatfaua"), turns);
            let kept: String = kept
                .iter()
                .map(|m| m["content"].as_str().unwrap())
                .collect();
            assert_eq!(kept, left, "{turns}");
        }

        let row = |role: &str, text: &str| json!({"role": role, "content": text, "id": 1});
        let text = "\u{e9}".repeat(700) + &"b".repeat(500);
        let cut = |start: &str, dropped: i64, end: &str| {
            format!(
                "{start}\n[... truncated {dropped} chars to preserve context window ...]\n{end}"
            )
        };
        let long = cut(
            &("\u{e9}".repeat(700) + &"b".repeat(50)),
            200,
            &"b".repeat(250),
        );
        let small = cut(&"x".repeat(75), -125, &"x".repeat(150));
        let list = json!({"role": "tool", "content": [1]});
        for (label, before, most, after) in [
            ("ends", row("tool", &text), 1000, row("tool", &long)),
            (
                "overlap",
                row("function", &"x".repeat(150)),
                100,
                row("function", &small),
            ),
            ("a user's", row("user", &text), 1000, row("user", &text)),
            ("not text", list.clone(), 1000, list),
            ("no limit", row("tool", &text), 0, row("tool", &text)),
        ] {
            assert_eq!(cap_tool_outputs(vec![before], most), [after], "{label}");
        }

        // The last question and all that followed it is kept.
        for (roles, keep) in [
            ("suauatatsat", 7),
            ("suau", 4),
            ("sdaaaaaaa", 4),
            ("suaaaada", 6),
        ] {
            assert_eq!(safe_keep_recent(&chat(roles), 4), keep, "{roles}");
        }

        let turn = json!([{"role": "user", "content": "hi"}]);
        let rows = turn.as_array().unwrap().clone();
        for (column, messages) in [
            (json!(turn.to_string()), Some(rows.clone())),
            (turn, Some(rows)),
            (Value::Null, Some(vec![])),
            (json!("[{"), None),
        ] {
            assert_eq!(stored_messages(&column).ok(), messages, "{column}");
        }
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_session_with_a_nul_is_stored() {
        let database = pg::testing::Database::with_schema("chat_history").await;
        let app = database.app("", &[]);
        for text in ["a\0b", r"a\u0000b"] {
            let sent = [json!({"role": "tool", "content": text})];
            save_gateway_session(&app, "s\0", &sent).await;
            let content = text.replace('\0', "\u{fffd}");
            assert_eq!(
                get_gateway_session(&app, "s\0").await,
                [json!({"role": "tool", "content": content})]
            );
        }
    }

    #[tokio::test]
    async fn a_summary_is_the_models_text_or_nothing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        // Answers with the last message, which holds the reply each case wants.
        let answer = |body: axum::Json<Value>| async move {
            assert_eq!(
                (&body["model"], &body["max_tokens"]),
                (&json!("small"), &json!(300))
            );
            let said = body["messages"][1]["content"].as_str().unwrap().to_owned();
            let (role, reply) = said.trim_end().split_once(": ").unwrap();
            assert_eq!(role, "USER");
            let status = if reply == "busy" { 503 } else { 200 };
            (StatusCode::from_u16(status).unwrap(), reply.to_owned())
        };
        let routes = Router::new().route("/v1/chat/completions", post(answer));
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let app = App::for_test(
            "",
            &[
                ("MIOS_AGENT_PIPE_ROUTER_MODEL", "small"),
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &at),
            ],
        );
        let ask = |reply: &str| {
            let evicted = [json!({"role": "user", "content": format!("  {reply} ")})];
            let request = summary_request(&app.part::<Config>(), &evicted);
            async { summary_in(request.send().await).await.map_err(|_| ()) }
        };
        let with = |message: Value| json!({"choices": [{"message": message}]}).to_string();
        for (reply, summary) in [
            (
                with(json!({"content": " facts\n"})),
                Ok(Some("facts".into())),
            ),
            (with(json!({})), Ok(Some(String::new()))),
            (r#"{"choices": []}"#.into(), Ok(Some(String::new()))),
            ("busy".into(), Ok(None)),
            (with(Value::Null), Err(())),
            ("<html>".into(), Err(())),
        ] {
            assert_eq!(ask(&reply).await, summary, "{reply}");
        }
    }
}
