// AI-hint: Follows changes of stored documents: listens for PostgreSQL's notifications, has the memory clean-up look at each change once, and keeps a receipt for it.
// AI-related: usr/lib/mios/agent-pipe/mios_pg_events.py, usr/lib/mios/agent-pipe/server.py, usr/share/mios/postgres/schema-init.sql, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs, src/mios-rs/mios-agent-pipe/src/memory/pg.rs
//! A trigger writes an `event` row for each change and notifies with its number. The rows without a receipt are the work
//! that is left, so a notification that got lost costs nothing: whoever starts to listen first does what is left.
use crate::{
    app::App,
    kernel::{config::Config, daemons::consolidate_memory_sweep_once},
    memory::pg,
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    error::Error,
    future::{pending, poll_fn},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};
use tokio_postgres::{AsyncMessage, NoTls};

const CHANNEL: &str = "mios_document_mutations";
/// PostgreSQL itself refuses to send as much.
const PAYLOAD_BYTES: usize = 8000;
/// How long the driver of the Python service tried to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(130);
/// A change that took longer is worth a line in the log.
const SLOW: Duration = Duration::from_millis(50);

/// Listens until its task is cancelled. With consolidation switched off it only does what is left, once.
pub fn listen<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !app.part::<Config>().memory_consolidate_enabled {
            crate::info!("EventBus: disabled; using direct dispatch fallback");
            return dispatch_pending(app).await;
        }
        let mut attempt = 0;
        loop {
            let why = listen_once(app, &mut attempt).await;
            let delay = backoff(attempt);
            crate::warning!(
                "EventBus: PG LISTEN unavailable ({why}); direct fallback + backoff {:.2}s",
                delay.as_secs_f64()
            );
            dispatch_pending(app).await;
            attempt += 1;
            sleep(delay).await;
        }
    })
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(250 << attempt.min(20)).min(Duration::from_secs(30))
}

/// One connection of its own, until it ends; says why. `attempt` is 0 again once it listens.
async fn listen_once(app: &Arc<App>, attempt: &mut u32) -> String {
    let reason = |e: tokio_postgres::Error| match e.source() {
        Some(cause) => format!("{e}: {cause}"),
        None => e.to_string(),
    };
    let own = app.clone();
    // Reads files, and on an installed system asks for the name of this account.
    let config = match tokio::task::spawn_blocking(move || pg::dsn(&own)).await {
        // The driver's own message may quote the address, which can hold a password.
        Ok(Ok(dsn)) => match dsn.parse::<tokio_postgres::Config>() {
            Ok(config) => config,
            Err(_) => return "the PostgreSQL address cannot be read".into(),
        },
        Ok(Err(why)) => return why,
        Err(why) => return why.to_string(),
    };
    let (client, mut connection) = match timeout(CONNECT_TIMEOUT, config.connect(NoTls)).await {
        Ok(Ok(connected)) => connected,
        Ok(Err(why)) => return reason(why),
        Err(_) => return "no answer in time".into(),
    };
    // Nothing moves on the connection unless it is asked for the next message. While a change is dealt with, further
    // notifications therefore wait at the server and not in this process.
    let mut messages = async || poll_fn(|cx| connection.poll_message(cx)).await;
    let listen = format!("LISTEN {CHANNEL}");
    let ready = tokio::select! {
        ready = client.batch_execute(&listen) => ready.map_err(reason),
        // What is notified this early is still without a receipt below.
        ended = async {
            loop {
                match messages().await {
                    Some(Ok(_)) => {}
                    Some(Err(why)) => break reason(why),
                    // The statement knows why.
                    None => pending().await,
                }
            }
        } => Err(ended),
    };
    if let Err(why) = ready {
        return why;
    }
    crate::info!("EventBus: listening on channels {CHANNEL}");
    dispatch_pending(app).await;
    *attempt = 0;
    loop {
        match messages().await {
            Some(Ok(AsyncMessage::Notification(change))) => {
                let started = Instant::now();
                if let Some(id) = event_id(change.payload()) {
                    dispatch(app, id).await;
                }
                let took = started.elapsed();
                if took > SLOW {
                    crate::warning!(
                        "EventBus: handler latency {:.1} ms > SLA {:.1} ms",
                        took.as_secs_f64() * 1000.0,
                        SLOW.as_secs_f64() * 1000.0
                    );
                }
            }
            Some(Ok(_)) => {}
            Some(Err(why)) => return reason(why),
            None => return "PG LISTEN stream closed".into(),
        }
    }
}

