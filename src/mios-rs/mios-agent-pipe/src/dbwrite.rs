// AI-hint: Writes of the agent plane: builds the signed, audit-stamped CREATE statement of a row and mirrors the row to PostgreSQL in the background.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/dbwrite.py, src/mios-rs/mios-agent-pipe/src/db.rs, src/mios-rs/mios-agent-pipe/src/memory/pg.rs
use crate::{app::App, ctx};
use serde_json::Value;
use std::{future::Future, sync::Arc};

/// Run a write in the background. Without a running async runtime it is dropped, as in Python.
pub fn db_fire<F>(work: F)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        ctx::spawn(work);
    }
}

/// `_db_fire(_db_post(sql))`
pub fn db_fire_post(app: &Arc<App>, sql: String) {
    let app = app.clone();
    db_fire(async move { crate::db::post(&app, &sql).await });
}

/// Write a row to PostgreSQL in the background, without its null fields.
pub fn pg_mirror(app: &Arc<App>, table: &str, fields: &Value, rls_owner: Option<&str>) {
    todo!("port")
}

/// The keyword arguments of `db_create` and `db_write`: `Create { now_fields: &["ts"], ..Create::default() }`.
#[derive(Clone, Copy, Debug)]
pub struct Create<'a> {
    /// Fields the database sets to its own current time.
    pub now_fields: &'a [&'a str],
    /// Text after the SET list, such as `RETURN id`.
    pub extra: &'a str,
    pub passport_sign: bool,
    /// Also write the row to PostgreSQL; `db_write` always does.
    pub mirror: bool,
}

impl Default for Create<'_> {
    fn default() -> Self {
        Create {
            now_fields: &[],
            extra: "",
            passport_sign: true,
            mirror: true,
        }
    }
}

/// The CREATE statement for `db::post`, ending in ";". It already mirrors the row unless told not to.
pub fn db_create(app: &Arc<App>, table: &str, fields: &Value, options: Create<'_>) -> String {
    todo!("port")
}

/// `db_create` for one tool's run, tied to the session it ran in ("" for none), where the firewall looks for taints.
pub fn tool_call_sql(app: &Arc<App>, row: &Value, session_id: &str) -> String {
    todo!("port")
}

/// Store a row in the background.
pub fn db_write(app: &Arc<App>, table: &str, fields: &Value, options: Create<'_>) {
    todo!("port")
}
