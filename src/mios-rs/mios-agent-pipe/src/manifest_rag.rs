// AI-hint: Manifest-guided retrieval: let a model choose branches of a tree of directory summaries top-down, then rank the surviving documents by vector similarity.
// AI-related: usr/lib/mios/agent-pipe/mios_manifest_rag.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures_util::future::BoxFuture;
use mios_runtime::support::float_repr;
use serde_json::{json, Map, Value};

use crate::{
    app::App,
    info,
    memory::pg,
    py,
    server::{enrich::embed_one, ops::select_branches},
    warning,
};

const QUERY_PREFIX: &str = "search_query: ";
const DOC_PREFIX: &str = "search_document: ";
/// How many stored documents a search without vectors reads.
const LEXICAL_CAP: i64 = 500;

/// The retrieval knobs a request may change (`[knowledge].manifest_*`).
#[derive(Clone, Debug, PartialEq)]
pub struct Tuning {
    pub top_k: i64,
    pub beam_width: i64,
    pub max_depth: i64,
    pub min_score: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            top_k: 5,
            beam_width: 3,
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
            children: names(field("children"))?
                .iter()
                .filter(|child| !child.is_empty())
                .filter_map(|child| child_path(path, child))
                .collect(),
            leaf_docs: items(field("leaf_docs"))?
                .iter()
                .filter_map(|leaf| Some(Leaf::new(leaf.as_object()?.clone(), path)))
                .collect(),
            emb: as_vector(field("emb")),
        })
    }
}

