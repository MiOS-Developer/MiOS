// AI-hint: Manifest-guided retrieval: prune a tree of directory summaries top-down, then rank the surviving documents by vector similarity.
// AI-related: usr/lib/mios/agent-pipe/mios_manifest_rag.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::App;

/// The retrieval knobs a request may change (`[knowledge].manifest_*`).
#[derive(Clone, Debug, PartialEq)]
pub struct Tuning {
    pub top_k: i64,
    pub beam_width: i64,
    pub branch_ratio: f64,
    pub max_depth: i64,
    pub min_score: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            top_k: 5,
            beam_width: 3,
            branch_ratio: 0.5,
            max_depth: 6,
            min_score: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
struct ManifestNode {
    path: String,
    summary: String,
    children: Vec<String>,
    leaf_docs: Vec<Value>,
    emb: Option<Vec<f64>>,
}

/// A manifest tree. A clone shares the nodes and the learned document vectors, so a cached tree
/// can be cloned per request and given that request's `tuning`.
#[derive(Clone)]
pub struct ManifestRag {
    pub tuning: Tuning,
    root: Arc<ManifestNode>,
    /// In registration order, root first.
    nodes: Arc<Vec<ManifestNode>>,
    /// Vectors embedded so far, by (node path, document id).
    leaf_vecs: Arc<Mutex<HashMap<(String, String), Vec<f64>>>>,
}

/// The documents, best first, and the statistics object of the search.
pub type Retrieved = (Vec<Value>, Value);

/// Read every manifest.json under `root_path`, with the default tuning. Blocking: call it from `spawn_blocking`.
pub fn load_manifest_tree(root_path: &Path) -> ManifestRag {
    todo!("port")
}

/// Search a loaded tree; `flat` scores every document without pruning. Embeds at most `max_leaf_embeds` documents.
pub fn aretrieve<'a>(
    app: &'a Arc<App>,
    rag: &'a ManifestRag,
    query: &'a str,
    flat: bool,
    max_leaf_embeds: i64,
) -> BoxFuture<'a, Retrieved> {
    Box::pin(async move { todo!("port") })
}

/// Search the tree stored in Postgres; None when the database is unavailable or holds no tree.
pub fn pg_retrieve<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    tuning: Tuning,
) -> BoxFuture<'a, Option<Retrieved>> {
    Box::pin(async move { todo!("port") })
}

/// Mirror the tree into Postgres: `{nodes, leaves, embedded, pending_embeds}`, or None when the database is unavailable.
pub fn sync_to_pg<'a>(
    app: &'a Arc<App>,
    rag: &'a ManifestRag,
    max_embeds: i64,
    emb_version: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}
