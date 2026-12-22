// AI-hint: Manifest-guided retrieval: prune a tree of directory summaries top-down, then rank the surviving documents by vector similarity.
// AI-related: usr/lib/mios/agent-pipe/mios_manifest_rag.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures_util::future::BoxFuture;
use mios_runtime::support::float_repr;
use serde_json::{json, Map, Value};

use crate::{app::App, memory::pg, py, server::enrich::embed_one, warning};

const QUERY_PREFIX: &str = "search_query: ";
const DOC_PREFIX: &str = "search_document: ";
/// How many stored documents a search without vectors reads.
const LEXICAL_CAP: i64 = 500;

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

/// A document listed in a manifest.
#[derive(Clone, Debug)]
struct Leaf {
    node: String,
    id: String,
    summary: String,
    emb: Option<Vec<f64>>,
    /// The answer for this document: its fields and its node, without the vector.
    doc: Map<String, Value>,
}

impl Leaf {
    fn new(mut doc: Map<String, Value>, node: &str) -> Leaf {
        let field = |key: &str| doc.get(key).unwrap_or(&Value::Null);
        let (id, summary) = (py::str(field("id")), py::str_or_empty(field("summary")));
        let emb = as_vector(field("emb"));
        doc.shift_remove("emb");
        doc.insert("node".into(), node.into());
        Leaf {
            node: node.into(),
            id,
            summary,
            emb,
            doc,
        }
    }

    fn key(&self) -> (String, String) {
        (self.node.clone(), self.id.clone())
    }
}

#[derive(Clone, Debug, Default)]
struct ManifestNode {
    path: String,
    summary: String,
    children: Vec<String>,
    leaf_docs: Vec<Leaf>,
    emb: Option<Vec<f64>>,
}

impl ManifestNode {
    fn from_manifest(path: &str, data: &Map<String, Value>) -> Result<Self, String> {
        let field = |key: &str| data.get(key).unwrap_or(&Value::Null);
        Ok(ManifestNode {
            path: path.into(),
            summary: py::str_or_empty(field("summary")),
            children: items(field("children"))?
                .iter()
                .filter_map(|child| child_path(path, child.as_str().filter(|c| !c.is_empty())?))
                .collect(),
            leaf_docs: items(field("leaf_docs"))?
                .iter()
                .filter_map(|leaf| Some(Leaf::new(leaf.as_object()?.clone(), path)))
                .collect(),
            emb: as_vector(field("emb")),
        })
    }
}

/// A list's items; text and tables count as empty, a bare number or true makes the manifest invalid.
fn items(value: &Value) -> Result<&[Value], String> {
    match value {
        Value::Array(rows) => Ok(rows),
        Value::Number(_) | Value::Bool(_) if py::truthy(value) => {
            Err("children and leaf_docs must be lists".into())
        }
        _ => Ok(&[]),
    }
}

/// Vectors embedded so far, by (node path, document id).
type Learned = HashMap<(String, String), Vec<f64>>;

/// A manifest tree. A clone shares the nodes and the learned document vectors, so a cached tree
/// can be cloned per request and given that request's `tuning`.
#[derive(Clone)]
pub struct ManifestRag {
    pub tuning: Tuning,
    /// Root first.
    nodes: Arc<Vec<ManifestNode>>,
    /// Where each path is in `nodes`.
    by_path: Arc<HashMap<String, usize>>,
    leaf_vecs: Arc<Mutex<Learned>>,
}

/// The documents, best first, and the statistics object of the search.
pub type Retrieved = (Vec<Value>, Value);

