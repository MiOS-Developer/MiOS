#!/usr/bin/env python3
# AI-hint: python Manual anchor scheme: duplicate mios-src anchors fail `mios-manual landing --check`; moved vs lost are distinguished.
# AI-doc: usr/share/mios/mios.toml ([docs].anchor_duplicates_grandfathered)
import os, shutil, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = ["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-manual"]
SHA = "aaaaaaaaaaaa"
COLUMNS = ("path start_line end_line lines words sha12 class reason as stale "
           "landed_doc landed_anchor landed_words pruned").split()


def landing(root):
    r = subprocess.run([*TOOL, "--root", root, "landing", "--check"], capture_output=True, text=True)
    return r.returncode, r.stdout, r.stderr


A = f"<!-- mios-src:{SHA} from x.sh:1-5 -->\nbody\n"


class Anchors(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        ready = subprocess.run([*TOOL, "--help"], capture_output=True, text=True)
        if ready.returncode == 127:
            raise unittest.SkipTest(ready.stderr.strip())

    def fixture(self, docs, grandfather=()):
        """A tree with these docs and one pruned ledger row that says it lives in a.md."""
        root = tempfile.mkdtemp(prefix="t2325-")
        self.addCleanup(shutil.rmtree, root, True)
        row = {"path": "x.sh", "words": "10", "sha12": SHA, "pruned": "1", "landed_words": "10",
               "landed_doc": "usr/share/doc/mios/manual/a.md", "landed_anchor": f"mios-src:{SHA}"}
        ledger = ["# " + "\t".join(COLUMNS), "\t".join(row.get(c, "") for c in COLUMNS)]
        quoted = ", ".join(f'"{g}"' for g in grandfather)
        files = {"usr/share/mios/mios.toml": f"[docs]\nanchor_duplicates_grandfathered = [{quoted}]\n",
                 "usr/share/mios/reference/manual-corpus.tsv": "\n".join(ledger) + "\n", **docs}
        for rel, text in files.items():
            path = os.path.join(root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
        return root

    def test_clean_passes(self):
        rc, out, _ = landing(self.fixture({"usr/share/doc/mios/manual/a.md": A}))
        self.assertEqual(rc, 0, out)

    def test_duplicate_fails(self):
        r = self.fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": A})
        rc, _, err = landing(r)
        self.assertEqual(rc, 1)
        self.assertIn("duplicate anchor", err)

    def test_duplicate_in_one_doc_fails(self):
        rc, _, err = landing(self.fixture({"usr/share/doc/mios/manual/a.md": A + A}))
        self.assertEqual(rc, 1)

    def test_grandfathered_duplicate_passes(self):
        r = self.fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": A},
                         [f"{SHA} x.sh:1-5"])
        self.assertEqual(landing(r)[0], 0)

    def test_same_hash_other_source_is_not_duplicate(self):
        b = f"<!-- mios-src:{SHA} from y.sh:9-12 -->\nbody\n"
        r = self.fixture({"usr/share/doc/mios/manual/a.md": A, "usr/share/doc/mios/manual/b.md": b})
        self.assertEqual(landing(r)[0], 0)

    def test_moved_is_reported_not_lost(self):
        r = self.fixture({"usr/share/doc/mios/manual/b.md": A})
        rc, out, err = landing(r)  # ledger still says a.md
        self.assertEqual(rc, 0)
        self.assertIn(f"moved: block {SHA}", out)
        self.assertNotIn("lost", err)

    def test_lost_fails(self):
        rc, _, err = landing(self.fixture({"usr/share/doc/mios/manual/b.md": "nothing\n"}))
        self.assertEqual(rc, 1)
        self.assertIn("lost", err)

    def test_repo_tree_has_no_ungrandfathered_duplicates(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            self.assertTrue(tomllib.load(fh)["docs"]["anchor_duplicates_grandfathered"])
        rc, out, err = landing(ROOT)
        self.assertEqual((rc, err), (0, ""))
        self.assertIn("landing proofs intact", out)


if __name__ == "__main__":
    unittest.main()
