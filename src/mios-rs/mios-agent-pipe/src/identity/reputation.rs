// AI-hint: Counts how delegations to each peer agent went, and scores and ranks peers by reliability.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/reputation.py, usr/lib/mios/agent-pipe/mios_pipe/kernel/daemons.py
use crate::app::{App, Part};
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex};

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    ok: i64,
    bad: i64,
    streak_bad: i64,
}

/// server.py's `_A2A_REPUTATION`: `app.part::<PeerReputation>()`.
#[derive(Default)]
pub struct PeerReputation {
    stats: Mutex<HashMap<String, Counts>>,
}

impl Part for PeerReputation {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl PeerReputation {
    pub fn record(&self, peer_id: &str, ok: bool) {
        todo!("port")
    }

    /// 0 to 1; 0.5 without history.
    pub fn score(&self, peer_id: &str) -> f64 {
        todo!("port")
    }

    /// Best first; equal scores keep their order.
    pub fn rank(&self, peer_ids: &[String]) -> Vec<String> {
        todo!("port")
    }

    /// `{peer: {ok, bad, streak_bad, score}}`
    pub fn snapshot(&self) -> Value {
        todo!("port")
    }

    /// `{peer_id, ok, bad, streak_bad}` rows, sorted by peer.
    pub fn rows(&self) -> Vec<Value> {
        todo!("port")
    }

    /// Replaces all counts with these rows, skipping malformed ones.
    pub fn restore(&self, rows: &[Value]) {
        todo!("port")
    }
}
