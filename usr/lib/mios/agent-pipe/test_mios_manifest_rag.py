#!/usr/bin/env python3
# AI-hint: Unit test for mios_manifest_rag.py
# AI-related: mios_manifest_rag
# AI-functions: test_manifest_node, test_manifest_rag_walk, class TestManifestRAG
import asyncio
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(__file__))
from mios_manifest_rag import (
    ManifestNode, ManifestRAG, aretrieve, estimate_tokens, load_manifest_tree,
    pg_retrieve, sync_to_pg,
)

AREAS = {
    "storage": "ceph block volumes snapshots and filesystem quotas",
    "network": "firewall routing dns and wireguard tunnels",
    "inference": "model lanes gpu scheduling and token streaming",
    "identity": "accounts passkeys login sessions and roles",
    "desktop": "compositor windows panels and input devices",
    "build": "image bake pipeline packages and container layers",
}


def build_tree(leaves_per_area=20, **kwargs):
    root = ManifestNode(path=".", summary="MiOS documentation", children=list(AREAS))
    rag = ManifestRAG(root_node=root, **kwargs)
    for area, summary in AREAS.items():
        docs = [{"id": f"{area}-{i}", "summary": f"reference note {i} for topic {area}"}
                for i in range(leaves_per_area)]
        rag.register_node(ManifestNode(path=area, summary=summary, leaf_docs=docs))
    return rag