fn words(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// About 4 characters to a token.
fn estimate_tokens(text: &str) -> usize {
    py::len(text).div_ceil(4)
}

/// A non-empty list of numbers, or its JSON text.
fn as_vector(value: &Value) -> Option<Vec<f64>> {
    match value {
        Value::String(text) => match serde_json::from_str(text).ok()? {
            Value::String(_) => None,
            parsed => as_vector(&parsed),
        },
        Value::Array(rows) if !rows.is_empty() => rows.iter().map(py::float).collect(),
        _ => None,
    }
}

fn vector_literal(vec: &[f64]) -> String {
    let numbers: Vec<_> = vec.iter().map(|x| float_repr(*x)).collect();
    format!("[{}]", numbers.join(","))
}

fn cosine(a: &[f64], b: &[f64]) -> Option<f64> {
    if a.len() != b.len() {
        return None;
    }
    let norm = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
    let size = norm(a) * norm(b);
    (size != 0.0).then(|| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>() / size)
}

/// Cosine similarity, or without two comparable vectors the share of the query's words in the summary.
fn score(query: &HashSet<String>, qvec: Option<&[f64]>, summary: &str, vec: Option<&[f64]>) -> f64 {
    if let Some(similarity) = qvec.zip(vec).and_then(|(q, v)| cosine(q, v)) {
        return similarity;
    }
    if query.is_empty() {
        return 0.0;
    }
    query.intersection(&words(summary)).count() as f64 / query.len() as f64
}

fn highest<T>(scored: &[(f64, T)]) -> f64 {
    scored
        .iter()
        .map(|(s, _)| *s)
        .fold(f64::NEG_INFINITY, f64::max)
}

/// Keep the scores above zero that reach `floor`, highest first.
fn keep_best<T>(scored: &mut Vec<(f64, T)>, floor: f64) {
    scored.retain(|(s, _)| *s > 0.0 && *s >= floor);
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
}

/// `round(value, digits)`
fn round(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

/// `stats[key] = value` for each of `more`.
fn update(stats: &mut Value, more: Value) {
    if let (Value::Object(stats), Value::Object(more)) = (stats, more) {
        stats.extend(more);
    }
}

fn finish(mut stats: Value, docs: Vec<Value>) -> Retrieved {
    let count = |key: &str| stats[key].as_f64().unwrap_or(0.0);
    let (flat, disclosed) = (count("flat_tokens"), count("disclosed_tokens"));
    let savings = if flat == 0.0 {
        0.0
    } else {
        round(1.0 - disclosed / flat, 4)
    };
    update(
        &mut stats,
        json!({"returned": docs.len(), "token_savings": savings}),
    );
    (docs, stats)
}

/// The walk down the tree so far.
#[derive(Default)]
struct Walk<'a> {
    seen: HashSet<&'a str>,
    /// The paths in `seen`, in the order they were reached.
    visited: Vec<&'a str>,
    branches_pruned: usize,
    fallback_expansions: usize,
    disclosed_tokens: usize,
    candidates: Vec<&'a Leaf>,
}

impl ManifestRag {
    /// `nodes` has the root first and every path once.
    fn new(nodes: Vec<ManifestNode>, tuning: Tuning) -> ManifestRag {
        let by_path = nodes.iter().enumerate();
        ManifestRag {
            tuning,
            by_path: Arc::new(by_path.map(|(at, n)| (n.path.clone(), at)).collect()),
            nodes: Arc::new(nodes),
            leaf_vecs: Arc::default(),
        }
    }

    /// The tree in the manifest_node rows, without its documents; None when there is no root.
    fn from_rows(rows: &[Value], tuning: Tuning) -> Option<ManifestRag> {
        let mut nodes = BTreeMap::new();
        let mut parents = BTreeMap::new();
        for row in rows {
            let path = py::str_or_empty(&row["path"]);
            if path.is_empty() {
                continue;
            }
            parents.insert(
                path.clone(),
                row["parent_path"].as_str().map(str::to_string),
            );
            let node = ManifestNode {
                path: path.clone(),
                summary: py::str_or_empty(&row["summary"]),
                emb: as_vector(&row["emb"]),
                ..ManifestNode::default()
            };
            nodes.insert(path, node);
        }
        let mut roots = Vec::new();
        for (path, parent) in parents {
            match parent.and_then(|parent| nodes.get_mut(&parent)) {
                None => roots.push(path),
                Some(parent) if parent.path != path => parent.children.push(path),
                Some(_) => {}
            }
        }
        let root = match roots.as_slice() {
            [] => return None,
            [only] => nodes.remove(only)?,
            _ => ManifestNode {
                summary: "root".into(),
                children: roots,
                ..ManifestNode::default()
            },
        };
        let all = std::iter::once(root).chain(nodes.into_values()).collect();
        Some(ManifestRag::new(all, tuning))
    }

    fn node(&self, path: &str) -> Option<&ManifestNode> {
        self.nodes.get(*self.by_path.get(path)?)
    }

    fn learned(&self) -> MutexGuard<'_, Learned> {
        self.leaf_vecs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn base_stats(&self) -> Value {
        let leaves = || self.nodes.iter().flat_map(|node| &node.leaf_docs);
        json!({
            "nodes_total": self.nodes.len(),
            "leaves_total": leaves().count(),
            "flat_tokens": leaves().map(|leaf| estimate_tokens(&leaf.summary)).sum::<usize>(),
        })
    }

    /// Walk down from the root: the documents of the surviving branches, the paths visited, and the statistics.
    fn select(&self, query: &str, qvec: Option<&[f64]>) -> (Vec<&Leaf>, Vec<&str>, Value) {
        let mut walk = Walk::default();
        if let Some(root) = self.nodes.first() {
            self.walk(root, &words(query), qvec, 0, &mut walk);
        }
        let leaf_tokens = walk.candidates.iter().map(|c| estimate_tokens(&c.summary));
        let mut stats = self.base_stats();
        update(
            &mut stats,
            json!({
                "mode": "hierarchical",
                "nodes_visited": walk.visited.len(),
                "branches_pruned": walk.branches_pruned,
                "fallback_expansions": walk.fallback_expansions,
                "disclosed_tokens": walk.disclosed_tokens + leaf_tokens.sum::<usize>(),
                "leaves_scored": walk.candidates.len(),
            }),
        );
        (walk.candidates, walk.visited, stats)
    }

    fn walk<'a>(
        &'a self,
        node: &'a ManifestNode,
        query: &HashSet<String>,
        qvec: Option<&[f64]>,
        depth: i64,
        walk: &mut Walk<'a>,
    ) {
        if depth >= self.tuning.max_depth || !walk.seen.insert(&node.path) {
            return;
        }
        walk.visited.push(&node.path);
        if !node.children.is_empty() {
            // A listed directory without a manifest still counts, by its name.
            let mut branches: Vec<(f64, Option<&ManifestNode>)> = Vec::new();
            for path in &node.children {
                let child = self.node(path);
                let summary = child.map_or(path, |child| &child.summary);
                let vec = child.and_then(|child| child.emb.as_deref());
                walk.disclosed_tokens += estimate_tokens(summary);
                branches.push((score(query, qvec, summary, vec), child));
            }
            let best = highest(&branches);
            if best <= 0.0 {
                // No evidence for any branch: expanding all of them keeps recall.
                walk.fallback_expansions += 1;
            } else {
                keep_best(&mut branches, best * self.tuning.branch_ratio);
                let beam = usize::try_from(self.tuning.beam_width).unwrap_or(0);
                branches.truncate(beam);
            }
            walk.branches_pruned += node.children.len() - branches.len();
            for child in branches.into_iter().filter_map(|(_, child)| child) {
                self.walk(child, query, qvec, depth + 1, walk);
            }
        }
        walk.candidates.extend(&node.leaf_docs);
    }

    /// The best `top_k` documents, by vector similarity, else by the words they share with the query.
    fn rank(&self, query: &str, candidates: &[&Leaf], qvec: Option<&[f64]>) -> Vec<Value> {
        let query = words(query);
        let mut scored: Vec<(f64, &Leaf)> = {
            let learned = self.learned();
            candidates
                .iter()
                .map(|leaf| {
                    let vec = leaf.emb.as_ref().or_else(|| learned.get(&leaf.key()));
                    (
                        score(&query, qvec, &leaf.summary, vec.map(Vec::as_slice)),
                        *leaf,
                    )
                })
                .collect()
        };
        if highest(&scored) > 0.0 {
            keep_best(&mut scored, qvec.map_or(0.0, |_| self.tuning.min_score));
        }
        scored.truncate(usize::try_from(self.tuning.top_k).unwrap_or(0));
        scored
            .into_iter()
            .map(|(score, leaf)| {
                let mut doc = leaf.doc.clone();
                doc.insert("score".into(), round(score, 6).into());
                Value::Object(doc)
            })
            .collect()
    }

    /// Score every document in the tree, without pruning.
    fn flat_retrieve(&self, query: &str, qvec: Option<&[f64]>) -> Retrieved {
        let candidates: Vec<&Leaf> = self.nodes.iter().flat_map(|n| &n.leaf_docs).collect();
        let mut stats = self.base_stats();
        let more = json!({
            "mode": "flat",
            "nodes_visited": stats["nodes_total"],
            "leaves_scored": candidates.len(),
            "disclosed_tokens": stats["flat_tokens"],
        });
        update(&mut stats, more);
        finish(stats, self.rank(query, &candidates, qvec))
    }

    /// Every node reachable from the root with its parent, parents first.
    fn reachable(&self) -> Vec<(&ManifestNode, Option<&str>)> {
        let Some(root) = self.nodes.first() else {
            return Vec::new();
        };
        let mut found = HashSet::from([root.path.as_str()]);
        let mut queue = VecDeque::from([(root, None)]);
        let mut order = Vec::new();
        while let Some((node, parent)) = queue.pop_front() {
            order.push((node, parent));
            for child in node.children.iter().filter_map(|path| self.node(path)) {
                if found.insert(&child.path) {
                    queue.push_back((child, Some(node.path.as_str())));
                }
            }
        }
        order
    }
}

