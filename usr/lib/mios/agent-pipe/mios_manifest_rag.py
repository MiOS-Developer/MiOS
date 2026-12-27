# AI-hint: Manifest-guided tree retrieval: prune node summaries top-down, then rank surviving leaves by vector similarity.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
# AI-functions: from_dict, __init__, register_node, retrieve, retrieve_with_stats, select, select_async, rank, flat_retrieve, to_rows, from_rows, aretrieve, pg_retrieve, sync_to_pg, upsert_path_to_pg, estimate_tokens, _keyword_pruner, load_manifest_tree, ManifestNode, ManifestRAG

"""
mios_manifest_rag.py — task_287 MAO-04
Manifest-Guided Progressive-Disclosure Tree Retrieval.

Prevents cosine vector space collapse by navigating a hierarchical manifest
tree top-down (LLM-select pruning on node summaries) before executing vector
similarity on leaf documents.

manifest.json format at each node:
  {
    "summary": "<natural language description of this directory>",
    "children": ["subdir-a", "subdir-b", ...],
    "leaf_docs": [{"id": "...", "path": "...", "summary": "..."}]
  }
"""
from __future__ import annotations

import json
import logging
import math
import posixpath
import re
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Awaitable, Callable, Iterable, Optional

log = logging.getLogger(__name__)

# Callable type: (query, candidates: list[dict]) -> list[dict] (pruned & ranked)
NodePruner = Callable[[str, list[dict[str, Any]]], list[dict[str, Any]]]
AsyncNodePruner = Callable[[str, list[dict[str, Any]]], Awaitable[list[dict[str, Any]]]]
Embedder = Callable[[str], Optional[list[float]]]
AsyncEmbedder = Callable[[str, str], Awaitable[Optional[list[float]]]]

QUERY_PREFIX = "search_query: "
DOC_PREFIX = "search_document: "

_WORD_RE = re.compile(r"[a-z0-9_]+")


def _words(text: Any) -> set[str]:
    return set(_WORD_RE.findall(str(text or "").lower()))


def estimate_tokens(text: Any) -> int:
    """Approximate token count (4 chars per token) of a disclosed summary."""
    text = str(text or "")
    return (len(text) + 3) // 4 if text else 0


def _as_vector(value: Any) -> Optional[list[float]]:
    if isinstance(value, str):
        try:
            value = json.loads(value)
        except ValueError:
            return None
    if not isinstance(value, (list, tuple)) or not value:
        return None
    try:
        return [float(x) for x in value]
    except (TypeError, ValueError):
        return None


def _cosine(a: Optional[list[float]], b: Optional[list[float]]) -> Optional[float]:
    if not a or not b or len(a) != len(b):
        return None
    na = math.sqrt(sum(x * x for x in a))
    nb = math.sqrt(sum(x * x for x in b))
    if na == 0.0 or nb == 0.0:
        return None
    return sum(x * y for x, y in zip(a, b)) / (na * nb)


@dataclass
class ManifestNode:
    path:     str
    summary:  str
    children: list[str]           = field(default_factory=list)
    leaf_docs: list[dict[str, Any]] = field(default_factory=list)
    emb: Optional[list[float]]    = None

    @classmethod
    def from_dict(cls, path: str, d: dict[str, Any]) -> "ManifestNode":
        children = d.get("children") or []
        leaf_docs = d.get("leaf_docs") or []
        return cls(
            path=path,
            summary=str(d.get("summary") or ""),
            children=[str(c) for c in children if isinstance(c, str) and c],
            leaf_docs=[dict(x) for x in leaf_docs if isinstance(x, dict)],
            emb=_as_vector(d.get("emb")),
        )

