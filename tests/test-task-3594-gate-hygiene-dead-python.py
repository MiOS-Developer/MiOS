#!/usr/bin/env python3
"""task_3594: tools/drift-checks.py carries no undispatched subcommand, and a
check registered twice in main() is reported as a duplicate registration."""
import re, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PY = ROOT / "tools/drift-checks.py"
GATE = ROOT / "src/mios-rs/mios-gate/src/gate_registry.rs"


def subcommands(text):
    block = re.search(r"_SUBCOMMAND_NAMES = \((.*?)\n\)", text, re.S).group(1)
    return re.findall(r'"([a-z0-9-]+)"', block)


def dispatched(name):
    pat = re.compile(r"drift-checks(?:\.py)?\"?'? +%s\b" % re.escape(name))
    for base in ("automation", "tests", "tools", "src", "justfile", "Justfile"):
        p = ROOT / base
        files = [p] if p.is_file() else [f for f in p.rglob("*") if f.is_file() and "target" not in f.parts and f != PY] if p.is_dir() else []
        for f in files:
            try:
                if pat.search(f.read_text(errors="ignore")):
                    return True
            except OSError:
                pass
    return False


class DeadSubcommands(unittest.TestCase):
    def test_every_subcommand_is_dispatched(self):
        dead = [n for n in subcommands(PY.read_text()) if not dispatched(n)]
        self.assertEqual(dead, [], "undispatched drift-checks.py subcommands")

    def test_detector_flags_a_dead_name(self):
        self.assertFalse(dispatched("no-such-subcommand-3594"))

    def test_removed_entries_have_no_function(self):
        text = PY.read_text()
        for fn in ("check_gate_registry", "check_bake_plan_integrity", "check_agent_pipe_budgets"):
            self.assertNotIn("def %s(" % fn, text)


class DuplicateRegistration(unittest.TestCase):
    def test_message_says_duplicate(self):
        text = GATE.read_text()
        m = re.search(r'"([^"]*multiple times[^"]*)"', text)
        self.assertIsNotNone(m)
        self.assertRegex(m.group(1), r"twice|duplicate")

    def test_negative_message_without_keyword_fails_regex(self):
        self.assertIsNone(re.search(r"twice|duplicate", "check called multiple times in main(): x"))


if __name__ == "__main__":
    unittest.main()
