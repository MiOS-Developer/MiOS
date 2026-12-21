// AI-hint: Per-turn helpers: which agents are reachable, which agent takes a role, removal of thinking tags, and the last user text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/turn.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/server/settings.rs
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::{
    app::{App, Part},
    py,
};

/// `_NODE_LIVE`: when each agent was last probed (`py::now`) and whether it answered.
/// The circuit breaker in agent_call writes here too.
#[derive(Default)]
pub struct NodeLive(Mutex<HashMap<String, (f64, bool)>>);

impl Part for NodeLive {
    fn build(_app: &App) -> Self {
        NodeLive::default()
    }
}

impl NodeLive {
    pub fn get(&self, name: &str) -> Option<(f64, bool)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .copied()
    }

    /// Record the agent as reachable or not, as of now.
    pub fn mark(&self, name: &str, reachable: bool) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), (py::now(), reachable));
    }
}

/// Names of the enabled agents that are reachable, probing those whose last result is too old.
pub fn live_agent_names<'a>(app: &'a Arc<App>) -> BoxFuture<'a, HashSet<String>> {
    Box::pin(async move { todo!("port") })
}

/// Name and configuration of the agent with this role, else the default, else the first. The endpoint is empty
/// when the agent is health-gated and not known to be reachable.
pub fn pick_agent(app: &Arc<App>, role: &str) -> (String, Value) {
    todo!("port")
}

/// The answer without the model's thinking.
pub fn strip_think_tags(text: &str) -> String {
    todo!("port")
}

/// Text of the newest user message: its first text part when the content is a list, empty when there is none.
pub fn extract_last_user_text(messages: &[Value]) -> String {
    todo!("port")
}
