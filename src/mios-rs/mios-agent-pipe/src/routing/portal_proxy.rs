// AI-hint: Portal service links and embed metadata, the same-origin terminal and chat pages, and the HTTP and WebSocket proxy to registered loopback services.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py, src/mios-rs/mios-agent-pipe/src/routing/portal.rs
use crate::app::App;
use axum::{
    extract::{
        ws::{WebSocket, WebSocketUpgrade},
        Request,
    },
    http::HeaderMap,
    response::Response,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;

/// "http" or "https": the first X-Forwarded-Proto value when it is one of them, else "http" (the server itself never speaks TLS).
pub fn request_scheme(headers: &HeaderMap) -> String {
    todo!("port")
}

/// The host without its port (an IPv6 address keeps its brackets); empty when it is not a plain host.
pub fn strip_host_port(host: &str) -> String {
    todo!("port")
}

/// The address a browser opens for service `svc`: MIOS_PUBLIC_HOST, then `public_host_cfg`, then the request's own host, then `default_host`.
pub fn resolve_public_url(
    app: &Arc<App>,
    headers: &HeaderMap,
    svc: &Value,
    default_host: &str,
    public_host_cfg: &str,
) -> String {
    todo!("port")
}

/// (embeddable, embed_url) of a service card; the URL is empty when it cannot be embedded.
pub fn embed_metadata(headers: &HeaderMap, svc: &Value, public_url: &str) -> (bool, String) {
    todo!("port")
}

/// The xterm page for /portal/term/{port}. `palette` is the [colors] table, `glass` the shared Portal head,
/// `font_px` 0 for xterm's own size, `keepalive` portal_term's page_config (None: no resumable terminal).
pub fn render_terminal_html(
    port: i64,
    title: &str,
    palette: &Value,
    glass: &str,
    font_px: f64,
    keepalive: Option<&Value>,
) -> String {
    todo!("port")
}

pub fn render_v1_chat_html(fg: &str, bg: &str, cursor: &str, model: &str, glass: &str) -> String {
    todo!("port")
}

/// Forward `request` to the entry of `services` (the Portal's service list) whose "port" is `port`; `path` is the
/// decoded rest of the route. An unknown port is a 404, a path that climbs is a 400, a failed upstream is a 502.
pub fn proxy_http<'a>(
    app: &'a Arc<App>,
    request: Request,
    port: i64,
    path: &'a str,
    services: &'a [Value],
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}

/// Forward /portal/search to the search service's port.
pub fn proxy_search(app: &Arc<App>, request: Request) -> BoxFuture<'_, Response> {
    Box::pin(async move { todo!("port") })
}

/// Copy frames both ways until either side ends, then close both. `encode_text` sends the browser's text frames as
/// binary (the terminal); `trace_desktop` logs which side closed first, never a payload.
pub fn bridge_ws<S>(
    ws: WebSocket,
    upstream: WebSocketStream<S>,
    encode_text: bool,
    trace_desktop: bool,
) -> BoxFuture<'static, ()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    Box::pin(async move { todo!("port") })
}

/// The answer to a WebSocket request for a service in `services`: the upgrade, whose task connects and bridges, or a
/// 403 for an unknown port or a path that climbs. `headers` and `query` (without "?") are the request's own.
pub fn proxy_ws(
    app: &Arc<App>,
    upgrade: WebSocketUpgrade,
    headers: &HeaderMap,
    query: &str,
    port: i64,
    path: &str,
    services: &[Value],
) -> Response {
    todo!("port")
}
