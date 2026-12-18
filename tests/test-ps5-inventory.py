#!/usr/bin/env python3
"""Tests for tools/ps5-inventory.sh using an empty temp store and planted logs."""
import pathlib, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "ps5-inventory.sh"


def run(*args):
    return subprocess.run(["sh", str(SCRIPT), *args], capture_output=True, text=True, timeout=120)


class Inventory(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.store = pathlib.Path(self.tmp.name, "store")
        self.store.mkdir()
        self.logs = pathlib.Path(self.tmp.name, "logs")
        self.logs.mkdir()

    def test_expect_missing_tag_fails_and_names_it(self):
        r = run("--root-dir", str(self.store), "--logs", str(self.logs), "--expect", "mios-ps5:deadbeef0000")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("deadbeef0000", r.stdout)
        self.assertIn("MISSING", r.stdout)

    def test_no_expect_empty_store_succeeds(self):
        r = run("--root-dir", str(self.store), "--logs", str(self.logs))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("no localhost/mios-ps5* images", r.stdout)

    def test_log_with_and_without_exit_differ(self):
        (self.logs / "done.log").write_text("step\nEXIT 0\n")
        (self.logs / "bad.log").write_text("step\nEXIT 3\n")
        (self.logs / "killed.log").write_text("step\nerror: terminated by signal 15\n")
        r = run("--root-dir", str(self.store), "--logs", str(self.logs))
        lines = {pathlib.Path(l.split("\t")[0]).name: l for l in r.stdout.splitlines() if ".log\t" in l}
        self.assertIn("EXIT 0", lines["done.log"])
        self.assertIn("EXIT 3", lines["bad.log"])
        self.assertIn("NO-EXIT", lines["killed.log"])
        self.assertNotIn("NO-EXIT", lines["done.log"])

    def test_unknown_option_rejected(self):
        self.assertEqual(run("--bogus").returncode, 2)


if __name__ == "__main__":
    unittest.main()
