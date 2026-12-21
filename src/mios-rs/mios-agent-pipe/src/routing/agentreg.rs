// AI-hint: The registry of agents and research nodes, built from [agents.*] and [nodes.*], with each one's lane, role text and place in a fan-out.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/agentreg.py, src/mios-rs/mios-agent-pipe/src/routing/lanes_resolver.rs, src/mios-rs/mios-agent-pipe/src/kernel/config.rs
use crate::app::{App, Part};
use serde_json::{Map, Value};
use std::sync::{Arc, PoisonError, RwLock};

/// Name to configuration, in registry order. Nodes are `node:<name>`, A2A peers `a2a:<id>`.
pub type Registry = Map<String, Value>;

/// The registry in use (`_AGENT_REGISTRY`): the one copy every module reads.
pub struct AgentRegistry {
    agents: RwLock<Arc<Registry>>,
    problem: Option<String>,
}

impl Part for AgentRegistry {
    fn build(app: &App) -> Self {
        let (mut agents, problem) = match load_agent_registry(app) {
            Ok(agents) => (agents, None),
            Err(why) => (Registry::new(), Some(why)),
        };
        if problem.is_none() {
            if let Err(why) = load_node_pool(app, &mut agents) {
                crate::warning!("node pool injection failed: {why}");
            }
        }
        AgentRegistry {
            agents: RwLock::new(Arc::new(agents)),
            problem,
        }
    }
}

impl AgentRegistry {
    /// Err when `[agents]` did not load and the catalog fail mode is "fail". Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        self.problem.clone().map_or(Ok(()), Err)
    }

    /// The registry as it is now; later changes do not show in it.
    pub fn all(&self) -> Arc<Registry> {
        self.agents
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        self.all().get(name).cloned()
    }

    /// Add or replace one entry, such as an A2A peer.
    pub fn insert(&self, name: &str, cfg: Value) {
        let mut agents = self.agents.write().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut agents).insert(name.to_string(), cfg);
    }

    /// Put a newly loaded registry in place of the whole old one.
    pub fn replace(&self, agents: Registry) {
        *self.agents.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(agents);
    }
}

/// `[agents.*]` as registry rows, or the backend alone when there are none. It also rebuilds
/// `Config::agent_auth_by_hostport`. Err only when the catalog fail mode is "fail".
pub fn load_agent_registry(app: &App) -> Result<Registry, String> {
    todo!("port")
}

/// Add `[nodes.*]` to `registry`. A node that does not validate is logged and left out; on Err the nodes before the
/// unreadable one stay.
pub fn load_node_pool(app: &App, registry: &mut Registry) -> Result<(), String> {
    todo!("port")
}

/// cpu, gpu, igpu, accelerator or mobile: the row's own lane, else a guess from its endpoint and model.
pub fn agent_lane(app: &App, cfg: &Value) -> String {
    todo!("port")
}

/// The planner's list of the agents in `registry`, which may be only the live ones; "" for none.
pub fn render_agent_catalog(app: &App, registry: &Registry) -> String {
    todo!("port")
}

/// The role instructions kept for this agent on the machine; "" when there are none.
pub fn role_system(app: &App, aname: &str) -> String {
    todo!("port")
}

/// `pool` in its own order with one agent for each endpoint and model, cut to the width the effort level allows.
pub fn dedup_pool_by_target(app: &Arc<App>, pool: &[String]) -> Vec<String> {
    todo!("port")
}
