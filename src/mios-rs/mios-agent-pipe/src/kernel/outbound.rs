// AI-hint: One JSON POST to a model with the caller's own time limit.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/outbound.py, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs, src/mios-rs/mios-agent-pipe/src/routing/planner.rs
use crate::{app::App, http, kernel::httpclient};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

pub fn post_json<'a>(
    app: &'a Arc<App>,
    url: &'a str,
    json: &'a Value,
    headers: Vec<(String, String)>,
    timeout_s: f64,
) -> BoxFuture<'a, Result<http::Response, http::Error>> {
    Box::pin(async move {
        let request = http::post(url, json).headers(headers).timeout(timeout_s);
        httpclient::post(app, request).await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn one_post_goes_out_under_the_callers_time_limit() {
        let app = App::for_test("", &[]);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let answer = |headers: axum::http::HeaderMap, body: String| async move {
            count.fetch_add(1, Ordering::SeqCst);
            let own = headers
                .get("x-own")
                .map(|own| own.to_str().unwrap().to_owned());
            axum::Json(json!({"ok": 1, "body": body, "own": own}))
        };
        let bind = || tokio::net::TcpListener::bind("127.0.0.1:0");
        // The second takes connections and never answers.
        let (live, silent) = (bind().await.unwrap(), bind().await.unwrap());
        let urls = [&live, &silent].map(|at| format!("http://{}/v1", at.local_addr().unwrap()));
        let router = axum::Router::new().route("/v1", axum::routing::post(answer));
        tokio::spawn(async move { axum::serve(live, router).await });
        let own = vec![("X-Own".to_owned(), "yes".to_owned())];
        for (label, url, headers, limit, want) in [
            ("answered", &urls[0], vec![], 7.0, Some(Value::Null)),
            ("with headers", &urls[0], own, 7.0, Some("yes".into())),
            ("silent", &urls[1], vec![], 0.1, None),
        ] {
            let before = asked.load(Ordering::SeqCst);
            let start = std::time::Instant::now();
            let reply = post_json(&app, url, &json!({"a": 1}), headers, limit).await;
            match want {
                Some(own) => {
                    let reply = reply.unwrap().json().await.unwrap();
                    assert_eq!(
                        reply,
                        json!({"ok": 1, "body": "{\"a\":1}", "own": own}),
                        "{label}"
                    );
                    assert_eq!(asked.load(Ordering::SeqCst), before + 1, "{label}");
                }
                None => {
                    assert!(matches!(reply, Err(http::Error::ReadTimeout(_))), "{label}");
                    // Without the caller's limit it is 5 seconds.
                    assert!(start.elapsed().as_secs() < 4, "{label}");
                }
            }
        }
    }
}
