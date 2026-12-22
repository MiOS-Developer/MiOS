// AI-hint: Sends every model request: recording, replay and the optional batching window are applied here.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/httpclient.py, src/mios-rs/mios-agent-pipe/src/http.rs, src/mios-rs/mios-agent-pipe/src/scheduler/batch.rs
use crate::{
    app::{App, Part},
    ctx,
    dbwrite::{self, Create},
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
    mut request: http::Request,
) -> BoxFuture<'a, Result<http::Response, http::Error>> {
    Box::pin(async move {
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
    // Checked first, because a reply that is read and turns out not to be JSON cannot be handed on.
    let is_json = reply
        .header("content-type")
        .is_some_and(|kind| kind.contains("json"));
    if !is_json || reply.header("content-length") == Some("0") {
        crate::warning!("Failed to record LLM call in session: the reply is not JSON");
        return Ok(reply);
    }
    let (status, url) = (reply.status, reply.url.clone());
    let mut headers = reply.headers.clone();
    let completion = reply.json().await?;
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
    // The text is written again below, so its length may differ.
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-length"));
    let mut copy = http::Response::local(status, &completion);
    (copy.headers, copy.url) = (headers, url);
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::App, routing::chat::ReplayQueue};
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::post as route,
        Router,
    };
    use std::time::{Duration, Instant};

    /// Answers with the content types it was sent.
    async fn server() -> String {
        let types = |headers: HeaderMap| async move {
            let sent = headers.get_all("content-type").iter();
            let sent: Vec<_> = sent.map(|kind| kind.to_str().unwrap().to_owned()).collect();
            axum::Json(json!({"types": sent}))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let app = Router::new().route("/v1/chat/completions", route(types));
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    async fn ask(app: &Arc<App>, url: &str, body: Value) -> Value {
        let reply = post(app, http::post(url, &body)).await.unwrap();
        assert_eq!(reply.status, 200);
        reply.json().await.unwrap()
    }

    #[tokio::test]
    async fn a_replayed_turn_takes_whole_replies_from_its_queue() {
        let live = server().await;
        ctx::scope(async {
            let app = App::for_test("", &[]);
            ctx::set(ReplayActive(true));
            ctx::set(ReplayLlmQueue(ReplayQueue::new(vec![
                json!({"meta": {"completion": {"choices": [1]}}}),
                json!({"meta": null}),
            ])));
            // Nothing listens there.
            let dead = "http://127.0.0.1:1/v1/chat/completions";
            assert_eq!(ask(&app, dead, json!({})).await, json!({"choices": [1]}));
            assert_eq!(ask(&app, dead, json!({})).await, json!({}));
            let empty = ask(&app, dead, json!({"stream": false})).await;
            let said = &empty["choices"][0]["message"]["content"];
            assert_eq!(said, "(error: no recorded LLM response found)");
            let streamed = ask(&app, &live, json!({"stream": true})).await;
            assert_eq!(streamed, json!({"types": ["application/json"]}));
            assert!(post(
                &app,
                http::post("http://127.0.0.1:1/v1/embeddings", &json!({}))
            )
            .await
            .is_err());
        })
        .await;
    }

    #[tokio::test]
    async fn the_callers_content_type_wins() {
        let (app, url) = (App::for_test("", &[]), server().await);
        let request = http::post(url, &json!({}))
            .header("content-type", "application/json; charset=utf-8")
            .header("X-Other", "1");
        let reply = post(&app, request).await.unwrap().json().await.unwrap();
        assert_eq!(reply, json!({"types": ["application/json; charset=utf-8"]}));
    }

    #[tokio::test]
    async fn calls_are_held_together_when_batching_is_on() {
        let url = server().await;
        let took = |interval_s: f64, models: [&'static str; 2]| {
            let app = App::for_test("", &[]);
            app.preset(HttpClient {
                coalescer: Some(Coalescer::new(interval_s, 2, &[])),
            });
            let url = &url;
            async move {
                let start = Instant::now();
                let calls = models.map(|model| ask(&app, url, json!({"model": model})));
                futures_util::future::join_all(calls).await;
                start.elapsed()
            }
        };
        assert!(took(30.0, ["a", "a"]).await < Duration::from_secs(10));
        assert!(took(0.1, ["a", "b"]).await >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn a_reply_that_cannot_be_recorded_is_still_handed_on() {
        let kinds = [("application/json", ""), ("text/html", "<p>busy</p>")];
        for (kind, text) in kinds {
            let busy =
                move || async move { (StatusCode::BAD_GATEWAY, [("content-type", kind)], text) };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/chat/completions", listener.local_addr().unwrap());
            let app = Router::new().route("/chat/completions", route(busy));
            tokio::spawn(async move { axum::serve(listener, app).await });
            ctx::scope(async {
                ctx::set(RecordActive(true));
                let app = App::for_test("", &[]);
                let reply = post(&app, http::post(url, &json!({}))).await.unwrap();
                assert_eq!(reply.status, 502);
                assert_eq!(reply.text().await.unwrap(), text);
            })
            .await;
        }
    }

    #[test]
    fn batching_is_off_by_default() {
        for word in ["", "off", "No"] {
            let app = App::for_test("", &[("MIOS_BATCH_ENABLE", word)]);
            assert!(app.part::<HttpClient>().coalescer.is_none());
        }
    }
}