/// The number of the `event` row a notification is about. Anybody with a login can notify, so it may hold anything.
fn event_id(payload: &str) -> Option<i64> {
    let sized = Some(payload).filter(|text| text.len() <= PAYLOAD_BYTES)?;
    py::int(py::loads(sized).ok()?.get("event_id")?).filter(|id| *id > 0)
}

/// Every change without a receipt, oldest first.
async fn dispatch_pending(app: &Arc<App>) {
    let mut last = 0;
    loop {
        let rows = pg::execute(
            app,
            "SELECT e.id FROM event e WHERE e.kind = 'document_mutation' \
             AND e.id > %(after)s \
             AND NOT EXISTS (SELECT 1 FROM document_mutation_receipt r WHERE r.event_id = e.id) \
             ORDER BY e.id LIMIT 100",
            &json!({"after": last}),
        )
        .await
        .unwrap_or_default();
        if rows.is_empty() {
            return;
        }
        for id in rows.iter().filter_map(|row| row["id"].as_i64()) {
            last = last.max(id);
            dispatch(app, id).await;
        }
    }
}

/// Deals with one change, unless it has its receipt.
async fn dispatch(app: &Arc<App>, id: i64) {
    let found = async |sql: &str| {
        let rows = pg::execute(app, sql, &json!({"id": id})).await;
        rows.unwrap_or_default().into_iter().next()
    };
    let source = "SELECT payload FROM event WHERE id = %(id)s AND kind = 'document_mutation'";
    let receipt = "SELECT event_id FROM document_mutation_receipt WHERE event_id = %(id)s";
    let Some(row) = found(source).await else {
        return;
    };
    if found(receipt).await.is_some() {
        return;
    }
    let decision =
        if is_knowledge(&row["payload"]) && app.part::<Config>().memory_consolidate_enabled {
            consolidate_memory_sweep_once(app).await
        } else {
            json!({"observed": true, "consolidation": "disabled_or_not_applicable"})
        };
    pg::execute(
        app,
        "INSERT INTO document_mutation_receipt (event_id, subscriber, decision) \
         VALUES (%(id)s, 'agent-pipe-memory-coordinator', %(decision)s::jsonb) \
         ON CONFLICT (event_id) DO NOTHING",
        &json!({"id": id, "decision": py::json(&decision).dumps(true, true)}),
    )
    .await;
}

