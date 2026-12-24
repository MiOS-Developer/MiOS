#!/usr/bin/env python3
"""Task 2443: moving code without changing it must not churn manual-corpus.tsv.

Builds a scratch git repo, runs `mios-manual ledger --write`, moves a commented
function elsewhere in the file (and inserts blank lines above it), and asserts
the committed ledger is byte-identical, while `mios-manual locate` still
reports the block's current position.  Negative cases: editing the comment text
or adding a block must change the ledger; locate must follow the move.

Override the tool under test with MIOS_MANUAL_BIN (default: the one in miosd).
"""
import os, shutil, subprocess, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
OVERRIDE = os.environ.get("MIOS_MANUAL_BIN")
TOOL = [OVERRIDE] if OVERRIDE else ["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-manual"]
LEDGER = "usr/share/mios/reference/manual-corpus.tsv"

NOTE = ("# This function folds the heredoc into a single printf so the caller\n"
        "# never sees a partial write when the disk fills; keep it atomic.\n")
FUNC_A = "def alpha():\n" + NOTE + "    return 1\n"
FUNC_B = "def beta():\n    return 2\n"


def run(args, cwd, check=True):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, check=check)


class LedgerChurn(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        ready = run([*TOOL, "--help"], ROOT, check=False)
        if ready.returncode == 127:
            raise unittest.SkipTest(ready.stderr.strip())

    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-corpus-")
        self.addCleanup(shutil.rmtree, self.d, True)
        os.makedirs(os.path.join(self.d, "usr/share/mios/reference"))
        shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"),
                    os.path.join(self.d, "usr/share/mios/mios.toml"))
        self.put("mod.py", FUNC_A + "\n" + FUNC_B)
        run(["git", "init", "-q"], self.d)
        run(["git", "add", "-A"], self.d)

    def put(self, rel, text):
        with open(os.path.join(self.d, rel), "w", encoding="utf-8") as fh:
            fh.write(text)

    def ledger(self):
        run([*TOOL, "--root", self.d, "ledger", "--write"], self.d)
        with open(os.path.join(self.d, LEDGER), encoding="utf-8") as fh:
            return fh.read()

    def rows_for(self, text):
        return [l for l in text.splitlines() if l.startswith("mod.py\t")]

    def test_moving_code_does_not_churn(self):
        before = self.ledger()
        self.assertTrue(self.rows_for(before), "scratch comment was not censused")
        self.put("mod.py", "\n\n\n" + FUNC_B + "\n\n" + FUNC_A)
        self.assertEqual(before, self.ledger())

    def test_editing_comment_changes_ledger(self):
        before = self.ledger()
        self.put("mod.py", (FUNC_A + "\n" + FUNC_B).replace("atomic", "atomic and fsynced"))
        self.assertNotEqual(before, self.ledger())

    def test_adding_a_comment_changes_ledger(self):
        before = self.ledger()
        self.put("mod.py", FUNC_A + "\n# a brand new design note about beta ordering\n" + FUNC_B)
        self.assertNotEqual(before, self.ledger())

    def test_position_still_recoverable_on_read(self):
        text = self.ledger()
        sha = self.rows_for(text)[0].split("\t")[5]
        p1 = run([*TOOL, "--root", self.d, "locate", sha], self.d, check=False)
        self.assertEqual(p1.returncode, 0, p1.stderr)
        self.assertIn("mod.py:", p1.stdout)
        self.put("mod.py", "\n\n\n" + FUNC_B + "\n\n" + FUNC_A)
        p2 = run([*TOOL, "--root", self.d, "locate", sha], self.d, check=False)
        self.assertEqual(p2.returncode, 0, p2.stderr)
        self.assertNotEqual(p1.stdout, p2.stdout, "locate must follow the moved block")

    def test_locate_unknown_hash_fails(self):
        self.ledger()
        p = run([*TOOL, "--root", self.d, "locate", "000000000000"],
                self.d, check=False)
        self.assertNotEqual(p.returncode, 0)


if __name__ == "__main__":
    unittest.main()
