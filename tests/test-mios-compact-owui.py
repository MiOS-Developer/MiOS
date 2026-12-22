"""Exercise mios-compact against synthetic databases."""

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
CLI = [str(ROOT / "tools/lib/miosd.sh"), "mios-compact"]


class TestCompactorOpenWebUI(unittest.TestCase):
    def render(self, db_path: Path) -> str:
        result = subprocess.run(
            [*CLI, "--stdout", "--no-llm",
             "--since", "1970-01-02 UTC", "--chats", "2"],
            env={**os.environ, "MIOS_OWUI_DB": str(db_path),
                 "MIOS_DAEMON_STATE": str(db_path.with_name("absent-state")),
                 "MIOS_DAEMON_LAUNCH_FAILURES": str(db_path.with_name("absent-failures")),
                 "MIOS_REPO_ROOT": str(db_path.with_name("absent-repo"))},
            capture_output=True, text=True, timeout=10,
        )
        if result.returncode == 127:
            self.skipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_normalized_active_branch_not_sibling_or_other_chat(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "fixture with spaces #1.db"
            with sqlite3.connect(path) as db:
                db.executescript("""
                    CREATE TABLE chat (id TEXT, title TEXT, chat JSON,
                                       updated_at INTEGER, current_message_id TEXT);
                    CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT,
                                               role TEXT, parent_id TEXT, content JSON);
                """)
                db.executemany("INSERT INTO chat VALUES (?, ?, ?, ?, ?)", [
                    ("c-one", "Normalized title", "{}", 300000, "a-current"),
                    ("c-two", "No current candidate", "{}", 200000, "unknown"),
                    ("c-hidden", "Outside count", "{}", 100000, "a"),
                ])
                db.executemany("INSERT INTO chat_message VALUES (?, ?, ?, ?, ?)", [
                    ("c-one-u", "c-one", "user", None, json.dumps("active question")),
                    ("c-one-a-current", "c-one", "assistant", "u", json.dumps("active answer")),
                    ("c-one-a-alternate", "c-one", "assistant", "u", json.dumps("do not include sibling")),
                    ("c-two-unknown", "c-other", "user", None, json.dumps("do not cross into another chat")),
                    ("c-two-other", "c-two", "user", None, json.dumps("do not guess a branch")),
                    ("c-hidden-a", "c-hidden", "assistant", None, json.dumps("outside count")),
                ])
            digest = self.render(path)
            self.assertIn("### Normalized title", digest)
            self.assertIn("- **user**: active question", digest)
            self.assertIn("- **agent**: active answer", digest)
            self.assertNotIn("do not ", digest)
            self.assertNotIn("outside count", digest)

    def test_legacy_list_remains_supported(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "legacy.db"
            with sqlite3.connect(path) as db:
                db.execute("CREATE TABLE chat (id TEXT, chat JSON, updated_at INTEGER)")
                db.execute("INSERT INTO chat VALUES (?, ?, ?)", (
                    "legacy", json.dumps({"title": "Legacy title", "messages": [
                        {"role": "user", "content": "legacy question"},
                        {"role": "assistant", "content": "legacy answer"},
                    ]}), 300000,
                ))
            digest = self.render(path)
            self.assertIn("### Legacy title", digest)
            self.assertIn("- **user**: legacy question", digest)
            self.assertIn("- **agent**: legacy answer", digest)

    def test_missing_normalized_rows_fall_back_and_keep_legacy_cap(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "mixed.db"
            with sqlite3.connect(path) as db:
                db.executescript("""
                    CREATE TABLE chat (id TEXT, title TEXT, chat JSON,
                                       updated_at INTEGER, current_message_id TEXT);
                    CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT,
                                               role TEXT, parent_id TEXT, content JSON);
                """)
                legacy = {
                    "messages": [{"role": "user", "content": f"turn {i}"} for i in range(5)],
                }
                db.execute("INSERT INTO chat VALUES (?, ?, ?, ?, ?)", (
                    "mixed", "Imported title", json.dumps(legacy), 300000, None,
                ))
            digest = self.render(path)
            self.assertIn("### Imported title", digest)
            self.assertNotIn("- **user**: turn 0", digest)
            self.assertNotIn("- **user**: turn 1", digest)
            for i in range(2, 5):
                self.assertIn(f"- **user**: turn {i}", digest)

    def test_normalized_branch_cycle_is_not_rendered(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cycle.db"
            with sqlite3.connect(path) as db:
                db.executescript("""
                    CREATE TABLE chat (id TEXT, title TEXT, chat JSON,
                                       updated_at INTEGER, current_message_id TEXT);
                    INSERT INTO chat VALUES ('c', 'Cycle', '{}', 300000, 'a');
                    CREATE TABLE chat_message (id TEXT PRIMARY KEY, chat_id TEXT,
                                               role TEXT, parent_id TEXT, content JSON);
                    INSERT INTO chat_message VALUES ('c-a', 'c', 'assistant', 'b', '"cycle answer"');
                    INSERT INTO chat_message VALUES ('c-b', 'c', 'user', 'a', '"cycle question"');
                """)
            digest = self.render(path)
            self.assertIn("### Cycle", digest)
            self.assertNotIn("cycle answer", digest)
            self.assertNotIn("cycle question", digest)


if __name__ == "__main__":
    unittest.main()
