// AI-hint: The Portal's sign-in, session tokens, service list, host and container status, terminal bridge and page routes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, src/mios-rs/mios-agent-pipe/src/routing/portal_config.rs
use std::sync::Arc;

use axum::http::request::Parts;
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::{App, Part};

/// The session cookie; over https its name also carries the `__Host-` prefix.
pub const PORTAL_COOKIE: &str = "mios_portal";

/// What the Portal reads once, when the server starts.
pub struct Portal {
    /// The merged configuration as it was then (`_PORTAL_TOML`).
    pub toml: Arc<Value>,
    pub public_host: String,
    /// Empty when no credential is applied: every password sign-in is then refused.
    pub password: String,
    pub user: String,
    pub require_login: bool,
    /// Seconds.
    pub session_ttl: i64,
    /// The key that signs session tokens (`_PORTAL_SECRET`).
    pub secret: Vec<u8>,
    /// Why a setting is unusable; `check` then keeps the server from starting.
    pub problem: Option<String>,
}

impl Portal {
    /// The error that stops the Python at import: an unusable session_ttl or session_kdf_iterations.
    pub fn check(&self) -> Result<(), String> {
        self.problem.clone().map_or(Ok(()), Err)
    }
}

impl Part for Portal {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// `_PORTAL_SERVICES`: `{name, port, path, container_name, kind, local}` of each service with a page, found once.
/// Building it scans files and asks systemctl, so the server does it before it accepts requests.
pub struct PortalServices(pub Vec<Value>);

impl Part for PortalServices {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// `[section].key` of the configuration read at the start; None when it is not set.
pub fn pcfg(app: &Arc<App>, section: &str, key: &str) -> Option<Value> {
    app.part::<Portal>().toml.get(section)?.get(key).cloned()
}

/// A signed session token; `ttl` in seconds, None or 0 for the Portal's own.
pub fn portal_make_token(app: &Arc<App>, user: &str, ttl: Option<i64>) -> String {
    todo!("port")
}

pub fn portal_token_ok(app: &Arc<App>, token: Option<&str>) -> bool {
    todo!("port")
}

/// Whether this request or websocket is signed in; reads its headers and its `auth::Scope`.
/// The websocket routes are stricter: they count no bearer.
pub fn portal_authed(app: &Arc<App>, request: &Parts) -> bool {
    todo!("port")
}

/// `{cpu, host, load, mem_used_pct, mem_total_gb, uptime_s}`, each only when it can be read.
pub fn host_stats(app: &Arc<App>) -> Value {
    todo!("port")
}

/// `{"port": {"<host port>": info}, "name": {name: info}}`, info being `{container, state, image}`.
pub fn podman_ps(app: &Arc<App>) -> BoxFuture<'_, Value> {
    Box::pin(async move { todo!("port") })
}

/// The palette and the terminal card rules as style elements; empty without a palette.
pub fn portal_theme_css(app: &Arc<App>) -> String {
    todo!("port")
}

/// Compare credentials in constant time.
pub fn cteq(left: &str, right: &str) -> bool {
    todo!("port")
}

/// The Portal's pages, assets, sign-in, status, terminal and proxy routes, with those of `portal_config`.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
