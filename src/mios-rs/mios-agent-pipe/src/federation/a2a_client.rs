// AI-hint: Client side of agent-to-agent federation: finds and probes peer agents, keeps their state, and sends them messages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// server.py's `_A2A_PEERS`, `_A2A_PEER_SKILLS` and `_A2A_PEERS_LOCK`: `app.part::<A2aPeers>().lock()`.
#[derive(Default)]
pub struct A2aPeers(Mutex<PeerTable>);

#[derive(Default)]
pub struct PeerTable {
    /// Peer id to its state: `url`, `status` (`ready` once probed), `card`, `skills`, ...
    /// A peer learned by gossip has only `url`, `status` and `heartbeat`.
    pub peers: Map<String, Value>,
    /// Each skill id with the ids of the peers that declare it, in the order they were found.
    pub skills: Vec<(String, Vec<String>)>,
}

impl Part for A2aPeers {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl A2aPeers {
    /// Not to be held across an `.await`.
    pub fn lock(&self) -> MutexGuard<'_, PeerTable> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads the peer registry and probes every peer in it; also run again when membership is reloaded.
pub fn a2a_client_startup<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// The peer's task or message object, or `{"error": ...}`.
pub fn a2a_send_message_to_peer<'a>(
    app: &'a Arc<App>,
    peer_id: &'a str,
    text: &'a str,
    context_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// The reply text in what `a2a_send_message_to_peer` returned; empty for an error.
pub fn a2a_extract_text(env: &Value) -> String {
    todo!("port")
}
