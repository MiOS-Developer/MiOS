// AI-hint: Sends every model request: recording, replay and the optional batching window are applied here.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/httpclient.py, src/mios-rs/mios-agent-pipe/src/http.rs, src/mios-rs/mios-agent-pipe/src/scheduler/batch.rs
use crate::{
    app::{App, Part},
    ctx,
    dbwrite::{self, Create},
    dispatch::on_behalf,
    http,
    kernel::config::{dispatch_num, Config},
    py,
    routing::{
        chat::{RecordActive, ReplayActive, ReplayLlmQueue},
        endpoints::EndpointHints,
    },
    scheduler::{batch::Coalescer, sched::setting_word},
    server::registries,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::Arc;

/// The shared client's limits, for calls where Python passes no timeout. `http::Request` starts with httpx's shorter
/// ones, so set this: `http::post(url, &body).timeout(httpclient::DEFAULT_TIMEOUT)`.
pub const DEFAULT_TIMEOUT: http::Timeout = http::Timeout {
    connect: Some(10.0),
    read: None,
};

pub struct HttpClient {
    /// None when `[dispatch].batch_enable` is off.
    pub coalescer: Option<Coalescer>,
}

impl Part for HttpClient {
    fn build(app: &App) -> Self {
        let dispatch = &app.part::<Config>().dispatch;
        let word = setting_word(app, dispatch, "MIOS_BATCH_ENABLE", "batch_enable", "false");
        let on = !matches!(word.as_str(), "false" | "0" | "no" | "off" | "");
        HttpClient {
            coalescer: on.then(|| {
                Coalescer::new(
                    dispatch_num(app, "MIOS_BATCH_INTERVAL_S", "batch_interval_s", 0.05),
                    dispatch_num(app, "MIOS_BATCH_MAX_SIZE", "batch_max_size", 8),
                    &app.part::<EndpointHints>().batch_native,
                )
            }),
        }
    }
}

/// `(await _get_client()).post(...)` and `.stream("POST", ...)` for a model request; the reply's body can be streamed.
pub fn post<'a>(
    app: &'a Arc<App>,
    request: http::Request,
) -> BoxFuture<'a, Result<http::Response, http::Error>> {
    Box::pin(async move {
        // The model may be an agent on another machine, with tools of its own.
        let mut request = on_behalf(request);
        let client = app.part::<HttpClient>();
        let is_llm = request.url.contains("/chat/completions");
        let replay = is_llm && ctx::get::<ReplayActive>().is_some_and(|on| on.0);
        let record = is_llm && ctx::get::<RecordActive>().is_some_and(|on| on.0);
        let mut body = Value::Null;
        if replay || record || client.coalescer.is_some() {
            body = serde_json::from_slice(&request.body).unwrap_or_default();
        }
        // Python records and replays whole replies only; a streamed call always reaches the model.
        let whole = !py::truthy(&body["stream"]);
        if replay && whole {
            return Ok(replayed(&request.url));
        }
        // The caller's own Content-Type replaces the one `http::post` set.
        let is_type = |name: &str| name.eq_ignore_ascii_case("content-type");
        if let Some(last) = request.headers.iter().rposition(|(name, _)| is_type(name)) {
            let mut at = 0..;
            request
                .headers
                .retain(|(name, _)| at.next() == Some(last) || !is_type(name));
        }
        if let Some(coalescer) = &client.coalescer {
            if let Ok(url) = reqwest::Url::parse(&request.url) {
                let host = url.host_str().unwrap_or_default();
                let endpoint = match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_owned(),
                };
                coalescer
                    .hold(&endpoint, &py::str_or_empty(&body["model"]))
                    .await;
            }
        }
        let reply = request.send().await?;
        if record && whole {
            return recorded(app, &body, reply).await;
        }
        Ok(reply)
    })
}