class ManifestRAG:
    """
    Progressive disclosure retrieval over a manifest tree.

    `pruner` selects and re-ranks child nodes or leaf documents by
    LLM-assisted relevance.  In dry-run / unit-test mode a simple
    substring keyword filter serves as the pruner.
    """

    def __init__(self, root_node: ManifestNode,
                 pruner: NodePruner | None = None,
                 max_depth: int = 6,
                 top_k: int = 5,
                 beam_width: int = 3,
                 branch_ratio: float = 0.5,
                 min_score: float = 0.0,
                 embed: Embedder | None = None) -> None:
        self.root    = root_node
        self.pruner  = pruner
        self.max_depth = max_depth
        self.top_k   = top_k
        self.beam_width = max(1, int(beam_width))
        self.branch_ratio = min(1.0, max(0.0, float(branch_ratio)))
        self.min_score = float(min_score)
        self.embed = embed
        self._node_registry: dict[str, ManifestNode] = {root_node.path: root_node}
        self._leaf_vecs: dict[tuple[str, str], list[float]] = {}

    def register_node(self, node: ManifestNode) -> None:
        self._node_registry[node.path] = node

    def retrieve(self, query: str) -> list[dict[str, Any]]:
        """Top-k leaf documents after top-down branch pruning."""
        return self.retrieve_with_stats(query)[0]

    def retrieve_with_stats(self, query: str, qvec: Optional[list[float]] = None,
                            ) -> tuple[list[dict[str, Any]], dict[str, Any]]:
        if qvec is None and self.embed is not None:
            qvec = _as_vector(self.embed(QUERY_PREFIX + query))
        candidates, stats = self.select(query, qvec)
        if qvec is not None and self.embed is not None:
            for cand in candidates:
                if self.leaf_vector(cand) is None:
                    self.set_leaf_vector(
                        cand, self.embed(DOC_PREFIX + str(cand.get("summary") or "")))
        docs = self.rank(query, candidates, qvec)
        return docs, self._finish(stats, docs)

    def flat_retrieve(self, query: str, qvec: Optional[list[float]] = None,
                      ) -> tuple[list[dict[str, Any]], dict[str, Any]]:
        """Baseline: score every leaf in the tree with no branch pruning."""
        candidates = [c for node in self._node_registry.values()
                      for c in self._leaf_candidates(node)]
        stats = self._base_stats()
        stats.update(mode="flat", nodes_visited=stats["nodes_total"],
                     leaves_scored=len(candidates),
                     disclosed_tokens=stats["flat_tokens"])
        docs = self.rank(query, candidates, qvec)
        return docs, self._finish(stats, docs)

    def select(self, query: str, qvec: Optional[list[float]] = None,
               ) -> tuple[list[dict[str, Any]], dict[str, Any]]:
        """Walk top-down and return the leaf candidates of surviving branches."""
        stats = self._base_stats()
        stats.update(mode="hierarchical", nodes_visited=0, branches_pruned=0,
                     fallback_expansions=0, disclosed_tokens=0, visited=[])
        candidates: list[dict[str, Any]] = []
        self._walk(self.root, query, qvec, 0, set(), candidates, stats)
        stats["leaves_scored"] = len(candidates)
        stats["disclosed_tokens"] += sum(
            estimate_tokens(c.get("summary")) for c in candidates)
        return candidates, stats

    async def select_async(self, query: str, qvec: Optional[list[float]],
                           pruner: AsyncNodePruner,
                           ) -> tuple[list[dict[str, Any]], dict[str, Any]]:
        """Walk manifests with an async model selector; expand a node on selector failure."""
        stats = self._base_stats()
        stats.update(mode="hierarchical", nodes_visited=0, branches_pruned=0,
                     fallback_expansions=0, llm_selects=0, llm_fallbacks=0,
                     disclosed_tokens=0, visited=[])
        candidates: list[dict[str, Any]] = []

        async def walk(node: ManifestNode, depth: int, seen: set[str]) -> None:
            if depth >= self.max_depth or node.path in seen:
                return
            seen.add(node.path)
            stats["nodes_visited"] += 1
            stats["visited"].append(node.path)
            child_candidates = []
            for child in node.children:
                child_node = self._node_registry.get(child)
                child_candidates.append({
                    "id": child,
                    "summary": child_node.summary if child_node else child,
                    "emb": child_node.emb if child_node else None,
                })
            if child_candidates:
                stats["disclosed_tokens"] += sum(
                    estimate_tokens(item["summary"]) for item in child_candidates)
                stats["llm_selects"] += 1
                try:
                    selected = await pruner(query, [dict(c) for c in child_candidates])
                    by_id = {str(c["id"]): c for c in child_candidates}
                    ids = []
                    for item in selected:
                        item_id = str(item.get("id")) if isinstance(item, dict) else str(item)
                        if item_id in by_id and item_id not in ids:
                            ids.append(item_id)
                    if not ids:
                        raise ValueError("manifest selector returned no valid child")
                    ranked = [by_id[item_id] for item_id in ids[:self.beam_width]]
                except Exception as exc:  # noqa: BLE001 -- preserve recall when model selection fails
                    log.info("ManifestRAG: model selection failed at %s; expanding children: %s",
                             node.path, type(exc).__name__)
                    stats["llm_fallbacks"] += 1
                    stats["fallback_expansions"] += 1
                    ranked = child_candidates
                stats["branches_pruned"] += max(0, len(child_candidates) - len(ranked))
                for child_meta in ranked:
                    child_node = self._node_registry.get(str(child_meta.get("id")))
                    if child_node:
                        await walk(child_node, depth + 1, seen)
            candidates.extend(self._leaf_candidates(node))

        await walk(self.root, 0, set())
        stats["leaves_scored"] = len(candidates)
        stats["disclosed_tokens"] += sum(
            estimate_tokens(c.get("summary")) for c in candidates)
        return candidates, stats

    def rank(self, query: str, candidates: list[dict[str, Any]],
             qvec: Optional[list[float]] = None) -> list[dict[str, Any]]:
        """Order leaf candidates by vector similarity, else by keyword overlap."""
        if not candidates:
            return []
        if self.pruner is not None and qvec is None:
            ranked = [(None, c) for c in self.pruner(query, candidates)]
        else:
            q_words = _words(query)
            scored = [(self._score(q_words, qvec, c, self.leaf_vector(c)), c)
                      for c in candidates]
            if max(s for s, _ in scored) > 0.0:
                floor = self.min_score if qvec is not None else 0.0
                scored = [(s, c) for s, c in scored
                          if s > 0.0 and s >= floor]
                scored.sort(key=lambda x: -x[0])
            ranked = scored
        out = []
        for score, cand in ranked[:max(0, int(self.top_k))]:
            doc = {k: v for k, v in cand.items() if k != "emb"}
            if score is not None:
                doc["score"] = round(float(score), 6)
            out.append(doc)
        return out

    def leaf_vector(self, cand: dict[str, Any]) -> Optional[list[float]]:
        vec = _as_vector(cand.get("emb"))
        if vec is None:
            vec = self._leaf_vecs.get((str(cand.get("node")), str(cand.get("id"))))
        return vec

    def set_leaf_vector(self, cand: dict[str, Any], vec: Any) -> None:
        vec = _as_vector(vec)
        if vec is not None:
            self._leaf_vecs[(str(cand.get("node")), str(cand.get("id")))] = vec

    def to_rows(self) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
        """Rows for the manifest_node and manifest_leaf tables, parents first."""
        parents: dict[str, str] = {}
        order: list[str] = []
        queue = [self.root.path]
        while queue:
            path = queue.pop(0)
            if path in order or path not in self._node_registry:
                continue
            order.append(path)
            for child in self._node_registry[path].children:
                if child in self._node_registry and child not in parents \
                        and child != self.root.path:
                    parents[child] = path
                    queue.append(child)
        nodes, leaves = [], []
        for path in order:
            node = self._node_registry[path]
            nodes.append({"path": path, "parent_path": parents.get(path),
                          "summary": node.summary, "emb": node.emb})
            for leaf in self._leaf_candidates(node):
                leaves.append({"node_path": path, "doc_id": str(leaf.get("id")),
                               "doc_path": leaf.get("path"),
                               "summary": str(leaf.get("summary") or ""),
                               "emb": self.leaf_vector(leaf)})
        return nodes, leaves

    @classmethod
    def from_rows(cls, node_rows: Iterable[dict[str, Any]],
                  leaf_rows: Iterable[dict[str, Any]],
                  **kwargs: Any) -> Optional["ManifestRAG"]:
        """Rebuild a tree from manifest_node / manifest_leaf rows."""
        nodes: dict[str, ManifestNode] = {}
        parent_of: dict[str, Any] = {}
        for row in node_rows:
            path = str(row.get("path") or "")
            if not path:
                continue
            nodes[path] = ManifestNode(path=path, summary=str(row.get("summary") or ""),
                                       emb=_as_vector(row.get("emb")))
            parent_of[path] = row.get("parent_path")
        roots = [p for p in sorted(nodes) if parent_of.get(p) not in nodes]
        if not roots:
            return None
        for path in sorted(nodes):
            parent = parent_of.get(path)
            if parent in nodes and parent != path:
                nodes[parent].children.append(path)
        for row in leaf_rows:
            node = nodes.get(str(row.get("node_path") or ""))
            if node is None:
                continue
            leaf = {"id": str(row.get("doc_id") or ""),
                    "summary": str(row.get("summary") or "")}
            if row.get("doc_path"):
                leaf["path"] = row["doc_path"]
            vec = _as_vector(row.get("emb"))
            if vec is not None:
                leaf["emb"] = vec
            node.leaf_docs.append(leaf)
        if len(roots) == 1:
            root = nodes[roots[0]]
        else:
            root = ManifestNode(path="", summary="root", children=roots)
        rag = cls(root_node=root, **kwargs)
        for node in nodes.values():
            rag.register_node(node)
        return rag

    def _base_stats(self) -> dict[str, Any]:
        leaves = [c for node in self._node_registry.values() for c in node.leaf_docs]
        return {
            "nodes_total": len(self._node_registry),
            "leaves_total": len(leaves),
            "flat_tokens": sum(estimate_tokens(c.get("summary")) for c in leaves),
        }

    def _finish(self, stats: dict[str, Any],
                docs: list[dict[str, Any]]) -> dict[str, Any]:
        flat = stats.get("flat_tokens") or 0
        disclosed = stats.get("disclosed_tokens") or 0
        stats["returned"] = len(docs)
        stats.pop("visited", None)
        stats["token_savings"] = round(1.0 - disclosed / flat, 4) if flat else 0.0
        return stats

    @staticmethod
    def _leaf_candidates(node: ManifestNode) -> list[dict[str, Any]]:
        return [{**leaf, "node": node.path} for leaf in node.leaf_docs]

    @staticmethod
    def _score(q_words: set[str], qvec: Optional[list[float]],
               cand: dict[str, Any], vec: Optional[list[float]]) -> float:
        cos = _cosine(qvec, vec) if qvec is not None else None
        if cos is not None:
            return cos
        if not q_words:
            return 0.0
        return len(q_words & _words(cand.get("summary"))) / len(q_words)

    def _select_children(self, query: str, qvec: Optional[list[float]],
                         cands: list[dict[str, Any]], stats: dict[str, Any],
                         ) -> list[dict[str, Any]]:
        if self.pruner is not None:
            return self.pruner(query, cands)
        q_words = _words(query)
        scored = [(self._score(q_words, qvec, c, c.get("emb")), c) for c in cands]
        best = max(s for s, _ in scored)
        if best <= 0.0:
            # No evidence for any branch: expanding all of them keeps recall.
            stats["fallback_expansions"] += 1
            return cands
        kept = [(s, c) for s, c in scored if s > 0.0 and s >= best * self.branch_ratio]
        kept.sort(key=lambda x: -x[0])
        return [c for _, c in kept[:self.beam_width]]

    def _walk(self, node: ManifestNode, query: str, qvec: Optional[list[float]],
              depth: int, seen: set[str], candidates: list[dict[str, Any]],
              stats: dict[str, Any]) -> None:
        if depth >= self.max_depth or node.path in seen:
            return
        seen.add(node.path)
        stats["nodes_visited"] += 1
        stats["visited"].append(node.path)

        child_candidates = []
        for child in node.children:
            child_node = self._node_registry.get(child)
            child_candidates.append({
                "id": child,
                "summary": child_node.summary if child_node else child,
                "emb": child_node.emb if child_node else None,
            })
        if child_candidates:
            stats["disclosed_tokens"] += sum(
                estimate_tokens(c["summary"]) for c in child_candidates)
            ranked = self._select_children(query, qvec, child_candidates, stats)
            stats["branches_pruned"] += max(0, len(child_candidates) - len(ranked))
            for child_meta in ranked:
                child_node = self._node_registry.get(child_meta.get("id"))
                if child_node:
                    self._walk(child_node, query, qvec, depth + 1, seen,
                               candidates, stats)

        candidates.extend(self._leaf_candidates(node))

