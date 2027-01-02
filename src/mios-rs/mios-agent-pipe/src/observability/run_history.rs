// AI-hint: The ordered history of one task graph run, kept as event rows in PostgreSQL.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/run_history.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/dbwrite.rs
use crate::{app::App, dbwrite::persist_event, memory::pg, py};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Mutex;

/// One stored step of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunEvent {
    pub sequence: i64,
    pub kind: String,
    pub payload: Value,
}

impl RunEvent {
    fn from_row(row: &Value) -> RunEvent {
        let payload = match &row["payload"] {
            Value::String(text) => py::loads(text).unwrap_or_default(),
            payload => payload.clone(),
        };
        let first = |own: &Value, given: &Value| match py::truthy(own) {
            true => own.clone(),
            false => given.clone(),
        };
        RunEvent {
            sequence: py::int(&first(&row["run_seq"], &payload["run_seq"])).unwrap_or(0),
            kind: py::str_or_empty(&first(&payload["event"], &row["kind"])),
            payload,
        }
    }
}

#[derive(Default)]
struct Place {
    /// The number of the last step that is stored.
    sequence: i64,
    /// Whether `sequence` is known. Without it a step could take the number of a stored one.
    known: bool,
}

/// Numbers the steps of a run and stores them one after the other. A step that cannot be stored is reported and left
/// out: the run goes on.
pub struct RunHistory<'a> {
    app: &'a Arc<App>,
    run_id: String,
    session_id: Option<&'a str>,
    place: Mutex<Place>,
}

