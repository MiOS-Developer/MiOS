#!/usr/bin/env python3
# AI-hint: Task 1763: golden snapshots of the pure SQL builders in memory/pg.py, plus randomized round-trip properties and identifier-injection negatives. No DB.
"""Task 1763: golden snapshots of the pure SQL builders in memory/pg.py, plus
randomized round-trip properties and identifier-injection negatives. No DB."""
import json
import os
import random
import sys
import unittest

ROOT = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
from mios_pipe.memory import pg as P  # noqa: E402

RECALL_TAIL = " ORDER BY emb <=> %(qvec)s::vector LIMIT %(k)s;"
KN = "id, q, answer, tier, satisfied, access_count, ts, last_access"
SC = ", 1 - (emb <=> %(qvec)s::vector) AS score FROM "
OWN = " AND (owner_user = %(owner)s OR owner_user IS NULL)"
VER = " AND (emb_version = %(emb_version)s OR emb_version IS NULL)"


class Golden(unittest.TestCase):
    def test_recall_matrix(self):
        self.assertEqual(P.build_recall("knowledge", 5),
            ("SELECT " + KN + SC + "knowledge WHERE emb IS NOT NULL" + RECALL_TAIL,
             {"qvec": None, "k": 5}))
        sql, params = P.build_recall("knowledge", 3, owner="alice", emb_version="v2")
        self.assertEqual(sql, "SELECT " + KN + SC + "knowledge WHERE emb IS NOT NULL"
                         + OWN + VER + RECALL_TAIL)
        self.assertEqual(params, {"qvec": None, "k": 3, "owner": "alice", "emb_version": "v2"})
        sql, _ = P.build_recall("agent_memory", 3)
        self.assertEqual(sql, "SELECT mem_key AS id, fact, scope, source, ts" + SC
                         + "agent_memory WHERE emb IS NOT NULL" + RECALL_TAIL)
        sql, params = P.build_recall("mios_rag", 2, emb_version="v2")
        self.assertEqual(sql, "SELECT id, source, content" + SC
                         + "mios_rag WHERE emb IS NOT NULL" + RECALL_TAIL)
        self.assertNotIn("emb_version", params)

    def test_fts(self):
        sql, params = P.build_fts_query("knowledge", 3, owner="alice")
        self.assertEqual(sql, "SELECT " + KN + ", ts_rank(fts, plainto_tsquery('simple', "
            "%(query_text)s)) AS score FROM knowledge WHERE fts @@ plainto_tsquery('simple', "
            "%(query_text)s)" + OWN + " ORDER BY score DESC LIMIT %(k)s;")
        self.assertEqual(params, {"query_text": None, "k": 3, "owner": "alice"})

    def test_insert_and_owner(self):
        sql, params = P.build_insert("knowledge",
            {"q": "x", "emb": [0.1, 0.2], "meta": {"a": 1}, "tier": 2})
        self.assertEqual(sql, "INSERT INTO knowledge (q, emb, meta, tier) VALUES "
                         "(%(q)s, %(emb)s::vector, %(meta)s::jsonb, %(tier)s) RETURNING id;")
        self.assertEqual(params, {"q": "x", "emb": "[0.1,0.2]", "meta": '{"a": 1}', "tier": 2})
        self.assertEqual(P.build_set_owner("alice"),
            ("SELECT set_config(%(guc)s, %(owner)s, true)",
             {"guc": "mios.owner_user", "owner": "alice"}))

    def test_values_never_spliced(self):
        evil = "x'); DROP TABLE knowledge;--"
        for sql, params in (P.build_insert("knowledge", {"q": evil}),
                            P.build_recall("knowledge", 3, owner=evil, emb_version=evil),
                            P.build_fts_query("knowledge", 3, owner=evil),
                            P.build_set_owner(evil)):
            self.assertNotIn("DROP", sql)
            self.assertIn(evil, params.values())


class Properties(unittest.TestCase):
    def test_vector_literal_roundtrip(self):
        rng = random.Random(1763)
        for _ in range(300):
            v = [rng.uniform(-1e6, 1e6) * rng.choice([1, 1e-9, 1e-3]) for _ in range(rng.randint(0, 40))]
            lit = P.vector_literal(v)
            self.assertTrue(lit.startswith("[") and lit.endswith("]"))
            body = lit[1:-1]
            self.assertEqual([float(t) for t in body.split(",")] if body else [], v)

    def test_rid_roundtrip(self):
        rng = random.Random(7)
        for _ in range(300):
            n = rng.randint(0, 10**9)
            self.assertEqual(P.rid_to_pg_id(n), n)
            self.assertEqual(P.rid_to_pg_id(f"knowledge:{n}"), n)
        for bad in (None, "", "knowledge:", "a:b", object()):
            self.assertIsNone(P.rid_to_pg_id(bad))


class IdentifierGuard(unittest.TestCase):
    BAD = ["knowledge; DROP TABLE x", "k--", "a b", "", "1abc", 'q"', "a.b.c"]

    def test_bad_table_refused(self):
        for t in self.BAD:
            for fn in (lambda: P.build_insert(t, {"q": 1}),
                       lambda: P.build_recall(t, 1),
                       lambda: P.build_fts_query(t, 1)):
                with self.assertRaises(ValueError, msg=t):
                    fn()

    def test_bad_column_refused(self):
        for c in self.BAD:
            with self.assertRaises(ValueError, msg=c):
                P.build_insert("knowledge", {c: 1})

    def test_good_identifiers_pass(self):
        P.build_insert("public.knowledge", {"owner_user": "a"})


if __name__ == "__main__":
    unittest.main()
