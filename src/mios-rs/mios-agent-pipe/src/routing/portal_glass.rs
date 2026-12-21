// AI-hint: The Portal's one glass and style for every page: configured style tokens, colour roles and the shared stylesheet.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py, usr/lib/mios/ts/portal/styles.ts, src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// `{file, missing}` when the installed vendor mios.toml lacks style keys the Portal was built with.
pub fn style_health(app: &Arc<App>) -> Option<Value> {
    todo!("port")
}

/// [theme.portal_style] as an object: every vendor key in its order, the layered value where it is valid.
pub fn style_tokens(app: &Arc<App>, merged: &Value) -> Value {
    todo!("port")
}

/// The [colors] roles as one `:root` rule; empty without a palette.
/// Without `merged` the palette comes from the layered configuration.
pub fn roles_css(app: &Arc<App>, merged: Option<&Value>) -> String {
    todo!("port")
}

/// The colour roles and the shared glass in one `<style>`; empty, and logged, when they cannot be built.
pub fn glass_head(app: &Arc<App>, merged: Option<&Value>) -> String {
    todo!("port")
}

/// The data-theme a page starts in: "light" or "dark" (also when it cannot be told).
pub fn theme_attr(app: &Arc<App>, merged: &Value) -> String {
    todo!("port")
}

/// Serves GET /portal/glass.css.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
