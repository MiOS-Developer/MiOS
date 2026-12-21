// AI-hint: What the server works out once at start from the configuration and the catalogs: routing domains and phrases, fast-path verbs, council settings and the agent contract, plus the reload of agents and peers without a restart.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/routing/agentreg.rs, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs
use crate::{
    app::{App, Part},
    ctx, py,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

/// `_conv_key_var`: the chat this request belongs to. Read it with `conv_key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvKey(pub String);

/// `_conv_key_var.get()`: "default" when unset.
pub fn conv_key() -> String {
    ctx::get::<ConvKey>().map_or_else(|| "default".to_owned(), |key| key.0)
}

/// `_LAUNCH_VERBS`: the verbs that open something.
pub const LAUNCH_VERBS: [&str; 4] = ["open_app", "launch_app", "launch_verified", "open_url"];

/// `_DISPATCH_CFG`: whether and how widely a turn also goes to other agents.
pub struct DispatchCfg {
    pub enable: bool,
    /// At least 1 and at least the configured `fanout_min`, unless the environment sets it lower.
    pub fanout_max: i64,
    /// Lower case; "relevance" when empty.
    pub mode: String,
}

impl Part for DispatchCfg {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The routing domains of `[routing]` and the config database. The first use blocks on the database.
pub struct RoutingDomains {
    /// `_ROUTING_DOMAINS`: domain name to `{desc, verbs}`.
    pub domains: Value,
    /// `_ROUTING_ENABLE`
    pub enable: bool,
}

impl Part for RoutingDomains {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The phrase lists of `[routing]`: lower case, longest first. A field ending in `_alt` is the
/// escaped phrases joined with `|` for use inside a pattern, "" when there are none.
pub struct RoutingPhrases {
    pub launch_fillers: Vec<String>,
    pub launch_lead_words: HashSet<String>,
    pub launch_trail_words: HashSet<String>,
    /// This list and the next two are not yet normalized as `routing::routing` compares them.
    pub launch_followup_phrases: Vec<String>,
    pub launch_retry_phrases: Vec<String>,
    pub launch_followup_exclude_phrases: Vec<String>,
    pub remember_triggers: Vec<String>,
    pub web_search_triggers: Vec<String>,
    pub web_search_contexts: Vec<String>,
    pub location_sensitive_phrases: Vec<String>,
    pub browser_action_alt: String,
    pub compound_action_alt: String,
    pub compound_connective_alt: String,
}

impl Part for RoutingPhrases {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The sets of verbs the fast paths treat specially, taken from the verb catalog's sections.
pub struct VerbSets {
    /// `_FASTPATH_VERBS`: window and app control, scheduling, memory and PC input.
    pub fastpath: BTreeSet<String>,
    /// `_OS_CONTROL_ACTION_VERBS`: the window and app control verbs with write permission.
    pub os_control_action: BTreeSet<String>,
    /// `_LAUNCH_TRIGGERS`: the first word of each launch verb that is a fast-path verb.
    pub launch_triggers: BTreeSet<String>,
}

impl Part for VerbSets {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The planner's text for the agents the server started with; a reload does not change it.
pub struct AgentCatalog {
    /// `_AGENT_CATALOG_RENDERED`
    pub rendered: String,
}

impl Part for AgentCatalog {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The contract file's text as it was at start.
struct AgentContract(String);

impl Part for AgentContract {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The rules given to every agent; "" when no contract file is readable.
pub fn agent_contract(app: &Arc<App>) -> String {
    app.part::<AgentContract>().0.clone()
}

/// Endpoint and model for an agent, on `engine` when the agent has it there, else its default.
/// A slow light lane always gets the small model.
pub fn agent_binding(app: &Arc<App>, cfg: &Value, engine: Option<&str>) -> (String, String) {
    todo!("port")
}

/// Whether an endpoint is one of the CPU or integrated-graphics lanes.
pub fn is_slow_lane_ep(app: &Arc<App>, ep: &str) -> bool {
    todo!("port")
}

/// An agent's role, lane and strengths, sorted: what its card advertises and what routing matches.
pub fn agent_skill_tags(app: &Arc<App>, cfg: &Value) -> Vec<String> {
    todo!("port")
}

/// A `vram_mb` or `ram_mb` setting as whole MB; 0 (unknown) when unset or not a number.
pub fn opt_int_mb(value: &Value) -> i64 {
    py::float(value)
        .filter(|mb| mb.is_finite())
        .map_or(0, |mb| mb as i64)
}

/// `text` without the mode and model lines an agent's own interface leaked into it.
pub fn strip_agent_chrome(text: &str) -> String {
    todo!("port")
}

/// Read the agents, nodes and A2A peers again without a restart. Returns `{reason}` with `agents` or
/// `agents_error`, and `a2a_peers` or `a2a_error`; one part failing does not stop the other.
pub fn reload_membership<'a>(app: &'a Arc<App>, reason: &'a str) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}
