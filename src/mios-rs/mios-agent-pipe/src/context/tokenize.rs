// AI-hint: Counts and truncates text in model tokens with the configured tokenizer (about four characters a token without one), and shapes OpenAI usage objects.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/tokenize.py, src/mios-rs/mios-agent-pipe/src/context/compact.rs
use crate::app::{App, Part};
use serde_json::Value;
use std::sync::Arc;

/// The token counter chosen by MIOS_TOKENIZER_BACKEND, _ENCODING, _PATH and _CACHE_DIR.
/// Building it does what server.py did with make_backend and set_backend.
pub struct Tokenizer {}

impl Part for Tokenizer {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

pub fn count_text(app: &Arc<App>, text: &str) -> i64 {
    todo!("port")
}

/// `tools` is the request's `tools` value; None, null and an empty list count nothing.
pub fn count_messages(app: &Arc<App>, messages: &[Value], tools: Option<&Value>) -> i64 {
    todo!("port")
}

/// At most about `max_tokens` tokens of `text`; trailing space is removed only when it is cut.
pub fn truncate_to_tokens(app: &Arc<App>, text: &str, max_tokens: i64) -> String {
    todo!("port")
}

/// Every field OpenAI clients expect; null or a non-object gives all zeros.
pub fn normalize_usage(usage: &Value) -> Value {
    todo!("port")
}

pub fn usage_estimate(app: &Arc<App>, prompt: &str, completion: &str) -> Value {
    todo!("port")
}
