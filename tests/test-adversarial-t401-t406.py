#!/usr/bin/env python3
# AI-hint: Adversarial tests of the database and storage tools: pgvector upkeep, ledger replication, CephFS quotas, database repair and schema migration.
# AI-related: usr/libexec/mios/db/mios-pgvector-optimize.py, usr/libexec/mios/storage/mios-ledger-sync, usr/libexec/mios/storage/mios-cephfs-quota, usr/libexec/mios/db/mios-db-doctor.py, usr/libexec/mios/db/mios-db-migrate.py, tools/lib/miosd.sh
"""Runs the compiled tools through tools/lib/miosd.sh; the migration runner is loaded as a module."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_ZEROS = "0" * 64

_spec = importlib.util.spec_from_file_location(
    "db_migrate", os.path.join(_ROOT, "usr/libexec/mios/db/mios-db-migrate.py"))
migrate_mod = importlib.util.module_from_spec(_spec)
sys.modules["db_migrate"] = migrate_mod
_spec.loader.exec_module(migrate_mod)


def run_tool(name, *args, root=_ROOT):
    """Run a compiled tool on the configuration below `root`; skip, naming the build, when there is none."""
    done = subprocess.run([os.path.join(_ROOT, "tools/lib/miosd.sh"), name, *map(str, args)],
                          env={**os.environ, "MIOS_TOML_ROOT": root}, capture_output=True, text=True)
    if done.returncode == 127 and "needs miosd" in done.stderr:
        raise unittest.SkipTest(done.stderr.strip())
    return done


def sha256(text):
    return hashlib.sha256(text.encode()).hexdigest()


def forge_ledger(path, payloads, first=0, prev=_ZEROS):
    """Write a ledger without the tool, so that the tool's hashes are checked against another program's."""
    os.makedirs(os.path.join(path, "blocks"))
    for index, payload in enumerate(payloads, first):
        stamp = f"2026-01-01T00:00:00.{index:06d}+00:00"
        digest = sha256(json.dumps(payload, sort_keys=True, separators=(",", ":")))
        head = sha256(f"{index}:{stamp}:{prev}:{digest}")
        with open(os.path.join(path, "blocks", f"block_{index:08d}.json"), "w", encoding="utf-8") as f:
            json.dump({"index": index, "timestamp": stamp, "prev_hash": prev, "payload": payload,
                       "payload_hash": digest, "block_hash": head}, f)
        prev = head


class ToolTest(unittest.TestCase):
    def setUp(self):
        self.test_dir = tempfile.mkdtemp(prefix="mios-adv-")
        self.addCleanup(shutil.rmtree, self.test_dir, ignore_errors=True)

    def path(self, *names):
        return os.path.join(self.test_dir, *names)

    def report(self, name, *args, code=0, root=_ROOT):
        done = run_tool(name, *args, root=root)
        self.assertEqual(done.returncode, code, done.stderr)
        return json.loads(done.stdout)


class TestAdversarialPgVectorOptimize(ToolTest):
    """Reindexing never locks readers, and the worker count and table list are respected."""

    def optimize(self, *args):
        return self.report("mios-pgvector-optimize.py", "--mock", "--json", *args)

    def test_reindex_is_concurrent_for_every_index(self):
        report = self.optimize("--parallel", 2)
        self.assertEqual(report["status"], "completed")
        self.assertEqual(report["parallel_workers"], 2)
        self.assertEqual(len(report["reindex_details"]), report["indexes_reindexed"])
        self.assertGreater(report["indexes_reindexed"], 0)
        for step in report["reindex_details"]:
            self.assertRegex(step["command"], r"^REINDEX INDEX CONCURRENTLY \w+;$")
            self.assertEqual(step["status"], "success")

    def test_vacuum_worker_bounds_and_table_scope(self):
        for asked, used in ((1, 1), (8, 8), (-5, 1)):
            with self.subTest(parallel=asked):
                report = self.optimize("--parallel", asked, "--tables", "knowledge")
                self.assertEqual(report["status"], "completed")
                self.assertEqual(report["tables_vacuumed"], 1)
                self.assertIn(f"PARALLEL {used})", report["vacuum_details"][0]["command"])


class TestAdversarialLedgerSync(ToolTest):
    """A chain is refused when it is forged, tampered with, forked or signed with another key."""

    def setUp(self):
        super().setUp()
        self.src, self.dst = self.path("hot"), self.path("bulk")

    def ledger(self, *args, code=0):
        # An empty root has no configuration, so no signing key either.
        return self.report("mios-ledger-sync", "--json", *args, code=code, root=self.path("root"))

    def sync(self):
        return run_tool("mios-ledger-sync", "--json", "sync", "--src", self.src, "--dst", self.dst,
                        "--reconciliation-log", self.path("sync.log"), root=self.path("root"))

    def assert_valid(self, path, blocks):
        report = self.ledger("verify", "--dir", path)
        self.assertEqual((report["valid"], report["block_count"], report["errors"]), (True, blocks, []))

    def test_genesis_block_strict_invariants(self):
        for name, first, prev, error in (("index", 1, _ZEROS, "Genesis block index must be 0"),
                                         ("prev", 0, "1" * 64, "Genesis block prev_hash must be")):
            with self.subTest(wrong=name):
                forge_ledger(self.path(name), [{"a": 1}], first, prev)
                report = self.ledger("verify", "--dir", self.path(name), code=1)
                self.assertFalse(report["valid"])
                self.assertIn(error, report["errors"][0])

    def test_large_chain_verifies_and_replicates(self):
        forge_ledger(self.src, [{"sequence": i, "nested": {"tags": [f"tag_{i}", "audit"], "score": i * 1.5}}
                                for i in range(150)])
        self.assert_valid(self.src, 150)
        done = self.sync()
        self.assertEqual(done.returncode, 0, done.stderr)
        report = json.loads(done.stdout)
        self.assertEqual((report["status"], report["synced_blocks"], report["total_blocks"]),
                         ("synchronized", 150, 150))
        self.assert_valid(self.dst, 150)

    def test_fork_divergence_aborts_without_a_write(self):
        forge_ledger(self.src, [{"init": True}, {"branch": "source", "val": 100}])
        forge_ledger(self.dst, [{"init": True}, {"branch": "dest", "val": 200}])
        done = self.sync()
        self.assertEqual(done.returncode, 1)
        self.assertIn("divergence detected at block index 1", done.stderr)
        self.assert_valid(self.dst, 2)

    def test_tamper_detection_in_middle_of_chain(self):
        forge_ledger(self.src, [{"idx": i, "data": f"block_{i}"} for i in range(10)])
        path = os.path.join(self.src, "blocks", "block_00000005.json")
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
        data["payload"]["data"] = "MUTATED_PAYLOAD"
        with open(path, "w", encoding="utf-8") as f:
            json.dump(data, f)
        report = self.ledger("verify", "--dir", self.src, code=1)
        self.assertFalse(report["valid"])
        self.assertTrue(any("Block 5 payload hash mismatch" in e for e in report["errors"]))

    def test_hmac_secret_key_enforcement(self):
        key = "correct-audit-secret-key"
        block = self.ledger("--secret-key", key, "append", "--dir", self.src, "--payload", '{"action": "x"}')
        self.assertTrue(block["signature"])
        self.assert_valid(self.src, 1)
        self.assertTrue(self.ledger("--secret-key", key, "verify", "--dir", self.src)["valid"])
        report = self.ledger("--secret-key", "wrong-key", "verify", "--dir", self.src, code=1)
        self.assertFalse(report["valid"])
        self.assertTrue(any("signature" in e for e in report["errors"]))


class TestAdversarialCephFSQuota(ToolTest):
    def test_quota_threshold_alert_states(self):
        self.report("mios-cephfs-quota", "--json", "set", "--path", self.test_dir,
                    "--max-bytes", 10000, "--max-files", 100)
        for size, percent, status in ((0, 0.0, "OK"), (8000, 80.0, "WARNING"), (9200, 92.0, "CRITICAL"),
                                      (10000, 100.0, "EXCEEDED"), (11000, 110.0, "EXCEEDED")):
            with self.subTest(size=size):
                with open(self.path("file.dat"), "wb") as f:
                    f.write(b"a" * size)
                info = self.report("mios-cephfs-quota", "--json", "get", "--path", self.test_dir)
                self.assertEqual((info["used_bytes"], info["used_files"], info["bytes_percent"], info["status"]),
                                 (size, 1, percent, status))


class TestAdversarialDbDoctor(ToolTest):
    """A healthy database is never rewritten; a damaged one is copied aside before any repair."""

    def doctor(self, *args, code=0):
        return self.report("mios-db-doctor.py", "--json", "--db-type", "sqlite",
                           "--sqlite-path", self.test_dir, *args, code=code)["sqlite_databases"]

    def create_db(self, name):
        conn = sqlite3.connect(self.path(name))
        conn.execute("CREATE TABLE records (id INTEGER PRIMARY KEY, content TEXT);")
        conn.execute("CREATE INDEX idx_rec_content ON records(content);")
        conn.executemany("INSERT INTO records (content) VALUES (?);", [(f"row_{i}",) for i in range(100)])
        conn.commit()
        conn.close()
        with open(self.path(name), "rb") as f:
            return f.read()

    def test_healthy_database_is_not_repaired(self):
        before = self.create_db("healthy.db")
        [row] = self.doctor("--repair")
        self.assertEqual((row["status"], row["action"]), ("healthy", "none_needed"))
        self.assertIn("skipping repair", row["message"])
        with open(self.path("healthy.db"), "rb") as f:
            self.assertEqual(f.read(), before)

    def test_corruption_is_detected_and_backed_up(self):
        self.create_db("corrupt.db")
        with open(self.path("corrupt.db"), "r+b") as f:
            f.seek(4096)
            f.write(b"\xDE\xAD\xBE\xEF" * 64)
            f.seek(0)
            damaged = f.read()
        [row] = self.doctor(code=1)
        self.assertEqual(row["status"], "corrupt")
        self.assertGreater(len(row["errors"]), 0)

        done = run_tool("mios-db-doctor.py", "--json", "--repair", "--db-type", "sqlite",
                        "--sqlite-path", self.test_dir)
        [row] = json.loads(done.stdout)["sqlite_databases"]
        self.assertIn(row["status"], ("repaired", "unrecoverable"))
        self.assertEqual(done.returncode, 0 if row["status"] == "repaired" else 1)
        with open(row["backup_path"], "rb") as f:
            self.assertEqual(f.read(), damaged)

    def test_only_real_databases_are_found(self):
        self.create_db("app.sqlite")
        self.create_db("cache.db")
        with open(self.path("fake.db"), "w", encoding="utf-8") as f:
            f.write("This is not a sqlite database.")
        self.assertEqual([row["path"] for row in self.doctor()], [self.path("app.sqlite"), self.path("cache.db")])


class TestAdversarialDbMigrate(unittest.TestCase):
    """Stress tests on Database Schema Migrations, Checksum Integrity, and Transaction Rollback."""

    def setUp(self):
        self.test_dir = tempfile.mkdtemp(prefix="mios-adv-migrate-")
        self.migrator = migrate_mod.DbMigrator(
            migrations_dir=self.test_dir,
            db_name="test_mios",
            mock=True,
        )

    def tearDown(self):
        shutil.rmtree(self.test_dir, ignore_errors=True)

    def test_migration_version_ordering_and_hashing(self):
        # Create out-of-order migrations
        m2 = os.path.join(self.test_dir, "0002_add_field.sql")
        m1 = os.path.join(self.test_dir, "0001_create_table.sql")
        m10 = os.path.join(self.test_dir, "0010_indexes.sql")

        with open(m2, "w", encoding="utf-8") as f:
            f.write("ALTER TABLE users ADD COLUMN email text;")
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE users (id serial primary key, name text);")
        with open(m10, "w", encoding="utf-8") as f:
            f.write("CREATE INDEX idx_users_email ON users(email);")

        migrations = self.migrator.load_migrations()
        self.assertEqual(len(migrations), 3)
        self.assertEqual([m.version for m in migrations], [1, 2, 10])

    def test_checksum_tampering_aborts_migration_pipeline(self):
        m1 = os.path.join(self.test_dir, "0001_init.sql")
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE test (id int);")

        # Apply migration 1
        rep = self.migrator.migrate()
        self.assertEqual(rep["total_applied"], 1)

        # Tamper migration 1 on disk (e.g. add a comment or change column)
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE test (id int); -- TAMPERED COMMENT")

        # Adding migration 2
        m2 = os.path.join(self.test_dir, "0002_next.sql")
        with open(m2, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE next (id int);")

        # Running migrate() MUST fail immediately due to checksum tampering on migration 1
        with self.assertRaises(RuntimeError) as ctx:
            self.migrator.migrate()
        self.assertIn("checksum mismatch", str(ctx.exception).lower())

    def test_atomic_rollback_on_syntax_error(self):
        m1 = os.path.join(self.test_dir, "0001_good.sql")
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE good_table (id serial);")

        m2 = os.path.join(self.test_dir, "0002_bad.sql")
        with open(m2, "w", encoding="utf-8") as f:
            f.write("SYNTAX_ERROR_IN_MIGRATION; INVALID SQL BLOCK;")

        with self.assertRaises(RuntimeError) as ctx:
            self.migrator.migrate()
        self.assertIn("ROLLED BACK", str(ctx.exception))

        # Migration 2 should NOT be in applied migrations
        applied = self.migrator.get_applied_migrations()
        self.assertIn(1, applied)
        self.assertNotIn(2, applied)


if __name__ == "__main__":
    unittest.main(verbosity=2)
