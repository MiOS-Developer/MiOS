# AI-hint: Task 1785 gate: the python-test template accepts tests in the tests/ tree mirroring mios_pipe, not only the flat agent-pipe top level.
# AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/module_tests.rs, usr/lib/mios/agent-pipe/tests
"""The python-test template must conform mirrored test paths (tests/<pkg>/test_<mod>.py)."""

import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = "usr/lib/mios/agent-pipe"


def _match():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
        return re.compile(tomllib.load(fh)["templates"]["python-test"]["match"])


class MirroredTestLayout(unittest.TestCase):
    def test_mirrored_paths_conform(self):
        m = _match()
        for rel in ("tests/routing/test_chat.py", "tests/scheduler/test_preempt.py",
                    "tests/context/test_scratchpad.py", "tests/test_health.py"):
            self.assertTrue(m.match(f"{PIPE}/{rel}"), rel)

    def test_flat_layout_still_conforms(self):
        self.assertTrue(_match().match(f"{PIPE}/test_mios_chat.py"))

    def test_negatives(self):
        m = _match()
        for rel in ("tests/routing/chat.py", "tests/../test_x.py/../../x.py",
                    "tests/routing/test_chat.txt", "tests/a b/test_x.py",
                    "other/tests/test_chat.py", "tests/routing/helper_chat.py"):
            self.assertFalse(m.match(f"{PIPE}/{rel}"), rel)
        self.assertFalse(m.match("tests/routing/test_chat.py"))

    def test_gate_scans_tests_tree(self):
        src = (ROOT / "src/mios-rs/mios-gate/src/module_tests.rs").read_text()
        self.assertIn('SUITE_DIRS: [&str; 2] = [COMPONENT, "tests"]', src)
        self.assertIn("walk_py(&root.join(d)", src)


if __name__ == "__main__":
    unittest.main()
