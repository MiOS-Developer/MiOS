// AI-hint: The per-person Portal ([desktop.portal.person]): forwards a signed-in person to the Portal that runs as their own account, and in that process limits callers, pages and terminals to theirs.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_person.py, src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/systemd/system/mios-portal-person@.service, usr/lib/systemd/system/mios-ttyd-person@.service
use crate::{app::App, kernel::config::env_str};
use axum::{extract::Request, response::Response, Router};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};
use tokio::net::UnixStream;

/// Whether this process is a person's Portal (mios-portal-person@.service sets the variable).
pub fn person_mode(app: &App) -> bool {
    env_str(app, "MIOS_PORTAL_PERSON", "") == "1"
}

/// Hands a request, HTTP or websocket, to the service on a unix socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub path: PathBuf,
    /// What the "not available" page calls the service.
    pub what: String,
}

impl Forward {
    /// The ASGI `__call__`: the service's answer, or 503 when it cannot be reached. The forwarded scheme is the
    /// request's `auth::Scope` one. A sign-out ends an open websocket through `Scope::cut`, not here.
    pub fn call(&self, request: Request) -> BoxFuture<'static, Response> {
        Box::pin(async move { todo!("port") })
    }
}

/// The way to this signed-in person's own Portal, or None: they get `person_home`.
/// While it serves them, the sign-in gate rechecks with `still_signed_in`.
pub fn forward_for(app: &Arc<App>, session: &Value) -> Option<Forward> {
    todo!("port")
}

/// Whether a fresh sign-in check (`again`: None without an answer, an empty object when signed out) still finds the
/// login `session`; None without an answer. This is the `still` that Python's forward_for returns.
pub fn still_signed_in(session: &Value, again: Option<&Value>) -> Option<bool> {
    again.map(|now| crate::py::truthy(now) && now.get("id") == session.get("id"))
}

/// In a person's Portal, the socket of their own web terminal, never the owner's; elsewhere "".
pub fn terminal_socket(app: &Arc<App>, variant: &str) -> String {
    todo!("port")
}

/// The apps and terminals a person's Portal shows and proxies; elsewhere the list as it is.
/// It takes `&App` because `portal::PortalServices` calls it while it is built.
pub fn visible(app: &App, services: Vec<Value>) -> Vec<Value> {
    todo!("port")
}

/// The sidebar pages of a person's Portal, each with only the services they may open; elsewhere the list as it is.
pub fn nav(app: &Arc<App>, pages: Vec<Value>) -> Vec<Value> {
    todo!("port")
}

/// The default pins without a service the person may not open; elsewhere the list as it is.
pub fn pins(app: &Arc<App>, keys: Vec<String>) -> Vec<String> {
    todo!("port")
}

/// Local port to service, for services without a login of their own that the sign-in gate guards (the IDE).
pub fn doors(app: &Arc<App>) -> HashMap<u16, Forward> {
    todo!("port")
}

/// Python's PersonGate, the outermost layer of a person's Portal: refuses TCP (`auth::Scope::server` is set, or the
/// request has no `Scope`), answers /portal/session and signs every other request in as this process's own account by
/// setting `tailnet`, `signed_in` and `username` in its `Scope`.
pub fn person_gate(app: &Arc<App>, inner: Router) -> Router {
    todo!("port")
}

/// Who may connect to a person's Portal: this account and the owner's Portal process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerGuard {
    pub allowed_uids: HashSet<u32>,
}

/// Built once at start; the server asks `admits` for each accepted connection and closes a refused one unread.
pub fn guard_protocol(app: &Arc<App>) -> PeerGuard {
    todo!("port")
}

impl PeerGuard {
    /// By SO_PEERCRED; a peer whose uid cannot be read is refused.
    pub fn admits(&self, connection: &UnixStream) -> bool {
        connection
            .peer_cred()
            .is_ok_and(|peer| self.allowed_uids.contains(&peer.uid()))
    }
}

/// The page of a signed-in person without a Portal of their own here: the services they were given.
pub fn person_home(app: &Arc<App>, session: &Value, host_header: &str, status: u16) -> Response {
    todo!("port")
}
