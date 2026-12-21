// AI-hint: Peer discovery by gossip, without the network part: which peers to ask this round, and which of their peers to accept.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/gossip.py, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs

#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: String,
    pub endpoint: String,
    /// Only ever rises for one peer; a rumor that does not raise it is stale.
    pub heartbeat: i64,
}

/// Up to `fanout` distinct ids, always the same ones for the same `seed` (the round number).
pub fn select_gossip_peers(peer_ids: &[String], fanout: i64, seed: u64) -> Vec<String> {
    todo!("port")
}

/// Merges rumors into `local` (one entry per id, new ones at the end) and returns how many were
/// accepted. Peers that `trust_of` scores below `min_trust` are refused.
pub fn merge_peer_set(
    local: &mut Vec<Peer>,
    incoming: &[Peer],
    min_trust: f64,
    trust_of: &dyn Fn(&str) -> f64,
) -> usize {
    todo!("port")
}