/// Every manifest.json under `root`; symbolic links to directories are not followed.
fn manifest_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                queue.push(entry.path());
            }
            if entry.file_name() == "manifest.json" {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    files
}

fn read_manifest(root: &Path, file: &Path) -> Result<ManifestNode, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let data = data.as_object().ok_or("manifest is not an object")?;
    let dir = file.parent().and_then(|dir| dir.strip_prefix(root).ok());
    let path = match dir.and_then(Path::to_str) {
        Some("") => ".",
        Some(path) => path,
        None => return Err("its path is not text".into()),
    };
    ManifestNode::from_manifest(path, data)
}

/// The tree path of a child named in the manifest at `parent`, or None when it leaves the tree.
fn child_path(parent: &str, child: &str) -> Option<String> {
    let child = child.replace('\\', "/");
    if child.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    // Steps above the root can be undone only by leaving the tree, so the first one ends it.
    for part in parent.split('/').chain(child.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

/// Read every manifest.json under `root_path`, with the default tuning. Blocking: call it from `spawn_blocking`.
pub fn load_manifest_tree(root_path: &Path) -> ManifestRag {
    let mut nodes = Vec::new();
    for file in manifest_files(root_path) {
        match read_manifest(root_path, &file) {
            Ok(node) => nodes.push(node),
            Err(why) => warning!("ManifestRAG: skip {}: {why}", file.display()),
        }
    }
    // The root's own manifest, or a root over every node no other node lists.
    let root = match nodes.iter().position(|node| node.path == ".") {
        Some(at) => nodes.remove(at),
        None => {
            let listed: HashSet<&String> = nodes.iter().flat_map(|n| &n.children).collect();
            let mut children: Vec<String> = nodes.iter().map(|n| n.path.clone()).collect();
            children.retain(|path| !listed.contains(path));
            children.sort();
            ManifestNode {
                path: ".".into(),
                summary: "root".into(),
                children,
                ..ManifestNode::default()
            }
        }
    };
    nodes.insert(0, root);
    ManifestRag::new(nodes, Tuning::default())
}

async fn embed(app: &Arc<App>, text: &str, prefix: &str) -> Option<Vec<f64>> {
    embed_one(app, text, Some(prefix), "manifest_retrieval", false)
        .await
        .filter(|vec| !vec.is_empty())
}

/// Search a loaded tree; `flat` scores every document without pruning. Embeds at most `max_leaf_embeds` documents.
pub fn aretrieve<'a>(
    app: &'a Arc<App>,
    rag: &'a ManifestRag,
    query: &'a str,
    flat: bool,
    max_leaf_embeds: i64,
) -> BoxFuture<'a, Retrieved> {
    Box::pin(async move {
        let qvec = embed(app, query, QUERY_PREFIX).await;
        let qvec = qvec.as_deref();
        if flat {
            return rag.flat_retrieve(query, qvec);
        }
        let (candidates, _, mut stats) = rag.select(query, qvec);
        let mut embedded = 0;
        if qvec.is_some() {
            for leaf in &candidates {
                if embedded >= max_leaf_embeds {
                    break;
                }
                if leaf.emb.is_some() || rag.learned().contains_key(&leaf.key()) {
                    continue;
                }
                embedded += 1;
                if let Some(vec) = embed(app, &leaf.summary, DOC_PREFIX).await {
                    rag.learned().insert(leaf.key(), vec);
                }
            }
        }
        update(
            &mut stats,
            json!({"leaf_embeds": embedded, "vector": qvec.is_some()}),
        );
        finish(stats, rag.rank(query, &candidates, qvec))
    })
}

