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

    /// A tracker with these delegations, `+` for one that worked and `-` for one that failed.
    fn tracker(histories: &[(&str, &str)]) -> PeerReputation {
        let peers = PeerReputation::default();
        for (id, outcomes) in histories {
            outcomes.chars().for_each(|c| peers.record(id, c == '+'));
        }
        peers
    }

    fn row(id: &str, ok: i64, bad: i64, streak_bad: i64) -> Value {
        json!({"peer_id": id, "ok": ok, "bad": bad, "streak_bad": streak_bad})
    }

    #[test]
    fn peers_are_scored_ranked_and_restored_as_in_python() {
        let steady = "+".repeat(20);
        let (failing, forgiven) = (format!("{steady}---"), format!("{steady}---+"));
        for (label, id, outcomes, counts, score) in [
            ("unknown", "p", "", None, 0.5),
            ("no name", "", "+", None, 0.5),
            (
                "one failure",
                "p",
                "-",
                Some((0, 1, 1)),
                0.18333333333333332,
            ),
            (
                "failed only at first",
                "p",
                "-++++++++",
                Some((8, 1, 0)),
                0.8181818181818182,
            ),
            ("never works", "p", "--------", Some((0, 8, 8)), 0.0),
            (
                "always works",
                "p",
                &steady,
                Some((20, 0, 0)),
                0.9545454545454546,
            ),
            ("fails lately", "p", &failing, Some((20, 3, 3)), 0.39),
            (
                "works again",
                "p",
                &forgiven,
                Some((21, 3, 0)),
                0.8461538461538461,
            ),
            (
                "three good, one bad",
                "p",
                "+++-",
                Some((3, 1, 1)),
                0.5166666666666666,
            ),
            (
                "then a good one",
                "p",
                "+++++-+",
                Some((6, 1, 0)),
                7.0 / 9.0,
            ),
        ] {
            let peers = tracker(&[(id, outcomes)]);
            assert_eq!(peers.score(id), score, "{label}: score");
            assert_eq!(peers.score("nobody"), 0.5, "{label}: another peer");
            let rows: Vec<_> = counts
                .into_iter()
                .map(|(ok, bad, streak)| row(id, ok, bad, streak))
                .collect();
            assert_eq!(peers.rows(), rows, "{label}: counts");
        }

        let mixed = [("p1", "+++++-"), ("bad", "------"), ("one", "-")];
        let extremes = [("reliable", "++++++++++"), ("flaky", "----------")];
        for (label, histories, given, best_first) in [
            ("nothing", &[][..], &[][..], &[][..]),
            (
                "no history keeps the order",
                &[],
                &["a", "b", "c", "d"],
                &["a", "b", "c", "d"],
            ),
            (
                "new ones in the middle",
                &extremes,
                &["flaky", "reliable", "fresh"],
                &["reliable", "fresh", "flaky"],
            ),
            (
                "equal ones keep their order",
                &mixed,
                &["bad", "new", "one", "p1", "new2"],
                &["p1", "new", "new2", "one", "bad"],
            ),
        ] {
            let given: Vec<_> = given.iter().map(|id| id.to_string()).collect();
            assert_eq!(tracker(histories).rank(&given), best_first, "rank: {label}");
        }
        // Compared as text, because the peers stand in the order they were met.
        assert_eq!(
            tracker(&mixed).snapshot().to_string(),
            concat!(
                r#"{"p1":{"ok":5,"bad":1,"streak_bad":1,"score":0.6},"#,
                r#""bad":{"ok":0,"bad":6,"streak_bad":6,"score":0.0},"#,
                r#""one":{"ok":0,"bad":1,"streak_bad":1,"score":0.183}}"#
            ),
            "snapshot"
        );

        let before = tracker(&[("p2", "---"), ("p1", "+++++-"), ("p0", "++")]);
        let sorted = vec![row("p0", 2, 0, 0), row("p1", 5, 1, 1), row("p2", 0, 3, 3)];
        assert_eq!(before.rows(), sorted, "rows are sorted");
        let malformed = [
            json!({"no_id": 1}),
            json!(null),
            json!("text"),
            json!({"peer_id": "", "ok": 9}),
            json!({"peer_id": "x", "ok": "many"}),
            json!({"peer_id": " ok ", "ok": "2", "bad": null}),
        ];
        for (label, stored, kept) in [
            ("a restart", &sorted[..], &sorted[..]),
            ("malformed rows", &malformed, &[row("ok", 2, 0, 0)]),
            ("nothing", &[], &[]),
        ] {
            let after = tracker(&[("gone", "+")]);
            after.restore(stored);
            assert_eq!(after.rows(), kept, "restore: {label}");
        }
        let after = tracker(&[]);
        after.restore(&sorted);
        for id in ["p0", "p1", "p2"] {
            assert_eq!(after.score(id), before.score(id), "restored score of {id}");
        }
    }
}
