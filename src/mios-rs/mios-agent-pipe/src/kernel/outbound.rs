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

    #[tokio::test]
    async fn the_callers_time_limit_applies() {
        let app = App::for_test("", &[]);
        // Takes connections and never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat/completions", silent.local_addr().unwrap());
        let reply = post_json(&app, &url, &json!({}), Vec::new(), 0.1).await;
        assert!(matches!(reply, Err(http::Error::ReadTimeout(_))));
    }
}
