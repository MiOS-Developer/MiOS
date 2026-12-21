// AI-hint: One bounded call to another agent: admission, token budgets, failover, KV-slot paging and round-robin decoding.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/agent_call.py, src/mios-rs/mios-agent-pipe/src/streaming.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// `_autonomous_var`: the turn was started by a schedule or rule, not a person. Unset means false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Autonomous(pub bool);

/// `_autonomous_source_var`: which schedule or rule started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomousSource(pub Option<String>);

/// server.py's `_kv_fork_parent_var`: the conversation whose KV cache a parallel node may fork. Unset or empty means none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvForkParent(pub String);

/// `_KV_RESIDENT`: the conversation each llama.cpp slot (`base#slot`) holds, None after it was saved and unloaded.
#[derive(Default)]
pub struct KvResident(Mutex<HashMap<String, Option<String>>>);

impl Part for KvResident {
    fn build(_app: &App) -> Self {
        KvResident::default()
    }
}

impl KvResident {
    /// How many slots have been used, unloaded ones included.
    pub fn slots(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// The conversations now held in a slot, whose snapshot files must be kept.
    pub fn conversations(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .flatten()
            .filter(|conv| !conv.is_empty())
            .cloned()
            .collect()
    }
}

/// Where a streaming call reports; it always speaks for the agent it was called with.
#[derive(Clone)]
pub struct StreamOutput {
    /// `q.put((tag, name, data))` with tag "SS", "SF" or "SE": waits until there is room.
    pub put: Arc<dyn Fn(&'static str, Value) -> BoxFuture<'static, ()> + Send + Sync>,
    /// `q.put_nowait(("SP", name, data))`: optional progress, dropped when there is no room.
    pub progress: Arc<dyn Fn(Value) + Send + Sync>,
}

/// `(name, text)` of the agent that answered, which is another one after failover; the text is empty when none did
/// or the call was shed. Equal calls in flight share one request. Err when the dispatch depth is used up.
pub fn call_agent_complete<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    prefer_cpu: bool,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move { todo!("port") })
}

/// The streaming call itself; the caller (`streaming::call_agent_stream`) already holds the admission and lane limits.
/// The text is empty when it failed, which `q` has then been told.
pub fn call_agent_stream_inner<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    q: StreamOutput,
    prefer_cpu: bool,
) -> BoxFuture<'a, (String, String)> {
    Box::pin(async move { todo!("port") })
}
