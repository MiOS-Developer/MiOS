// AI-hint: Scores the council's members by their share in each turn and keeps the scores in PostgreSQL over a restart.
// AI-related: usr/lib/mios/agent-pipe/mios_reputation.py, usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/identity/reputation.rs
pub use crate::identity::reputation::PeerReputation;
use crate::{
    app::{App, Part},
    kernel::config::Config,
    memory::pg,
    py,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// The score without any history.
const NEUTRAL: f64 = 0.5;
/// The weight of the newest turn in the score.
const NEWEST: f64 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Record {
    /// 0 to 1
    score: f64,
    /// What the last turn would have lacked without this member.
    delta: f64,
    turns: i64,
}

impl Default for Record {
    fn default() -> Self {
        Record {
            score: NEUTRAL,
            delta: 0.0,
            turns: 0,
        }
    }
}

/// server.py's `_COUNCIL_REPUTATION`. `PeerReputation` keeps its delivery counters in the same table.
#[derive(Default)]
pub struct CouncilReputation(Mutex<HashMap<String, Record>>);

impl Part for CouncilReputation {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

impl CouncilReputation {
    fn records(&self) -> MutexGuard<'_, HashMap<String, Record>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who was scored so far.
    #[cfg(test)]
    pub fn scored(&self) -> Vec<String> {
        self.records().keys().cloned().collect()
    }

    /// The new records of one turn, `answered` naming who gave each contribution.
    fn evaluate<'a>(&self, answered: &[&'a str]) -> Vec<(&'a str, Record)> {
        let mut shares: Vec<(&str, usize)> = Vec::new();
        for member in answered {
            match shares.iter_mut().find(|(known, _)| known == member) {
                Some((_, count)) => *count += 1,
                None => shares.push((member, 1)),
            }
        }
        let total = answered.len();
        let mut records = self.records();
        shares
            .into_iter()
            .map(|(member, count)| {
                let delta = 1.0 - (total - count) as f64 / total as f64;
                let record = records.entry(member.to_owned()).or_default();
                let value = (0.5 + delta).clamp(0.0, 1.0);
                record.score = NEWEST * value + (1.0 - NEWEST) * record.score;
                record.delta = delta;
                record.turns += 1;
                crate::info!(
                    "LOO: peer={member} delta={delta:.4} new_score={:.4}",
                    record.score
                );
                (member, *record)
            })
            .collect()
    }

    /// Replaces all records with these rows, skipping malformed ones.
    fn restore(&self, rows: &[Value]) {
        let read = |row: &Value| {
            let number = |key: &str, absent: f64| row.get(key).map_or(Some(absent), py::float);
            let member = py::str_or_empty(&row["peer_id"]).trim().to_owned();
            let record = Record {
                score: number("score", NEUTRAL)?,
                delta: number("delta", 0.0)?,
                turns: row.get("eval_count").map_or(Some(0), py::int)?,
            };
            let sound = (0.0..=1.0).contains(&record.score)
                && record.delta.is_finite()
                && record.turns >= 0;
            (sound && !member.is_empty()).then_some((member, record))
        };
        *self.records() = rows.iter().filter_map(read).collect();
    }
}

/// Loads the saved scores; without a database every member starts neutral.
pub async fn restore(app: &Arc<App>) {
    if !app.part::<Config>().pg_primary {
        return;
    }
    let sql = "SELECT peer_id, delta, score, eval_count FROM peer_reputation WHERE eval_count > 0";
    let rows = pg::execute(app, sql, &Value::Null).await;
    app.part::<CouncilReputation>()
        .restore(&rows.unwrap_or_default());
}

