// AI-hint: The Portal home's server side: the page at /, its facts, desktop targets, quick stats, wallpaper and script, and the glass tokens other Portal pages share.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, usr/lib/mios/ts/portal/facts.ts, usr/share/mios/portal/home.js
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

use axum::{http::request::Parts, response::Response};
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::{app::App, kernel::config};

/// `BUNDLE`: the page's built script, usr/share/mios/portal/home.js in the installed tree.
pub fn bundle(app: &App) -> PathBuf {
    todo!("port")
}

/// The settings with the operator switches as root acts on them.
pub fn merged(app: &App) -> Value {
    config::overlay_operator_toggles(&config::merged(app))
}

/// The page's glass: the panel sizes, and the desktop's glass preset for the `dark` and `light` themes.
/// `theme` is absent when no preset is configured.
pub fn glass_tokens(merged: &Value) -> Value {
    todo!("port")
}

/// GET / and /configure (the person's name comes from `auth::Scope`): a redirect to /login without a session, else the Portal, or a plain list of
/// the services while `[portal.home]` or the bundle is missing.
pub fn home_page<'a>(app: &'a Arc<App>, request: &'a Parts) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}

/// Whose pages may read the quick stats: tailnet suffixes, and the public host written `=host`.
pub fn mesh_suffixes(app: &Arc<App>, host_header: &str) -> BTreeSet<String> {
    todo!("port")
}

/// Whether `origin` is an https page of a machine of this tailnet or of the public host.
pub fn origin_allowed(app: &Arc<App>, origin: &str, host_header: &str) -> bool {
    todo!("port")
}

/// Lets a page that `origin_allowed` admitted read the answer with the person's session.
pub fn cors_headers(origin: &str) -> [(&'static str, String); 3] {
    [
        ("Access-Control-Allow-Origin", origin.to_string()),
        ("Access-Control-Allow-Credentials", "true".to_string()),
        ("Vary", "Origin".to_string()),
    ]
}

/// `home_router`: /portal/home.json, /portal/home/{desktops,stats,wallpaper}, /portal/home.js and /portal/classic.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
