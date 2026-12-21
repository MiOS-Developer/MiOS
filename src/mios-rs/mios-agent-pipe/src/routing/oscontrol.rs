// AI-hint: Carries out one desktop action (open, close, focus a window), compares the open windows before and after it, and answers only with what was verified.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol.py, src/mios-rs/mios-agent-pipe/src/routing/oscontrol_evidence.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use crate::{
    app::{App, Part},
    kernel::config::env_set,
    py,
};
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// The last launch of each conversation (`_LAST_LAUNCH_ATTEMPT`), emptied when `cap` conversations are held.
pub struct LaunchAttempts {
    cap: i64,
    /// Seconds; 0 or less keeps an attempt until the map is emptied.
    ttl_s: f64,
    by_conversation: Mutex<HashMap<String, Value>>,
}

impl Part for LaunchAttempts {
    fn build(app: &App) -> Self {
        let read = |key| env_set(app, key).map(Value::String);
        LaunchAttempts {
            cap: read("MIOS_LAST_WINDOW_CAP")
                .and_then(|v| py::int(&v))
                .unwrap_or(256),
            ttl_s: read("MIOS_LAST_LAUNCH_TTL_S")
                .and_then(|v| py::float(&v))
                .unwrap_or(600.0),
            by_conversation: Mutex::default(),
        }
    }
}

/// The keyword arguments of `_respond_os_control`.
#[derive(Clone, Copy, Debug)]
pub struct OsTurn<'a> {
    pub streaming: bool,
    pub chat_id: &'a str,
    pub model: &'a str,
    pub session_id: Option<&'a str>,
    pub last_user_text: &'a str,
    /// Empty when the request has no system message.
    pub persona_system: &'a str,
}

/// Run the desktop verb `tool`, verify it, and answer as a chat completion, or as its event stream when `turn.streaming`.
pub fn respond_os_control<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    refined: Option<&'a Value>,
    turn: OsTurn<'a>,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}

/// The last launch of this conversation while it is fresh: `verb`, `target_name`, `args`, `status`, `exit_code`,
/// `window_match` and `timestamp`. Without a key, the request's own conversation.
pub fn get_last_launch_attempt(app: &Arc<App>, session_key: Option<&str>) -> Option<Value> {
    todo!("port")
}

/// One line per fast-path verb for the refine prompt; empty when there are none (server.py's `_OS_CONTROL_VERBS_RENDERED`).
pub fn render_os_control_verbs(app: &Arc<App>) -> String {
    todo!("port")
}
