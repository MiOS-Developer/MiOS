// AI-hint: The PostgreSQL and pgvector client of the agent plane: bound parameters only, redacted writes, owner scoping, an optional connection pool and vector recall.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py, src/mios-rs/mios-agent-pipe/src/db.rs, src/mios-rs/mios-agent-pipe/src/redact.rs, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs
//! SQL keeps psycopg's placeholders: `%(name)s` with an object of parameters, `%s` with an array, null for none.
//! A row is an object in column order; dates are the text `str(datetime)` gives, json columns their value, numeric a number.
use crate::{app::App, py};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{ops::Deref, sync::Arc};

/// The number in a record id such as `event:12`.
pub fn rid_to_pg_id(rid: &Value) -> Option<i64> {
    let text = py::str(rid);
    py::int(&Value::from(text.rsplit(':').next()?.trim()))
}

/// The connection URI of this program's own login. It can hold a password, so never log it.
pub fn dsn(app: &App) -> Result<String, String> {
    todo!("port")
}

/// A connection of the caller's own, in autocommit, for modules that read outside `execute`. The error never holds the URI.
pub fn connect<'a>(
    dsn: &'a str,
    timeout_s: f64,
) -> BoxFuture<'a, Result<tokio_postgres::Client, String>> {
    Box::pin(async move { todo!("port") })
}

/// One statement on a connection the caller holds: its rows, empty when it returns none.
pub fn query<'a>(
    client: &'a tokio_postgres::Client,
    sql: &'a str,
    params: &'a Value,
) -> BoxFuture<'a, Result<Vec<Value>, String>> {
    Box::pin(async move { todo!("port") })
}

/// One `SELECT` without parameters on a connection of its own, for the loaders that run in a `Part::build` (the verb
/// catalog and the routing domains). It waits up to 2 seconds for the connection and may block, but works on any thread:
/// the query runs on a runtime of its own in a separate thread.
pub fn query_blocking(app: &App, sql: &str) -> Result<Vec<Value>, String> {
    todo!("port")
}

/// A checked-out connection; dropping it returns it to the pool or closes it.
pub struct Conn {
    client: tokio_postgres::Client,
}

impl Deref for Conn {
    type Target = tokio_postgres::Client;
    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

/// `_conn()`: unlike `execute` it also tries while the server counts as down, and reports the failure.
pub fn conn<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<Conn, String>> {
    Box::pin(async move { todo!("port") })
}

/// None when the statement failed or the server counts as down; otherwise its rows, empty when it returns none
/// (Python's `fetch=False` gave True there: test `is_some()`).
pub fn execute<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: &'a Value,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    Box::pin(async move { todo!("port") })
}

/// Whether the row was written. Fields the live table has no column for are left out.
pub fn insert<'a>(
    app: &'a Arc<App>,
    table: &'a str,
    fields: &'a Value,
    rls_owner: Option<&'a str>,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// The keyword arguments of `recall`.
#[derive(Clone, Copy, Debug)]
pub struct Recall<'a> {
    pub table: &'a str,
    pub k: usize,
    /// Filters in the statement itself: this owner's rows and those without an owner.
    pub owner: Option<&'a str>,
    /// The principal the database's own row policies see.
    pub rls_owner: Option<&'a str>,
    pub emb_version: Option<&'a str>,
    pub query_text: Option<&'a str>,
    pub hybrid: bool,
    pub rerank: bool,
}

impl Default for Recall<'_> {
    fn default() -> Self {
        Recall {
            table: "knowledge",
            k: 3,
            owner: None,
            rls_owner: None,
            emb_version: None,
            query_text: None,
            hybrid: false,
            rerank: false,
        }
    }
}

/// The nearest rows, each with its `score`; empty on any failure.
pub fn recall<'a>(
    app: &'a Arc<App>,
    qvec: &'a [f64],
    options: Recall<'a>,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Seconds since a row's timestamp (epoch number or PostgreSQL/ISO text), or None when it cannot be read.
pub fn row_age_seconds(ts: &Value) -> Option<f64> {
    todo!("port")
}

/// "5m ago"; None gives "time unknown".
pub fn humanize_age(seconds: Option<f64>) -> String {
    todo!("port")
}