/// Scores and saves who gave a finished text in a council turn. A score that cannot be saved stays in memory.
pub async fn record(app: &Arc<App>, turn_id: &str, answers: &[(&str, String)]) {
    let answered: Vec<&str> = answers
        .iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(member, _)| *member)
        .collect();
    let records = app.part::<CouncilReputation>().evaluate(&answered);
    if !app.part::<Config>().pg_primary {
        return;
    }
    for (member, record) in records {
        let _ = pg::execute(
            app,
            "INSERT INTO peer_reputation (peer_id, session_id, delta, score, eval_count, ts) \
             VALUES (%(peer_id)s, %(session_id)s, %(delta)s, %(score)s, %(eval_count)s, now()) \
             ON CONFLICT (peer_id) DO UPDATE SET session_id=EXCLUDED.session_id, \
             delta=EXCLUDED.delta, score=EXCLUDED.score, \
             eval_count=peer_reputation.eval_count+1, ts=now()",
            &json!({"peer_id": member, "session_id": turn_id, "delta": record.delta,
                    "score": record.score, "eval_count": record.turns}),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLUMNS: &str = "ALTER TABLE peer_reputation ADD COLUMN IF NOT EXISTS session_id text, \
        ADD COLUMN IF NOT EXISTS delta double precision NOT NULL DEFAULT 0.0, \
        ADD COLUMN IF NOT EXISTS score double precision NOT NULL DEFAULT 0.5, \
        ADD COLUMN IF NOT EXISTS eval_count integer NOT NULL DEFAULT 0";

    #[test]
    fn members_are_scored_and_restored_as_in_python() {
        let council = CouncilReputation::default();
        for (answered, records) in [
            ("a", &[("a", 0.6499999999999999, 1.0, 1)][..]),
            (
                "a b",
                &[
                    ("a", 0.7549999999999999, 0.5, 2),
                    ("b", 0.6499999999999999, 0.5, 1),
                ],
            ),
            (
                "b c a",
                &[
                    ("b", 0.7049999999999998, 0.33333333333333337, 2),
                    ("c", 0.6, 0.33333333333333337, 1),
                    ("a", 0.7784999999999999, 0.33333333333333337, 3),
                ],
            ),
            (
                "a b a",
                &[
                    ("a", 0.8449499999999999, 0.6666666666666667, 4),
                    ("b", 0.7434999999999998, 0.33333333333333337, 3),
                ],
            ),
            ("", &[]),
        ] {
            let answered: Vec<_> = answered.split_whitespace().collect();
            let want: Vec<_> = records
                .iter()
                .map(|&(id, score, delta, turns)| {
                    (
                        id,
                        Record {
                            score,
                            delta,
                            turns,
                        },
                    )
                })
                .collect();
            assert_eq!(council.evaluate(&answered), want, "{answered:?}");
        }
        for _ in 0..50 {
            council.evaluate(&["a", "a", "b"]);
        }
        let score = |id: &str| council.records()[id].score;
        assert_eq!(
            [score("a"), score("b"), score("c")],
            [0.9999999972114797, 0.8333333317177121, 0.6],
            "after many turns"
        );

        let rows = json!([
            {"peer_id": " ok ", "score": "0.25", "delta": null, "eval_count": 1},
            {"peer_id": " ok ", "score": "0.25", "delta": -1, "eval_count": "2"},
            {"peer_id": "defaults"}, {"peer_id": "", "score": 1}, {"peer_id": "high", "score": 1.01},
            {"peer_id": "low", "score": -0.1}, {"peer_id": "nan", "score": "nan"},
            {"peer_id": "inf", "delta": "inf"}, {"peer_id": "neg", "eval_count": -1},
            {"peer_id": "many", "eval_count": "many"}, null, "text",
            {"peer_id": 7, "score": true, "delta": 0.5, "eval_count": 3.9},
        ]);
        council.restore(rows.as_array().unwrap());
        let record = |id: &str, score, delta, turns| {
            (
                id.to_owned(),
                Record {
                    score,
                    delta,
                    turns,
                },
            )
        };
        let kept = [
            record("ok", 0.25, -1.0, 2),
            record("defaults", 0.5, 0.0, 0),
            record("7", 1.0, 0.5, 3),
        ];
        assert_eq!(*council.records(), kept.into(), "restored");
        council.restore(&[]);
        assert_eq!(council.records().len(), 0, "nothing saved");
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn scores_outlive_a_restart_beside_the_delivery_counters() {
        let database = pg::testing::Database::with_schema("council_reputation").await;
        database.client.batch_execute(COLUMNS).await.unwrap();
        database
            .rows("INSERT INTO peer_reputation (peer_id, ok, bad) VALUES ('a', 4, 2), ('only-counted', 1, 0) RETURNING ok")
            .await;
        let app = database.app("", &[]);
        let said = |member: &'static str, text: &str| (member, text.to_owned());
        record(
            &app,
            "t1",
            &[said("a", "x"), said("b", "y"), said("c", " ")],
        )
        .await;
        record(&app, "t2", &[said("a", "x")]).await;
        record(&app, "t3", &[]).await;
        let rows = database
            .rows("SELECT peer_id, session_id, delta, eval_count, ok, bad FROM peer_reputation ORDER BY peer_id")
            .await;
        assert_eq!(
            rows,
            [
                json!({"peer_id": "a", "session_id": "t2", "delta": 1.0, "eval_count": 2, "ok": 4, "bad": 2}),
                json!({"peer_id": "b", "session_id": "t1", "delta": 0.5, "eval_count": 1, "ok": 0, "bad": 0}),
                json!({"peer_id": "only-counted", "session_id": null, "delta": 0.0, "eval_count": 0, "ok": 1, "bad": 0}),
            ]
        );
        let next = database.app("", &[]);
        restore(&next).await;
        let of = |app: &Arc<App>| {
            let part = app.part::<CouncilReputation>();
            let records = part.records();
            let mut scores: Vec<_> = records
                .iter()
                .map(|(id, r)| (id.clone(), r.score))
                .collect();
            scores.sort_by(|a, b| a.0.cmp(&b.0));
            scores
        };
        assert_eq!(of(&next), of(&app), "after a restart");
        assert_eq!(of(&next).len(), 2);
        let off = database.app("", &[("MIOS_PG_BACKEND", "surreal")]);
        restore(&off).await;
        record(&off, "t4", &[said("z", "x")]).await;
        assert_eq!(of(&off).len(), 1, "switched off: only in memory");
        let rows = database
            .rows("SELECT count(*) n FROM peer_reputation")
            .await;
        assert_eq!(rows[0]["n"], 3);
    }
}
