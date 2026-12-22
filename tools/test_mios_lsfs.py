"""LSFS-01: write/search round-trip, rollback, path confinement (filesystem-only mode)."""
import json, os, subprocess, tempfile, unittest

MIOSD = os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib", "miosd.sh")


class LsfsTest(unittest.TestCase):
    def run_cli(self, *a):
        r = subprocess.run([MIOSD, "mios-lsfs", *a], capture_output=True, text=True, env=self.env)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        return r.returncode, json.loads(r.stdout)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = dict(os.environ, MIOS_LSFS_ROOT_DIR=self.tmp.name, MIOS_LSFS_INDEX="off",
                        MIOS_RAG_EMBED_ENDPOINT="http://127.0.0.1:1")

    def tearDown(self):
        self.tmp.cleanup()

    def test_write_search_rollback(self):
        self.run_cli("write", "n/a.md", "firewall blocks port 8080")
        self.run_cli("write", "n/a.md", "nightly database backup")
        self.assertEqual("n/a.md", self.run_cli("search", "backup")[1]["hits"][0]["path"])
        self.assertEqual([], self.run_cli("search", "firewall")[1]["hits"])
        rc, res = self.run_cli("rollback", "n/a.md")
        self.assertEqual((0, 1, 3), (rc, res["restored_from"], res["version"]))
        self.assertEqual("n/a.md", self.run_cli("search", "firewall")[1]["hits"][0]["path"])

    def test_rejects_escape(self):
        self.assertEqual(2, self.run_cli("write", "../x", "y")[0])
        self.assertEqual(2, self.run_cli("write", ".versions/x", "y")[0])


if __name__ == "__main__":
    unittest.main()