def _keyword_pruner(query: str,
                    candidates: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """
    Simple keyword-match pruner for unit tests.
    Keeps candidates whose summary contains any token from the query.
    Falls back to all candidates when nothing matches.
    """
    tokens = set(query.lower().split())
    scored = []
    for c in candidates:
        summary_tokens = set(c.get("summary", "").lower().split())
        score = len(tokens & summary_tokens)
        scored.append((score, c))
    scored.sort(key=lambda x: -x[0])
    relevant = [c for sc, c in scored if sc > 0]
    return relevant or candidates

async def aretrieve(rag: ManifestRAG, query: str, embed: AsyncEmbedder | None,
                    *, flat: bool = False, max_leaf_embeds: int = 64,
                    llm_pruner: AsyncNodePruner | None = None,
                    ) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Prune first, then embed only the surviving leaves that lack a vector."""
    qvec = _as_vector(await embed(query, QUERY_PREFIX)) if embed else None
    if flat:
        return rag.flat_retrieve(query, qvec)
    candidates, stats = (await rag.select_async(query, qvec, llm_pruner)
                         if llm_pruner is not None else rag.select(query, qvec))
    embedded = 0
    if qvec is not None and embed is not None:
        for cand in candidates:
            if embedded >= max_leaf_embeds:
                break
            if rag.leaf_vector(cand) is None:
                embedded += 1
                rag.set_leaf_vector(
                    cand, await embed(str(cand.get("summary") or ""), DOC_PREFIX))
    stats["leaf_embeds"] = embedded
    stats["vector"] = qvec is not None
    docs = rag.rank(query, candidates, qvec)
    return docs, rag._finish(stats, docs)

PgExecute = Callable[..., Awaitable[Any]]

_NODE_SELECT_SQL = "SELECT path, parent_path, summary, emb::text AS emb FROM manifest_node;"
_LEAF_STATS_SQL = (
    "SELECT count(*) AS leaves_total,"
    " coalesce(sum((length(summary) + 3) / 4), 0) AS flat_tokens,"
    " count(*) FILTER (WHERE node_path = ANY(%(paths)s)) AS leaves_scored,"
    " coalesce(sum((length(summary) + 3) / 4)"
    " FILTER (WHERE node_path = ANY(%(paths)s)), 0) AS leaf_tokens"
    " FROM manifest_leaf;"
)
_LEAF_VECTOR_SQL = (
    "SELECT doc_id AS id, doc_path AS path, summary, node_path AS node,"
    " 1 - (emb <=> %(qvec)s::vector) AS score FROM manifest_leaf"
    " WHERE node_path = ANY(%(paths)s) AND emb IS NOT NULL"
    " ORDER BY emb <=> %(qvec)s::vector LIMIT %(k)s;"
)
_LEAF_TEXT_SQL = (
    "SELECT doc_id AS id, doc_path AS path, summary, node_path AS node"
    " FROM manifest_leaf WHERE node_path = ANY(%(paths)s)"
    " ORDER BY node_path, doc_id LIMIT %(cap)s;"
)
_KEEP_EMB = ("CASE WHEN EXCLUDED.emb IS NULL AND {t}.summary = EXCLUDED.summary"
             " THEN {t}.emb ELSE EXCLUDED.emb END")
_NODE_UPSERT_SQL = (
    "INSERT INTO manifest_node (path, parent_path, summary, emb, emb_version, updated_at)"
    " VALUES (%(path)s, %(parent_path)s, %(summary)s, %(emb)s::vector, %(emb_version)s, now())"
    " ON CONFLICT (path) DO UPDATE SET parent_path = EXCLUDED.parent_path,"
    " emb = " + _KEEP_EMB.format(t="manifest_node") + ","
    " emb_version = coalesce(EXCLUDED.emb_version, manifest_node.emb_version),"
    " summary = EXCLUDED.summary, updated_at = now();"
)
_LEAF_UPSERT_SQL = (
    "INSERT INTO manifest_leaf (node_path, doc_id, doc_path, summary, emb, emb_version, updated_at)"
    " VALUES (%(node_path)s, %(doc_id)s, %(doc_path)s, %(summary)s, %(emb)s::vector,"
    " %(emb_version)s, now())"
    " ON CONFLICT (node_path, doc_id) DO UPDATE SET doc_path = EXCLUDED.doc_path,"
    " emb = " + _KEEP_EMB.format(t="manifest_leaf") + ","
    " emb_version = coalesce(EXCLUDED.emb_version, manifest_leaf.emb_version),"
    " summary = EXCLUDED.summary, updated_at = now();"
)
_EMBEDDED_NODES_SQL = "SELECT path, summary FROM manifest_node WHERE emb IS NOT NULL;"
_EMBEDDED_LEAVES_SQL = ("SELECT node_path, doc_id, summary FROM manifest_leaf"
                        " WHERE emb IS NOT NULL;")
_NODE_PRUNE_SQL = "DELETE FROM manifest_node WHERE NOT (path = ANY(%(paths)s));"
_LEAF_PRUNE_SQL = ("DELETE FROM manifest_leaf WHERE node_path = %(node_path)s"
                   " AND NOT (doc_id = ANY(%(doc_ids)s));")


def _vector_literal(vec: Optional[list[float]]) -> Optional[str]:
    return "[" + ",".join(repr(float(x)) for x in vec) + "]" if vec else None


async def pg_retrieve(execute: PgExecute, query: str, embed: AsyncEmbedder | None,
                      *, lexical_cap: int = 500, flat: bool = False,
                      llm_pruner: AsyncNodePruner | None = None, **tuning: Any,
                      ) -> Optional[tuple[list[dict[str, Any]], dict[str, Any]]]:
    """Prune over stored node rows, then search leaves of the surviving nodes in SQL."""
    node_rows = await execute(_NODE_SELECT_SQL, None, fetch=True)
    rag = ManifestRAG.from_rows(node_rows or [], [], **tuning)
    if rag is None:
        return None
    qvec = _as_vector(await embed(query, QUERY_PREFIX)) if embed else None
    if flat:
        stats = rag._base_stats()
        stats.update(mode="flat", nodes_visited=len(rag._node_registry),
                     branches_pruned=0, fallback_expansions=0,
                     disclosed_tokens=0, visited=list(rag._node_registry))
    elif llm_pruner is not None:
        _, stats = await rag.select_async(query, qvec, llm_pruner)
    else:
        _, stats = rag.select(query, qvec)
    paths = list(stats["visited"])
    counts = await execute(_LEAF_STATS_SQL, {"paths": paths}, fetch=True)
    if not counts:
        return None
    row = counts[0]
    stats.update(leaves_total=int(row["leaves_total"]), flat_tokens=int(row["flat_tokens"]),
                 leaves_scored=int(row["leaves_scored"]), vector=False, source="postgres")
    stats["disclosed_tokens"] += int(row["leaf_tokens"])
    docs: list[dict[str, Any]] = []
    if qvec is not None:
        found = await execute(_LEAF_VECTOR_SQL, {
            "paths": paths, "qvec": _vector_literal(qvec), "k": int(rag.top_k)}, fetch=True)
        docs = [{k: v for k, v in dict(r, score=round(float(r["score"]), 6)).items()
                 if v is not None} for r in found or []
                if float(r["score"]) >= rag.min_score]
        stats["vector"] = bool(docs)
    if not docs:
        found = await execute(_LEAF_TEXT_SQL, {"paths": paths, "cap": int(lexical_cap)},
                              fetch=True)
        docs = rag.rank(query, [{k: v for k, v in dict(r).items() if v is not None}
                                for r in found or []])
    return docs, rag._finish(stats, docs)


async def sync_to_pg(rag: ManifestRAG, execute: PgExecute, embed: AsyncEmbedder | None,
                     *, max_embeds: int = 2000, emb_version: str | None = None,
                     ) -> Optional[dict[str, int]]:
    """Mirror the tree into manifest_node / manifest_leaf, embedding new summaries."""
    have_nodes = await execute(_EMBEDDED_NODES_SQL, None, fetch=True)
    have_leaves = await execute(_EMBEDDED_LEAVES_SQL, None, fetch=True)
    if have_nodes is None or have_leaves is None:
        return None
    done = {("n", r["path"]): r["summary"] for r in have_nodes}
    done.update({("l", r["node_path"], r["doc_id"]): r["summary"] for r in have_leaves})
    nodes, leaves = rag.to_rows()
    budget = max(0, int(max_embeds))
    embedded = pending = 0

    async def fill(row: dict[str, Any], key: tuple) -> None:
        nonlocal budget, embedded, pending
        row["emb_version"] = None
        if row["emb"] is None and row["summary"] and done.get(key) != row["summary"]:
            if embed is not None and budget > 0:
                budget -= 1
                row["emb"] = _as_vector(await embed(row["summary"], DOC_PREFIX))
            if row["emb"] is None:
                pending += 1
            else:
                embedded += 1
        if row["emb"] is not None:
            row["emb_version"] = emb_version
        row["emb"] = _vector_literal(row["emb"])

    for row in nodes:
        await fill(row, ("n", row["path"]))
        if await execute(_NODE_UPSERT_SQL, row) is None:
            return None
    by_node: dict[str, list[str]] = {row["path"]: [] for row in nodes}
    for row in leaves:
        await fill(row, ("l", row["node_path"], row["doc_id"]))
        if await execute(_LEAF_UPSERT_SQL, row) is None:
            return None
        by_node[row["node_path"]].append(row["doc_id"])
    await execute(_NODE_PRUNE_SQL, {"paths": list(by_node)})
    for node_path, doc_ids in by_node.items():
        await execute(_LEAF_PRUNE_SQL, {"node_path": node_path, "doc_ids": doc_ids})
    return {"nodes": len(nodes), "leaves": len(leaves),
            "embedded": embedded, "pending_embeds": pending}


async def upsert_path_to_pg(execute: PgExecute, nodes: list[dict[str, Any]],
                            leaf: dict[str, Any], embed: AsyncEmbedder | None,
                            *, emb_version: str | None = None,
                            ) -> Optional[dict[str, int]]:
    """Update one document and its ancestor manifests without scanning siblings."""
    if not isinstance(nodes, list) or not nodes or not isinstance(leaf, dict):
        raise ValueError("nodes and leaf are required")
    normalized: list[dict[str, Any]] = []
    seen: set[str] = set()
    for index, item in enumerate(nodes):
        if not isinstance(item, dict):
            raise ValueError("each node must be an object")
        path = posixpath.normpath(str(item.get("path") or "").replace("\\", "/"))
        if path in ("", "."):
            path = "."
        if path.startswith("/") or path == ".." or path.startswith("../") or path in seen:
            raise ValueError("node paths must be unique and relative")
        parent = None if index == 0 else normalized[-1]["path"]
        supplied_parent = item.get("parent_path")
        if supplied_parent is not None:
            supplied_parent = posixpath.normpath(str(supplied_parent).replace("\\", "/"))
        if supplied_parent != parent:
            raise ValueError("nodes must be an ordered ancestor path")
        summary = str(item.get("summary") or "").strip()
        if not summary:
            raise ValueError("each manifest node needs a summary")
        seen.add(path)
        normalized.append({"path": path, "parent_path": parent, "summary": summary})
    node_path = posixpath.normpath(str(leaf.get("node_path") or "").replace("\\", "/"))
    doc_id = str(leaf.get("doc_id") or "").strip()
    summary = str(leaf.get("summary") or "").strip()
    if node_path != normalized[-1]["path"] or not doc_id or not summary:
        raise ValueError("leaf must name the final node and include doc_id and summary")
    doc_path = str(leaf.get("doc_path") or "").replace("\\", "/")
    if doc_path and (doc_path.startswith("/") or ".." in doc_path.split("/")):
        raise ValueError("document path must be relative")
    if doc_path:
        doc_parent = posixpath.normpath(posixpath.dirname(doc_path) or ".")
        if doc_parent != node_path:
            raise ValueError("document path must belong to the final manifest node")

    embedded = pending = 0
    for node in normalized:
        vector = _as_vector(await embed(node["summary"], DOC_PREFIX)) if embed else None
        if vector is None:
            pending += 1
        else:
            embedded += 1
        row = {**node, "emb": _vector_literal(vector), "emb_version": emb_version}
        if await execute(_NODE_UPSERT_SQL, row) is None:
            return None
    vector = _as_vector(await embed(summary, DOC_PREFIX)) if embed else None
    if vector is None:
        pending += 1
    else:
        embedded += 1
    row = {"node_path": node_path, "doc_id": doc_id, "doc_path": doc_path or None,
           "summary": summary, "emb": _vector_literal(vector), "emb_version": emb_version}
    if await execute(_LEAF_UPSERT_SQL, row) is None:
        return None
    return {"nodes_updated": len(normalized), "leaves_updated": 1,
            "embedded": embedded, "pending_embeds": pending}


def _child_path(parent: str, child: str) -> Optional[str]:
    joined = posixpath.normpath(posixpath.join(parent, child.replace("\\", "/")))
    if joined.startswith("../") or joined == ".." or posixpath.isabs(joined):
        return None
    return joined

def load_manifest_tree(root_path: str | Path, **kwargs: Any) -> ManifestRAG:
    """
    Load a manifest tree from a directory hierarchy.
    Each directory with a `manifest.json` becomes a ManifestNode.
    """
    root_path = Path(root_path)
    nodes: dict[str, ManifestNode] = {}
    for manifest_file in sorted(root_path.rglob("manifest.json")):
        try:
            data = json.loads(manifest_file.read_text(encoding="utf-8"))
            if not isinstance(data, dict):
                raise ValueError("manifest is not an object")
            node_path = manifest_file.parent.relative_to(root_path).as_posix()
            node = ManifestNode.from_dict(node_path, data)
            node.children = [p for p in (_child_path(node_path, c)
                                         for c in node.children) if p]
            nodes[node_path] = node
        except Exception as exc:
            log.warning("ManifestRAG: skip %s: %s", manifest_file, exc)
    root = nodes.get(".")
    if root is None:
        listed = {c for n in nodes.values() for c in n.children}
        root = ManifestNode(path=".", summary="root",
                            children=[p for p in sorted(nodes) if p not in listed])
    rag = ManifestRAG(root_node=root, **kwargs)
    for node in nodes.values():
        rag.register_node(node)
    return rag
