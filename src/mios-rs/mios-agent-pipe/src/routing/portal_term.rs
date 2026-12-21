// AI-hint: Resumable Portal web terminals ([portal.terminal]): a dropped browser connection parks its ttyd session, and the same signed-in page attaches to it again.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_term.py, src/mios-rs/mios-agent-pipe/src/routing/portal.rs, src/mios-rs/mios-agent-pipe/src/routing/portal_proxy.rs
use crate::app::App;
use axum::extract::ws::WebSocket;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::net::UnixStream;
use tokio_tungstenite::WebSocketStream;

/// [portal.terminal], validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub heartbeat_s: u64,
    pub dead_after_s: u64,
    pub park_s: u64,
    pub replay_bytes: usize,
    pub max_parked: usize,
    pub reconnect_min_ms: u64,
    pub reconnect_max_ms: u64,
    pub redraw_ms: u64,
    pub ws_ping_interval_s: u64,
    pub ws_ping_timeout_s: u64,
}

/// The open websocket to a ttyd on its private socket.
pub type Upstream = WebSocketStream<UnixStream>;

/// [portal.terminal] of the merged configuration, or None with a warning when it is missing or its timers do not nest.
pub fn settings_or_none(merged: &Value) -> Option<Settings> {
    todo!("port")
}

/// Who the Portal signed this connection in as, or None. `signed_in` is the name the sign-in gate gave the request
/// (`mios_portal_username`; "" when it signed in someone without a name), None when that gate did not sign it in;
/// `cookie` is the Portal cookie, checked here.
pub fn identity(app: &Arc<App>, signed_in: Option<&str>, cookie: Option<&str>) -> Option<String> {
    todo!("port")
}

/// The `resume` value of the websocket's query string ("" asks for a new resumable terminal), None when absent.
pub fn resume_of(query: &str) -> Option<String> {
    todo!("port")
}

/// What the terminal page needs, in milliseconds; None: the page does not reconnect.
pub fn page_config(settings: Option<&Settings>) -> Option<Value> {
    settings.map(|s| {
        json!({"heartbeat_ms": s.heartbeat_s * 1000, "dead_ms": s.dead_after_s * 1000,
               "retry_min_ms": s.reconnect_min_ms, "retry_max_ms": s.reconnect_max_ms, "redraw_ms": s.redraw_ms})
    })
}

/// Serve one browser connection that asked for a resumable terminal. The caller has accepted `ws` with the
/// subprotocol "tty"; `connect` is awaited only when no parked session is taken over.
pub fn serve<'a>(
    app: &'a Arc<App>,
    ws: WebSocket,
    port: u16,
    identity: Option<String>,
    resume: String,
    connect: BoxFuture<'a, Result<Upstream, String>>,
    settings: Settings,
) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}
