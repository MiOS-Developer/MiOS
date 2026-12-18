#!/usr/bin/env python3
# AI-hint: python Manual anchor scheme: duplicate mios-src anchors fail `mios-manual landing --check`; moved vs lost are distinguished.
# AI-doc: usr/share/mios/mios.toml ([docs].anchor_duplicates_grandfathered)
import importlib.machinery, importlib.util, io, os, sys, tempfile, types, unittest
from contextlib import redirect_stderr, redirect_stdout

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CLI = os.path.join(ROOT, "usr", "libexec", "mios", "mios-manual")
sys.path.insert(0, os.path.join(ROOT, "usr", "lib", "mios"))
_l = importlib.machinery.SourceFileLoader("mios_manual_t2325", CLI)
mm = importlib.util.module_from_spec(importlib.util.spec_from_loader(_l.name, _l))
_l.exec_module(mm)

SHA = "aaaaaaaaaaaa"
HEAD = "path\tsha12\twords\tpruned\tlanded_doc\tlanded_anchor\tlanded_words\n"


def fixture(docs, grandfather=()):
    root = tempfile.mkdtemp(prefix="t2325-")
    def w(rel, text):
        p = os.path.join(root, rel); os.makedirs(os.path.dirname(p), exist_ok=True)
        open(p, "w").write(text)
    gf = ", ".join(f'"{g}"' for g in grandfather)
    w("usr/share/mios/mios.toml", f"[docs]\nanchor_duplicates_grandfathered = [{gf}]\n")
    for rel, text in docs.items():
        w(rel, text)
    return root


def landing(root, ledger_doc="usr/share/doc/mios/manual/a.md"):
    # the real ledger reader is bypassed: one pruned row, ledger says it lives in ledger_doc
    row = {"sha12": SHA, "path": "x.sh", "words": "10", "pruned": "1",
           "landed_doc": ledger_doc, "landed_anchor": f"mios-src:{SHA}", "landed_words": "10"}
    mm._read_ledger = lambda p: {SHA: row}
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        rc = mm.cmd_landing(types.SimpleNamespace(root=root, check=True))
    return rc, out.getvalue(), err.getvalue()


A = f"<!-- mios-src:{SHA} from x.sh:1-5 -->\nbody\n"


class Anchors(unittest.TestCase):
    def test_clean_passes(self):
        rc, out, _ = landing(fixture({"usr/share/doc/mios/manual/a.md": A}))
        self.assertEqual(rc, 0, out)

    def test_duplicate_fails(self):
        r = fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": A})
        rc, _, err = landing(r)
        self.assertEqual(rc, 1)
        self.assertIn("duplicate anchor", err)

    def test_duplicate_in_one_doc_fails(self):
        rc, _, err = landing(fixture({"usr/share/doc/mios/manual/a.md": A + A}))
        self.assertEqual(rc, 1)

    def test_grandfathered_duplicate_passes(self):
        r = fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": A},
                    [f"{SHA} x.sh:1-5"])
        self.assertEqual(landing(r)[0], 0)

    def test_same_hash_other_source_is_not_duplicate(self):
        b = f"<!-- mios-src:{SHA} from y.sh:9-12 -->\nbody\n"
        r = fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": b})
        self.assertEqual(landing(r)[0], 0)

    def test_moved_is_reported_not_lost(self):
        r = fixture({"usr/share/doc/mios/manual/b.md": A})
        rc, out, err = landing(r)  # ledger still says a.md
        self.assertEqual(rc, 0)
        self.assertIn("moved", out)
        self.assertNotIn("lost", err)

    def test_lost_fails(self):
        rc, _, err = landing(fixture({"usr/share/doc/mios/manual/b.md": "nothing\n"}))
        self.assertEqual(rc, 1)
        self.assertIn("lost", err)

    def test_repo_tree_has_no_ungrandfathered_duplicates(self):
        gf = mm._grandfathered(ROOT)
        self.assertTrue(gf)
        self.assertEqual(mm.duplicate_anchors(mm.scan_anchors(ROOT), gf), {})


if __name__ == "__main__":
    unittest.main()
