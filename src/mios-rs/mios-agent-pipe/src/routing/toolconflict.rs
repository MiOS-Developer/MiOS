// AI-hint: Holds back a verb's dispatch while its conflict group is busy or its parallel limit is reached.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolconflict.py, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use super::verbcatalog::VerbCatalog;
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::collections::HashMap;
use tokio::sync::OwnedSemaphorePermit;

/// `_TOOL_CONFLICT`: the gate for the server's own verb catalog.
pub struct ConflictGate {
    limits: HashMap<String, usize>,
    groups: HashMap<String, String>,
}

/// The right to run one dispatch; dropping it gives the verb's and the group's places back.
#[must_use]
pub struct Guard {
    permits: Vec<OwnedSemaphorePermit>,
}

impl ConflictGate {
    pub fn from_catalog(catalog: &Value) -> ConflictGate {
        todo!("port")
    }

    /// Waits for the verb's group, then for the verb. An unconstrained verb never waits.
    pub fn guard<'a>(&'a self, verb: &'a str) -> BoxFuture<'a, Guard> {
        Box::pin(async move { todo!("port") })
    }

    pub fn stats(&self) -> Value {
        todo!("port")
    }
}

impl Part for ConflictGate {
    fn build(app: &App) -> Self {
        ConflictGate::from_catalog(&app.part::<VerbCatalog>().verbs)
    }
}