/// Whether a change was one of the `knowledge` table. The payload may be the text of an object.
fn is_knowledge(payload: &Value) -> bool {
    let read = payload.as_str().and_then(|text| py::loads(text).ok());
    read.as_ref().unwrap_or(payload)["table"] == "knowledge"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ctx, memory::pg::testing::Database};

    #[test]
    fn notifications_payloads_and_waits_are_read_as_by_the_python() {
        let long = |id: &str| format!("{{\"pad\": \"{}\", \"event_id\": {id}}}", "x".repeat(8000));
        for (payload, id) in [
            (
                r#"{"table": "knowledge", "op": "INSERT", "event_id": 7}"#,
                Some(7),
            ),
            (r#"{"event_id": " 12 "}"#, Some(12)),
            (r#"{"event_id": 12.7}"#, Some(12)),
            (r#"{"event_id": true}"#, Some(1)),
            (r#"{"event_id": 5, "event_id": 6}"#, Some(6)),
            (r#"{"event_id": 0}"#, None),
            (r#"{"event_id": -1}"#, None),
            (r#"{"event_id": "x"}"#, None),
            (r#"{"event_id": null}"#, None),
            (r#"{"event_id": [1]}"#, None),
            (r#"{"event_id": NaN}"#, None),
            (r#"{"event_id": Infinity}"#, None),
            (&"[".repeat(7999), None),
            (r#"{"table": "knowledge", "id": "7"}"#, None),
            ("{not-valid-json", None),
            ("[1, 2, 3]", None),
            ("7", None),
            ("", None),
            (&long("7"), None),
        ] {
            assert_eq!(event_id(payload), id, "{payload:.60}");
        }
        for (payload, yes) in [
            (json!({"table": "knowledge"}), true),
            (json!(r#"{"table": "knowledge"}"#), true),
            (json!({"table": "agent_memory"}), false),
            (json!({"table": ["knowledge"]}), false),
            (json!("knowledge"), false),
            (json!("[1]"), false),
            (json!([1]), false),
            (json!(5), false),
            (Value::Null, false),
        ] {
            assert_eq!(is_knowledge(&payload), yes, "{payload}");
        }
        let waits: Vec<_> = [0, 1, 2, 6, 7, 40].map(|n| backoff(n).as_secs_f64()).into();
        assert_eq!(waits, [0.25, 0.5, 1.0, 16.0, 30.0, 30.0]);
    }

    /// Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn no_broadcast_carries_a_password_hash() {
        let database = Database::with_schema("pg_broadcast").await;
        let app = database.app("", &[]);
        let config: tokio_postgres::Config = pg::dsn(&app).unwrap().parse().unwrap();
        let (client, mut connection) = config.connect(NoTls).await.unwrap();
        let heard = tokio::spawn(async move {
            let mut heard = Vec::new();
            while let Some(Ok(message)) = poll_fn(|cx| connection.poll_message(cx)).await {
                if let AsyncMessage::Notification(change) = message {
                    if change.payload() == "end" {
                        break;
                    }
                    heard.push(change.payload().to_owned());
                }
            }
            heard
        });
        client
            .batch_execute("LISTEN mios_agent_events")
            .await
            .unwrap();
        // The second write has the shared trigger function on the table of the logins, where the shipped schema has none.
        let hash = "$6$salt$hunter2";
        let write = format!(
            "INSERT INTO account (name, uid, password_hash) VALUES ('anna', 2001, '{hash}'); \
             CREATE TRIGGER told AFTER UPDATE ON account FOR EACH ROW \
               EXECUTE FUNCTION mios_notify_table_change(''); \
             UPDATE account SET password_hash = '{hash}2'; NOTIFY mios_agent_events, 'end'"
        );
        database.client.batch_execute(&write).await.unwrap();
        let heard = heard.await.unwrap();
        assert_eq!(heard.len(), 1, "one broadcast for the update: {heard:?}");
        let sent: Value = serde_json::from_str(&heard[0]).unwrap();
        let keys: Vec<_> = sent.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["table", "op", "id", "status", "ts"]);
        assert_eq!(sent["table"], "account");
        assert!(!heard[0].contains("$6$"), "{heard:?}");
    }

    /// Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn each_change_gets_one_receipt_and_a_lost_session_is_replaced() {
        let database = Database::with_schema("pg_events").await;
        let run = async |sql: &str| database.client.batch_execute(sql).await.expect(sql);
        run(
            "CREATE TABLE IF NOT EXISTS document_mutation_receipt (event_id bigint PRIMARY KEY \
               REFERENCES event (id) ON DELETE CASCADE, subscriber text NOT NULL, decision jsonb NOT NULL, \
               processed_at timestamptz NOT NULL DEFAULT now()); \
             ALTER TABLE knowledge DISABLE TRIGGER USER; \
             INSERT INTO knowledge (q, answer) VALUES ('a', '1'), ('A', '2'); \
             INSERT INTO event (kind, severity, payload) \
               SELECT 'document_mutation', 'info', '{\"table\": \"agent_memory\"}' FROM generate_series(1, 101); \
             INSERT INTO event (kind, severity, payload) VALUES \
               ('document_mutation', 'info', '{\"table\": \"knowledge\"}'), \
               ('document_mutation', 'info', '\"no json\"'), ('other', 'info', '{\"table\": \"knowledge\"}')",
        )
        .await;
        const RECEIPTS: &str = "SELECT count(*) FROM document_mutation_receipt";
        const SESSIONS: &str =
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                                AND query = 'LISTEN mios_document_mutations'";
        let app = database.app("[memory]\nconsolidate = false", &[]);
        run("DELETE FROM event WHERE id = 1").await;
        listen(&app).await;
        let decisions = "SELECT decision::text FROM document_mutation_receipt GROUP BY 1";
        let seen = database.rows(decisions).await;
        let skipped = r#"{"observed": true, "consolidation": "disabled_or_not_applicable"}"#;
        assert_eq!(seen, [json!({"decision": skipped})]);
        database.until(RECEIPTS, 102).await;
        database.until(SESSIONS, 0).await;

        run("DELETE FROM document_mutation_receipt WHERE event_id > 100").await;
        let app = database.app("", &[]);
        let own = app.clone();
        let listener = ctx::spawn_owned(async move { listen(&own).await });
        database.until(RECEIPTS, 102).await;
        database.until(SESSIONS, 1).await;
        let notify = "INSERT INTO event (kind, severity, payload) \
                        VALUES ('document_mutation', 'info', '{\"table\": \"knowledge\"}'); \
                      SELECT pg_notify('mios_document_mutations', 'nothing'); \
                      SELECT pg_notify('mios_document_mutations', json_build_object('event_id', max(id))::text) \
                        FROM event, generate_series(1, 2)";
        run(notify).await;
        database.until(RECEIPTS, 103).await;
        run("SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE query = 'LISTEN mios_document_mutations' AND datname = current_database()")
        .await;
        run(notify).await;
        database.until(RECEIPTS, 104).await;
        let swept = "SELECT event_id, decision::text FROM document_mutation_receipt \
                     WHERE decision ? 'merged' ORDER BY event_id";
        let row = |id: i64, count: u8| {
            let decision = format!(r#"{{"groups": {count}, "merged": {count}, "skipped": 0}}"#);
            json!({"event_id": id, "decision": decision})
        };
        let seen = database.rows(swept).await;
        assert_eq!(seen, [row(102, 1), row(105, 0), row(106, 0)]);
        database.until(SESSIONS, 1).await;

        // A change that has its receipt and a row of another kind bring no new sweep. The last one says both are done.
        let last = "INSERT INTO event (kind, severity, payload) \
                      VALUES ('document_mutation', 'info', '{\"table\": \"agent_memory\"}'); \
                    SELECT pg_notify('mios_document_mutations', json_build_object('event_id', max(id))::text) FROM event";
        run(last).await;
        // From here on the new session surely listens.
        database.until(RECEIPTS, 105).await;
        run(&format!(
            "INSERT INTO knowledge (q, answer) VALUES ('b', '1'), ('B', '2'); \
             SELECT pg_notify('mios_document_mutations', '{{\"event_id\": 106}}'); \
             SELECT pg_notify('mios_document_mutations', '{{\"event_id\": 104}}'); {last}"
        ))
        .await;
        database.until(RECEIPTS, 106).await;
        let kept = "SELECT count(*) AS n, (SELECT string_agg(DISTINCT subscriber, ',') \
                      FROM document_mutation_receipt) AS by FROM knowledge WHERE lower(q) = 'b'";
        let by = json!({"n": 2, "by": "agent-pipe-memory-coordinator"});
        assert_eq!(database.rows(kept).await, [by]);
        drop(listener);
        database.until(SESSIONS, 0).await;
    }
}
