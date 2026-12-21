// AI-hint: The agent-to-agent server: signed agent card, skill directory, shared contexts, task store with push notifications, and the passport and peer routes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, src/mios-rs/mios-agent-pipe/src/federation/a2a_rpc.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_msg.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs, src/mios-rs/mios-agent-pipe/src/federation/agentcard.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_crl.rs
use crate::{
    app::{App, Part},
    federation::payload_negotiation,
    kernel::config::{env_str, toml_section},
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

/// What to do with an incoming message whose signed principal is missing or wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrincipalMode {
    Off,
    /// Let it through and log it.
    Verify,
    /// Refuse it (`_A2A_PRINCIPAL_REQUIRE`).
    Enforce,
}

pub struct A2a {
    pub protocol_version: String,
    /// Whether this node sends, accepts and declares semantic frames.
    pub payload_semantic_frame: bool,
    pub principal_mode: PrincipalMode,
    pub stream_enabled: bool,
    pub tasks_max: usize,
    /// Task id to task, least recently used first.
    pub tasks: Mutex<Map<String, Value>>,
    /// Task id to its push settings by their id, in the order they were set. The tokens in them are secret.
    pub push_configs: Mutex<HashMap<String, Map<String, Value>>>,
}

/// One `[a2a]` value, which MIOS_A2A_<KEY> overrides; null when neither is set.
fn a2a_cfg(app: &App, key: &str) -> Value {
    let env = env_str(app, &format!("MIOS_A2A_{}", key.to_uppercase()), "");
    if env.trim().is_empty() {
        toml_section(app, "a2a")[key].clone()
    } else {
        Value::String(env)
    }
}

impl Part for A2a {
    fn build(app: &App) -> Self {
        let mut version = env_str(app, "MIOS_A2A_PROTOCOL_VERSION", "");
        if version.is_empty() {
            version = py::str_or_empty(&toml_section(app, "a2a")["protocol_version"]);
        }
        if version.is_empty() {
            version = "1.0".to_owned();
        }
        let configured = match &toml_section(app, "agent_passport")["principal_mode"] {
            Value::Null => "off".to_owned(),
            mode => py::str(mode),
        };
        let mode = env_str(app, "MIOS_A2A_PRINCIPAL_MODE", &configured);
        let max = Value::String(env_str(app, "MIOS_A2A_TASKS_MAX", "512"));
        A2a {
            protocol_version: version.trim().to_owned(),
            payload_semantic_frame: payload_negotiation::as_bool(
                &a2a_cfg(app, "payload_semantic_frame"),
                true,
            ),
            principal_mode: match mode.trim().to_lowercase().as_str() {
                "require" | "enforce" | "1" | "true" | "yes" => PrincipalMode::Enforce,
                "verify" => PrincipalMode::Verify,
                _ => PrincipalMode::Off,
            },
            stream_enabled: env_str(app, "MIOS_A2A_STREAM", "1") != "0",
            tasks_max: py::int(&max)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(512),
            tasks: Mutex::default(),
            push_configs: Mutex::default(),
        }
    }
}

/// The signed agent card this node serves; unsigned when it has no key.
pub fn build_agent_card(app: &Arc<App>) -> Value {
    todo!("port")
}

/// Log what `PrincipalMode::Enforce` would have refused.
pub fn a2a_principal_audit(outcome: &str, reason: &str, claims: &Value) {
    todo!("port")
}

/// The signed `mios_principal` metadata for a message to a peer; None when passports are off.
/// The person it speaks for comes from the current request's variables.
pub fn a2a_principal_metadata(
    app: &Arc<App>,
    text: &str,
    peer_id: &str,
    context_id: Option<&str>,
) -> Option<Value> {
    todo!("port")
}

/// (verdict, reason, claims) for an incoming message; no verdict when it carries no principal.
/// A revoked principal or agent is refused.
pub fn a2a_verify_principal(app: &Arc<App>, in_msg: &Value) -> (Option<bool>, String, Value) {
    todo!("port")
}

/// Store a task, or refresh it, and drop the oldest beyond the limit.
pub fn a2a_task_record<'a>(app: &'a Arc<App>, task: &'a Value) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Post the redacted task to every address registered for it; failures are only logged.
pub fn a2a_fire_push_notifications<'a>(app: &'a Arc<App>, task: &'a Value) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Run a recorded task through this server's own chat endpoint; returns it completed or failed.
/// `reply_format` is one of the `payload_negotiation` formats.
pub fn a2a_dispatch_send<'a>(
    app: &'a Arc<App>,
    task: Value,
    reply_format: &'a str,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// `a2a_router`: `/a2a*`, `/v1/a2a/*`, `/v1/contexts/{context_id}`, `/v1/admin/keys/revoke`, the
/// `/.well-known/` card, passport and manifest, `/passport/*`, `/v1/agent-card` and `/v1/agntcy/manifest`.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
