// AI-hint: Who may call agent-pipe and what it sends upstream: caller keys, the credential each backend gets, and the tailnet identity of a caller from another machine.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/authn.py, src/mios-rs/mios-agent-pipe/src/auth.rs, usr/share/mios/mios.toml [security]
use crate::{
    app::{App, Part},
    ctx,
};
use axum::http::HeaderMap;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::SystemTime,
};

pub const PRIORITY_HEADER: &str = "X-MiOS-Priority";

/// `_dispatch_prio_var`: the gate priority of the current dispatch (higher = more urgent), unset outside one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DispatchPrio(pub f64);

/// The caller-key file as last read, and its modification time then.
#[derive(Default)]
pub struct CallerKeys {
    cache: Mutex<(Option<SystemTime>, Value)>,
}

impl Part for CallerKeys {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// The key agent-pipe shows its own backend: the environment first, then the gateway's api.env; "" without one.
pub fn load_backend_key(app: &App) -> String {
    todo!("port")
}

/// Set the engine's "priority" (lower = more urgent) from `DispatchPrio`; nothing outside a dispatch.
pub fn apply_priority_body(payload: &mut Value) {
    if let (Some(DispatchPrio(prio)), Some(body)) = (ctx::get(), payload.as_object_mut()) {
        body.insert("priority".into(), json!(-prio));
    }
}

/// Add the credential for `endpoint`, replacing one of the same name in any case, and the dispatch priority.
pub fn apply_outbound_auth(app: &Arc<App>, headers: &mut Vec<(String, String)>, endpoint: &str) {
    todo!("port")
}

/// The credential for a liveness or model-list probe; empty when the endpoint asks for none.
pub fn probe_auth_headers(app: &Arc<App>, endpoint: &str) -> Vec<(String, String)> {
    todo!("port")
}

/// Who a bearer token belongs to (`principal`, `via`, and `scope` or the key's own fields), or None.
pub fn check_inbound_principal(app: &Arc<App>, token: &str) -> Option<Value> {
    todo!("port")
}

/// The address to listen on: `configured` when set, else loopback unless callers must sign in.
pub fn bind_host(require_auth: bool, configured: &str) -> String {
    match configured.trim() {
        "" if require_auth => "0.0.0.0".into(),
        "" => "127.0.0.1".into(),
        host => host.into(),
    }
}

/// What besides a Portal session signs a caller from another machine in ([security]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffboxPolicy {
    pub accept: BTreeSet<String>,
    pub users: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub socket: String,
}

pub fn offbox_policy(app: &Arc<App>) -> OffboxPolicy {
    todo!("port")
}

/// Whether an address is this machine's loopback, also when written as an IPv4-mapped one.
pub fn loopback(address: IpAddr) -> bool {
    address.to_canonical().is_loopback()
}

/// Whether the connection belongs to the local tailscaled, so that its X-Forwarded-For names the caller.
/// Reads the kernel's socket tables: call it on a blocking thread.
pub fn from_tailscaled(app: &Arc<App>, peer: SocketAddr, here: SocketAddr) -> bool {
    todo!("port")
}

/// What the local tailscaled answers for an address, or None.
pub fn whois<'a>(
    app: &'a Arc<App>,
    address: &'a str,
    socket: &'a str,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// `tailnet:NAME` for an answer the policy allows, or "". A tagged device is its tags, never the person who tagged it.
pub fn whois_identity(found: Option<&Value>, policy: &OffboxPolicy) -> String {
    todo!("port")
}

/// Whether the request's Host is an address or a name of this machine, not one a stranger points at it.
pub fn named_by_us(app: &Arc<App>, headers: &HeaderMap) -> bool {
    todo!("port")
}
