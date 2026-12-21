// AI-hint: Builds the list of tools offered to worker agents and picks the ones that fit a request.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolsurface.py, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};

/// The tool lists built so far; None until the first request needs them.
#[derive(Default)]
pub struct WorkerTools {
    full: Mutex<Option<Arc<Vec<Value>>>>,
    core: Mutex<Option<Arc<Vec<Value>>>>,
}

impl Part for WorkerTools {
    fn build(_app: &App) -> Self {
        WorkerTools::default()
    }
}

/// `_invalidate_worker_cache`: the next request builds the full list again.
pub fn invalidate_worker_cache(app: &Arc<App>) {
    let tools = app.part::<WorkerTools>();
    *tools.full.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// `_worker_tools_core_cache()`: the core tools, None before the full list was first built.
pub fn worker_tools_core_cache(app: &Arc<App>) -> Option<Arc<Vec<Value>>> {
    let tools = app.part::<WorkerTools>();
    let core = tools.core.lock().unwrap_or_else(PoisonError::into_inner);
    core.clone()
}

/// Verbs, recipes, promoted skills and MCP tools, limited to the routed domain.
/// A `cap` above 0 keeps that many, chosen by `intent`.
pub fn worker_tools_surface_async<'a>(
    app: &'a Arc<App>,
    cap: i64,
    intent: &'a str,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// At most `cap` tools of `surface` that fit the text; all of them when `cap` is 0 or less.
pub fn select_child_tools<'a>(
    app: &'a Arc<App>,
    surface: &'a [Value],
    intent_text: &'a str,
    cap: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// One sentence naming the likely tools for a request, or empty.
pub fn tool_pref_block<'a>(app: &'a Arc<App>, intent_text: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}
