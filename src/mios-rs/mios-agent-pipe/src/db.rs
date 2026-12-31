// AI-hint: Reads and updates of the agent plane: PostgreSQL when it is the primary store, else the older HTTP SQL endpoint.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/db.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs, src/mios-rs/mios-agent-pipe/src/dbwrite.rs
use crate::{
    app::{App, Part},
    errors::MiosConfigError,
    http,
    kernel::config::{effective_env, env_set, env_str, ssot_port, Config},
    memory::pg,
    py,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const TIMEOUT_S: f64 = 3.0;
const BACKOFF: Duration = Duration::from_secs(30);

/// The older SQL endpoint, and until when it counts as down.
struct Endpoint {
    /// None without a configured port.
    url: Option<String>,
    auth: String,
    /// Put before every statement: which database it is for.
    scope: String,
    down_until: Mutex<Option<Instant>>,
}

impl Part for Endpoint {
    fn build(app: &App) -> Self {
        let login = format!(
            "{}:{}",
            env_str(app, "MIOS_DB_USER", "root"),
            env_str(app, "MIOS_DB_PASS", "root")
        );
        Endpoint {
            url: resolve_db_url(app).ok().map(|url| url + "/sql"),
            auth: format!("Basic {}", STANDARD.encode(login)),
            scope: format!(
                "USE NS {} DB {}; ",
                env_str(app, "MIOS_DB_NS", "mios"),
                env_str(app, "MIOS_DB_DB", "mios")
            ),
            down_until: Mutex::default(),
        }
    }
}

impl Endpoint {
    fn down_until(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    async fn ask(&self, sql: &str) -> Option<Value> {
        let answer = http::Request::new("POST", self.url.as_deref()?)
            .header("Authorization", &self.auth)
            .header("Accept", "application/json")
            .body(format!("{}{sql}", self.scope))
            .timeout(TIMEOUT_S)
            .send()
            .await
            .ok()?;
        if answer.status != 200 {
            return None;
        }
        answer.json().await.ok()
    }
}

fn pg_primary(app: &App) -> bool {
    app.part::<Config>().pg_primary
}

/// MIOS_DB_URL, else this machine's `[ports].pgvector`. A port variable that is not a number is refused, unless the
/// other one gives a port: the configured port may not be the one that was meant.
pub fn resolve_db_url(app: &App) -> Result<String, MiosConfigError> {
    let url = effective_env(app, "MIOS_DB_URL");
    if !url.is_empty() {
        return Ok(url);
    }
    let number = |name| py::int(&Value::String(effective_env(app, name)));
    // Blanks and a placeholder that was never filled in are no number either: the login reads the variable as it is.
    if env_set(app, "MIOS_PORTS_PGVECTOR").is_some()
        && number("MIOS_PORTS_PGVECTOR").is_none()
        && !number("MIOS_PORT_PGVECTOR").is_some_and(|port| (1..=65535).contains(&port))
    {
        return Err(MiosConfigError::new(
            "MIOS_PORTS_PGVECTOR is not a number",
            "ports",
            "pgvector",
            "give MIOS_PORTS_PGVECTOR a TCP port, or unset it to use [ports].pgvector",
        ));
    }
    ssot_port(app, "pgvector", "MIOS_PORTS_PGVECTOR", "MIOS_PORT_PGVECTOR")
        .map(|port| format!("http://localhost:{port}"))
}

/// The endpoint's answer, one `{"result": [...]}` per statement. None when it failed or counts as down, and for
/// every write while PostgreSQL is primary.
pub fn post<'a>(app: &'a Arc<App>, sql: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let first = sql.split_whitespace().next()?.to_uppercase();
        if pg_primary(app)
            && matches!(
                first.as_str(),
                "CREATE" | "UPDATE" | "DELETE" | "INSERT" | "RELATE"
            )
        {
            return None;
        }
        let endpoint = app.part::<Endpoint>();
        if endpoint
            .down_until()
            .is_some_and(|until| Instant::now() < until)
        {
            return None;
        }
        let answer = endpoint.ask(sql).await;
        if answer.is_none() {
            *endpoint.down_until() = Some(Instant::now() + BACKOFF);
        }
        answer
    })
}

