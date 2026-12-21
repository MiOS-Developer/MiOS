// AI-hint: Per-turn grounding text for model prompts (identity, architecture, date, location, live environment) and the client environment it is read from.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/grounding.py, src/mios-rs/mios-agent-pipe/src/context/time_window.rs
use crate::{app::App, ctx};
use axum::http::HeaderMap;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::Arc;

/// Who and where this request is for, as `client_env` built it (`_client_env_var`).
#[derive(Clone)]
pub struct ClientEnv(pub Value);

/// `[security].principal_bind_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrincipalBindMode {
    Off,
    Verify,
    Enforce,
}

/// This request's client environment, or `{}` when none (or no object) was set.
pub fn get_client_env() -> Value {
    ctx::get::<ClientEnv>()
        .map(|env| env.0)
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// Today as YYYY-MM-DD: the client's date when it sent one, else the server clock.
pub fn current_date_str() -> String {
    todo!("port")
}

/// The four-digit year, from the client's date when it sent one, else the server clock.
pub fn current_year() -> String {
    todo!("port")
}

/// The capability list for a prompt, from the verb catalog; empty when there is nothing to list.
pub fn capability_grounding(app: &Arc<App>, cat: &Value) -> String {
    todo!("port")
}

/// Identity, architecture, freshness rules and client context. Fails when a service port is not configured.
pub fn env_grounding_static(app: &Arc<App>) -> Result<String, String> {
    todo!("port")
}

/// Date and time plus the `<env>` block. Async because the first call asks the host for its OS details.
pub fn env_grounding_dynamic<'a>(app: &'a Arc<App>) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

pub fn env_grounding<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<String, String>> {
    Box::pin(async move {
        let fixed = env_grounding_static(app)?;
        Ok(format!("{fixed}\n{}", env_grounding_dynamic(app).await))
    })
}

/// The mode in force now; an unknown configured value counts as `Enforce`.
pub fn principal_bind_mode(app: &Arc<App>) -> PrincipalBindMode {
    todo!("port")
}

/// The client environment of a request, from its body, its Open WebUI headers and account, and the
/// configuration, with the principal bind mode applied. `{}` when the body is not an object.
/// The caller puts it in place with `ctx::set(ClientEnv(..))`.
pub fn client_env<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    headers: Option<&'a HeaderMap>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// `{"date": "YYYY-MM-DD", "timezone": name or null}` for `env`, or for this request's own when None.
pub fn temporal_reference(env: Option<&Value>, fallback_date: Option<&str>) -> Value {
    todo!("port")
}
