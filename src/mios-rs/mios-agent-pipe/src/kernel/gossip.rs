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

    #[test]
    fn a_round_asks_the_python_services_peers_and_merges_trusted_newer_rumors() {
        let ids: Vec<String> = "abcdefgha".chars().map(String::from).collect();
        for (fanout, seed, asked) in [(3, 1, "dga"), (3, 2, "hce"), (0, 1, ""), (-1, 1, "")] {
            let got = select_gossip_peers(&ids, fanout, seed).concat();
            assert_eq!(got, asked, "{fanout} of round {seed}");
        }
        let mut all = select_gossip_peers(&ids, 99, 1);
        all.sort();
        assert_eq!(all.concat(), "abcdefgh", "more than there are");

        let peer = |(id, endpoint, heartbeat): (&str, &str, i64)| Peer {
            id: id.into(),
            endpoint: endpoint.into(),
            heartbeat,
        };
        let trust = |id: &str| match id {
            "rogue" => 0.1,
            "revoked" => 0.0,
            "just" => 0.5,
            _ => 0.9,
        };
        let known = [peer(("p1", "u1", 1))];
        let (mut one_by_one, mut rumors) = (known.to_vec(), Vec::new());
        for (label, rumor, accepted) in [
            ("the same heartbeat", ("p1", "other", 1), 0),
            ("an older heartbeat", ("p1", "other", 0), 0),
            ("too little trust", ("rogue", "r", 9), 0),
            ("no trust at all", ("revoked", "r", 1), 0),
            ("no name", ("", "x", 9), 0),
            ("a new peer", ("p2", "u2", 1), 1),
            ("just enough trust", ("just", "j", 1), 1),
            ("newer, without an address", ("p1", "", 2), 1),
            ("newer, at another address", ("p2", "u3", 2), 1),
        ] {
            let rumor = peer(rumor);
            let got = merge_peer_set(&mut one_by_one, std::slice::from_ref(&rumor), 0.5, &trust);
            assert_eq!(got, accepted, "{label}");
            rumors.push(rumor);
        }
        let merged = [("p1", "u1", 2), ("p2", "u3", 2), ("just", "j", 1)].map(peer);
        assert_eq!(one_by_one, merged);
        let mut at_once = known.to_vec();
        assert_eq!(merge_peer_set(&mut at_once, &rumors, 0.5, &trust), 4);
        assert_eq!(at_once, merged);
    }
}