class FakePg:
    """In-memory stand-in for the two manifest tables, keyed on the SQL text."""

    def __init__(self, down=False):
        self.nodes, self.leaves, self.down, self.calls = {}, {}, down, []

    @staticmethod
    def _vec(text):
        return json.loads(text) if text else None

    async def __call__(self, sql, params=None, fetch=False):
        self.calls.append(sql)
        if self.down:
            return None
        p = params or {}
        if sql.startswith("INSERT INTO manifest_node"):
            old = self.nodes.get(p["path"])
            emb = self._vec(p["emb"])
            if emb is None and old and old["summary"] == p["summary"]:
                emb = old["emb"]
            self.nodes[p["path"]] = dict(p, emb=emb)
            return True
        if sql.startswith("INSERT INTO manifest_leaf"):
            key = (p["node_path"], p["doc_id"])
            old = self.leaves.get(key)
            emb = self._vec(p["emb"])
            if emb is None and old and old["summary"] == p["summary"]:
                emb = old["emb"]
            self.leaves[key] = dict(p, emb=emb)
            return True
        if sql.startswith("DELETE FROM manifest_node"):
            for path in [k for k in self.nodes if k not in p["paths"]]:
                del self.nodes[path]
                for key in [k for k in self.leaves if k[0] == path]:
                    del self.leaves[key]
            return True
        if sql.startswith("DELETE FROM manifest_leaf"):
            for key in [k for k in self.leaves
                        if k[0] == p["node_path"] and k[1] not in p["doc_ids"]]:
                del self.leaves[key]
            return True
        if sql.startswith("SELECT path, summary FROM manifest_node"):
            return [r for r in self.nodes.values() if r["emb"]]
        if sql.startswith("SELECT node_path, doc_id, summary FROM manifest_leaf"):
            return [r for r in self.leaves.values() if r["emb"]]
        if sql.startswith("SELECT path, parent_path"):
            return [dict(r, emb=json.dumps(r["emb"]) if r["emb"] else None)
                    for r in self.nodes.values()]
        if sql.startswith("SELECT count(*)"):
            hit = [r for r in self.leaves.values() if r["node_path"] in p["paths"]]
            tok = lambda rows: sum((len(r["summary"]) + 3) // 4 for r in rows)
            return [{"leaves_total": len(self.leaves), "flat_tokens": tok(self.leaves.values()),
                     "leaves_scored": len(hit), "leaf_tokens": tok(hit)}]
        rows = [r for r in self.leaves.values() if r["node_path"] in p["paths"]]
        base = [{"id": r["doc_id"], "path": r["doc_path"], "summary": r["summary"],
                 "node": r["node_path"]} for r in rows]
        if "<=>" in sql:
            q = self._vec(p["qvec"])
            out = [dict(b, score=sum(x * y for x, y in zip(q, r["emb"])))
                   for b, r in zip(base, rows) if r["emb"]]
            return sorted(out, key=lambda r: -r["score"])[:p["k"]]
        return base[:p["cap"]]


async def area_embed(text, prefix):
    words = text.lower().replace("-", " ").split()
    vec = [float(sum(w == a for w in words)) for a in AREAS]
    norm = sum(x * x for x in vec) ** 0.5
    return [x / norm for x in vec] if norm else None


class TestManifestRAG(unittest.TestCase):
    def test_manifest_node(self):
        node = ManifestNode(path="root", summary="Root directory", children=["child1"], leaf_docs=[{"id": "doc1", "summary": "A doc"}])
        self.assertEqual(node.path, "root")
        self.assertEqual(len(node.children), 1)

    def test_manifest_rag_walk(self):
        root = ManifestNode(path="root", summary="Root dir", leaf_docs=[{"id": "doc1", "summary": "Target content"}])
        rag = ManifestRAG(root_node=root)
        results = rag.retrieve("Target")
        self.assertIsInstance(results, list)

    def test_hierarchical_matches_flat_with_fewer_tokens(self):
        rag = build_tree()
        target = rag._node_registry["network"].leaf_docs[7]
        target["summary"] = "wireguard tunnels handshake failure checklist"
        query = "wireguard tunnels handshake failure"
        docs, stats = rag.retrieve_with_stats(query)
        flat_docs, flat_stats = rag.flat_retrieve(query)
        self.assertEqual(docs[0]["id"], "network-7")
        self.assertEqual(flat_docs[0]["id"], "network-7")
        self.assertEqual(docs[0]["node"], "network")
        self.assertEqual(stats["leaves_scored"], 20)
        self.assertEqual(flat_stats["leaves_scored"], 120)
        self.assertEqual(stats["branches_pruned"], 5)
        self.assertLess(stats["disclosed_tokens"], flat_stats["disclosed_tokens"] / 2)
        self.assertGreater(stats["token_savings"], 0.5)
        self.assertEqual(flat_stats["token_savings"], 0.0)

    def test_pruning_survives_collapsed_leaf_vectors(self):
        # Every leaf shares one direction, as in a collapsed embedding space:
        # flat cosine cannot separate them, the node summaries still can.
        def vec(area):
            axis = list(AREAS).index(area)
            return [1.0 if i == axis else 0.0 for i in range(len(AREAS))]

        rag = build_tree(leaves_per_area=4, top_k=4)
        for area in AREAS:
            node = rag._node_registry[area]
            node.emb = vec(area)
            for leaf in node.leaf_docs:
                leaf["emb"] = [1.0] * len(AREAS)
        qvec = vec("identity")
        docs, stats = rag.retrieve_with_stats("who may sign in", qvec)
        flat_docs, _ = rag.flat_retrieve("who may sign in", qvec)
        self.assertEqual({d["node"] for d in docs}, {"identity"})
        self.assertNotEqual({d["node"] for d in flat_docs}, {"identity"})
        self.assertEqual(stats["leaves_scored"], 4)
        self.assertNotIn("emb", docs[0])

    def test_unmatched_query_keeps_every_branch(self):
        rag = build_tree(leaves_per_area=2, top_k=50)
        docs, stats = rag.retrieve_with_stats("zzz_no_such_term")
        self.assertEqual(len(docs), 12)
        self.assertEqual(stats["branches_pruned"], 0)
        self.assertEqual(stats["fallback_expansions"], 1)

    def test_beam_width_and_depth_bound_the_walk(self):
        rag = build_tree(leaves_per_area=1, beam_width=1, branch_ratio=0.0)
        rag._node_registry["storage"].summary = "gpu snapshots"
        _, stats = rag.retrieve_with_stats("gpu scheduling snapshots")
        self.assertEqual(stats["nodes_visited"], 2)
        shallow = build_tree(leaves_per_area=1, max_depth=1)
        self.assertEqual(shallow.retrieve("gpu"), [])

    def test_cycle_does_not_recurse_forever(self):
        a = ManifestNode(path="a", summary="alpha", children=["b"])
        b = ManifestNode(path="b", summary="alpha", children=["a"],
                         leaf_docs=[{"id": "d", "summary": "alpha doc"}])
        rag = ManifestRAG(root_node=a, max_depth=50)
        rag.register_node(b)
        self.assertEqual([d["id"] for d in rag.retrieve("alpha")], ["d"])

    def test_custom_pruner_is_honoured(self):
        calls = []

        def pruner(query, candidates):
            calls.append(len(candidates))
            return [c for c in candidates if c["id"] in ("build", "build-1")]

        rag = build_tree(leaves_per_area=3, pruner=pruner)
        self.assertEqual([d["id"] for d in rag.retrieve("anything")], ["build-1"])
        self.assertEqual(calls, [6, 3])

    def test_load_manifest_tree_resolves_nested_children(self):
        with tempfile.TemporaryDirectory() as tmp:
            def put(rel, data):
                d = os.path.join(tmp, rel)
                os.makedirs(d, exist_ok=True)
                with open(os.path.join(d, "manifest.json"), "w", encoding="utf-8") as fh:
                    fh.write(data if isinstance(data, str) else json.dumps(data))

            put("", {"summary": "top", "children": ["zeta", "alpha", "../outside"]})
            put("alpha", {"summary": "kernel tuning", "children": ["deep"]})
            put("alpha/deep", {"summary": "kernel scheduler", "leaf_docs": [
                {"id": "sched", "path": "alpha/deep/sched.md", "summary": "kernel scheduler knobs"}]})
            put("zeta", {"summary": "printing", "leaf_docs": [
                {"id": "cups", "summary": "printer queues"}]})
            put("broken", "{not json")
            rag = load_manifest_tree(tmp, top_k=3)
            self.assertEqual(rag.root.path, ".")
            self.assertEqual(rag.root.children, ["zeta", "alpha"])
            self.assertEqual(rag._node_registry["alpha"].children, ["alpha/deep"])
            docs, stats = rag.retrieve_with_stats("kernel scheduler")
            self.assertEqual([d["id"] for d in docs], ["sched"])
            self.assertEqual(docs[0]["node"], "alpha/deep")
            self.assertEqual(stats["branches_pruned"], 1)

    def test_load_without_root_manifest_synthesizes_root(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "one"))
            with open(os.path.join(tmp, "one", "manifest.json"), "w", encoding="utf-8") as fh:
                json.dump({"summary": "s", "leaf_docs": [{"id": "x", "summary": "needle"}]}, fh)
            rag = load_manifest_tree(tmp)
            self.assertEqual(rag.root.children, ["one"])
            self.assertEqual(rag.retrieve("needle")[0]["id"], "x")
            self.assertEqual(load_manifest_tree(os.path.join(tmp, "absent")).retrieve("q"), [])

    def test_rows_round_trip(self):
        rag = build_tree(leaves_per_area=2)
        rag._node_registry["storage"].emb = [0.5, 0.25]
        nodes, leaves = rag.to_rows()
        self.assertEqual(nodes[0], {"path": ".", "parent_path": None,
                                    "summary": "MiOS documentation", "emb": None})
        self.assertEqual(len(nodes), 7)
        self.assertEqual(len(leaves), 12)
        for row in nodes:
            if row["emb"] is not None:
                row["emb"] = json.dumps(row["emb"])
        back = ManifestRAG.from_rows(nodes, leaves)
        self.assertEqual(back.root.path, ".")
        self.assertEqual(sorted(back.root.children), sorted(AREAS))
        self.assertEqual(back._node_registry["storage"].emb, [0.5, 0.25])
        self.assertEqual(back.retrieve("ceph block volumes")[0]["node"], "storage")
        self.assertIsNone(ManifestRAG.from_rows([], []))

    def test_aretrieve_embeds_only_surviving_leaves(self):
        embedded = []

        async def embed(text, prefix):
            embedded.append((prefix, text))
            words = text.lower().split()
            return [float(sum(w == a for w in words)) for a in AREAS] if words else None

        rag = build_tree(leaves_per_area=5)
        docs, stats = asyncio.run(aretrieve(rag, "topic desktop compositor windows", embed))
        self.assertEqual({d["node"] for d in docs}, {"desktop"})
        self.assertTrue(stats["vector"])
        self.assertEqual(stats["leaf_embeds"], 5)
        self.assertEqual(len(embedded), 6)
        asyncio.run(aretrieve(rag, "topic desktop compositor windows", embed))
        self.assertEqual(len(embedded), 7)
        flat_docs, flat_stats = asyncio.run(aretrieve(rag, "compositor", None, flat=True))
        self.assertEqual(flat_stats["mode"], "flat")
        self.assertEqual(flat_stats["leaves_scored"], 30)
        self.assertEqual(len(flat_docs), rag.top_k)

    def test_sync_then_pg_retrieve(self):
        pg = FakePg()
        rag = build_tree(leaves_per_area=4)
        for area in AREAS:
            rag._node_registry[area].summary += f" {area}"
        first = asyncio.run(sync_to_pg(rag, pg, area_embed, emb_version="v1"))
        self.assertEqual(first, {"nodes": 7, "leaves": 24, "embedded": 30, "pending_embeds": 1})
        self.assertEqual(pg.nodes["build"]["parent_path"], ".")
        self.assertEqual(pg.leaves[("build", "build-0")]["emb_version"], "v1")
        again = asyncio.run(sync_to_pg(rag, pg, area_embed))
        self.assertEqual((again["embedded"], again["pending_embeds"]), (0, 1))
        self.assertIsNotNone(pg.leaves[("build", "build-0")]["emb"])

        docs, stats = asyncio.run(pg_retrieve(pg, "storage quotas", area_embed, top_k=3))
        self.assertEqual([d["node"] for d in docs], ["storage"] * 3)
        self.assertTrue(stats["vector"])
        self.assertEqual(stats["source"], "postgres")
        self.assertEqual((stats["leaves_scored"], stats["leaves_total"]), (4, 24))
        self.assertLess(stats["disclosed_tokens"], stats["flat_tokens"])
        self.assertNotIn("visited", stats)
        self.assertNotIn("path", docs[0])

        docs, stats = asyncio.run(pg_retrieve(pg, "firewall routing note 2", None))
        self.assertEqual(docs[0]["id"], "network-2")
        self.assertFalse(stats["vector"])

        del rag._node_registry["build"]
        rag.root.children.remove("build")
        rag._node_registry["storage"].leaf_docs.pop()
        asyncio.run(sync_to_pg(rag, pg, None))
        self.assertNotIn("build", pg.nodes)
        self.assertEqual(len(pg.leaves), 19)

    def test_sync_budget_leaves_rows_pending(self):
        pg = FakePg()
        out = asyncio.run(sync_to_pg(build_tree(leaves_per_area=1), pg, area_embed, max_embeds=2))
        self.assertEqual((out["embedded"] + out["pending_embeds"], out["embedded"] <= 2), (13, True))
        self.assertEqual(len(pg.leaves), 6)

    def test_pg_unavailable_or_empty_returns_none(self):
        self.assertIsNone(asyncio.run(pg_retrieve(FakePg(down=True), "q", area_embed)))
        self.assertIsNone(asyncio.run(pg_retrieve(FakePg(), "q", area_embed)))
        self.assertIsNone(asyncio.run(sync_to_pg(build_tree(), FakePg(down=True), area_embed)))

    def test_estimate_tokens(self):
        self.assertEqual(estimate_tokens(""), 0)
        self.assertEqual(estimate_tokens("abcd"), 1)
        self.assertEqual(estimate_tokens("abcde"), 2)

if __name__ == "__main__":
    unittest.main()
