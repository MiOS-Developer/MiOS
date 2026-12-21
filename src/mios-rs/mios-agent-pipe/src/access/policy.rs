// AI-hint: Who may run which tool: permission tiers, per-agent and per-person rules, quotas, and the approval and arbiter gates.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/policy.py, src/mios-rs/mios-agent-pipe/src/access/hitlflow.rs, usr/libexec/mios/mios-policy-arbiter
use crate::{
    app::{App, Part},
    kernel::config::toml_section,
    py,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// `_dispatch_agent_var`: the agent whose tool calls run in this context; unset or "" when there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct DispatchAgent(pub String);

/// `_hitl_approved_var`: the `pending_hash` of the one action a person approved for this turn.
#[derive(Clone, Debug, PartialEq)]
pub struct HitlApproved(pub String);

/// The gate settings this module reads from mios.toml `[ai]` and `[ports]`.
pub struct Policy {
    /// `_PERMISSION_TIERS`, safest first.
    pub permission_tiers: Vec<String>,
    /// `[ai].hitl_mode`; not the `[hitl]` mode in `Settings`.
    pub hitl_mode: String,
    pub hitl_threshold: String,
    /// Never empty: falls back to the loopback arbiter port.
    pub hitl_arbiter_url: String,
    pub arbiter_fail_closed: bool,
    pub pdp_audit_allow: bool,
}

impl Part for Policy {
    fn build(app: &App) -> Self {
        let ai = toml_section(app, "ai");
        let text = |key: &str| py::str_or_empty(&ai[key]).trim().to_string();
        let word = |key: &str, default: &str| {
            let set = py::str_or_empty(&ai[key]);
            let set = if set.is_empty() { default } else { &set };
            set.trim().to_lowercase()
        };
        let mut permission_tiers: Vec<String> = ai["permission_tiers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tier| py::str(tier).trim().to_lowercase())
            .filter(|tier| !tier.is_empty())
            .collect();
        if permission_tiers.is_empty() {
            permission_tiers = ["read", "write", "interactive"].map(String::from).to_vec();
        }
        let mut hitl_arbiter_url = text("hitl_arbiter_url");
        if hitl_arbiter_url.is_empty() {
            let port = py::int(&toml_section(app, "ports")["arbiter"])
                .filter(|port| *port != 0)
                .unwrap_or(8760);
            hitl_arbiter_url = format!("http://127.0.0.1:{port}");
        }
        Policy {
            permission_tiers,
            hitl_mode: word("hitl_mode", "off"),
            hitl_threshold: word("hitl_threshold", "interactive"),
            hitl_arbiter_url,
            // Only an explicit "open" lets a dead arbiter permit.
            arbiter_fail_closed: word("hitl_arbiter_fail", "closed") != "open",
            pdp_audit_allow: matches!(
                word("pdp_audit_allow", "").as_str(),
                "1" | "true" | "yes" | "on"
            ),
        }
    }
}

/// Would the approval gate hold this call? Records no refusal and no proposal.
pub fn needs_approval(app: &Arc<App>, tool: &str, args: Option<&Value>) -> bool {
    todo!("port")
}

/// The refusal text when `[ai].hitl_mode` holds this call for approval.
pub fn hitl_block_reason(app: &Arc<App>, tool: &str, args: Option<&Value>) -> Option<String> {
    todo!("port")
}

/// Asks the external arbiter about a high-risk call; the refusal text, or None to proceed.
pub fn hitl_arbiter_verdict<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move { todo!("port") })
}

/// The tools of `tools` this agent's registry entry permits.
pub fn agent_rbac_filter(app: &Arc<App>, aname: &str, tools: Vec<Value>) -> Vec<Value> {
    todo!("port")
}

/// The tools of `tools` the current request's person may use.
pub fn user_rbac_filter(app: &Arc<App>, tools: Vec<Value>) -> Vec<Value> {
    todo!("port")
}

/// The current request's person and the rules that apply to them; ("", None) when nobody matches.
pub fn match_user_cfg(app: &Arc<App>) -> (String, Option<Value>) {
    todo!("port")
}

/// Loads the persisted budget windows at start; how many are held. 0 when the store is unreachable.
pub fn quota_preload<'a>(app: &'a Arc<App>) -> BoxFuture<'a, usize> {
    Box::pin(async move { todo!("port") })
}

/// Counts one request for the current person; the refusal text when over their limit.
pub fn dispatch_quota_reason(app: &Arc<App>, verb: &str) -> Option<String> {
    todo!("port")
}

/// The refusal text when the dispatching agent's or the person's rules forbid `verb`.
pub fn dispatch_pdp_reason(app: &Arc<App>, verb: &str) -> Option<String> {
    todo!("port")
}
