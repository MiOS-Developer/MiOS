// AI-hint: The routes server.py defines itself: CephFS and LoRA state, AST diff and review, verdict drift, the agent directory, kernel pressure, manifest retrieval, webhooks and the event stream; plus load shedding.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/psi.rs, src/mios-rs/mios-agent-pipe/src/events.rs, src/mios-rs/mios-agent-pipe/src/manifest_rag.rs
use crate::app::App;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// Refuses requests under critical kernel pressure, except health, discovery and other open paths.
/// Layer: `axum::middleware::from_fn_with_state(app, psi_shed_load_mw)`, outside `host_guard_mw`.
pub fn psi_shed_load_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move { todo!("port") })
}

/// `/v1/storage/cephfs/{users,health}`, `/v1/inference/lora/{load,list}`, `/v1/ast/{diff,review}`,
/// `/v1/drift`, `/v1/agents`, `/v1/system/psi`, `/v1/retrieval/manifest`, `/v1/webhooks/{source}`
/// and the websocket `/v1/events/ws`.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_as_a_layer() {
        let app = App::for_test("", &[]);
        let _: axum::Router =
            axum::Router::new().layer(axum::middleware::from_fn_with_state(app, psi_shed_load_mw));
    }
}
