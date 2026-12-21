// AI-hint: Semantic search over tools and installed apps: keeps their embeddings, persists them, and serves /v1/tool-search and /v1/app-search.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolsearch.py, usr/libexec/mios/mios-tool-search, usr/libexec/mios/mios-app-search
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock},
};

/// Names with their vectors, in the order they were embedded.
pub type Embeddings = Vec<(String, Vec<f64>)>;

struct AppEntry {
    key: String,
    vec: Vec<f64>,
    record: Value,
}

#[derive(Default)]
pub struct ToolSearch {
    verbs: RwLock<Arc<Embeddings>>,
    /// Held while the verb embeddings are computed.
    verbs_lock: tokio::sync::Mutex<()>,
    mcp: RwLock<Arc<Embeddings>>,
    /// Text hash to vector; None until the persisted cache is read.
    mcp_cache: tokio::sync::Mutex<Option<HashMap<String, Vec<f64>>>>,
    apps: RwLock<Vec<AppEntry>>,
    /// Held while the app inventory is refreshed.
    apps_lock: tokio::sync::Mutex<()>,
    apps_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Unix time until which a failed embedding backend is left alone.
    cooldown_until: Mutex<f64>,
}

impl Part for ToolSearch {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// Cosine similarity; 0.0 for empty, zero or differently sized vectors.
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    todo!("port")
}

/// The text a verb is embedded and lexically indexed by; `verb` is its catalog entry.
pub fn verb_embed_text(name: &str, verb: &Value) -> String {
    todo!("port")
}

/// Hash over the embed text of every verb in the catalog; it changes when any of them does.
pub fn verb_embed_fingerprint(app: &Arc<App>) -> String {
    todo!("port")
}

/// `_VERB_EMBEDDINGS`: the native verbs embedded so far, by resolved key.
pub fn verb_embeddings(app: &Arc<App>) -> Arc<Embeddings> {
    todo!("port")
}

/// The vector of a native verb (resolved key) or an external tool (`mcp.<id>.<tool>`).
pub fn tool_embedding(app: &Arc<App>, name: &str) -> Option<Vec<f64>> {
    todo!("port")
}

/// Embed registered external tools that have no vector yet; a failure only leaves them without one.
pub fn mcp_embed_new_tools<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Fill the verb embeddings on first use; a failure only leaves some verbs without one.
pub fn ensure_verb_embeddings<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Bring the app inventory up to date; `background` embeds yield to live chat turns.
pub fn refresh_app_inventory<'a>(app: &'a Arc<App>, background: bool) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// `toolsearch_router`: GET /v1/tool-search and GET /v1/app-search.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
