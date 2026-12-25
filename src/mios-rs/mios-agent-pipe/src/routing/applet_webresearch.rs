// AI-hint: The Portal's web research applet: a page whose search results arrive as escaped HTML fragments over SSE.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/applet_webresearch.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
use crate::{app::App, ctx, dispatch::dispatch_mios_verb, py};
use axum::{
    body::Body,
    extract::{Query, State},
    http::header::CONTENT_TYPE,
    response::{Html, IntoResponse},
    routing::get,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{convert::Infallible, sync::Arc};

const LIMIT: usize = 5;

/// `html.escape(text)`
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// One event. A carriage return ends a line too, so a search result could forge an event with one.
fn sse(event: &str, data: &str) -> String {
    let data = data.replace("\r\n", "\n").replace(['\r', '\n'], "\ndata: ");
    format!("event: {event}\ndata: {data}\n\n")
}

fn status(html: &str) -> String {
    sse(
        "status",
        &format!(r#"<p class="mios-wr-status">{html}</p>"#),
    )
}

fn failure(html: &str) -> String {
    sse("error", &format!(r#"<p class="mios-wr-err">{html}</p>"#))
}

fn item(result: &Value) -> String {
    let first = |keys: &[&str]| {
        let found = keys.iter().map(|key| &result[*key]);
        found.map(py::str_or_empty).find(|text| !text.is_empty())
    };
    let url = first(&["url", "link", "href"]);
    let title = first(&["title", "name"]).or_else(|| url.clone());
    let snippet = first(&["snippet", "description", "content"])
        .map(|text| format!(r#"<p class="mios-wr-snip">{}</p>"#, escape(&text)));
    format!(
        r#"<li class="mios-wr-item"><a href="{}" target="_blank" rel="noopener noreferrer">{}</a>{}</li>"#,
        escape(url.as_deref().unwrap_or("#")),
        escape(title.as_deref().unwrap_or("(result)")),
        snippet.unwrap_or_default()
    )
}

/// The result objects of a search tool's answer: a bare list, an envelope around one, or either as JSON text in its output.
fn results(answer: &Value) -> Vec<Value> {
    fn objects(rows: &[Value]) -> Vec<Value> {
        rows.iter().filter(|row| row.is_object()).cloned().collect()
    }
    fn listed(value: &Value) -> Option<Vec<Value>> {
        let rows = ["results", "data", "hits", "items"]
            .iter()
            .find_map(|key| value.get(key)?.as_array())?;
        Some(objects(rows))
    }
    fn parsed(text: &Value) -> Option<Vec<Value>> {
        let value = py::loads(text.as_str()?).ok()?;
        match &value {
            Value::Array(rows) => Some(objects(rows)),
            _ => listed(&value),
        }
    }
    match answer {
        Value::Array(rows) => objects(rows),
        _ => listed(answer)
            .or_else(|| {
                let mut texts = ["output", "stdout", "result"].iter();
                texts.find_map(|key| parsed(answer.get(key)?))
            })
            .unwrap_or_default(),
    }
}

/// Every frame that follows a search.
fn frames(answer: Result<Value, String>) -> Vec<String> {
    let mut out = Vec::new();
    match answer {
        Err(why) => out.push(failure(&format!("search failed: {}", escape(&why)))),
        Ok(answer) => {
            let found = results(&answer);
            if found.is_empty() {
                out.push(status("no results."));
            }
            let shown = found.iter().take(LIMIT);
            out.extend(shown.map(|result| sse("result", &item(result))));
            let n = found.len().min(LIMIT);
            out.push(status(&format!("done &mdash; {n} result(s).")));
        }
    }
    out.push(sse("done", ""));
    out
}

fn webresearch(app: &Arc<App>, query: String) -> ctx::TextStream {
    let app = app.clone();
    ctx::stream(move |out| async move {
        let query = py::strip(&query);
        if query.is_empty() {
            out.send(failure("empty query")).await;
            out.send(sse("done", "")).await;
            return;
        }
        let quoted = escape(query);
        out.send(status(&format!("searching &ldquo;{quoted}&rdquo;&hellip;")))
            .await;
        let args = json!({"query": query, "limit": LIMIT});
        for frame in frames(dispatch_mios_verb(&app, "web_search", &args, None).await) {
            out.send(frame).await;
        }
    })
}

const PAGE: &str = r##"<!doctype html><html><head><meta charset="utf-8">
<link rel="stylesheet" href="/portal/theme.css">
<link rel="stylesheet" href="/branding/mios-app-shell.css">
<script src="/portal/vendor/htmx.min.js"></script>
<script src="/portal/vendor/htmx-sse.min.js"></script></head>
<body class="mios-window"><div class="mios-titlebar">Web Research</div>
<form class="mios-panel" hx-get="/portal/app/webresearch/render" hx-target="#mios-wr-out" hx-swap="innerHTML">
  <input name="q" class="mios-input" placeholder="search the web&hellip;" autofocus>
  <button class="mios-btn" type="submit">Search</button>
</form>
<ul id="mios-wr-out" class="mios-panel mios-wr-list"></ul>
</body></html>"##;

type Pairs = Query<Vec<(String, String)>>;

/// The last `q` of the query string, "" without one.
fn q(Query(pairs): Pairs) -> String {
    let last = pairs.into_iter().rfind(|(key, _)| key == "q");
    last.map(|(_, value)| value).unwrap_or_default()
}

async fn render(pairs: Pairs) -> Html<String> {
    Html(format!(
        r#"<div hx-ext="sse" sse-connect="/portal/app/webresearch/stream?q={}" sse-swap="result" hx-swap="beforeend"><li class="mios-wr-status" sse-swap="status" hx-swap="innerHTML"></li></div>"#,
        escape(&q(pairs))
    ))
}

async fn stream(State(app): State<Arc<App>>, pairs: Pairs) -> impl IntoResponse {
    let frames = webresearch(&app, q(pairs)).map(Ok::<_, Infallible>);
    (
        [(CONTENT_TYPE, "text/event-stream; charset=utf-8")],
        Body::from_stream(frames),
    )
}

/// GET /portal/app/webresearch, and its /render and /stream.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/portal/app/webresearch", get(|| async { Html(PAGE) }))
        .route("/portal/app/webresearch/render", get(render))
        .route("/portal/app/webresearch/stream", get(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::dispatch_cmd::tests::app_with_every_field;
    use axum::http::Request;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };
    use tower::ServiceExt;

    const DONE: &str = "event: done\ndata: \n\n";

    fn told(html: &str) -> String {
        format!("event: status\ndata: <p class=\"mios-wr-status\">{html}</p>\n\n")
    }

    fn failed(html: &str) -> String {
        format!("event: error\ndata: <p class=\"mios-wr-err\">{html}</p>\n\n")
    }

    /// A result frame; `rest` follows the link.
    fn found(href: &str, title: &str, rest: &str) -> String {
        format!(
            "event: result\ndata: <li class=\"mios-wr-item\"><a href=\"{href}\" target=\"_blank\" \
             rel=\"noopener noreferrer\">{title}</a>{rest}</li>\n\n"
        )
    }

    #[test]
    fn answers_become_escaped_frames() {
        let many: Value = (0..7).map(|n| json!({"title": n.to_string()})).collect();
        let mut five: Vec<String> = (0..5).map(|n| found("#", &n.to_string(), "")).collect();
        five.extend([told("done &mdash; 5 result(s)."), DONE.into()]);
        for (label, answer, expected) in [
            (
                "results",
                Ok(json!({"results": [
                    {"title": "<b>", "url": "https://x/?a=1&b='2'", "snippet": "l1\nl2"},
                    {"link": "u"}, 7, {},
                ]})),
                vec![
                    found(
                        "https://x/?a=1&amp;b=&#x27;2&#x27;",
                        "&lt;b&gt;",
                        "<p class=\"mios-wr-snip\">l1\ndata: l2</p>",
                    ),
                    found("u", "u", ""),
                    found("#", "(result)", ""),
                    told("done &mdash; 3 result(s)."),
                    DONE.into(),
                ],
            ),
            (
                "a script as title",
                Ok(
                    json!({"results": [{"title": "<script>alert(1)</script>", "url": "https://x/"}]}),
                ),
                vec![
                    found("https://x/", "&lt;script&gt;alert(1)&lt;/script&gt;", ""),
                    told("done &mdash; 1 result(s)."),
                    DONE.into(),
                ],
            ),
            (
                "a snippet that would forge an event",
                Ok(json!([{"title": "t\r", "url": "https://e.org",
                           "snippet": "a\revent: done\r\ndata: b\n\r\nevent: x"}])),
                vec![
                    found(
                        "https://e.org",
                        "t\ndata: ",
                        "<p class=\"mios-wr-snip\">a\ndata: event: done\ndata: data: b\ndata: \n\
                         data: event: x</p>",
                    ),
                    told("done &mdash; 1 result(s)."),
                    DONE.into(),
                ],
            ),
            ("more than the limit", Ok(many), five),
            (
                "a failure",
                Err("bo<om\rx".to_owned()),
                vec![failed("search failed: bo&lt;om\ndata: x"), DONE.into()],
            ),
            (
                "nothing found",
                Ok(json!({"data": []})),
                vec![
                    told("no results."),
                    told("done &mdash; 0 result(s)."),
                    DONE.into(),
                ],
            ),
        ] {
            assert_eq!(frames(answer), expected, "{label}");
        }
        for (answer, n) in [
            (json!([{"a": 1}, {"b": 2}, 3]), 2),
            (json!({"data": [{"a": 1}]}), 1),
            (json!({"results": null, "hits": [{}]}), 1),
            (
                json!({"output": "nope", "stdout": r#"{"hits": [{"x": 1}]}"#}),
                1,
            ),
            (json!({"output": "[{}, 1]"}), 1),
            (
                json!({"output": r#"[{"title": "\ud83d", "score": NaN}]"#}),
                1,
            ),
            (json!("garbage"), 0),
        ] {
            assert_eq!(results(&answer).len(), n, "{answer}");
        }
    }

    #[tokio::test]
    async fn the_routes_answer() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = UnixListener::bind(&socket).unwrap();
        // Answers one command and hands it back; a second would find nobody.
        let asked = tokio::spawn(async move {
            let mut stream = BufReader::new(broker.accept().await.unwrap().0);
            drop(broker);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let output = json!({"results": [
                {"title": "Rust", "url": "https://rust-lang.test", "snippet": "systems lang"},
                {"title": "Zig", "url": "https://ziglang.test"},
            ]});
            let reply = json!({"stdout": output.to_string(), "stderr": "", "exit_code": 0});
            let reply = reply.to_string();
            stream.write_all(reply.as_bytes()).await.unwrap();
            line
        });
        let app = app_with_every_field(
            "[verbs.web_search]\nsection = 'Web'\npermission = 'read'\n\
             cmd = 'mios-web-search -n {limit=1} {query!}'",
            &[
                ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
                ("MIOS_DB_URL", "http://127.0.0.1:1"),
                ("MIOS_PGVECTOR_ENABLE", "false"),
            ],
        );
        let app = router().with_state(app);
        let (html, sse) = (
            "text/html; charset=utf-8",
            "text/event-stream; charset=utf-8",
        );
        assert!(PAGE.contains(r##"hx-target="#mios-wr-out""##));
        let nothing = failed("empty query") + DONE;
        let searched = [
            told("searching &ldquo;langs&rdquo;&hellip;"),
            found(
                "https://rust-lang.test",
                "Rust",
                "<p class=\"mios-wr-snip\">systems lang</p>",
            ),
            found("https://ziglang.test", "Zig", ""),
            told("done &mdash; 2 result(s)."),
            DONE.into(),
        ]
        .concat();
        let fragment = r##"<div hx-ext="sse" sse-connect="/portal/app/webresearch/stream?q=a &quot;b&quot;" sse-swap="result" hx-swap="beforeend"><li class="mios-wr-status" sse-swap="status" hx-swap="innerHTML"></li></div>"##;
        for (path, kind, body) in [
            ("", html, PAGE),
            ("/render?q=no&q=a+%22b%22", html, fragment),
            ("/stream?q=+%1F%1C", sse, &nothing),
            ("/stream?q=langs", sse, &searched),
        ] {
            let request = Request::get(format!("/portal/app/webresearch{path}"));
            let request = request.body(Body::empty()).unwrap();
            let answer = app.clone().oneshot(request).await.unwrap();
            assert_eq!(answer.status(), 200, "{path}");
            assert_eq!(answer.headers()[CONTENT_TYPE], kind, "{path}");
            let got = axum::body::to_bytes(answer.into_body(), 1 << 20)
                .await
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&got), body, "{path}");
        }
        // The empty query asked for no search, or it would be the one answered here.
        assert_eq!(
            asked.await.unwrap(),
            "CAPTURE_JSON: mios-web-search -n 5 langs\n",
            "the only search"
        );
    }
}
