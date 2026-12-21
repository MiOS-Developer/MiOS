// AI-hint: Sends every model request: recording, replay and the optional batching window are applied here.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/httpclient.py, src/mios-rs/mios-agent-pipe/src/http.rs, src/mios-rs/mios-agent-pipe/src/scheduler/batch.rs
use crate::{
    app::{App, Part},
    http,
    scheduler::batch::Coalescer,
};
use futures_util::future::BoxFuture;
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
        todo!("port")
    }
}

/// `(await _get_client()).post(...)` and `.stream("POST", ...)` for a model request; the reply's body can be streamed.
pub fn post<'a>(
    app: &'a Arc<App>,
    request: http::Request,
) -> BoxFuture<'a, Result<http::Response, http::Error>> {
    Box::pin(async move { todo!("port") })
}
