// AI-hint: Peer discovery by gossip, without the network part: which peers to ask this round, and which of their peers to accept.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/gossip.py, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: String,
    pub endpoint: String,
    /// Only ever rises for one peer; a rumor that does not raise it is stale.
    pub heartbeat: i64,
}

/// Up to `fanout` distinct ids, always the same ones for the same `seed` (the round number).
pub fn select_gossip_peers(peer_ids: &[String], fanout: i64, seed: u64) -> Vec<String> {
    let mut ids: Vec<&String> = peer_ids
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    ids.sort_by_cached_key(|id| Sha256::digest(format!("{seed}:{id}")));
    ids.truncate(usize::try_from(fanout).unwrap_or(0));
    ids.into_iter().cloned().collect()
}

/// Merges rumors into `local` (one entry per id, new ones at the end) and returns how many were
/// accepted. Peers that `trust_of` scores below `min_trust` are refused.
pub fn merge_peer_set(
    local: &mut Vec<Peer>,
    incoming: &[Peer],
    min_trust: f64,
    trust_of: &dyn Fn(&str) -> f64,
) -> usize {
    let mut places: HashMap<String, usize> = local
        .iter()
        .enumerate()
        .map(|(at, peer)| (peer.id.clone(), at))
        .collect();
    let mut accepted = 0;
    for rumor in incoming {
        if rumor.id.is_empty() || trust_of(&rumor.id) < min_trust {
            continue;
        }
        match places.get(&rumor.id).map(|at| &mut local[*at]) {
            Some(known) if rumor.heartbeat <= known.heartbeat => continue,
            Some(known) => {
                known.heartbeat = rumor.heartbeat;
                if !rumor.endpoint.is_empty() {
                    known.endpoint.clone_from(&rumor.endpoint);
                }
            }
            None => {
                places.insert(rumor.id.clone(), local.len());
                local.push(rumor.clone());
            }
        }
        accepted += 1;
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str, endpoint: &str, heartbeat: i64) -> Peer {
        Peer {
            id: id.into(),
            endpoint: endpoint.into(),
            heartbeat,
        }
    }

    #[test]
    fn a_round_asks_the_same_peers_as_the_python_service() {
        let ids: Vec<String> = ["a", "b", "c", "d", "e", "f", "g", "h", "a"]
            .map(String::from)
            .into();
        assert_eq!(select_gossip_peers(&ids, 3, 1), ["d", "g", "a"]);
        assert_eq!(select_gossip_peers(&ids, 3, 2), ["h", "c", "e"]);
        assert_eq!(select_gossip_peers(&ids, 99, 1).len(), 8);
        assert!(select_gossip_peers(&ids, -1, 1).is_empty());
    }

    #[test]
    fn only_trusted_and_newer_rumors_are_merged() {
        let mut local = vec![peer("p1", "u1", 1)];
        let trust = |id: &str| if id == "rogue" { 0.1 } else { 0.9 };
        let rumors = [
            peer("p1", "other", 1),
            peer("p1", "other", 0),
            peer("rogue", "r", 9),
            peer("", "x", 9),
            peer("p2", "u2", 1),
            peer("p1", "", 2),
            peer("p2", "u3", 2),
        ];
        assert_eq!(merge_peer_set(&mut local, &rumors, 0.5, &trust), 3);
        assert_eq!(local, [peer("p1", "u1", 2), peer("p2", "u3", 2)]);
    }
}
