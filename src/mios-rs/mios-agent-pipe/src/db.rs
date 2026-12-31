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
    async fn the_older_endpoint_gets_the_scoped_statement_and_a_failure_rests_it() {
        let (url, seen) = endpoint(200, r#"[{"result":[1]}]"#).await;
        let env = [
            ("MIOS_DB_URL", url.as_str()),
            ("MIOS_PG_BACKEND", "other"),
            ("MIOS_DB_PASS", "p"),
            ("MIOS_DB_NS", "n"),
        ];
        let app = App::for_test("", &env);
        let none = Value::Null;
        assert_eq!(post(&app, "  ").await, None);
        let read = read(&app, "SELECT 1", Some("SELECT 2"), &none).await;
        assert_eq!(read, Some(json!([{ "result": [1] }])));
        update(&app, "UPDATE a SET b = 1", None, &none).await;
        let auth = "Basic cm9vdDpw".to_owned(); // root:p
        assert_eq!(
            *seen.lock().unwrap(),
            [
                (auth.clone(), "USE NS n DB mios; SELECT 1".to_owned()),
                (auth, "USE NS n DB mios; UPDATE a SET b = 1".to_owned())
            ]
        );

        for (status, body) in [(500, "[]"), (200, "no json")] {
            let (url, seen) = endpoint(status, body).await;
            let app = App::for_test("", &[("MIOS_DB_URL", &url), ("MIOS_PG_BACKEND", "other")]);
            assert_eq!(post(&app, "SELECT 1").await, None);
            assert_eq!(post(&app, "SELECT 1").await, None);
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn with_postgresql_primary_no_write_reaches_the_older_endpoint() {
        let (url, seen) = endpoint(200, "[]").await;
        let app = App::for_test("", &[("MIOS_DB_URL", &url)]);
        for sql in ["CREATE a", " update a", "delete a", "INSERT a", "RELATE a"] {
            assert_eq!(post(&app, sql).await, None);
        }
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(post(&app, "SELECT 1").await, Some(json!([])));
    }

    #[test]
    fn the_address_is_the_override_else_the_configured_port() {
        let url = |toml: &str, env: &[(&str, &str)]| resolve_db_url(&App::for_test(toml, env));
        let toml = "[ports]\npgvector = 5\nstack_id = 1";
        assert_eq!(url(toml, &[]).unwrap(), "http://localhost:10005");
        let env = [
            ("MIOS_DB_URL", "${MIOS_X}"),
            ("MIOS_PORTS_PGVECTOR", "70000"),
            ("MIOS_PORT_PGVECTOR", "7"),
        ];
        assert_eq!(url(toml, &env).unwrap(), "http://localhost:7");
        assert_eq!(
            url("", &[("MIOS_DB_URL", " http://h ")]).unwrap(),
            "http://h"
        );
        assert!(url("", &[]).is_err());
        for text in ["abc", "${PG}", "  "] {
            assert!(
                url(toml, &[("MIOS_PORTS_PGVECTOR", text)]).is_err(),
                "{text:?}"
            );
        }
        assert!(url(toml, &[("MIOS_PORTS_PGVECTOR", "")]).is_ok());
        let text = ("MIOS_PORTS_PGVECTOR", "abc");
        let other = ("MIOS_PORT_PGVECTOR", "7");
        assert_eq!(url(toml, &[text, other]).unwrap(), "http://localhost:7");
    }
}
