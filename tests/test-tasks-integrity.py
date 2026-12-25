#!/usr/bin/env python3
# AI-hint: No task may claim DONE in its title while its status says otherwise: mios-task refuses to render such a list (ADR-0028).
# AI-related: tasks.jsonl, TASKS.md, tools/lib/native.sh, tools/native/mios-task/
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Title/status contradictions in the task list: the shipped list has none, planted ones are refused."""
import json
import os
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCHEMA = "usr/lib/mios/schemas/task-record.schema.json"
TOML = f'[tasks.store]\npath = "tasks.jsonl"\nschema = "{SCHEMA}"\ndoc = "TASKS.md"\nretired = []\n'
CLEAN = [
    ("completed", "Legitimate finished task"),
    ("pending", "Clean pending backlog item"),
    ("pending", "Clean pending task describing an ABANDONED legacy subsystem"),
    ("pending", "Give every task marked done-by-code a command that demonstrates it"),
    ("completed", "Task completed with marker [DONE]"),
]
CONTRADICTIONS = [
    ("pending", "Task claiming completion in title [DONE]"),
    ("pending", "Task with markdown badge **[P1] ✅ DONE**"),
    ("pending", "Task annotated with **✅ DONE this session"),
    ("in_progress", "In-progress task prematurely claiming DONE"),
    ("incomplete", "Incomplete task claiming DONE"),
]


class TaskIntegrity(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="test-tasks-integrity-")
        self.addCleanup(shutil.rmtree, self.root, True)
        self.copy(SCHEMA)

    def copy(self, rel):
        os.makedirs(os.path.dirname(os.path.join(self.root, rel)), exist_ok=True)
        shutil.copy(os.path.join(ROOT, rel), os.path.join(self.root, rel))

    def render(self):
        p = subprocess.run([os.path.join(ROOT, "tools/lib/native.sh"), "mios-task", "render", "--root", self.root],
                           capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    def test_the_shipped_list_has_none(self):
        for rel in ("tasks.jsonl", "TASKS.md", "usr/share/mios/mios.toml"):
            self.copy(rel)
        rc, out = self.render()
        self.assertEqual(rc, 0, out)

    def test_planted_contradictions_are_refused(self):
        os.makedirs(os.path.join(self.root, "usr/share/mios"))
        with open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
            fh.write(TOML)
        for planted in [None, *CONTRADICTIONS]:
            with self.subTest(planted=planted):
                with open(os.path.join(self.root, "tasks.jsonl"), "w", encoding="utf-8") as fh:
                    for n, (status, title) in enumerate(CLEAN + [planted] * bool(planted), 1):
                        record = {"id": f"task_{n}", "number": n, "status": status, "title": title}
                        if status == "completed":
                            record["verification_evidence"] = "verified in test"
                        fh.write(json.dumps(record) + "\n")
                rc, out = self.render()
                if planted is None:
                    self.assertEqual(rc, 0, out)
                    continue
                self.assertNotEqual(rc, 0, out)
                self.assertIn(f"task_{len(CLEAN) + 1}: title/status contradiction: status is '{planted[0]}'", out)
                self.assertIn("1 title/status contradiction(s)", out)


if __name__ == "__main__":
    unittest.main()
