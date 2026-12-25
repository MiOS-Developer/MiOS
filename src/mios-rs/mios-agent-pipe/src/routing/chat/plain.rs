// AI-hint: Relays a request without tools to the model as it is: no plan, no tools, only the turn's budget.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs, src/mios-rs/mios-agent-pipe/src/routing/mesh_answer.rs
use super::{
    budget::{self, Admitted},
    error_response, event_response, unattended_source,
};
use crate::{
    app::App,
    context::scratchpad::scratchpad_key,
    http,
    kernel::{
        config::{is_agent_alias, Config},
        httpclient,
    },
    py,
    routing::{
        lanes_resolver::{inference_headers, pick_inference_backend},
        mesh_answer::for_lane,
    },
};
use axum::{body::Body, http::StatusCode, response::Response, Json};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;

/// Fields that only the agent pipeline reads.
const PIPELINE_FIELDS: [&str; 6] = [
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "mios_flags",
    "_allow_write",
    "num_ctx",
];

/// Whether the request leaves the model to MiOS: it names none, or the MiOS agent itself.
pub fn leaves_model(app: &Arc<App>, model: &Value) -> bool {
    !py::truthy(model)
        || model
            .as_str()
            .is_some_and(|model| is_agent_alias(app, model))
}

async fn send(
    app: &Arc<App>,
    backend: &str,
    payload: &Value,
) -> Result<http::Response, http::Error> {
    let url = format!("{}/chat/completions", backend.trim_end_matches('/'));
    let request = http::post(url, payload)
        .headers(inference_headers(app, backend))
        .timeout(httpclient::DEFAULT_TIMEOUT);
    httpclient::post(app, request).await
}

/// A status and the whole body.
async fn exchange(
    app: &Arc<App>,
    backend: &str,
    payload: &Value,
) -> Result<(u16, Vec<u8>), http::Error> {
    let reply = send(app, backend, payload).await?;
    Ok((reply.status, reply.bytes().await?))
}

pub fn json_reply(status: u16, body: Value) -> Response {
    let mut response = axum::response::IntoResponse::into_response(Json(body));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    response
}

/// The model's bytes as they come; `held` keeps the turn counted until the stream ends or is dropped.
fn relay(upstream: http::Response, held: Admitted) -> Response {
    let state = Some((upstream.chunks(), held));
    event_response(Body::from_stream(futures_util::stream::unfold(
        state,
        |state| async move {
            let (mut chunks, held) = state?;
            match chunks.next().await? {
                Ok(piece) => Some((
                    Ok::<_, std::convert::Infallible>(piece),
                    Some((chunks, held)),
                )),
                Err(why) => {
                    crate::error!("plain inference stream failed: {why}");
                    let error = json!({"error": {
                        "message": "The inference backend stream failed",
                        "type": "server_error", "code": "inference_unavailable"}});
                    let last = format!("data: {}\n\ndata: [DONE]\n\n", py::dumps(&error));
                    Some((Ok(last.into_bytes()), None))
                }
            }
        },
    )))
}

pub async fn complete(app: &Arc<App>, body: &Value) -> Response {
    let turn = super::new_chat_id();
    let source = unattended_source(body);
    let conversation = scratchpad_key(body, &turn);
    let held = match budget::admit(app, &conversation, source.as_deref(), &turn) {
        Ok(held) => held,
        Err(why) => return error_response(429, &why, "rate_limit_error", "budget_exhausted"),
    };
    let sent = match forward(app, body, held).await {
        Ok(response) => return response,
        Err(why) => why,
    };
    crate::error!("plain inference relay failed: {sent}");
    error_response(
        502,
        "The configured inference backend is unavailable",
        "server_error",
        "inference_unavailable",
    )
}

async fn forward(app: &Arc<App>, body: &Value, held: Admitted) -> Result<Response, String> {
    let text = |why: http::Error| why.to_string();
    let config = app.part::<Config>();
    let mut payload = body.clone();
    if let Some(fields) = payload.as_object_mut() {
        for name in PIPELINE_FIELDS {
            fields.shift_remove(name);
        }
    }
    payload["tool_choice"] = "none".into();
    // The front door advertises the agent's own name; the lane serves the configured model. Other names stay exact.
    let ours = leaves_model(app, &body["model"]);
    let (backend, picked) = pick_inference_backend(
        app,
        &config.backend,
        &config.backend_model,
        &["MIOS_AGENT_PIPE_BACKEND"],
        &["MIOS_AGENT_PIPE_BACKEND_MODEL"],
        !ours,
    )
    .await?;
    if ours {
        payload["model"] = picked.into();
    }
    let streaming = py::truthy(&payload["stream"]);
    payload["stream"] = streaming.into();
    if backend.is_empty() {
        return Err("no inference backend is configured".into());
    }
    let mut payload = for_lane(app, payload, &backend);
    if streaming {
        let upstream = send(app, &backend, &payload).await.map_err(text)?;
        if upstream.status < 400 {
            return Ok(relay(upstream, held));
        }
        let status = upstream.status;
        return Ok(json_reply(status, upstream.json().await.map_err(text)?));
    }
    let elsewhere = backend.trim_end_matches('/') != config.backend.trim_end_matches('/');
    let mut reply = exchange(app, &backend, &payload).await;
    if elsewhere && !matches!(&reply, Ok((status, _)) if *status < 500) {
        // Nothing has run or been shown yet, so one try on the configured lane is safe.
        if ours {
            payload["model"] = config.backend_model.as_str().into();
        }
        reply = exchange(app, &config.backend, &payload).await;
    }
    let (status, bytes) = reply.map_err(text)?;
    let mut data: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(fields) = data.as_object_mut() {
        fields.shift_remove("timings");
    }
    Ok(json_reply(status, data))
}
