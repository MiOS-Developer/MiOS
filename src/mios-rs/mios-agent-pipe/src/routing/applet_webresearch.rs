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

fn sse(event: &str, data: &str) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        data.replace('\n', "\ndata: ")
    )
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
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn results_arrive_as_escaped_items() {
        let answer = json!({"results": [
            {"title": "<b>", "url": "https://x/?a=1&b='2'", "snippet": "l1\nl2"},
            {"link": "u"}, 7, {},
        ]});
        assert_eq!(frames(Ok(answer)), [
            "event: result\ndata: <li class=\"mios-wr-item\"><a href=\"https://x/?a=1&amp;b=&#x27;2&#x27;\" target=\"_blank\" rel=\"noopener noreferrer\">&lt;b&gt;</a><p class=\"mios-wr-snip\">l1\ndata: l2</p></li>\n\n",
            "event: result\ndata: <li class=\"mios-wr-item\"><a href=\"u\" target=\"_blank\" rel=\"noopener noreferrer\">u</a></li>\n\n",
            "event: result\ndata: <li class=\"mios-wr-item\"><a href=\"#\" target=\"_blank\" rel=\"noopener noreferrer\">(result)</a></li>\n\n",
            "event: status\ndata: <p class=\"mios-wr-status\">done &mdash; 3 result(s).</p>\n\n",
            "event: done\ndata: \n\n",
        ]);
        let many: Value = (0..7).map(|n| json!({"title": n.to_string()})).collect();
        let shown = frames(Ok(many));
        assert_eq!(shown.len(), 7);
        assert!(shown[5].contains("done &mdash; 5 result(s)."));
    }

    #[test]
    fn a_failed_or_empty_search_says_so() {
        assert_eq!(
            frames(Err("bo<om".into())),
            [
                "event: error\ndata: <p class=\"mios-wr-err\">search failed: bo&lt;om</p>\n\n",
                "event: done\ndata: \n\n",
            ]
        );
        assert_eq!(
            frames(Ok(json!({"data": []}))),
            [
                "event: status\ndata: <p class=\"mios-wr-status\">no results.</p>\n\n",
                "event: status\ndata: <p class=\"mios-wr-status\">done &mdash; 0 result(s).</p>\n\n",
                "event: done\ndata: \n\n",
            ]
        );
    }

    #[test]
    fn every_shape_of_answer_is_read() {
        for (answer, n) in [
            (json!([{"a": 1}, {"b": 2}, 3]), 2),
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
        let app = router().with_state(App::for_test("", &[]));
        let ask = |path: &'static str| {
            let app = app.clone();
            async move {
                let request = Request::get(path).body(Body::empty()).unwrap();
                let answer = app.oneshot(request).await.unwrap();
                assert_eq!(answer.status(), 200);
                let kind = answer.headers()[CONTENT_TYPE].to_str().unwrap().to_owned();
                let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
                (kind, String::from_utf8(body.unwrap().to_vec()).unwrap())
            }
        };
        let (kind, page) = ask("/portal/app/webresearch").await;
        assert_eq!(kind, "text/html; charset=utf-8");
        assert!(page.contains(r##"hx-target="#mios-wr-out""##));
        let (_, page) = ask("/portal/app/webresearch/render?q=no&q=a+%22b%22").await;
        assert!(
            page.contains(r#"stream?q=a &quot;b&quot;" sse-swap="result""#),
            "{page}"
        );
        let (kind, frames) = ask("/portal/app/webresearch/stream?q=+%1F%1C").await;
        assert_eq!(kind, "text/event-stream; charset=utf-8");
        assert_eq!(
            frames,
            "event: error\ndata: <p class=\"mios-wr-err\">empty query</p>\n\nevent: done\ndata: \n\n"
        );
    }
}
