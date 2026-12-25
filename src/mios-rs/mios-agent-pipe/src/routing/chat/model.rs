// AI-hint: One short question to a small model: picks the lane, posts it, and hands back the message.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/lanes_resolver.rs
use crate::{
    app::App,
    http,
    kernel::{config::Config, httpclient},
    py,
    routing::lanes_resolver::{inference_headers, pick_inference_backend},
};
use serde_json::Value;
use std::sync::Arc;

/// (endpoint, model)
pub type Lane = (String, String);

pub async fn refine_lane(app: &Arc<App>) -> Result<Lane, String> {
    let config = app.part::<Config>();
    pick_inference_backend(
        app,
        &config.refine_endpoint,
        &config.refine_model,
        &["MIOS_REFINE_ENDPOINT"],
        &["MIOS_REFINE_MODEL"],
        false,
    )
    .await
}

/// The lane of the small router model.
pub async fn judge_lane(app: &Arc<App>) -> Result<Lane, String> {
    let config = app.part::<Config>();
    pick_inference_backend(
        app,
        &config.planner_endpoint,
        &config.router_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"],
        false,
    )
    .await
}

/// The first choice's message, None when the lane answers with another status than 200. `payload` needs no `model`.
pub async fn ask(
    app: &Arc<App>,
    (endpoint, model): Lane,
    mut payload: Value,
    timeout_s: f64,
) -> Result<Option<Value>, String> {
    payload["model"] = model.into();
    let request = http::post(format!("{endpoint}/chat/completions"), &payload)
        .headers(inference_headers(app, &endpoint))
        .timeout(timeout_s);
    let reply = httpclient::post(app, request)
        .await
        .map_err(|e| e.to_string())?;
    if reply.status != 200 {
        return Ok(None);
    }
    let body = reply.json().await.map_err(|e| e.to_string())?;
    Ok(Some(body["choices"][0]["message"].clone()))
}

/// The text of a message, or its reasoning when it has none.
pub fn said(message: &Value) -> String {
    let key = if py::truthy(&message["content"]) {
        "content"
    } else {
        "reasoning_content"
    };
    py::str_or_empty(&message[key]).trim().to_owned()
}
