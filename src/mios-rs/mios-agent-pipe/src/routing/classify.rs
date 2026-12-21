// AI-hint: Asks the small router model which capability domain a request needs, and corrects its answer from the verb catalog.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/classify.py, src/mios-rs/mios-agent-pipe/src/routing/routing.rs, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::app::App;

/// The domain (a key of `RoutingDomains::domains`) the request needs, or None for conversation, when routing is off,
/// or when the model fails: the caller then offers every tool.
pub fn route_domain<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move { todo!("port") })
}