/// `[{"result": rows}]` from PostgreSQL when it is primary and `pg_sql` is given, else what `post` answers.
/// `pg_params` is as in `memory::pg`; null for none.
pub fn read<'a>(
    app: &'a Arc<App>,
    surreal_sql: &'a str,
    pg_sql: Option<&'a str>,
    pg_params: &'a Value,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        match pg_sql.filter(|sql| !sql.is_empty() && pg_primary(app)) {
            Some(sql) => {
                let rows = pg::execute(app, sql, pg_params).await;
                Some(json!([{ "result": rows.unwrap_or_default() }]))
            }
            None => post(app, surreal_sql).await,
        }
    })
}

/// The rows of the last statement in an answer of `read`; none when it failed or holds no list.
pub fn rows(answer: Option<Value>) -> Vec<Value> {
    let Some(Value::Array(mut statements)) = answer else {
        return Vec::new();
    };
    let last = statements.pop().unwrap_or_default();
    last["result"].as_array().cloned().unwrap_or_default()
}

pub fn update<'a>(
    app: &'a Arc<App>,
    surreal_sql: &'a str,
    pg_sql: Option<&'a str>,
    pg_params: &'a Value,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        match pg_sql.filter(|sql| !sql.is_empty() && pg_primary(app)) {
            Some(sql) => drop(pg::execute(app, sql, pg_params).await),
            None => drop(post(app, surreal_sql).await),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, http::HeaderMap, routing::post as on_post, Router};

    type Seen = Arc<Mutex<Vec<(String, String)>>>;
    type Env<'a> = &'a [(&'a str, &'a str)];

    async fn endpoint(status: u16, body: &'static str) -> (String, Seen) {
        let seen = Seen::default();
        let app = Router::new()
            .route(
                "/sql",
                on_post(
                    move |State(seen): State<Seen>, headers: HeaderMap, sql: String| async move {
                        let auth = headers["authorization"].to_str().unwrap().to_owned();
                        seen.lock().unwrap().push((auth, sql));
                        (axum::http::StatusCode::from_u16(status).unwrap(), body)
                    },
                ),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    #[tokio::test]
    async fn statements_reach_the_endpoint_scoped_unless_postgresql_is_primary() {
        let none = Value::Null;
        // PostgreSQL gives no answer in this test.
        let app = |url: &str, backend: &str| {
            let env = [
                ("MIOS_DB_URL", url),
                ("MIOS_PG_BACKEND", backend),
                ("MIOS_DB_PASS", "p"),
                ("MIOS_DB_NS", "ns1"),
                ("MIOS_DB_DB", "db1"),
                ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
                ("MIOS_PORTS_PGVECTOR", "1"),
            ];
            App::for_test("", &env)
        };
        let (url, seen) = endpoint(200, r#"[{"result":[1]}]"#).await;
        let answer = Some(json!([{ "result": [1] }]));
        let sent = || {
            let sent = std::mem::take(&mut *seen.lock().unwrap());
            let sent = sent.into_iter().map(|(auth, sql)| {
                assert_eq!(auth, "Basic cm9vdDpw"); // root:p
                sql.strip_prefix("USE NS ns1 DB db1; ").unwrap().to_owned()
            });
            sent.collect::<Vec<_>>()
        };

        let other = app(&url, "other");
        assert_eq!(post(&other, "").await, None);
        assert_eq!(post(&other, "  ").await, None);
        assert_eq!(
            read(&other, "SELECT 1", Some("SELECT 2"), &none).await,
            answer
        );
        update(&other, "UPDATE a SET b = 1", None, &none).await;
        assert_eq!(sent(), ["SELECT 1", "UPDATE a SET b = 1"]);

        let primary = app(&url, "postgres");
        for sql in [
            "CREATE a",
            " update a",
            "Delete a",
            "INSERT a",
            "relate a->b->c",
        ] {
            assert_eq!(post(&primary, sql).await, None, "{sql}");
            update(&primary, sql, None, &none).await;
        }
        let empty = Some(json!([{ "result": [] }]));
        assert_eq!(
            read(&primary, "SELECT 1", Some("SELECT 2"), &none).await,
            empty
        );
        update(&primary, "SELECT 1", Some("UPDATE a SET b = 1"), &none).await;
        assert_eq!(sent(), [""; 0]);
        for pg_sql in [None, Some("")] {
            assert_eq!(read(&primary, "SELECT 1", pg_sql, &none).await, answer);
            assert_eq!(sent(), ["SELECT 1"], "{pg_sql:?}");
        }

        // Without settings PostgreSQL is primary, and the names and the login have their defaults.
        let plain = App::for_test("", &[("MIOS_DB_URL", &url)]);
        assert_eq!(post(&plain, "CREATE a").await, None);
        assert_eq!(post(&plain, "SELECT 1").await, answer);
        let root = "Basic cm9vdDpyb290".to_owned(); // root:root
        let asked = [(root, "USE NS mios DB mios; SELECT 1".to_owned())];
        assert_eq!(*seen.lock().unwrap(), asked, "defaults");

        // A failure rests the endpoint for half a minute.
        for (status, body) in [(503, "[]"), (500, "[]"), (200, "no json"), (0, "refused")] {
            let (url, seen) = match status {
                0 => ("http://127.0.0.1:1".to_owned(), Seen::default()),
                _ => endpoint(status, body).await,
            };
            let app = app(&url, "other");
            for _ in 0..2 {
                assert_eq!(post(&app, "SELECT 1").await, None, "{status} {body}");
            }
            let asked = usize::from(status != 0);
            assert_eq!(seen.lock().unwrap().len(), asked, "{status} {body}");
            let rest = app.part::<Endpoint>().down_until().unwrap() - Instant::now();
            assert!(
                rest > BACKOFF - Duration::from_secs(5) && rest <= BACKOFF,
                "{rest:?}"
            );
        }
    }

    #[test]
    fn the_address_is_the_override_else_the_configured_port() {
        let (url, port, older) = ("MIOS_DB_URL", "MIOS_PORTS_PGVECTOR", "MIOS_PORT_PGVECTOR");
        let ports = "[ports]\npgvector = 5\nstack_id = 1";
        #[rustfmt::skip]
        let cases: [(&str, Env, Option<&str>); 16] = [
            ("[ports]\npgvector = 9601", &[], Some("http://localhost:9601")),
            (ports, &[], Some("http://localhost:10005")),
            (ports, &[(url, "${MIOS_X}"), (port, "70000"), (older, "7")], Some("http://localhost:7")),
            (ports, &[(url, "${MIOS_DB_URL}")], Some("http://localhost:10005")),
            (ports, &[(port, "9617")], Some("http://localhost:9617")),
            (ports, &[(older, "9610")], Some("http://localhost:9610")),
            (ports, &[(port, "9620"), (older, "9610")], Some("http://localhost:9620")),
            (ports, &[(url, " http://h:9630 "), (port, "9620"), (older, "9610")], Some("http://h:9630")),
            ("", &[(url, "http://h")], Some("http://h")),
            (ports, &[(port, "")], Some("http://localhost:10005")),
            (ports, &[(port, "abc"), (older, "7")], Some("http://localhost:7")),
            // The login reads this variable too, and would stop at each of these.
            (ports, &[(port, "abc")], None),
            (ports, &[(port, "${PG}")], None),
            (ports, &[(port, "  ")], None),
            ("", &[], None),
            ("", &[(port, "99999"), (older, "notaport")], None),
        ];
        for (toml, env, expected) in cases {
            let got = resolve_db_url(&App::for_test(toml, env)).ok();
            assert_eq!(got.as_deref(), expected, "{toml:?} {env:?}");
        }
    }
}
