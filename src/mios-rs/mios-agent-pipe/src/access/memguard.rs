// AI-hint: Checks text for prompt injection before it is stored in memory, with a structural scan and a small-model judge.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/memguard.py, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    None,
    Low,
    High,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::None => "none",
            Severity::Low => "low",
            Severity::High => "high",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    /// False only when `mode` is "reject" and the severity is high.
    pub ok: bool,
    /// The text to store; "strip" mode defangs links and code fences in it.
    pub store_text: String,
    pub flags: Vec<String>,
    pub severity: Severity,
}

/// `mode` is "log", "strip" or "reject"; anything else accepts the text unchecked.
pub fn validate_for_store<'a>(
    app: &'a Arc<App>,
    text: &'a str,
    mode: &'a str,
) -> BoxFuture<'a, Checked> {
    Box::pin(async move { todo!("port") })
}
