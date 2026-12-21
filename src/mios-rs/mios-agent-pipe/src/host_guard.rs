// AI-hint: DNS-rebinding guard: refuses a request whose Host or Origin names a machine this one does not answer to.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/host_guard.py, usr/share/mios/mios.toml [security]
use crate::app::App;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// The outermost layer: `axum::middleware::from_fn_with_state(app, host_guard_mw)`.
pub fn host_guard_mw(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> BoxFuture<'static, Response> {
    Box::pin(async move { todo!("port") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_as_a_layer() {
        let app = App::for_test("", &[]);
        let _: axum::Router =
            axum::Router::new().layer(axum::middleware::from_fn_with_state(app, host_guard_mw));
    }
}
