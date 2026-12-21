// AI-hint: Asks the login database that all MiOS machines share. An answer counts only when the server could still save after reading it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs, usr/share/mios/mios.toml [shared_login]
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    os::fd::BorrowedFd,
    sync::{Arc, Mutex, PoisonError},
};

pub struct SharedLogin {
    /// Connection texts, the server that can save first. Empty when the machines share nothing.
    pub servers: Mutex<Vec<String>>,
}

impl Part for SharedLogin {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// Whether the machines share a login database. Without one, this machine's own PostgreSQL answers.
pub fn enabled(app: &Arc<App>) -> bool {
    !app.part::<SharedLogin>()
        .servers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty()
}

/// Keep this machine's key, which systemd opened for this service only. The caller still closes `fd`.
pub fn take_key(app: &Arc<App>, fd: BorrowedFd<'_>) -> Result<(), String> {
    todo!("port")
}

/// The rows of one statement (empty when it has none), or None when no machine can say yes; then
/// nobody knows whether a change was saved. `params` is an object that fills the `%(name)s` places.
/// Dropping the future does not interrupt the save.
pub fn ask<'a>(
    app: &'a Arc<App>,
    sql: &'a str,
    params: Option<&'a Value>,
) -> BoxFuture<'a, Option<Vec<Value>>> {
    Box::pin(async move { todo!("port") })
}
