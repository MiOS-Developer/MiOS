// AI-hint: Counts how delegations to each peer agent went, and scores and ranks peers by reliability.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/reputation.py, usr/lib/mios/agent-pipe/mios_pipe/kernel/daemons.py
use crate::{
    app::{App, Part},
    py,
};
use serde_json::{json, Map, Value};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    ok: i64,
    bad: i64,
    streak_bad: i64,
}

/// The score without any history.
const NEUTRAL: f64 = 0.5;
/// What each failure since the last success takes off the score.
const RECENT_PENALTY: f64 = 0.15;

impl Counts {
    fn score(&self) -> f64 {
        if self.ok + self.bad == 0 {
            return NEUTRAL;
        }
        let rate = (self.ok as f64 + 1.0) / ((self.ok + self.bad) as f64 + 2.0);
        (rate - RECENT_PENALTY * self.streak_bad as f64).clamp(0.0, 1.0)
    }
}

/// server.py's `_A2A_REPUTATION`: `app.part::<PeerReputation>()`.
#[derive(Default)]
pub struct PeerReputation {
    /// In the order the peers were first met; there are only a few.
    stats: Mutex<Vec<(String, Counts)>>,
}

/// The counts of `peer`, new ones when it has none.
fn counts_of<'a>(stats: &'a mut Vec<(String, Counts)>, peer: &str) -> &'a mut Counts {
    let at = stats.iter().position(|(known, _)| known == peer);
    let at = at.unwrap_or_else(|| {
        stats.push((peer.to_owned(), Counts::default()));
        stats.len() - 1
    });
    &mut stats[at].1
}

impl Part for PeerReputation {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl PeerReputation {
    fn stats(&self) -> MutexGuard<'_, Vec<(String, Counts)>> {
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn record(&self, peer_id: &str, ok: bool) {
        if peer_id.is_empty() {
            return;
        }
        let mut stats = self.stats();
        let counts = counts_of(&mut stats, peer_id);
        if ok {
            counts.ok += 1;
            counts.streak_bad = 0;
        } else {
            counts.bad += 1;
            counts.streak_bad += 1;
        }
    }

    /// 0 to 1; 0.5 without history.
    pub fn score(&self, peer_id: &str) -> f64 {
        let stats = self.stats();
        let known = stats.iter().find(|(peer, _)| peer == peer_id);
        known.map_or(NEUTRAL, |(_, counts)| counts.score())
    }

    /// Best first; equal scores keep their order.
    pub fn rank(&self, peer_ids: &[String]) -> Vec<String> {
        let mut ranked: Vec<_> = peer_ids.iter().map(|id| (self.score(id), id)).collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        ranked.into_iter().map(|(_, id)| id.clone()).collect()
    }

    /// `{peer: {ok, bad, streak_bad, score}}`
    pub fn snapshot(&self) -> Value {
        let row = |counts: &Counts| {
            let score: f64 = format!("{:.3}", counts.score()).parse().unwrap_or(NEUTRAL);
            json!({
                "ok": counts.ok,
                "bad": counts.bad,
                "streak_bad": counts.streak_bad,
                "score": score,
            })
        };
        let stats = self.stats();
        Value::Object(
            stats
                .iter()
                .map(|(peer, counts)| (peer.clone(), row(counts)))
                .collect::<Map<_, _>>(),
        )
    }

    /// `{peer_id, ok, bad, streak_bad}` rows, sorted by peer.
    pub fn rows(&self) -> Vec<Value> {
        let mut stats = self.stats().clone();
        stats.sort_by(|a, b| a.0.cmp(&b.0));
        stats
            .iter()
            .map(|(peer, counts)| {
                json!({
                    "peer_id": peer,
                    "ok": counts.ok,
                    "bad": counts.bad,
                    "streak_bad": counts.streak_bad,
                })
            })
            .collect()
    }

    /// Replaces all counts with these rows, skipping malformed ones.
    pub fn restore(&self, rows: &[Value]) {
        let read = |row: &Value| {
            let count = |key: &str| match &row[key] {
                value if py::truthy(value) => py::int(value),
                _ => Some(0),
            };
            let peer = py::str_or_empty(&row["peer_id"]).trim().to_owned();
            let counts = Counts {
                ok: count("ok")?,
                bad: count("bad")?,
                streak_bad: count("streak_bad")?,
            };
            (!peer.is_empty()).then_some((peer, counts))
        };
        let mut stats = Vec::new();
        for (peer, counts) in rows.iter().filter_map(read) {
            *counts_of(&mut stats, &peer) = counts;
        }
        *self.stats() = stats;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(peers: &PeerReputation, id: &str, ok: bool, times: usize) {
        (0..times).for_each(|_| peers.record(id, ok));
    }

    #[test]
    fn scores_and_ranks_as_the_python_tracker_does() {
        let peers = PeerReputation::default();
        record(&peers, "", true, 1);
        record(&peers, "p1", true, 5);
        record(&peers, "p1", false, 1);
        record(&peers, "bad", false, 6);
        record(&peers, "one", false, 1);
        assert_eq!(
            peers.snapshot(),
            json!({
                "p1": {"ok": 5, "bad": 1, "streak_bad": 1, "score": 0.6},
                "bad": {"ok": 0, "bad": 6, "streak_bad": 6, "score": 0.0},
                "one": {"ok": 0, "bad": 1, "streak_bad": 1, "score": 0.183},
            })
        );
        let met: Vec<_> = peers
            .snapshot()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(met, ["p1", "bad", "one"]);
        let ids = ["bad", "new", "one", "p1", "new2"].map(String::from);
        assert_eq!(peers.rank(&ids), ["p1", "new", "new2", "one", "bad"]);
        peers.record("p1", true);
        assert_eq!(peers.score("p1"), 7.0 / 9.0);
    }

    #[test]
    fn counts_survive_a_restart_and_bad_rows_are_skipped() {
        let peers = PeerReputation::default();
        record(&peers, "p2", false, 3);
        record(&peers, "p1", true, 2);
        let rows = peers.rows();
        assert_eq!(
            rows[0],
            json!({"peer_id": "p1", "ok": 2, "bad": 0, "streak_bad": 0})
        );
        let next = PeerReputation::default();
        next.record("gone", true);
        next.restore(&rows);
        assert_eq!(next.rows(), rows);
        assert_eq!(next.score("p2"), peers.score("p2"));
        next.restore(&[
            json!({"no_id": 1}),
            json!(null),
            json!("text"),
            json!({"peer_id": "", "ok": 9}),
            json!({"peer_id": "x", "ok": "many"}),
            json!({"peer_id": " ok ", "ok": "2", "bad": null}),
        ]);
        assert_eq!(
            next.rows(),
            [json!({"peer_id": "ok", "ok": 2, "bad": 0, "streak_bad": 0})]
        );
    }
}