const NODE_SELECT_SQL: &str =
    "SELECT path, parent_path, summary, emb::text AS emb FROM manifest_node;";
const LEAF_STATS_SQL: &str = "SELECT count(*) AS leaves_total,\
    \x20coalesce(sum((length(summary) + 3) / 4), 0) AS flat_tokens,\
    \x20count(*) FILTER (WHERE node_path = ANY(%(paths)s)) AS leaves_scored,\
    \x20coalesce(sum((length(summary) + 3) / 4)\
    \x20FILTER (WHERE node_path = ANY(%(paths)s)), 0) AS leaf_tokens\
    \x20FROM manifest_leaf;";
const LEAF_VECTOR_SQL: &str = "SELECT doc_id AS id, doc_path AS path, summary, node_path AS node,\
    \x201 - (emb <=> %(qvec)s::vector) AS score FROM manifest_leaf\
    \x20WHERE node_path = ANY(%(paths)s) AND emb IS NOT NULL\
    \x20ORDER BY emb <=> %(qvec)s::vector LIMIT %(k)s;";
const LEAF_TEXT_SQL: &str = "SELECT doc_id AS id, doc_path AS path, summary, node_path AS node\
    \x20FROM manifest_leaf WHERE node_path = ANY(%(paths)s)\
    \x20ORDER BY node_path, doc_id LIMIT %(cap)s;";
