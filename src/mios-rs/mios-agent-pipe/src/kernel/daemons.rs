// AI-hint: The background loops: membership watch, peer gossip, peer reputation persistence, self-improvement, cache file and memory clean-up.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/daemons.py, src/mios-rs/mios-agent-pipe/src/lifecycle/selfimprove.rs, src/mios-rs/mios-agent-pipe/src/context/kvgc.rs
//! Each `*_loop` runs until its task is cancelled; the caller decides from the configuration whether to start it.
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// Reloads the peers and tool servers when a watched configuration file changes.
pub fn membership_watch_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Returns at once when `[gossip].interval_min` is not positive.
pub fn gossip_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Loads the saved peer counters; without a database the server starts with none.
pub fn reputation_restore<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Saves the peer counters once; the caller repeats it.
pub fn reputation_flush<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Returns at once when `[selfimprove].interval_min` is not positive.
pub fn selfimprove_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Deletes old saved model-cache files.
pub fn kv_gc_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Merges knowledge rows that answer the same question.
pub fn consolidate_memory_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// `GET /v1/self-improve/report` and `GET /v1/self-improve/proposals`.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
