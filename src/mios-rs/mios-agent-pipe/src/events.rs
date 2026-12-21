// AI-hint: Subscribers of the /v1/events/ws stream: authentication, per-session filters and bounded delivery of agent events.
// AI-related: usr/lib/mios/agent-pipe/mios_events.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs
use std::{collections::HashMap, sync::Mutex};

use serde_json::Value;
use tokio::sync::mpsc;

use crate::app::{App, Part};

/// One connected client's messages. The stream ends when the hub drops a client that is too slow.
pub struct Subscription {
    /// What `unregister` takes.
    pub id: u64,
    pub messages: mpsc::Receiver<String>,
}

struct Subscriber {
    session_id: Option<String>,
    queue: mpsc::Sender<String>,
}

/// server.py's _event_hub.
pub struct AgentEventHub {
    /// Empty when no key is configured, which admits everyone.
    api_key: String,
    /// The next id, and the subscribers by id.
    subscribers: Mutex<(u64, HashMap<u64, Subscriber>)>,
}

impl Part for AgentEventHub {
    fn build(app: &App) -> Self {
        let env = app.env();
        Self {
            api_key: env
                .get("MIOS_AI_KEY")
                .or_else(|| env.get("MIOS_INGRESS_KEY"))
                .cloned()
                .unwrap_or_default(),
            subscribers: Mutex::default(),
        }
    }
}

impl AgentEventHub {
    /// `token` is a bare key or a "Bearer" header value.
    pub fn authenticate(&self, token: Option<&str>) -> bool {
        todo!("port")
    }

    /// Subscribe a client, optionally to one session's events only.
    pub fn register(&self, session_id: Option<&str>) -> Subscription {
        todo!("port")
    }

    pub fn unregister(&self, id: u64) {
        todo!("port")
    }

    /// Queue an event for every matching subscriber without waiting, dropping those whose queue is
    /// full; returns how many got it.
    pub fn broadcast(&self, event_type: &str, data: &Value, session_id: Option<&str>) -> usize {
        todo!("port")
    }
}