// A stored vector stays while its summary does.
const NODE_UPSERT_SQL: &str =
    "INSERT INTO manifest_node (path, parent_path, summary, emb, emb_version, updated_at)\
    \x20VALUES (%(path)s, %(parent_path)s, %(summary)s, %(emb)s::vector, %(emb_version)s, now())\
    \x20ON CONFLICT (path) DO UPDATE SET parent_path = EXCLUDED.parent_path,\
    \x20emb = CASE WHEN EXCLUDED.emb IS NULL AND manifest_node.summary = EXCLUDED.summary\
    \x20THEN manifest_node.emb ELSE EXCLUDED.emb END,\
    \x20emb_version = coalesce(EXCLUDED.emb_version, manifest_node.emb_version),\
    \x20summary = EXCLUDED.summary, updated_at = now();";
const LEAF_UPSERT_SQL: &str =
    "INSERT INTO manifest_leaf (node_path, doc_id, doc_path, summary, emb, emb_version, updated_at)\
    \x20VALUES (%(node_path)s, %(doc_id)s, %(doc_path)s, %(summary)s, %(emb)s::vector,\
    \x20%(emb_version)s, now())\
    \x20ON CONFLICT (node_path, doc_id) DO UPDATE SET doc_path = EXCLUDED.doc_path,\
    \x20emb = CASE WHEN EXCLUDED.emb IS NULL AND manifest_leaf.summary = EXCLUDED.summary\
    \x20THEN manifest_leaf.emb ELSE EXCLUDED.emb END,\
    \x20emb_version = coalesce(EXCLUDED.emb_version, manifest_leaf.emb_version),\
    \x20summary = EXCLUDED.summary, updated_at = now();";
const EMBEDDED_NODES_SQL: &str = "SELECT path, summary FROM manifest_node WHERE emb IS NOT NULL;";
const EMBEDDED_LEAVES_SQL: &str =
    "SELECT node_path, doc_id, summary FROM manifest_leaf WHERE emb IS NOT NULL;";
const NODE_PRUNE_SQL: &str = "DELETE FROM manifest_node WHERE NOT (path = ANY(%(paths)s));";
const LEAF_PRUNE_SQL: &str =
    "DELETE FROM manifest_leaf WHERE node_path = %(node_path)s AND NOT (doc_id = ANY(%(doc_ids)s));";

/// A row's columns that have a value.
fn filled(row: Value) -> Map<String, Value> {
    match row {
        Value::Object(row) => row.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    }
}

/// Search the tree stored in Postgres; None when the database is unavailable or holds no tree.
pub fn pg_retrieve<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    tuning: Tuning,
) -> BoxFuture<'a, Option<Retrieved>> {
    Box::pin(async move {
        let tuning = Tuning {
            beam_width: tuning.beam_width.max(1),
            branch_ratio: tuning.branch_ratio.clamp(0.0, 1.0),
            ..tuning
        };
        let rows = pg::execute(app, NODE_SELECT_SQL, &Value::Null).await?;
        let rag = ManifestRag::from_rows(&rows, tuning)?;
        let qvec = embed(app, query, QUERY_PREFIX).await;
        let (_, paths, mut stats) = rag.select(query, qvec.as_deref());
        let counts = pg::execute(app, LEAF_STATS_SQL, &json!({"paths": paths})).await?;
        let counts = counts.first()?;
        let count = |key: &str| py::int(&counts[key]).unwrap_or(0);
        let disclosed = stats["disclosed_tokens"].as_i64().unwrap_or(0) + count("leaf_tokens");
        update(
            &mut stats,
            json!({
                "leaves_total": count("leaves_total"),
                "flat_tokens": count("flat_tokens"),
                "leaves_scored": count("leaves_scored"),
                "vector": false,
                "source": "postgres",
                "disclosed_tokens": disclosed,
            }),
        );
        let mut docs: Vec<Value> = Vec::new();
        if let Some(qvec) = &qvec {
            let params = json!({
                "paths": paths,
                "qvec": vector_literal(qvec),
                "k": rag.tuning.top_k,
            });
            let found = pg::execute(app, LEAF_VECTOR_SQL, &params).await;
            for row in found.unwrap_or_default() {
                // A zero vector has no similarity.
                let Some(score) = py::float(&row["score"]) else {
                    continue;
                };
                if score >= rag.tuning.min_score {
                    let mut doc = filled(row);
                    doc.insert("score".into(), round(score, 6).into());
                    docs.push(Value::Object(doc));
                }
            }
            stats["vector"] = (!docs.is_empty()).into();
        }
        if docs.is_empty() {
            let params = json!({"paths": paths, "cap": LEXICAL_CAP});
            let found = pg::execute(app, LEAF_TEXT_SQL, &params).await;
            let leaves: Vec<Leaf> = found
                .unwrap_or_default()
                .into_iter()
                .map(|row| {
                    let node = py::str_or_empty(&row["node"]);
                    Leaf::new(filled(row), &node)
                })
                .collect();
            docs = rag.rank(query, &leaves.iter().collect::<Vec<_>>(), None);
        }
        Some(finish(stats, docs))
    })
}