impl<'a> RunHistory<'a> {
    /// `resume`: the run may have steps already, which are read before the first new one.
    pub fn new(app: &'a Arc<App>, run_id: String, session: Option<&'a str>, resume: bool) -> Self {
        RunHistory {
            app,
            run_id,
            session_id: session.filter(|id| !id.is_empty()),
            place: Mutex::new(Place {
                sequence: 0,
                known: !resume,
            }),
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Whether this can be the id of a run.
    pub fn is_run_id(id: &str) -> bool {
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    }

    /// The stored steps in their order; none when the database does not answer.
    pub async fn load(&self) -> Vec<RunEvent> {
        self.read(&mut *self.place.lock().await).await
    }

    async fn read(&self, place: &mut Place) -> Vec<RunEvent> {
        let sql = "SELECT run_id, run_seq, kind, severity, summary, payload, ts FROM event \
                   WHERE run_id = %(run_id)s ORDER BY run_seq ASC";
        let Some(rows) = pg::execute(self.app, sql, &json!({"run_id": self.run_id})).await else {
            return Vec::new();
        };
        let events: Vec<_> = rows.iter().map(RunEvent::from_row).collect();
        let last = events.iter().map(|event| event.sequence).max();
        place.sequence = last.unwrap_or(place.sequence);
        place.known = true;
        events
    }

    /// Store the next step; `ok` is false for a failure.
    pub async fn append(&self, kind: &str, ok: bool, summary: &str, mut payload: Value) {
        let mut place = self.place.lock().await;
        if !place.known {
            self.read(&mut place).await;
            if !place.known {
                crate::warning!("DAG history sequence unavailable for run {}", self.run_id);
                return;
            }
        }
        let sequence = place.sequence + 1;
        payload["run_id"] = json!(self.run_id);
        payload["run_seq"] = json!(sequence);
        payload["event"] = json!(kind);
        let row = json!({
            "source": "mios-agent-pipe",
            "kind": "swarm_run",
            "severity": if ok { "info" } else { "warning" },
            "summary": py::head(summary, 500),
            "payload": payload,
            "session_id": self.session_id,
            "run_id": self.run_id,
            "run_seq": sequence,
        });
        if persist_event(self.app, &row).await {
            place.sequence = sequence;
        } else {
            crate::warning!(
                "DAG history append was not committed for {}/{sequence}",
                self.run_id
            );
            self.read(&mut place).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_read_from_its_row_and_a_run_has_a_plain_id() {
        let long = "a".repeat(129);
        for (id, valid) in [
            ("a", true),
            ("9f.B_c:d-e", true),
            (&long[1..], true),
            (&long, false),
            ("", false),
            ("a b", false),
            ("a\n", false),
            ("é", false),
            ("a'b", false),
        ] {
            assert_eq!(RunHistory::is_run_id(id), valid, "{id:?}");
        }
        let step = json!({"event": "dag.started", "run_seq": 4});
        for (label, row, sequence, kind, payload) in [
            (
                "a stored row",
                json!({"run_seq": 7, "kind": "swarm_run", "payload": step}),
                7,
                "dag.started",
                &step,
            ),
            (
                "a payload as text",
                json!({"run_seq": null, "kind": "swarm_run", "payload": step.to_string()}),
                4,
                "dag.started",
                &step,
            ),
            (
                "no payload",
                json!({"run_seq": 2, "kind": "other", "payload": null}),
                2,
                "other",
                &Value::Null,
            ),
            (
                "an unreadable payload",
                json!({"kind": "other", "payload": "{"}),
                0,
                "other",
                &Value::Null,
            ),
        ] {
            let want = RunEvent {
                sequence,
                kind: kind.into(),
                payload: payload.clone(),
            };
            assert_eq!(RunEvent::from_row(&row), want, "{label}");
        }
    }

    /// Steps are numbered without a gap, also after a restart and beside another writer.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn steps_are_numbered_over_restarts_and_lost_writes() {
        let database = pg::testing::Database::with_schema("run_history").await;
        let app = database.app("", &[]);
        // The columns of a run, as the schema adds them to an older database.
        let columns = "ALTER TABLE event ADD COLUMN IF NOT EXISTS run_id text, \
            ADD COLUMN IF NOT EXISTS run_seq bigint; CREATE UNIQUE INDEX IF NOT EXISTS event_run_seq \
            ON event (run_id, run_seq) WHERE run_id IS NOT NULL AND run_seq IS NOT NULL";
        let lacking = RunHistory::new(&app, "lacking".into(), None, true);
        let has = database
            .rows("SELECT 1 FROM information_schema.columns WHERE table_name = 'event' AND column_name = 'run_seq'")
            .await;
        if has.is_empty() {
            lacking.append("dag.started", true, "s", json!({})).await;
            assert!(!lacking.place.lock().await.known, "a database without them");
        }
        database.client.batch_execute(columns).await.unwrap();

        let first = RunHistory::new(&app, "r1".into(), Some("chat"), false);
        first
            .append("dag.started", true, "begin", json!({"plan_hash": "h"}))
            .await;
        first
            .append(
                "node.completed",
                false,
                &"é".repeat(600),
                json!({"node_id": "a"}),
            )
            .await;
        // A later run under the same id goes on where the first one ended.
        let second = RunHistory::new(&app, "r1".into(), Some(""), true);
        let found = second.load().await;
        let kinds: Vec<_> = found
            .iter()
            .map(|e| (e.sequence, e.kind.as_str()))
            .collect();
        assert_eq!(kinds, [(1, "dag.started"), (2, "node.completed")]);
        assert_eq!(found[0].payload["plan_hash"], "h");
        second.append("dag.resumed", true, "again", json!({})).await;
        // The first does not know about that step: its own is refused, and the next one has the right number.
        first.append("node.started", true, "lost", json!({})).await;
        first.append("dag.completed", true, "end", json!({})).await;
        // Without having been read first, it looks for its place before it writes.
        let third = RunHistory::new(&app, "r1".into(), None, true);
        third.append("dag.resumed", true, "third", json!({})).await;
        let rows = database
            .rows(
                "SELECT run_seq, kind, severity, length(summary) size, session_id, payload->>'event' step, \
                 payload->>'run_seq' inner_seq FROM event WHERE run_id = 'r1' ORDER BY run_seq",
            )
            .await;
        let want = |seq: i64, severity: &str, size: i64, session: Option<&str>, step: &str| {
            json!({"run_seq": seq, "kind": "swarm_run", "severity": severity, "size": size,
                   "session_id": session, "step": step, "inner_seq": seq.to_string()})
        };
        assert_eq!(
            rows,
            [
                want(1, "info", 5, Some("chat"), "dag.started"),
                want(2, "warning", 500, Some("chat"), "node.completed"),
                want(3, "info", 5, None, "dag.resumed"),
                want(4, "info", 3, Some("chat"), "dag.completed"),
                want(5, "info", 5, None, "dag.resumed"),
            ]
        );
    }
}
