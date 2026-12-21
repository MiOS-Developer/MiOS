// AI-hint: Holds requests for the same endpoint and model for a short window so a server without its own batching gets them together.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/batch.py, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use futures_util::future::BoxFuture;

/// One hold window per endpoint and model. Endpoints matching a native hint are never held.
pub struct Coalescer {
    interval_s: f64,
    max_size: usize,
    native_hints: Vec<String>,
}

impl Coalescer {
    pub fn new(interval_s: f64, max_size: i64, native_hints: &[String]) -> Coalescer {
        todo!("port")
    }

    /// Returns when this key's window is full or its interval has passed.
    pub fn hold<'a>(&'a self, endpoint: &'a str, model: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { todo!("port") })
    }
}