/// What one sync may still embed, and what it did.
struct Embeds<'a> {
    app: &'a Arc<App>,
    emb_version: Option<&'a str>,
    budget: i64,
    embedded: usize,
    pending: usize,
}

impl Embeds<'_> {
    /// Add `emb` and `emb_version` to a row. `stored` is the summary the database holds a vector for;
    /// a row with that same summary gets none, and the database keeps its own.
    async fn fill(
        &mut self,
        mut row: Value,
        mut vec: Option<Vec<f64>>,
        stored: Option<&String>,
    ) -> Value {
        let summary = row["summary"].as_str().unwrap_or("");
        if vec.is_none() && !summary.is_empty() && stored.is_none_or(|s| s != summary) {
            if self.budget > 0 {
                self.budget -= 1;
                vec = embed(self.app, summary, DOC_PREFIX).await;
            }
            match vec {
                Some(_) => self.embedded += 1,
                None => self.pending += 1,
            }
        }
        row["emb_version"] = vec.as_ref().and(self.emb_version).into();
        row["emb"] = vec.as_deref().map(vector_literal).into();
        row
    }
}

/// Mirror the tree into Postgres: `{nodes, leaves, embedded, pending_embeds}`, or None when the database is unavailable.
pub fn sync_to_pg<'a>(
    app: &'a Arc<App>,
    rag: &'a ManifestRag,
    max_embeds: i64,
    emb_version: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let text = |row: &Value, key: &str| py::str_or_empty(&row[key]);
        let stored_nodes: HashMap<_, _> = pg::execute(app, EMBEDDED_NODES_SQL, &Value::Null)
            .await?
            .iter()
            .map(|row| (text(row, "path"), text(row, "summary")))
            .collect();
        let stored_leaves: HashMap<_, _> = pg::execute(app, EMBEDDED_LEAVES_SQL, &Value::Null)
            .await?
            .iter()
            .map(|row| {
                let key = (text(row, "node_path"), text(row, "doc_id"));
                (key, text(row, "summary"))
            })
            .collect();
        let mut embeds = Embeds {
            app,
            emb_version,
            budget: max_embeds,
            embedded: 0,
            pending: 0,
        };
        let nodes = rag.reachable();
        for (node, parent) in &nodes {
            let row = json!({"path": node.path, "parent_path": parent, "summary": node.summary});
            let stored = stored_nodes.get(&node.path);
            let row = embeds.fill(row, node.emb.clone(), stored).await;
            pg::execute(app, NODE_UPSERT_SQL, &row).await?;
        }
        let mut leaves = 0;
        for leaf in nodes.iter().flat_map(|(node, _)| &node.leaf_docs) {
            let row = json!({
                "node_path": leaf.node,
                "doc_id": leaf.id,
                "doc_path": leaf.doc.get("path"),
                "summary": leaf.summary,
            });
            let vec = leaf.emb.clone();
            let vec = vec.or_else(|| rag.learned().get(&leaf.key()).cloned());
            let row = embeds.fill(row, vec, stored_leaves.get(&leaf.key())).await;
            pg::execute(app, LEAF_UPSERT_SQL, &row).await?;
            leaves += 1;
        }
        let paths: Vec<&str> = nodes.iter().map(|(node, _)| node.path.as_str()).collect();
        pg::execute(app, NODE_PRUNE_SQL, &json!({"paths": paths})).await;
        for (node, _) in &nodes {
            let ids: Vec<&str> = node.leaf_docs.iter().map(|leaf| leaf.id.as_str()).collect();
            let params = json!({"node_path": node.path, "doc_ids": ids});
            pg::execute(app, LEAF_PRUNE_SQL, &params).await;
        }
        Some(json!({
            "nodes": nodes.len(),
            "leaves": leaves,
            "embedded": embeds.embedded,
            "pending_embeds": embeds.pending,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts are what the Python printed for the same tree.
    fn check((docs, stats): Retrieved, expected_docs: &str, expected_stats: &str) {
        assert_eq!(py::dumps(&docs.into()), expected_docs);
        assert_eq!(py::dumps(&stats), expected_stats);
    }

    fn search(rag: &ManifestRag, query: &str, qvec: Option<&[f64]>) -> Retrieved {
        let (candidates, _, stats) = rag.select(query, qvec);
        finish(stats, rag.rank(query, &candidates, qvec))
    }

    fn disk_tree() -> (tempfile::TempDir, ManifestRag) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in [
            (
                ".",
                r#"{"summary": "top", "children": ["zeta", "alpha", "../outside", "/abs", "gone"]}"#,
            ),
            (
                "alpha",
                r#"{"summary": "kernel tuning", "children": ["deep", "../zeta/./x/.."], "emb": [1, 0]}"#,
            ),
            (
                "alpha/deep",
                r#"{"summary": "kernel scheduler", "leaf_docs": [
                    {"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "emb": "[0.6, 0.8]"},
                    {"id": 7, "summary": "kernel notes", "score": "old"}, "no"]}"#,
            ),
            (
                "zeta",
                r#"{"summary": "printing", "emb": [0, 1], "leaf_docs": [{"id": "cups", "summary": "printer queues", "emb": [0, 2]}]}"#,
            ),
            ("broken", "{not json"),
            ("number", r#"{"children": 5}"#),
            ("list", "[]"),
        ] {
            std::fs::create_dir_all(dir.path().join(path)).unwrap();
            std::fs::write(dir.path().join(path).join("manifest.json"), text).unwrap();
        }
        std::os::unix::fs::symlink(dir.path().join("zeta"), dir.path().join("link")).unwrap();
        let rag = load_manifest_tree(dir.path());
        (dir, rag)
    }

    #[test]
    fn a_tree_loads_from_disk_and_stays_inside_it() {
        let (_dir, rag) = disk_tree();
        let nodes: Vec<_> = rag
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), node.children.join(" ")))
            .collect();
        let expected = [
            (".", "zeta alpha gone"),
            ("alpha/deep", ""),
            ("alpha", "alpha/deep zeta"),
            ("zeta", ""),
        ];
        assert_eq!(
            nodes,
            expected.map(|(path, children)| (path, children.to_string()))
        );
        let parents: Vec<_> = rag
            .reachable()
            .iter()
            .map(|(n, p)| (n.path.as_str(), *p))
            .collect();
        assert_eq!(
            parents,
            [
                (".", None),
                ("zeta", Some(".")),
                ("alpha", Some(".")),
                ("alpha/deep", Some("alpha"))
            ]
        );
    }

    #[test]
    fn a_tree_without_a_root_manifest_gets_a_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("one")).unwrap();
        let text = r#"{"summary": "s", "leaf_docs": [{"id": "x", "summary": "needle"}]}"#;
        std::fs::write(dir.path().join("one/manifest.json"), text).unwrap();
        let rag = load_manifest_tree(dir.path());
        assert_eq!(rag.nodes[0].children, ["one"]);
        assert_eq!(search(&rag, "needle", None).0[0]["id"], "x");
        let absent = load_manifest_tree(&dir.path().join("absent"));
        assert!(search(&absent, "q", None).0.is_empty());
    }

    #[test]
    fn searches_answer_as_the_python_did() {
        let (_dir, mut rag) = disk_tree();
        let stats = |visited, pruned, fallback, disclosed, scored, returned, savings| {
            format!(
                r#"{{"nodes_total": 4, "leaves_total": 3, "flat_tokens": 13, "mode": "hierarchical", "nodes_visited": {visited}, "branches_pruned": {pruned}, "fallback_expansions": {fallback}, "disclosed_tokens": {disclosed}, "leaves_scored": {scored}, "returned": {returned}, "token_savings": {savings}}}"#
            )
        };
        check(
            search(&rag, "kernel scheduler", None),
            r#"[{"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "node": "alpha/deep", "score": 1.0}, {"id": 7, "summary": "kernel notes", "score": 0.5, "node": "alpha/deep"}]"#,
            &stats(3, 3, 0, 22, 2, 2, "-0.6923"),
        );
        let qvec = [1.0, 0.2];
        check(
            rag.flat_retrieve("kernel scheduler", Some(&qvec)),
            r#"[{"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "node": "alpha/deep", "score": 0.745241}, {"id": 7, "summary": "kernel notes", "score": 0.5, "node": "alpha/deep"}, {"id": "cups", "summary": "printer queues", "node": "zeta", "score": 0.196116}]"#,
            r#"{"nodes_total": 4, "leaves_total": 3, "flat_tokens": 13, "mode": "flat", "nodes_visited": 4, "leaves_scored": 3, "disclosed_tokens": 13, "returned": 3, "token_savings": 0.0}"#,
        );
        // Nothing matches: every branch is opened and every document kept.
        check(
            search(&rag, "zzz", None),
            r#"[{"id": "cups", "summary": "printer queues", "node": "zeta", "score": 0.0}, {"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "node": "alpha/deep", "score": 0.0}, {"id": 7, "summary": "kernel notes", "score": 0.0, "node": "alpha/deep"}]"#,
            &stats(4, 0, 2, 26, 3, 3, "-1.0"),
        );
        rag.tuning.min_score = 0.9;
        check(
            search(&rag, "kernel", Some(&qvec)),
            r#"[{"id": 7, "summary": "kernel notes", "score": 1.0, "node": "alpha/deep"}]"#,
            &stats(3, 3, 0, 22, 2, 1, "-0.6923"),
        );
    }

    #[test]
    fn a_learned_vector_is_shared_by_the_clones_and_used() {
        let (_dir, rag) = disk_tree();
        let clone = rag.clone();
        rag.learned()
            .insert(("alpha/deep".into(), "7".into()), vec![1.0, 0.2]);
        let (docs, _) = search(&clone, "kernel scheduler", Some(&[1.0, 0.2]));
        assert_eq!(
            (&docs[0]["id"], &docs[0]["score"]),
            (&json!(7), &json!(1.0))
        );
    }

    #[test]
    fn stored_rows_make_the_tree_and_the_tuning_bounds_the_walk() {
        let row = |path: &str, parent: Option<&str>, summary: &str, emb: Option<&str>| json!({"path": path, "parent_path": parent, "summary": summary, "emb": emb});
        let tuning = |beam_width, max_depth| Tuning {
            beam_width,
            max_depth,
            branch_ratio: 0.0,
            ..Tuning::default()
        };
        let rows = [
            row("b", Some("."), "gpu", None),
            row("a", Some("."), "gpu snapshots", Some("[0.5,0.25]")),
            row("a/x", Some("a"), "gpu", None),
            row(".", None, "top", None),
        ];
        let visited = |tuning| {
            let rag = ManifestRag::from_rows(&rows, tuning).unwrap();
            let visited = rag.select("gpu snapshots", None).1;
            visited.join(" ")
        };
        assert_eq!(visited(tuning(3, 6)), ". a a/x b");
        assert_eq!(visited(tuning(1, 6)), ". a a/x");
        assert_eq!(visited(tuning(3, 1)), ".");
        let rag = ManifestRag::from_rows(&rows, Tuning::default()).unwrap();
        assert_eq!(rag.node("a").unwrap().emb, Some(vec![0.5, 0.25]));

        // Several roots get a common one; a cycle has none, and one below a root ends the walk.
        let rag = ManifestRag::from_rows(&rows[..3], Tuning::default()).unwrap();
        assert_eq!(
            (rag.nodes[0].path.as_str(), rag.nodes[0].children.join(" ")),
            ("", "a b".into())
        );
        let cycle = [row("a", Some("b"), "", None), row("b", Some("a"), "", None)];
        assert!(ManifestRag::from_rows(&cycle, Tuning::default()).is_none());
        assert!(ManifestRag::from_rows(&[], Tuning::default()).is_none());
        let looped = |path: &str, child: &str| ManifestNode {
            path: path.into(),
            children: vec![child.into()],
            ..ManifestNode::default()
        };
        let rag = ManifestRag::new(vec![looped("a", "b"), looped("b", "a")], tuning(3, 50));
        assert_eq!(rag.select("x", None).1, ["a", "b"]);
    }

    #[test]
    fn numbers_and_tokens_read_as_in_python() {
        assert_eq!(
            vector_literal(&[1.0, 0.1, 1e-7, -2.5e20, 1e16]),
            "[1.0,0.1,1e-07,-2.5e+20,1e+16]"
        );
        assert_eq!(
            ["", "abcd", "abcde", "éééé"].map(estimate_tokens),
            [0, 1, 2, 1]
        );
        assert_eq!(
            as_vector(&json!(["1.5", true, 2])),
            Some(vec![1.5, 1.0, 2.0])
        );
        for bad in [
            json!([]),
            json!("[]"),
            json!("x"),
            json!([null]),
            json!({}),
            json!("\"[1]\""),
        ] {
            assert_eq!(as_vector(&bad), None, "{bad}");
        }
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), None);
        assert_eq!(cosine(&[0.0], &[1.0]), None);
    }
}
