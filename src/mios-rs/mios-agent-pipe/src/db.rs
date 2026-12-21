// AI-hint: Reads and updates of the agent plane: PostgreSQL when it is the primary store, else the older HTTP SQL endpoint.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/db.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs, src/mios-rs/mios-agent-pipe/src/dbwrite.rs
use crate::{
    app::App,
    errors::MiosConfigError,
    kernel::config::{effective_env, ssot_port},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// MIOS_DB_URL, else this machine's `[ports].pgvector`.
pub fn resolve_db_url(app: &App) -> Result<String, MiosConfigError> {
    let url = effective_env(app, "MIOS_DB_URL");
    if !url.is_empty() {
        return Ok(url);
    }
    ssot_port(app, "pgvector", "MIOS_PORTS_PGVECTOR", "MIOS_PORT_PGVECTOR")
        .map(|port| format!("http://localhost:{port}"))
}

/// The endpoint's answer, one `{"result": [...]}` per statement. None when it failed or counts as down, and for
/// every write while PostgreSQL is primary.
pub fn post<'a>(app: &'a Arc<App>, sql: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// `[{"result": rows}]` from PostgreSQL when it is primary and `pg_sql` is given, else what `post` answers.
/// `pg_params` is as in `memory::pg`; null for none.
pub fn read<'a>(
    app: &'a Arc<App>,
    surreal_sql: &'a str,
    pg_sql: Option<&'a str>,
    pg_params: &'a Value,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

pub fn update<'a>(
    app: &'a Arc<App>,
    surreal_sql: &'a str,
    pg_sql: Option<&'a str>,
    pg_params: &'a Value,
) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}