/// What the loop over `children` finds: the texts of a list, the keys of a table, the characters of a text.
fn names(value: &Value) -> Result<Vec<String>, String> {
    Ok(match value {
        Value::Object(table) => table.keys().cloned().collect(),
        Value::String(text) => text.chars().map(String::from).collect(),
        _ => {
            let names = items(value)?.iter().filter_map(Value::as_str);
            names.map(str::to_string).collect()
        }
    })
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
        Value::String(text) => match py::loads(text).ok()? {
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

/// What a walk down the tree still has to do.
enum Step<'a> {
    /// Look at a node, so many levels below the root.
    Enter(&'a ManifestNode, i64),
    /// Its branches are done: take its own documents.
    Documents(&'a ManifestNode),
}

/// What a walk reached: the documents, the paths in the order they were visited, and the statistics.
struct Selection<'a> {
    candidates: Vec<&'a Leaf>,
    visited: Vec<&'a str>,
    stats: Value,
}

/// How many of `len` the slice `[:end]` keeps.
fn kept(len: usize, end: i64) -> usize {
    let end = if end < 0 { end + len as i64 } else { end };
    usize::try_from(end).unwrap_or(0).min(len)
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

    /// Walk down from the root. The model chooses at most `beam_width` branches of each node; where it fails,
    /// all of them are searched.
    async fn select(&self, app: &Arc<App>, query: &str) -> Selection<'_> {
        let mut todo: Vec<Step> = self
            .nodes
            .first()
            .map(|n| Step::Enter(n, 0))
            .into_iter()
            .collect();
        let mut seen: HashSet<&str> = HashSet::new();
        let (mut visited, mut candidates) = (Vec::new(), Vec::new());
        let (mut selects, mut fallbacks, mut pruned, mut disclosed) = (0, 0, 0, 0);
        while let Some(step) = todo.pop() {
            let (node, depth) = match step {
                Step::Enter(node, depth) => (node, depth),
                Step::Documents(node) => {
                    candidates.extend(&node.leaf_docs);
                    continue;
                }
            };
            if depth >= self.tuning.max_depth || !seen.insert(&node.path) {
                continue;
            }
            visited.push(node.path.as_str());
            todo.push(Step::Documents(node));
            if node.children.is_empty() {
                continue;
            }
            // A listed directory without a manifest still counts, by its name.
            let summary =
                |path: &String| self.node(path).map_or(path, |child| &child.summary).clone();
            let branches: Vec<_> = node
                .children
                .iter()
                .map(|path| (path.clone(), summary(path)))
                .collect();
            disclosed += branches
                .iter()
                .map(|(_, summary)| estimate_tokens(summary))
                .sum::<usize>();
            selects += 1;
            let chosen = match select_branches(app, query, &branches).await {
                Ok(mut chosen) => {
                    chosen.truncate(kept(chosen.len(), self.tuning.beam_width));
                    chosen
                }
                Err(why) => {
                    info!(
                        "ManifestRAG: model selection failed at {}; expanding children: {why}",
                        node.path
                    );
                    fallbacks += 1;
                    node.children.clone()
                }
            };
            pruned += node.children.len() - chosen.len();
            let children = chosen.iter().rev().filter_map(|path| self.node(path));
            todo.extend(children.map(|child| Step::Enter(child, depth + 1)));
        }
        let leaf_tokens = candidates
            .iter()
            .map(|c: &&Leaf| estimate_tokens(&c.summary));
        let mut stats = self.base_stats();
        update(
            &mut stats,
            json!({
                "mode": "hierarchical",
                "nodes_visited": visited.len(),
                "branches_pruned": pruned,
                "fallback_expansions": fallbacks,
                "llm_selects": selects,
                "llm_fallbacks": fallbacks,
                "disclosed_tokens": disclosed + leaf_tokens.sum::<usize>(),
                "leaves_scored": candidates.len(),
            }),
        );
        Selection {
            candidates,
            visited,
            stats,
        }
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
            let floor = qvec.map_or(0.0, |_| self.tuning.min_score);
            scored.retain(|(s, _)| *s > 0.0 && *s >= floor);
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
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
    // An id with more digits than a `Value` holds stays itself, as text.
    let data = py::loads_with(&text, char::REPLACEMENT_CHARACTER, |number| number.into())?;
    let data = data.as_object().ok_or("manifest is not an object")?;
    let dir = file.parent().and_then(|dir| dir.strip_prefix(root).ok());
    let path = match dir.and_then(Path::to_str) {
        Some("") => ".",
        Some(path) => path,
        None => return Err("its path is not text".into()),
    };
    ManifestNode::from_manifest(path, data)
}

/// `posixpath.normpath(path)`
fn normpath(path: &str) -> String {
    let root = match path.len() - path.trim_start_matches('/').len() {
        2 => "//",
        0 => "",
        _ => "/",
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/').filter(|part| !matches!(*part, "" | ".")) {
        let top = parts.last().copied();
        if part != ".." || top == Some("..") || (top.is_none() && root.is_empty()) {
            parts.push(part);
        } else {
            parts.pop();
        }
    }
    let path = root.to_owned() + &parts.join("/");
    if path.is_empty() {
        ".".into()
    } else {
        path
    }
}

fn leaves_tree(path: &str) -> bool {
    path.starts_with('/') || path == ".." || path.starts_with("../")
}

/// The tree path of a child named in the manifest at `parent`, or None when it leaves the tree.
fn child_path(parent: &str, child: &str) -> Option<String> {
    let child = child.replace('\\', "/");
    if child.starts_with('/') {
        return None;
    }
    Some(normpath(&format!("{parent}/{child}"))).filter(|path| !leaves_tree(path))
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
        let Selection {
            candidates,
            mut stats,
            ..
        } = rag.select(app, query).await;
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

/// Search the tree stored in Postgres; `flat` takes the documents of every node. None when the database is unavailable or holds no tree.
pub fn pg_retrieve<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    flat: bool,
    tuning: Tuning,
) -> BoxFuture<'a, Option<Retrieved>> {
    Box::pin(async move {
        let tuning = Tuning {
            beam_width: tuning.beam_width.max(1),
            ..tuning
        };
        let rows = pg::execute(app, NODE_SELECT_SQL, &Value::Null).await?;
        let rag = ManifestRag::from_rows(&rows, tuning)?;
        let qvec = embed(app, query, QUERY_PREFIX).await;
        let (paths, mut stats) = if flat {
            let paths: Vec<&str> = rag.nodes.iter().map(|node| node.path.as_str()).collect();
            let mut stats = rag.base_stats();
            let more = json!({
                "mode": "flat",
                "nodes_visited": paths.len(),
                "branches_pruned": 0,
                "fallback_expansions": 0,
                "disclosed_tokens": 0,
            });
            update(&mut stats, more);
            (paths, stats)
        } else {
            let walked = rag.select(app, query).await;
            (walked.visited, walked.stats)
        };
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

/// A document and the nodes above it, root first, as `upsert_path_to_pg` stores them.
struct DocumentPath {
    nodes: Vec<Value>,
    leaf: Value,
}

/// Check a posted path: `Err` says what is wrong with it.
fn document_path(nodes: &Value, leaf: &Value) -> Result<DocumentPath, &'static str> {
    let slashed = |value: &Value| py::str_or_empty(value).replace('\\', "/");
    let stripped = |value: &Value| py::strip(&py::str_or_empty(value)).to_owned();
    let (Some(items), Some(_)) = (nodes.as_array().filter(|n| !n.is_empty()), leaf.as_object())
    else {
        return Err("nodes and leaf are required");
    };
    let mut nodes: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    let mut above: Option<String> = None;
    for item in items {
        if !item.is_object() {
            return Err("each node must be an object");
        }
        let path = normpath(&slashed(&item["path"]));
        if leaves_tree(&path) || !seen.insert(path.clone()) {
            return Err("node paths must be unique and relative");
        }
        let parent = &item["parent_path"];
        let parent = (!parent.is_null()).then(|| normpath(&py::str(parent).replace('\\', "/")));
        if parent != above {
            return Err("nodes must be an ordered ancestor path");
        }
        let summary = stripped(&item["summary"]);
        if summary.is_empty() {
            return Err("each manifest node needs a summary");
        }
        nodes.push(json!({"path": path, "parent_path": parent, "summary": summary}));
        above = Some(path);
    }
    let node_path = normpath(&slashed(&leaf["node_path"]));
    let (doc_id, summary) = (stripped(&leaf["doc_id"]), stripped(&leaf["summary"]));
    if Some(&node_path) != above.as_ref() || doc_id.is_empty() || summary.is_empty() {
        return Err("leaf must name the final node and include doc_id and summary");
    }
    let doc_path = Some(slashed(&leaf["doc_path"])).filter(|path| !path.is_empty());
    if let Some(path) = &doc_path {
        if path.starts_with('/') || path.split('/').any(|part| part == "..") {
            return Err("document path must be relative");
        }
        if normpath(path.rsplit_once('/').map_or("", |(dir, _)| dir)) != node_path {
            return Err("document path must belong to the final manifest node");
        }
    }
    let leaf =
        json!({"node_path": node_path, "doc_id": doc_id, "doc_path": doc_path, "summary": summary});
    Ok(DocumentPath { nodes, leaf })
}

/// Store one document and the nodes above it, without looking at their siblings: `{nodes_updated, leaves_updated,
/// embedded, pending_embeds}`, None when the database is unavailable, or what is wrong with the posted path.
pub fn upsert_path_to_pg<'a>(
    app: &'a Arc<App>,
    nodes: &'a Value,
    leaf: &'a Value,
    emb_version: &'a str,
) -> BoxFuture<'a, Result<Option<Value>, &'static str>> {
    Box::pin(async move {
        let DocumentPath { nodes, leaf } = document_path(nodes, leaf)?;
        let updated = nodes.len();
        let (mut embedded, mut pending) = (0, 0);
        let nodes = nodes.into_iter().map(|row| (NODE_UPSERT_SQL, row));
        for (sql, mut row) in nodes.chain([(LEAF_UPSERT_SQL, leaf)]) {
            let vec = embed(app, row["summary"].as_str().unwrap_or(""), DOC_PREFIX).await;
            match vec {
                Some(_) => embedded += 1,
                None => pending += 1,
            }
            row["emb"] = vec.as_deref().map(vector_literal).into();
            row["emb_version"] = emb_version.into();
            if pg::execute(app, sql, &row).await.is_none() {
                return Ok(None);
            }
        }
        Ok(Some(json!({
            "nodes_updated": updated,
            "leaves_updated": 1,
            "embedded": embedded,
            "pending_embeds": pending,
        })))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::pg::testing::Database;

    /// The answers for the documents of the trees below, `@` for the score, as the Python printed them.
    #[rustfmt::skip]
    const DOCS: [(&str, &str); 11] = [
        ("sched", r#"{"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "node": "alpha/deep", "score": @}"#),
        ("7", r#"{"id": 7, "summary": "kernel notes", "score": @, "node": "alpha/deep"}"#),
        ("cups", r#"{"id": "cups", "summary": "printer queues", "node": "zeta", "score": @}"#),
        ("d", r#"{"id": "d", "summary": "alpha doc", "node": "b", "score": @}"#),
        ("doc1", r#"{"id": "doc1", "summary": "Target content", "node": "root", "score": @}"#),
        ("x", r#"{"id": "x", "summary": "needle", "node": "one", "score": @}"#),
        ("server", r#"{"id": "server", "summary": "HTTP gateway server for agent requests", "node": "pipe", "score": @}"#),
        ("council", r#"{"id": "council", "summary": "DCI deliberation and council", "node": "pipe", "score": @}"#),
        ("cuda", r#"{"id": "cuda", "summary": "CUDA graph capture replay", "node": "ai", "score": @}"#),
        ("rocm", r#"{"id": "rocm", "summary": "ROCm paged attention", "node": "ai", "score": @}"#),
        ("network-7", r#"{"id": "network-7", "summary": "wireguard tunnels handshake failure checklist", "node": "network", "score": @}"#),
    ];

    fn doc(id: &str, score: &str) -> String {
        if let Some((_, text)) = DOCS.iter().find(|(known, _)| *known == id) {
            return text.replace('@', score);
        }
        let (area, i) = id.split_once('-').unwrap();
        format!(
            r#"{{"id": "{id}", "summary": "reference note {i} for topic {area}", "node": "{area}", "score": {score}}}"#
        )
    }

    /// Compares whole texts. `docs` is `id=score ...`; `stats` the numbers, without those of the walk when
    /// the search was flat; `more` the statistics only some searches have.
    fn check(label: &str, got: Retrieved, docs: &str, stats: &str, more: &str) {
        let docs: Vec<_> = docs
            .split_whitespace()
            .map(|d| d.split_once('=').unwrap())
            .map(|(id, score)| doc(id, score))
            .collect();
        assert_eq!(
            py::dumps(&got.0.into()),
            format!("[{}]", docs.join(", ")),
            "{label}"
        );
        assert_eq!(py::dumps(&got.1), stats_text(stats, more), "{label}");
    }

    fn stats_text(stats: &str, more: &str) -> String {
        let n: Vec<_> = stats.split(' ').collect();
        let (start, end) = (&n[..3], &n[n.len() - 2..]);
        let middle = match n[3..n.len() - 2] {
            [visited, pruned, fallback, selects, disclosed, scored] => format!(
                r#""mode": "hierarchical", "nodes_visited": {visited}, "branches_pruned": {pruned}, "fallback_expansions": {fallback}, "llm_selects": {selects}, "llm_fallbacks": {fallback}, "disclosed_tokens": {disclosed}, "leaves_scored": {scored}"#
            ),
            [visited, scored, disclosed] => format!(
                r#""mode": "flat", "nodes_visited": {visited}, "leaves_scored": {scored}, "disclosed_tokens": {disclosed}"#
            ),
            _ => panic!("{stats}"),
        };
        format!(
            r#"{{"nodes_total": {}, "leaves_total": {}, "flat_tokens": {}, {middle}, {more}"returned": {}, "token_savings": {}}}"#,
            start[0], start[1], start[2], end[0], end[1]
        )
    }

    /// Path and manifest of each node, the root first.
    type Manifests = Vec<(&'static str, Value)>;

    fn tree(manifests: Manifests) -> ManifestRag {
        let node = |(path, data): (&str, Value)| {
            ManifestNode::from_manifest(path, data.as_object().unwrap()).unwrap()
        };
        ManifestRag::new(manifests.into_iter().map(node).collect(), Tuning::default())
    }

    #[rustfmt::skip]
    const AREAS: [(&str, &str); 6] = [
        ("storage", "ceph block volumes snapshots and filesystem quotas"),
        ("network", "firewall routing dns and wireguard tunnels"),
        ("inference", "model lanes gpu scheduling and token streaming"),
        ("identity", "accounts passkeys login sessions and roles"),
        ("desktop", "compositor windows panels and input devices"),
        ("build", "image bake pipeline packages and container layers"),
    ];

    /// A root over the areas, each with so many documents.
    fn areas(leaves: usize) -> Manifests {
        let names = AREAS.map(|(area, _)| area);
        let mut all = vec![(
            ".",
            json!({"summary": "MiOS documentation", "children": names}),
        )];
        all.extend(AREAS.map(|(area, summary)| {
            let leaf = |i| json!({"id": format!("{area}-{i}"), "summary": format!("reference note {i} for topic {area}")});
            let leaves: Vec<_> = (0..leaves).map(leaf).collect();
            (area, json!({"summary": summary, "leaf_docs": leaves}))
        }));
        all
    }

    fn on_disk(files: &[(&str, &str)]) -> (tempfile::TempDir, ManifestRag) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            std::fs::create_dir_all(dir.path().join(path)).unwrap();
            std::fs::write(dir.path().join(path).join("manifest.json"), text).unwrap();
        }
        // A link to a directory is not followed.
        std::os::unix::fs::symlink(dir.path().join("zeta"), dir.path().join("link")).unwrap();
        let rag = load_manifest_tree(dir.path());
        (dir, rag)
    }

    #[rustfmt::skip]
    const DISK: [(&str, &str); 7] = [
        (".", r#"{"summary": "top", "children": ["zeta", "alpha", "../outside", "/abs", "gone"]}"#),
        ("alpha", r#"{"summary": "kernel tuning", "children": ["deep", "../zeta/./x/.."], "emb": [1, 0]}"#),
        (
            "alpha/deep",
            r#"{"summary": "kernel scheduler", "leaf_docs": [
                {"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs", "emb": "[0.6, 0.8]"},
                {"id": 7, "summary": "kernel notes", "score": "old"}, "no"]}"#,
        ),
        ("zeta", r#"{"summary": "printing", "emb": [0, 1], "leaf_docs": [{"id": "cups", "summary": "printer queues", "emb": [0, 2]}]}"#),
        ("broken", "{not json"),
        ("number", r#"{"children": 5}"#),
        ("list", "[]"),
    ];

    /// Python writes and reads NaN.
    #[rustfmt::skip]
    const ROOTLESS: [(&str, &str); 1] = [
        ("one", r#"{"summary": "s", "leaf_docs": [{"id": "x", "summary": "needle", "emb": [NaN, 1]}]}"#),
    ];

    /// Trees from disk, from memory and from stored rows: their nodes with their children, each reachable
    /// node with its parent (`-` for none), and the nodes a walk visits when the model picks what it can of `picks`.
    #[tokio::test]
    async fn trees_are_built_and_walked_within_their_bounds() {
        let lanes = Lanes::start().await;
        let app = lanes.app();
        let (_disk, disk) = on_disk(&DISK);
        let (dir, rootless) = on_disk(&ROOTLESS);
        let absent = load_manifest_tree(&dir.path().join("absent"));
        let row = |path: &str, parent: Option<&str>, summary: &str, emb: Option<&str>| json!({"path": path, "parent_path": parent, "summary": summary, "emb": emb});
        let rows = [
            row("b", Some("."), "gpu", None),
            row("a", Some("."), "gpu snapshots", Some("[0.5,0.25]")),
            row("a/x", Some("a"), "gpu", None),
            row(".", None, "top", None),
        ];
        let from_rows = |rows: &[Value]| ManifestRag::from_rows(rows, Tuning::default());
        let stored = from_rows(&rows).unwrap();
        assert_eq!(stored.node("a").unwrap().emb, Some(vec![0.5, 0.25]));
        let looped = tree(vec![
            ("a", json!({"children": ["../b"]})),
            ("b", json!({"children": ["../a"]})),
        ]);
        #[rustfmt::skip]
        let odd = tree(vec![
            ("t", json!({"children": "xy"})),
            ("t/x", json!({"children": {"../y": ["z"], "": 1}})),
            ("t/y", json!({})),
        ]);
        let long = r#"{"leaf_docs": [{"id": 12345678901234567890123}]}"#;
        let (_long, long) = on_disk(&[("one", long)]);
        let long = &long.node("one").unwrap().leaf_docs[0].id;
        assert_eq!(long, "12345678901234567890123");
        let tuned = |rag: &ManifestRag, beam_width, max_depth| {
            let mut rag = rag.clone();
            rag.tuning = Tuning {
                beam_width,
                max_depth,
                ..Tuning::default()
            };
            rag
        };
        let stored_nodes = ".[a b] a[a/x] a/x[] b[]";
        let stored_parents = ".<- a<. b<. a/x<a";
        #[rustfmt::skip]
        let cases = [
            ("disk", disk, ".[zeta alpha gone] alpha/deep[] alpha[alpha/deep zeta] zeta[]", ".<- zeta<. alpha<. alpha/deep<alpha", "alpha zeta alpha/deep", ". alpha zeta alpha/deep"),
            ("no root manifest", rootless, ".[one] one[]", ".<- one<.", "one", ". one"),
            ("no directory", absent, ".[]", ".<-", "", "."),
            ("rows", tuned(&stored, 3, 6), stored_nodes, stored_parents, "a a/x b", ". a a/x b"),
            ("another order", tuned(&stored, 3, 6), stored_nodes, stored_parents, "b a", ". b a a/x"),
            ("beam", tuned(&stored, 1, 6), stored_nodes, stored_parents, "a a/x b", ". a a/x"),
            ("depth", tuned(&stored, 3, 1), stored_nodes, stored_parents, "a b", "."),
            ("several roots", from_rows(&rows[..3]).unwrap(), "[a b] a[a/x] a/x[] b[]", "<- a< b< a/x<a", "", " a a/x b"),
            ("children no list", odd, "t[t/x t/y] t/x[t/y] t/y[]", "t<- t/x<t t/y<t", "t/y t/x", "t t/y t/x"),
            ("cycle", tuned(&looped, 3, 50), "a[b] b[a]", "a<- b<a", "a b", "a b"),
        ];
        for (label, rag, nodes, parents, picks, visited) in cases {
            let made = rag.nodes.iter();
            let made: Vec<_> = made
                .map(|n| format!("{}[{}]", n.path, n.children.join(" ")))
                .collect();
            assert_eq!(made.join(" "), nodes, "{label}");
            let made = rag.reachable().into_iter();
            let made: Vec<_> = made
                .map(|(n, parent)| format!("{}<{}", n.path, parent.unwrap_or("-")))
                .collect();
            assert_eq!(made.join(" "), parents, "{label}");
            lanes.pick(picks);
            let walked = rag.select(&app, "gpu snapshots").await;
            assert_eq!(walked.visited.join(" "), visited, "{label}");
        }
        let cycle = [row("a", Some("b"), "", None), row("b", Some("a"), "", None)];
        assert!(from_rows(&cycle).is_none());
        assert!(from_rows(&[]).is_none());

        assert_eq!(
            vector_literal(&[1.0, 0.1, 1e-7, -2.5e20, 1e16]),
            "[1.0,0.1,1e-07,-2.5e+20,1e+16]"
        );
        assert_eq!(
            ["", "abcd", "abcde", "éééé"].map(estimate_tokens),
            [0, 1, 2, 1]
        );
        for (value, vector) in [
            (json!(["1.5", true, 2]), Some(vec![1.5, 1.0, 2.0])),
            (json!([]), None),
            (json!("[]"), None),
            (json!("x"), None),
            (json!([null]), None),
            (json!({}), None),
            (json!("\"[1]\""), None),
        ] {
            assert_eq!(as_vector(&value), vector, "{value}");
        }
        for (path, normal) in [
            ("", "."),
            ("/", "/"),
            ("//", "//"),
            ("///a", "/a"),
            ("//a/..", "//"),
            ("a//b/./c/..", "a/b"),
            ("../a", "../a"),
            ("a/../../b/..", ".."),
            ("/../a", "/a"),
            ("a/", "a"),
            ("...", "..."),
        ] {
            assert_eq!(normpath(path), normal, "{path}");
        }
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), None);
        assert_eq!(cosine(&[0.0], &[1.0]), None);
    }

    /// Every expected text is what the Python printed for the same tree.
    #[tokio::test]
    async fn searches_answer_as_the_python_did() {
        let usual = Tuning::default;
        let top = |top_k| Tuning { top_k, ..usual() };
        let beam = |beam_width| Tuning {
            beam_width,
            ..usual()
        };
        let depth = |max_depth| Tuning {
            max_depth,
            ..usual()
        };
        let (_dir, disk) = on_disk(&DISK);
        let strict = Tuning {
            min_score: 0.9,
            ..usual()
        };
        let mut learned = disk.clone();
        learned.leaf_vecs = Arc::default();
        let twin = learned.clone();
        let vector = vec![1.0, 0.2];
        learned
            .learned()
            .insert(("alpha/deep".into(), "7".into()), vector);

        let mut twenty = areas(20);
        twenty[2].1["leaf_docs"][7]["summary"] =
            json!("wireguard tunnels handshake failure checklist");
        let twenty = tree(twenty);
        // All documents share one direction, so only the summaries of the nodes tell them apart.
        let mut collapsed = areas(4);
        for (at, (_, node)) in collapsed[1..].iter_mut().enumerate() {
            node["emb"] = (0..6).map(|i| f64::from(i == at)).collect();
            for leaf in node["leaf_docs"].as_array_mut().unwrap() {
                leaf["emb"] = json!([1, 1, 1, 1, 1, 1]);
            }
        }
        let collapsed = tree(collapsed);
        let one = tree(areas(1));
        #[rustfmt::skip]
        let looped = tree(vec![
            ("a", json!({"summary": "alpha", "children": ["../b"]})),
            ("b", json!({"summary": "alpha", "children": ["../a"], "leaf_docs": [{"id": "d", "summary": "alpha doc"}]})),
        ]);
        #[rustfmt::skip]
        let single = tree(vec![
            ("root", json!({"summary": "Root dir", "leaf_docs": [{"id": "doc1", "summary": "Target content"}]})),
        ]);
        #[rustfmt::skip]
        let small = tree(vec![
            (".", json!({"summary": "MiOS agent runtime modules", "children": ["pipe", "ai"]})),
            ("pipe", json!({"summary": "OpenAI-compatible agent gateway, orchestration, routing", "leaf_docs": [
                {"id": "server", "summary": "HTTP gateway server for agent requests"},
                {"id": "council", "summary": "DCI deliberation and council"}]})),
            ("ai", json!({"summary": "AI inference adapters, CUDA and ROCm backends", "leaf_docs": [
                {"id": "cuda", "summary": "CUDA graph capture replay"},
                {"id": "rocm", "summary": "ROCm paged attention"}]})),
        ]);
        let (dir, rootless) = on_disk(&ROOTLESS);
        let absent = load_manifest_tree(&dir.path().join("absent"));
        let lanes = Lanes::start().await;
        let app = lanes.app();
        let near = Some(&[1.0, 0.2][..]);
        let identity = Some(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0][..]);
        let handshake = "wireguard tunnels handshake failure";
        let every = "storage-0=0.0 storage-1=0.0 network-0=0.0 network-1=0.0 inference-0=0.0 inference-1=0.0 identity-0=0.0 identity-1=0.0 desktop-0=0.0 desktop-1=0.0 build-0=0.0 build-1=0.0";
        let hidden = "storage-0=0.408248 storage-1=0.408248 storage-2=0.408248 storage-3=0.408248";
        #[rustfmt::skip]
        let cases = [
            // Eight statistics: a flat search, eleven: a walk.
            ("words", &disk, usual(), "kernel scheduler", None, "alpha alpha/deep", "sched=1.0 7=0.5", "4 3 13 3 3 0 2 22 2 2 -0.6923"),
            ("no choice opens every branch", &disk, usual(), "zzz", None, "", "cups=0.0 sched=0.0 7=0.0", "4 3 13 4 0 2 2 26 3 3 -1.0"),
            ("a branch without a manifest", &disk, usual(), "queues", None, "gone gone zeta", "cups=1.0", "4 3 13 2 1 0 1 11 1 1 0.1538"),
            ("lowest score", &disk, strict, "kernel", near, "alpha alpha/deep", "7=1.0", "4 3 13 3 3 0 2 22 2 1 -0.6923"),
            ("a clone's learned vector", &twin, usual(), "kernel scheduler", near, "alpha alpha/deep", "7=1.0 sched=0.745241", "4 3 13 3 3 0 2 22 2 2 -0.6923"),
            ("no root manifest", &rootless, usual(), "needle", None, "one", "x=1.0", "2 1 2 2 0 0 1 3 1 1 -0.5"),
            ("no directory", &absent, usual(), "q", None, "", "", "1 0 0 1 0 0 0 0 0 0 0.0"),
            ("20 per area", &twenty, usual(), handshake, None, "network", "network-7=1.0", "7 120 1083 2 5 0 1 254 20 1 0.7655"),
            ("collapsed", &collapsed, top(4), "who may sign in", identity, "identity", "identity-0=0.408248 identity-1=0.408248 identity-2=0.408248 identity-3=0.408248", "7 24 212 2 5 0 1 107 4 4 0.4953"),
            ("no choice", &tree(areas(2)), top(50), "zzz_no_such_term", None, "", every, "7 12 106 7 0 1 1 177 12 12 -0.6698"),
            ("beam of one", &one, beam(1), "gpu", None, "storage network", "storage-0=0.0", "7 6 53 2 5 0 1 80 1 1 -0.5094"),
            ("beam of none", &one, beam(0), "gpu", None, "storage network", "", "7 6 53 1 6 0 1 71 0 0 -0.3396"),
            ("beam below none", &one, beam(-1), "gpu", None, "storage network build", "storage-0=0.0 network-0=0.0", "7 6 53 3 4 0 1 89 2 2 -0.6792"),
            ("depth of one", &one, depth(1), "gpu", None, "storage", "", "7 6 53 1 5 0 1 71 0 0 -0.3396"),
            ("cycle", &looped, depth(50), "alpha", None, "a b", "d=1.0", "2 1 3 2 0 0 2 7 1 1 -1.3333"),
            ("root only", &single, usual(), "Target", None, "", "doc1=1.0", "1 1 4 1 0 0 0 4 1 1 0.0"),
            ("deliberation", &small, usual(), "DCI deliberation council", None, "pipe", "council=1.0", "3 4 29 2 1 0 1 43 2 1 -0.4828"),
            ("nothing relevant", &small, usual(), "xyz_unknown_topic_zzz", None, "", "server=0.0 council=0.0 cuda=0.0 rocm=0.0", "3 4 29 3 0 1 1 55 4 4 -0.8966"),
            ("in the model's order", &small, top(2), "gateway inference CUDA", None, "ai pipe", "cuda=0.333333 server=0.333333", "3 4 29 3 0 0 1 55 4 2 -0.8966"),
            ("flat vector", &disk, usual(), "kernel scheduler", near, "", "sched=0.745241 7=0.5 cups=0.196116", "4 3 13 4 3 13 3 0.0"),
            ("20 per area, flat", &twenty, usual(), handshake, None, "", "network-7=1.0", "7 120 1083 7 120 1083 1 0.0"),
            ("collapsed, flat", &collapsed, top(4), "who may sign in", identity, "", hidden, "7 24 212 7 24 212 4 0.0"),
        ];
        for (label, rag, tuning, query, qvec, picks, docs, stats) in cases {
            lanes.pick(picks);
            let mut rag = rag.clone();
            rag.tuning = tuning;
            let got = if stats.split(' ').count() == 8 {
                rag.flat_retrieve(query, qvec)
            } else {
                let walked = rag.select(&app, query).await;
                finish(walked.stats, rag.rank(query, &walked.candidates, qvec))
            };
            check(label, got, docs, stats, "");
        }

        // Only the documents the walk reaches are embedded, each once. The database is away.
        lanes.pick("desktop");
        let five = tree(areas(5));
        let query = "topic desktop compositor windows";
        let walked = "7 30 265 2 5 0 1 116 5 5 0.5623";
        let all = "desktop-0=1.0 desktop-1=1.0 desktop-2=1.0 desktop-3=1.0 desktop-4=1.0";
        let none = "storage-0=0.0 storage-1=0.0 storage-2=0.0 storage-3=0.0 storage-4=0.0";
        let note = |i| format!("search_document: reference note {i} for topic desktop");
        let asked = format!("search_query: {query}");
        #[rustfmt::skip]
        let cases = [
            ("two embeds", query, false, 2, "desktop-0=1.0 desktop-1=1.0 desktop-2=0.5 desktop-3=0.5 desktop-4=0.5", walked, r#""leaf_embeds": 2, "vector": true, "#, vec![asked.clone(), note(0), note(1)]),
            ("the other three", query, false, 64, all, walked, r#""leaf_embeds": 3, "vector": true, "#, vec![asked.clone(), note(2), note(3), note(4)]),
            ("all known", query, false, 64, all, walked, r#""leaf_embeds": 0, "vector": true, "#, vec![asked]),
            ("flat without a vector", "compositor", true, 64, none, "7 30 265 7 30 265 5 0.0", "", vec!["search_query: compositor".into()]),
        ];
        for (label, query, flat, most, docs, stats, more, texts) in cases {
            let got = aretrieve(&app, &five, query, flat, most).await;
            check(label, got, docs, stats, more);
            assert_eq!(lanes.sent(), texts, "{label}");
        }
        for flat in [false, true] {
            assert_eq!(pg_retrieve(&app, "q", flat, usual()).await, None);
        }
        assert_eq!(sync_to_pg(&app, &five, 2000, None).await, None);
        assert_eq!(lanes.sent(), [""; 0]);
        let (nodes, leaf) = (
            json!([{"summary": "top"}]),
            json!({"doc_id": 1, "summary": "one"}),
        );
        assert_eq!(upsert_path_to_pg(&app, &nodes, &leaf, "v1").await, Ok(None));
        assert_eq!(lanes.sent(), ["search_document: top"]);
    }

    /// The stored rows of a posted path, or the Python's refusal.
    #[test]
    fn a_posted_path_is_checked() {
        let root = json!({"path": ".", "summary": "top"});
        let area = json!({"path": "a", "parent_path": ".", "summary": "area"});
        let leaf =
            json!({"node_path": "a", "doc_id": "d", "doc_path": "a/d.md", "summary": "paper"});
        let with = |row: &Value, more: Value| {
            let mut row = row.clone();
            update(&mut row, more);
            row
        };
        let required = "nodes and leaf are required";
        let object = "each node must be an object";
        let unique = "node paths must be unique and relative";
        let ordered = "nodes must be an ordered ancestor path";
        let summary = "each manifest node needs a summary";
        let named = "leaf must name the final node and include doc_id and summary";
        let relative = "document path must be relative";
        let belong = "document path must belong to the final manifest node";
        let mut cases = vec![
            (Value::Null, leaf.clone(), required),
            (json!([]), leaf.clone(), required),
            (json!([root, area]), json!([leaf]), required),
            (json!([5]), leaf.clone(), object),
            (json!([root, area, area]), leaf.clone(), unique),
            (json!([area]), leaf.clone(), ordered),
            (
                json!([root, {"path": "a", "summary": "s"}]),
                leaf.clone(),
                ordered,
            ),
        ];
        for path in ["/", "..", "../a", "a/../..", "..\\a"] {
            cases.push((
                json!([with(&root, json!({"path": path}))]),
                leaf.clone(),
                unique,
            ));
        }
        for text in [json!(null), json!(" \u{1c}"), json!(0)] {
            let nodes = json!([root, with(&area, json!({"summary": text}))]);
            cases.push((nodes, leaf.clone(), summary));
            cases.push((
                json!([root, area]),
                with(&leaf, json!({"summary": text})),
                named,
            ));
            cases.push((
                json!([root, area]),
                with(&leaf, json!({"doc_id": text})),
                named,
            ));
        }
        for (key, value, why) in [
            ("node_path", ".", named),
            ("doc_path", "/a/d", relative),
            ("doc_path", "a\\..\\a\\d", relative),
            ("doc_path", "d", belong),
            ("doc_path", "a", belong),
            ("doc_path", "a/b/d", belong),
        ] {
            cases.push((json!([root, area]), with(&leaf, json!({key: value})), why));
        }
        for (nodes, leaf, why) in cases {
            let refused = document_path(&nodes, &leaf).err();
            assert_eq!(refused, Some(why), "{nodes} {leaf}");
        }
        let nodes =
            json!([{"summary": " top\n"}, {"path": "win\\x\\", "parent_path": "./", "summary": 5}]);
        let leaf = json!({"node_path": "win/./x", "doc_id": 7, "doc_path": "win\\x\\..a", "summary": " s "});
        let stored = document_path(&nodes, &leaf).unwrap();
        assert_eq!(
            json!([stored.nodes, stored.leaf]),
            json!([[
                {"path": ".", "parent_path": null, "summary": "top"},
                {"path": "win/x", "parent_path": ".", "summary": "5"},
            ], {"node_path": "win/x", "doc_id": "7", "doc_path": "win/x/..a", "summary": "s"}])
        );
        let bare = json!({"doc_id": "d", "doc_path": "", "summary": "s"});
        assert_eq!(
            document_path(&json!([root]), &bare).unwrap().leaf["doc_path"],
            Value::Null
        );
    }

    /// An embedding lane counting each area's name in a text, no vector when it names none, and a model that chooses
    /// the branches in `picks` that it is offered, in that order, or fails.
    struct Lanes {
        base: String,
        embedded: Arc<Mutex<Vec<String>>>,
        picks: Arc<Mutex<String>>,
    }

    impl Lanes {
        async fn start() -> Lanes {
            let (embedded, picks) = (
                Arc::<Mutex<Vec<String>>>::default(),
                Arc::<Mutex<String>>::default(),
            );
            let (seen, wanted) = (embedded.clone(), picks.clone());
            let embed = move |axum::Json(body): axum::Json<Value>| async move {
                let text = body["input"].as_str().unwrap().to_owned();
                let words: Vec<_> = text.split([' ', '-']).collect();
                let mut vec = AREAS
                    .map(|(area, _)| words.iter().filter(|w| **w == area).count())
                    .to_vec();
                if vec.iter().all(|n| *n == 0) {
                    vec.clear();
                } else {
                    // As long as the vectors the tables hold.
                    vec.resize(768, 0);
                }
                seen.lock().unwrap().push(text);
                axum::Json(json!({"data": [{"embedding": vec}]}))
            };
            let choose = move |axum::Json(body): axum::Json<Value>| async move {
                let asked = py::loads(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                let offered = asked["children"].as_array().unwrap();
                let picks = wanted.lock().unwrap().clone();
                let picks: Vec<_> = picks
                    .split_whitespace()
                    .filter(|pick| offered.iter().any(|child| child["id"] == **pick))
                    .collect();
                let content = json!({"selected_ids": picks}).to_string();
                axum::Json(json!({"choices": [{"message": {"content": content}}]}))
            };
            let router = axum::Router::new()
                .route("/v1/embeddings", axum::routing::post(embed))
                .route("/v1/chat/completions", axum::routing::post(choose));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await });
            Lanes {
                base,
                embedded,
                picks,
            }
        }

        fn env(&self) -> [(&'static str, String); 3] {
            [
                (
                    "MIOS_VERB_EMBED_URL",
                    format!("{}/v1/embeddings", self.base),
                ),
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", self.base.clone()),
                ("MIOS_AGENT_PIPE_PLANNER_MODEL", "m".into()),
            ]
        }

        /// An App with these lanes and without a database.
        fn app(&self) -> Arc<App> {
            let env = self.env();
            let mut env: Vec<_> = env.iter().map(|(key, to)| (*key, to.as_str())).collect();
            env.extend([
                ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
                ("MIOS_PORTS_PGVECTOR", "1"),
            ]);
            App::for_test("", &env)
        }

        fn pick(&self, picks: &str) {
            *self.picks.lock().unwrap() = picks.into();
        }

        /// The texts embedded since the last call.
        fn sent(&self) -> Vec<String> {
            std::mem::take(&mut *self.embedded.lock().unwrap())
        }
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_tree_is_kept_and_searched_in_postgres() {
        let database = Database::with_schema("manifest").await;
        let lanes = Lanes::start().await;
        lanes.pick("storage network");
        let env = lanes.env();
        let env: Vec<_> = env.iter().map(|(key, to)| (*key, to.as_str())).collect();
        let app = database.app("", &env);
        let top = |top_k| Tuning {
            top_k,
            ..Tuning::default()
        };
        assert_eq!(pg_retrieve(&app, "q", false, top(5)).await, None);

        let mut four = areas(4);
        for (area, node) in &mut four[1..] {
            node["summary"] = format!("{} {area}", node["summary"].as_str().unwrap()).into();
        }
        let mut fewer = four.clone();
        fewer.pop();
        fewer[0].1["children"].as_array_mut().unwrap().pop();
        fewer[1].1["leaf_docs"].as_array_mut().unwrap().pop();
        let stored = "SELECT (SELECT count(*) FROM manifest_node) AS nodes, (SELECT count(*) FROM manifest_leaf) AS leaves,
            (SELECT parent_path FROM manifest_node WHERE path = 'build') AS parent,
            (SELECT emb_version FROM manifest_leaf WHERE doc_id = 'build-0' AND emb IS NOT NULL) AS version";
        let kept = |nodes, leaves, parent: Value, version: Value| json!([{"nodes": nodes, "leaves": leaves, "parent": parent, "version": version}]);
        let build = kept(7, 24, json!("."), json!("v1"));
        let gone = kept(6, 19, Value::Null, Value::Null);
        // The numbers are nodes, documents, embedded, not embedded; a row's stored vector stays with its text.
        #[rustfmt::skip]
        let steps = [
            ("first", four.clone(), 2000, Some("v1"), [7, 24, 30, 1], build.clone()),
            ("again", four, 2000, None, [7, 24, 0, 1], build),
            ("shrunk", fewer, 0, None, [6, 19, 0, 1], gone),
            ("two embeds", areas(1), 2, None, [7, 6, 0, 13], kept(7, 6, json!("."), Value::Null)),
            ("nine embeds", areas(1), 9, None, [7, 6, 2, 11], kept(7, 6, json!("."), Value::Null)),
        ];
        for (label, manifests, most, version, [nodes, leaves, embedded, pending], kept) in steps {
            if label == "two embeds" {
                let clear = "DELETE FROM manifest_node";
                database.client.batch_execute(clear).await.unwrap();
            }
            assert_eq!(
                sync_to_pg(&app, &tree(manifests), most, version).await,
                Some(
                    json!({"nodes": nodes, "leaves": leaves, "embedded": embedded, "pending_embeds": pending})
                ),
                "{label}"
            );
            assert_eq!(Value::from(database.rows(stored).await), kept, "{label}");
            if label != "again" {
                continue;
            }
            // The four documents of the area are equally near; any three may come.
            for flat in [false, true] {
                lanes.pick("storage");
                let found = pg_retrieve(&app, "storage quotas", flat, top(3)).await;
                let (docs, stats) = found.unwrap();
                for found in &docs {
                    let id = found["id"].as_str().unwrap();
                    assert!(id.starts_with("storage-"), "{id}");
                    assert_eq!(py::dumps(found), doc(id, "1.0"));
                }
                let more = r#""vector": true, "source": "postgres", "#;
                let want = if flat {
                    format!(
                        r#"{{"nodes_total": 7, "leaves_total": 24, "flat_tokens": 212, "mode": "flat", "nodes_visited": 7, "branches_pruned": 0, "fallback_expansions": 0, "disclosed_tokens": 212, "leaves_scored": 24, {more}"returned": 3, "token_savings": 0.0}}"#
                    )
                } else {
                    stats_text("7 24 212 2 5 0 1 118 4 3 0.4434", more)
                };
                assert_eq!(py::dumps(&stats), want);
            }
            lanes.pick("network");
            let query = "firewall routing note 2";
            check(
                "by words",
                pg_retrieve(&app, query, false, top(5)).await.unwrap(),
                "network-2=0.5 network-0=0.25 network-1=0.25 network-3=0.25",
                "7 24 212 2 5 0 1 118 4 4 0.4434",
                r#""vector": false, "source": "postgres", "#,
            );
        }

        // One posted document: its rows and those above it change, a vector stays with its text, siblings stay.
        let nodes = json!([
            {"path": ".", "summary": "MiOS papers"},
            {"path": "new", "parent_path": ".", "summary": "storage of otters"},
        ]);
        let stored = "SELECT node_path, doc_id, doc_path, leaf.summary, leaf.emb IS NOT NULL AS embedded, leaf.emb_version,
                parent_path, node.summary AS area, node.emb IS NOT NULL AS area_embedded,
                (SELECT count(*) FROM manifest_node) AS nodes, (SELECT count(*) FROM manifest_leaf) AS leaves
            FROM manifest_leaf leaf JOIN manifest_node node ON node.path = node_path WHERE node_path = 'new'";
        for (summary, embedded, row_embedded) in
            [("desktop otters", 2, true), ("plain otters", 1, false)]
        {
            let leaf = json!({"node_path": "new", "doc_id": 1, "doc_path": "new\\1.md", "summary": summary});
            assert_eq!(
                upsert_path_to_pg(&app, &nodes, &leaf, "v2").await,
                Ok(Some(
                    json!({"nodes_updated": 2, "leaves_updated": 1, "embedded": embedded, "pending_embeds": 3 - embedded})
                )),
            );
            assert_eq!(
                Value::from(database.rows(stored).await),
                json!([{"node_path": "new", "doc_id": "1", "doc_path": "new/1.md", "summary": summary,
                    "embedded": row_embedded, "emb_version": "v2", "parent_path": ".", "area": "storage of otters",
                    "area_embedded": true, "nodes": 8, "leaves": 7}])
            );
        }
        lanes.pick("new");
        let (docs, _) = pg_retrieve(&app, "otters", false, top(1)).await.unwrap();
        assert_eq!(docs[0]["path"], "new/1.md");
    }
}
