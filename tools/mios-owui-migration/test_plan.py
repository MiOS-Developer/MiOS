# AI-hint: Synthetic checks for fail-closed Open WebUI consolidation planning.
import unittest
from plan import normalize, plan


def record(digest="a", grants=None, kind="model"):
    return {"kind": kind, "id": "synthetic", "owner": "u1",
            "sha256": digest * 64, "grants": [] if grants is None else grants}


class MergePlan(unittest.TestCase):
    def test_equivalent_ids_on_two_nodes(self):
        a = normalize([record(grants=[("user", "a", "read")])], {"u1": "owner", "a": "member"})
        b = normalize([record(grants=[("user", "b", "read")])], {"u1": "owner", "b": "member"})
        self.assertEqual(plan(a, b), {"identical": 1})

    def test_different_revisions_not_overwritten(self):
        a = normalize([record(kind="knowledge_file")], {"u1": "owner"})
        b = normalize([record(digest="b", kind="knowledge_file")], {"u1": "owner"})
        self.assertEqual(plan(a, b), {"content_conflict": 1, "blocked_records": 1})

    def test_private_and_public_not_coalesced(self):
        a = normalize([record()], {"u1": "owner"})
        b = normalize([record(grants=[("anyone", "*", "read")])], {"u1": "owner"})
        self.assertEqual(plan(a, b), {"access_conflict": 1, "blocked_records": 1})

    def test_owner_disagreement_blocks(self):
        self.assertEqual(plan(normalize([record()], {"u1": "a"}), normalize([record()], {"u1": "b"})),
                         {"access_conflict": 1, "blocked_records": 1})

    def test_unresolved_principal_blocks(self):
        with self.assertRaises(ValueError):
            normalize([record(grants=[("user", "unmapped", "write")])], {"u1": "owner"})

    def test_upload_not_merged_with_model(self):
        a = normalize([record(kind="upload")], {"u1": "owner"})
        b = normalize([record()], {"u1": "owner"})
        self.assertEqual(plan(a, b), {"unique": 2})

    def test_duplicate_rows_rejected(self):
        with self.assertRaises(ValueError):
            normalize([record(), record()], {"u1": "owner"})


if __name__ == "__main__":
    unittest.main()