/// The next recorded model reply of this turn, or a stand-in when none is left.
fn replayed(url: &str) -> http::Response {
    let queue = ctx::get::<ReplayLlmQueue>().unwrap_or_default();
    let completion = match queue.0.pop() {
        Some(row) => {
            crate::info!("Replayed LLM call for URL: {url}");
            Some(&row["meta"]["completion"])
                .filter(|completion| py::truthy(completion))
                .cloned()
                .unwrap_or_else(|| json!({}))
        }
        None => {
            crate::warning!("No recorded LLM response in queue for: {url}");
            let content = "(error: no recorded LLM response found)";
            json!({"choices": [{"message": {"role": "assistant", "content": content}}]})
        }
    };
    http::Response::local(200, &completion)
}

/// Store a call and its reply in this turn's session, and hand the reply on.
async fn recorded(
    app: &Arc<App>,
    body: &Value,
    reply: http::Response,
) -> Result<http::Response, http::Error> {
    let (status, url, headers) = (reply.status, reply.url.clone(), reply.headers.clone());
    let bytes = reply.bytes().await?;
    let completion = serde_json::from_slice::<Value>(&bytes);
    let mut copy = http::Response::from_parts(status, headers, bytes);
    copy.url = url;
    let Ok(completion) = completion else {
        crate::warning!("Failed to record LLM call in session: the reply is not JSON");
        return Ok(copy);
    };
    let prompt = Some(&body["messages"]).filter(|messages| py::truthy(messages));
    let session = registries::conv_key();
    let row = json!({
        "id": format!("session:llm:{}", py::head(&py::uuid_hex(), 24)),
        "kind": "llm_io",
        "owui_chat_id": session,
        "meta": {"prompt": prompt.unwrap_or(&json!([])), "completion": completion},
    });
    let options = Create {
        now_fields: &["ts"],
        passport_sign: false,
        ..Create::default()
    };
    dbwrite::db_write(app, "session", &row, options);
    crate::info!("Recorded LLM call in session: {session}");
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dispatch::Without, routing::chat::ReplayQueue};
    use axum::{
        extract::Path,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::post as route,
        Router,
    };
    use std::time::{Duration, Instant};

    const KIND: &str = "application/json; charset=utf-8";
    /// Replies of a server in trouble, as (content type, body).
    const BUSY: [(&str, &str); 4] = [
        ("application/json", ""),
        ("application/json", "<html>"),
        ("text/html", "<p>busy</p>"),
        ("text/plain", "{\"b\": 1, \"a\": 2}"),
    ];

    /// `/v1` answers with the content types it was sent and what the caller may not do; `/N` with `BUSY[N]`.
    async fn server() -> String {
        let told = |Path(at): Path<String>, headers: HeaderMap| async move {
            if let Ok(at) = at.parse::<usize>() {
                let (kind, text) = BUSY[at];
                return (StatusCode::BAD_GATEWAY, [("content-type", kind)], text).into_response();
            }
            let sent = headers.get_all("content-type").iter();
            let sent: Vec<_> = sent.map(|kind| kind.to_str().unwrap().to_owned()).collect();
            let mut told = json!({"types": sent});
            if let Some(without) = headers.get("mios-without") {
                told["without"] = without.to_str().unwrap().into();
            }
            axum::Json(told).into_response()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/{at}/chat/completions", route(told));
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    #[tokio::test]
    async fn each_call_gets_its_reply() {
        let live = server().await;
        let ask =
            |at: &str, body: Value| http::post(format!("{live}/{at}/chat/completions"), &body);
        // Nothing listens there.
        let dead = |at: &str, body: Value| http::post(format!("http://127.0.0.1:1/v1/{at}"), &body);
        let own = || ask("v1", json!({})).header("content-type", KIND);
        let own = || own().header("X-Other", "1");
        let fine = |body: Value| Some((200, body.to_string()));

        let replay: fn() = || {
            let rows = [json!({"completion": {"choices": [1]}}), Value::Null];
            let rows = rows.map(|meta| json!({ "meta": meta })).to_vec();
            ctx::set(ReplayActive(true));
            ctx::set(ReplayLlmQueue(ReplayQueue::new(rows)));
        };
        let none_left = json!({"choices": [{"message": {
            "role": "assistant", "content": "(error: no recorded LLM response found)"}}]});
        let replayed = vec![
            dead("chat/completions", json!({})),
            dead("chat/completions", json!({})),
            dead("chat/completions", json!({"stream": false})),
            ask("v1", json!({"stream": true})),
            dead("embeddings", json!({})),
        ];
        let from_queue = vec![
            fine(json!({"choices": [1]})),
            fine(json!({})),
            fine(none_left),
            fine(json!({"types": ["application/json"]})),
            None,
        ];
        let busy = ["0", "1", "2", "3"].map(|at| ask(at, json!({}))).to_vec();
        let unchanged = BUSY.map(|(_, text)| Some((502, text.to_owned()))).to_vec();
        let plain = || vec![fine(json!({ "types": [KIND] }))];
        let limited = fine(json!({"types": [KIND], "without": "desktop"}));
        // Each row: what is set for the turn, its calls, and their status and body; None when a call fails.
        for (label, set, calls, want) in [
            ("replay", replay, replayed, from_queue),
            (
                "record",
                || _ = ctx::set(RecordActive(true)),
                busy,
                unchanged,
            ),
            ("own content type", || {}, vec![own()], plain()),
            (
                "no limits",
                || _ = ctx::set(Without("".into())),
                vec![own()],
                plain(),
            ),
            (
                "limits",
                || _ = ctx::set(Without("desktop".into())),
                vec![own()],
                vec![limited],
            ),
        ] {
            let got = ctx::scope(async {
                set();
                let app = App::for_test("", &[]);
                let mut got = Vec::new();
                for request in calls {
                    got.push(match post(&app, request).await {
                        Ok(reply) => Some((reply.status, reply.text().await.unwrap())),
                        Err(_) => None,
                    });
                }
                got
            });
            assert_eq!(got.await, want, "{label}");
        }
    }

    #[tokio::test]
    async fn only_batching_holds_calls_and_only_in_an_open_window() {
        let live = server().await;
        let port = live.rsplit(':').next().unwrap();
        // Each row: the switch, the interval, the window's size and the lanes that batch themselves; the models called
        // together; whether they wait the interval out. No call may take the 30 seconds.
        for (label, [word, interval_s, size, native], models, waits) in [
            ("off by default", ["unset", "30", "8", ""], "a", false),
            ("empty", ["", "30", "8", ""], "a", false),
            ("off", ["off", "30", "8", ""], "a", false),
            ("No", ["No", "30", "8", ""], "a", false),
            ("full", ["true", "30", "2", ""], "a a", false),
            ("other models", ["true", "0.1", "2", ""], "a b", true),
            ("not full", ["true", "0.12", "8", "8500"], "m m m", true),
            ("native lane", ["true", "30", "8", port], "m", false),
            ("no address", ["true", "30", "8", ""], "m", false),
        ] {
            let env = [
                ("MIOS_BATCH_INTERVAL_S", interval_s),
                ("MIOS_BATCH_MAX_SIZE", size),
                ("MIOS_BATCH_NATIVE_HINTS", native),
                ("MIOS_BATCH_ENABLE", word),
            ];
            let app = &App::for_test("", &env[..if word == "unset" { 3 } else { 4 }]);
            let on = app.part::<HttpClient>().coalescer.is_some();
            assert_eq!(on, word == "true", "{label}");
            let lost = label == "no address";
            let to = if lost { "http://[" } else { &live };
            let start = Instant::now();
            let calls = models.split(' ').map(|model| async move {
                let url = format!("{to}/v1/chat/completions");
                let reply = post(app, http::post(url, &json!({ "model": model }))).await;
                assert_eq!(
                    reply.map(|reply| reply.status).ok(),
                    (!lost).then_some(200),
                    "{label}"
                );
                start.elapsed()
            });
            for took in futures_util::future::join_all(calls).await {
                assert!(took < Duration::from_secs(10), "{label}: {took:?}");
                assert!(
                    !waits || took >= Duration::from_millis(100),
                    "{label}: {took:?}"
                );
            }
        }
    }
}
