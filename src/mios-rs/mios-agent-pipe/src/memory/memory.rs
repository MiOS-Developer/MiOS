// AI-hint: The configured long-term memory provider's name, and the optional external memory server that can take over the memory tools.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/memory.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs
use crate::{
    app::{App, Part},
    kernel::config::{env_set, toml_section},
    py,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The one provider there is, `memory::pg`, as the health report names it.
pub const PROVIDER: &str = "PgVectorMemoryProvider";

/// Log an error when the configuration names a provider that does not exist; pgvector serves anyway. Call it once at start.
pub fn check_provider(app: &App) {
    let name = env_set(app, "MIOS_MEMORY_PROVIDER")
        .unwrap_or_else(|| py::str_or_empty(&toml_section(app, "pgvector")["memory_provider"]));
    let name = name.trim().to_lowercase();
    if !["", "pgvector"].contains(&name.as_str()) {
        crate::error!("unknown memory provider {name:?} -- falling back to pgvector");
    }
}

/// `LETTA_MEMORY_BACKEND` and `_LETTA_CLIENT`: the client when the external memory server is switched on, else None.
pub struct Letta(pub Option<LettaMemoryClient>);

impl Part for Letta {
    fn build(app: &App) -> Self {
        let agents = toml_section(app, "agents");
        let setting = |env: &str, key: &str, default: &str| {
            env_set(app, env).unwrap_or_else(|| {
                agents["letta"]
                    .get(key)
                    .map_or_else(|| default.to_owned(), py::str)
            })
        };
        let on = setting("MIOS_LETTA_MEMORY_BACKEND", "memory_backend", "false")
            .trim()
            .to_lowercase();
        Letta(["1", "true", "yes"].contains(&on.as_str()).then(|| {
            LettaMemoryClient {
                endpoint: setting("MIOS_LETTA_ENDPOINT", "endpoint", "http://localhost:8283")
                    .trim_end_matches('/')
                    .to_owned(),
            }
        }))
    }
}

/// Its failures are only logged.
#[derive(Clone, Debug)]
pub struct LettaMemoryClient {
    pub endpoint: String,
}

impl LettaMemoryClient {
    /// Ask the server to summarize the conversation.
    pub fn trigger_compaction<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { todo!("port") })
    }

    /// Drop the oldest message from the server's context.
    pub fn flush_oldest<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { todo!("port") })
    }

    /// Copy the server's memory blocks to `agent_memory` rows, written in the background.
    pub fn sync_to_pg<'a>(&'a self, app: &'a Arc<App>, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { todo!("port") })
    }
}

/// A memory tool's result from the external server; None when that is off or `tool` is not a memory tool.
/// Without a `session_id` it uses `server::registries::conv_key`.
pub fn letta_dispatch_handler<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}
