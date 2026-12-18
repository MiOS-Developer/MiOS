"""task 2329: test-directory-dispatch.sh asserts on an empty index and is registered in the unit tier."""
import os
import subprocess
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SUITE = "tests/test-directory-dispatch.sh"


def run_suite(rows=None):
    env = dict(os.environ, MIOS_PORTS_AGENT_PIPE="1")  # nothing listens: skip live half
    if rows is not None:
        env["MIOS_DISPATCH_TEST_ROWS"] = rows
    return subprocess.run(["bash", os.path.join(ROOT, SUITE)], capture_output=True,
                          text=True, env=env, timeout=120)


class DirectoryDispatch(unittest.TestCase):
    def test_populated_index_passes(self):
        p = run_suite()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("hits=1", p.stdout)

    def test_empty_index_fails_naming_the_index(self):
        p = run_suite("[]")
        self.assertNotEqual(p.returncode, 0, "suite passed on an empty index")
        self.assertIn("directory index", p.stderr)
        self.assertIn("directory_entry", p.stderr)
        self.assertNotIn("Traceback", p.stderr + p.stdout)

    def test_row_without_root_label_fails(self):
        p = run_suite('[{"path":"/a/mios.toml","basename":"mios.toml","kind":"file"}]')
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("root_label", p.stderr)

    def test_registry(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            ci = tomllib.load(f)["ci"]
        self.assertIn(SUITE, ci["tiers"]["unit"])
        self.assertNotIn(SUITE, ci["exempt"])
        self.assertLessEqual(ci["max_exempt_suites"], len(ci["exempt"]))


if __name__ == "__main__":
    unittest.main()
