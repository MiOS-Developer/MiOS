#!/usr/bin/env python3
# AI-hint: Consolidated database test suite: backup/retention, db doctor/corruption, migrations/rollback, SSOT materialization, PG events, streaming replica, autovacuum tuner, pgvector halfvec HNSW, and pgvector vacuum/reindexing.
# AI-related: usr/libexec/mios/db/, usr/lib/mios/ai/pgvector_hnsw.py, tests/test-db.py
"""Consolidated MiOS database tests (backup, doctor, migrate, ssot materialize, events, replica, vacuum, hnsw, optimize)."""

from __future__ import annotations

import asyncio
import copy
import importlib.util
import json
import os
import re
import shutil
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
# The SSOT under test is this checkout's, never the host's installed copy: mios_toml.load_vendor() (used by the
# config materializer and pgvector maintenance) would otherwise read /usr/share/mios/mios.toml and its drop-ins.
os.environ["MIOS_VENDOR_TOML"] = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
os.environ["MIOS_VENDOR_TOML_D"] = os.path.join(_ROOT, "usr", "lib", "mios", "mios.d")
# Every top-level table of the vendor SSOT; a round trip must keep them all.
with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _fh:
    _VENDOR_TABLES = len(__import__("tomllib").load(_fh))

_MIOSD = os.path.join(_ROOT, "tools", "lib", "miosd.sh")


def _run_tool(tool, *args, env=None):
    """Run a tool that is compiled into miosd, with this checkout's SSOT and no host or user layer."""
    with tempfile.TemporaryDirectory(prefix="mios-db-home-") as home:
        clean = {name: os.environ[name] for name in ("PATH", "MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR",
                                                     "MIOS_VENDOR_TOML", "MIOS_VENDOR_TOML_D") if name in os.environ}
        clean.update(HOME=home, MIOS_HOST_TOML=os.path.join(home, "no-host.toml"), **(env or {}))
        done = subprocess.run([_MIOSD, tool, *args], env=clean, capture_output=True, text=True, timeout=60)
    if done.returncode == 127:
        raise unittest.SkipTest(done.stderr.strip())
    return done


# ======================================================================
# from tests/test-backup-pgvector.py
# ======================================================================
class TestBackupPgVector(unittest.TestCase):
    """Validates backup filename format, mock snapshot generation, and 7-day retention rotation."""

    def _backup(self, folder, db_name, *args):
        done = _run_tool("mios-backup-pgvector.py", "--mock", "--db", db_name, "--output-dir", folder, *args)
        self.assertEqual(done.returncode, 0, done.stderr)
        first, *rest = done.stdout.splitlines()
        prefix = "[mios-backup-pgvector] Snapshot written: "
        self.assertTrue(first.startswith(prefix), done.stdout)
        return first[len(prefix):], rest

    def test_backup_filename_format(self):
        with tempfile.TemporaryDirectory(prefix="mios-backup-test-") as tmpdir:
            filename = os.path.basename(self._backup(tmpdir, "mios_test")[0])
        self.assertTrue(filename.startswith("mios_test_backup_"))
        self.assertTrue(filename.endswith(".sql.zst"))

    def test_mock_snapshot_generation_and_storage(self):
        with tempfile.TemporaryDirectory(prefix="mios-backup-test-") as tmpdir:
            out_path, _ = self._backup(tmpdir, "test_agent_db")
            self.assertEqual(os.path.dirname(out_path), tmpdir)
            self.assertTrue(os.path.isfile(out_path))
            self.assertGreater(os.path.getsize(out_path), 10)

    def test_rolling_retention_purge(self):
        with tempfile.TemporaryDirectory(prefix="mios-retention-test-") as tmpdir:
            # Create a recent backup
            recent_file = os.path.join(tmpdir, "mios_backup_recent.sql.zst")
            with open(recent_file, "wb") as f:
                f.write(b"RECENT_SNAPSHOT")

            # Create an old backup (10 days old)
            old_file = os.path.join(tmpdir, "mios_backup_old.sql.zst")
            with open(old_file, "wb") as f:
                f.write(b"OLD_SNAPSHOT")
            old_time = time.time() - (10 * 86400)
            os.utime(old_file, (old_time, old_time))

            # Enforce 7-day retention
            new_file, said = self._backup(tmpdir, "mios", "--retention-days", "7")
            self.assertEqual(said, ["[mios-backup-pgvector] Purged 1 expired snapshots"])
            self.assertFalse(os.path.exists(old_file))
            self.assertTrue(os.path.exists(recent_file))
            self.assertTrue(os.path.exists(new_file))


# ======================================================================
# from tests/test-db-doctor.py
# ======================================================================
class TestDbDoctor(unittest.TestCase):
    """Validates SQLite and PostgreSQL integrity checking and non-destructive repair logic."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios-db-doctor-test-")

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def _doctor(self, *args, expect=0):
        done = _run_tool("mios-db-doctor.py", "--json", "--sqlite-path", self.tmpdir,
                         "--pg-data-dir", os.path.join(self.tmpdir, "pgdata"), *args)
        self.assertEqual(done.returncode, expect, done.stderr)
        return json.loads(done.stdout)

    def _sqlite(self, *args, expect=0):
        """The report of every SQLite file in the test's folder."""
        return self._doctor("--db-type", "sqlite", *args, expect=expect)["sqlite_databases"]

    def _create_healthy_sqlite(self, filename: str = "healthy.sqlite") -> str:
        path = os.path.join(self.tmpdir, filename)
        conn = sqlite3.connect(path)
        cursor = conn.cursor()
        cursor.execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);")
        cursor.execute("CREATE INDEX idx_users_name ON users(name);")
        cursor.executemany("INSERT INTO users (name) VALUES (?);", [("alice",), ("bob",), ("charlie",)])
        conn.commit()
        conn.close()
        return path

    def test_sqlite_discovery(self):
        db1 = self._create_healthy_sqlite("app1.db")
        db2 = self._create_healthy_sqlite("app2.sqlite")
        with open(os.path.join(self.tmpdir, "notes.txt"), "w") as f:
            f.write("just text")

        found = [row["path"] for row in self._sqlite()]
        self.assertEqual(len(found), 2)
        self.assertIn(os.path.abspath(db1), found)
        self.assertIn(os.path.abspath(db2), found)

    def test_sqlite_healthy_check(self):
        db = self._create_healthy_sqlite("valid.sqlite3")
        (res,) = self._sqlite()
        self.assertEqual(res["path"], db)
        self.assertEqual(res["status"], "healthy")
        self.assertEqual(res["quick_check"], "ok")
        self.assertEqual(res["integrity_check"], "ok")
        self.assertEqual(len(res["errors"]), 0)

    def test_sqlite_healthy_repair_invariant(self):
        """Invariant check: Do NOT run destructive recovery over healthy databases."""
        db = self._create_healthy_sqlite("valid_untouched.db")
        before_mtime = os.path.getmtime(db)
        (repair_res,) = self._sqlite("--repair")
        self.assertEqual(repair_res["status"], "healthy")
        self.assertEqual(repair_res["action"], "none_needed")
        self.assertIn("skipping repair", repair_res["message"])
        self.assertEqual(os.path.getmtime(db), before_mtime)
        self.assertEqual(os.listdir(self.tmpdir), ["valid_untouched.db"])

    def test_sqlite_corrupt_detection_and_repair(self):
        db = self._create_healthy_sqlite("corrupt_test.db")
        # Corrupt table page 2 by overwriting b-tree page header
        with open(db, "r+b") as f:
            f.seek(4096)
            f.write(b"\xFF\xFE\xFD\xFC" * 64)

        (check_res,) = self._sqlite(expect=1)
        self.assertEqual(check_res["status"], "corrupt")
        self.assertGreater(len(check_res["errors"]), 0)

        done = _run_tool("mios-db-doctor.py", "--json", "--db-type", "sqlite", "--repair", "--sqlite-path", db)
        (repair_res,) = json.loads(done.stdout)["sqlite_databases"]
        self.assertIn(repair_res["status"], ("repaired", "unrecoverable"))
        self.assertEqual(done.returncode, int(repair_res["status"] != "repaired"), done.stderr)
        self.assertTrue(os.path.exists(repair_res["backup_path"]))

    def test_postgres_diagnostics_mock(self):
        pg_check = self._doctor("--mock", "--db-type", "postgres")["postgres"]
        self.assertEqual(pg_check["status"], "healthy")
        self.assertEqual(pg_check["corrupted_blocks"], 0)

        pg_repair = self._doctor("--mock", "--db-type", "postgres", "--repair")["postgres"]
        self.assertEqual(pg_repair["status"], "repaired")
        self.assertEqual(pg_repair["action"], "reindex_database")

    def test_overall_diagnostics_report(self):
        self._create_healthy_sqlite("sys.sqlite")
        report = self._doctor("--mock", "--check", "--db-type", "all")
        self.assertEqual(report["overall_status"], "healthy")
        self.assertEqual(report["mode"], "check")
        self.assertIn("sqlite_databases", report)
        self.assertIn("postgres", report)


# ======================================================================
# from tests/test-db-migrate.py
# ======================================================================
_MIGRATE_PATH = os.path.join(_ROOT, "usr", "libexec", "mios", "db", "mios-db-migrate.py")
spec_migrate = importlib.util.spec_from_file_location("db_migrate", _MIGRATE_PATH)
if spec_migrate and spec_migrate.loader:
    db_migrate = importlib.util.module_from_spec(spec_migrate)
    sys.modules[spec_migrate.name] = db_migrate
    spec_migrate.loader.exec_module(db_migrate)
else:
    raise ImportError(f"Could not load db_migrate module from {_MIGRATE_PATH}")


class TestDbMigrate(unittest.TestCase):
    """Validates migration discovery, SHA-256 hashing, transactional application, and rollback handling."""

    def setUp(self):
        self.tmpdir = tempfile.mkdtemp(prefix="mios-db-migrate-test-")
        self._create_sample_migrations()
        self.migrator = db_migrate.DbMigrator(
            migrations_dir=self.tmpdir,
            db_name="test_mios",
            mock=True,
        )

    def tearDown(self):
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def _create_sample_migrations(self):
        m1 = os.path.join(self.tmpdir, "0001_init.sql")
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE users (id serial primary key, name text);")

        m2 = os.path.join(self.tmpdir, "0002_add_index.sql")
        with open(m2, "w", encoding="utf-8") as f:
            f.write("CREATE INDEX idx_users_name ON users(name);")

    def test_load_migrations_and_checksum(self):
        migrations = self.migrator.load_migrations()
        self.assertEqual(len(migrations), 2)
        self.assertEqual(migrations[0].version, 1)
        self.assertEqual(migrations[0].name, "init")
        self.assertEqual(migrations[1].version, 2)
        self.assertEqual(migrations[1].name, "add_index")
        for m in migrations:
            self.assertEqual(len(m.checksum), 64)

    def test_initial_pending_status(self):
        status = self.migrator.check_status()
        self.assertEqual(len(status), 2)
        self.assertEqual(status[0]["state"], "pending")
        self.assertEqual(status[1]["state"], "pending")
        self.assertIsNone(status[0]["recorded_checksum"])

    def test_migration_application_and_ledger_recording(self):
        """Invariant check: Every applied migration MUST record version ID and SHA-256 checksum."""
        report = self.migrator.migrate()
        self.assertEqual(report["status"], "completed")
        self.assertEqual(report["total_applied"], 2)

        post_status = self.migrator.check_status()
        self.assertEqual(len(post_status), 2)
        for s in post_status:
            self.assertEqual(s["state"], "applied")
            self.assertIsNotNone(s["recorded_checksum"])
            self.assertEqual(s["checksum"], s["recorded_checksum"])

    def test_checksum_mismatch_detection(self):
        """Detects if a previously applied migration script was modified post-application."""
        self.migrator.migrate()

        m1 = os.path.join(self.tmpdir, "0001_init.sql")
        with open(m1, "w", encoding="utf-8") as f:
            f.write("CREATE TABLE users (id serial primary key, name text, TAMPERED text);")

        status = self.migrator.check_status()
        self.assertEqual(status[0]["state"], "checksum_mismatch")

        with self.assertRaises(RuntimeError) as ctx:
            self.migrator.migrate()
        self.assertIn("checksum mismatch", str(ctx.exception).lower())

    def test_transaction_rollback_on_failure(self):
        """Invariant check: Migration errors must trigger transaction rollback."""
        m3_bad = os.path.join(self.tmpdir, "0003_bad_migration.sql")
        with open(m3_bad, "w", encoding="utf-8") as f:
            f.write("SYNTAX_ERROR_IN_MIGRATION; INVALID SQL BLOCK;")

        with self.assertRaises(RuntimeError) as ctx:
            self.migrator.migrate()
        self.assertIn("ROLLED BACK", str(ctx.exception))

        applied = self.migrator.get_applied_migrations()
        self.assertNotIn(3, applied)

    def test_dry_run_mode(self):
        dry_migrator = db_migrate.DbMigrator(
            migrations_dir=self.tmpdir,
            db_name="test_mios",
            dry_run=True,
            mock=True,
        )
        report = dry_migrator.migrate()
        self.assertEqual(report["status"], "completed")
        for detail in report["applied_details"]:
            self.assertEqual(detail["status"], "dry_run")

        status = dry_migrator.check_status()
        for s in status:
            self.assertEqual(s["state"], "pending")

    def test_real_repo_migrations(self):
        """Verifies the actual migrations in usr/share/mios/postgres/migrations/ parse cleanly."""
        repo_migrations_dir = os.path.join(_ROOT, "usr", "share", "mios", "postgres", "migrations")
        real_migrator = db_migrate.DbMigrator(
            migrations_dir=repo_migrations_dir,
            db_name="mios",
            mock=True,
        )
        migrations = real_migrator.load_migrations()
        self.assertGreaterEqual(len(migrations), 3)
        versions = [m.version for m in migrations]
        self.assertEqual(versions, sorted(versions))
        report = real_migrator.migrate()
        self.assertEqual(report["status"], "completed")
        self.assertGreaterEqual(report["total_applied"], 3)


# ======================================================================
# from tests/test-db-ssot-materialize.py
# ======================================================================
try:
    import tomllib
except ImportError:
    import tomli as tomllib

_LIB_DIR = os.path.join(_ROOT, "usr", "lib", "mios")
if _LIB_DIR not in sys.path:
    sys.path.insert(0, _LIB_DIR)
import mios_toml
import mios_db_config


class _Database:
    """A PostgreSQL server on a loopback port that answers the materializer's queries from `tables`.

    Each query gives one text column: a row as JSON. A table that `tables` lacks is refused, and as in
    PostgreSQL every later statement of the transaction is too, until a ROLLBACK."""

    def __init__(self, tables):
        self.tables, self.refused, self.fault = tables, [], None
        self._listener = socket.create_server(("127.0.0.1", 0))
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *_exc):
        self._listener.shutdown(socket.SHUT_RDWR)  # ends a wait for a tool that never connected
        self._thread.join(10)
        self._listener.close()

    def env(self):
        return {"MIOS_PGVECTOR_HOST": "127.0.0.1", "MIOS_PORTS_PGVECTOR": str(self._listener.getsockname()[1]),
                "MIOS_PGVECTOR_USER": "fixture", "MIOS_PGVECTOR_DB": "fixture"}

    def _serve(self):
        try:
            connection, _ = self._listener.accept()
            with connection, connection.makefile("rwb") as stream:
                connection.settimeout(30)
                self._session(stream)
        except Exception as error:  # the test reads it: a thread cannot fail one
            self.fault = error

    @staticmethod
    def _send(stream, kind, body=b""):
        stream.write(kind + struct.pack("!I", len(body) + 4) + body)

    def _refuse(self, stream, code, message):
        self._failed = self._skip = True
        self._send(stream, b"E", f"SERROR\0VERROR\0C{code}\0M{message}\0\0".encode())

    def _ready(self, stream):
        self._send(stream, b"Z", b"E" if self._failed else b"T")
        stream.flush()

    def _session(self, stream):
        self._failed = self._skip = False
        size, _version = struct.unpack("!II", stream.read(8))
        stream.read(size - 8)
        self._send(stream, b"R", struct.pack("!I", 0))
        self._ready(stream)
        statements, bound = {}, None
        while kind := stream.read(1):
            body = stream.read(struct.unpack("!I", stream.read(4))[0] - 4)
            if kind == b"X":
                return
            if kind == b"S":
                self._skip = False
                self._ready(stream)
            elif kind == b"Q":
                if body.startswith(b"ROLLBACK"):
                    self._failed = False
                if self._failed:
                    self._refuse(stream, "25P02", "current transaction is aborted")
                    self._skip = False
                else:
                    self._send(stream, b"C", b"OK\0")
                self._ready(stream)
            elif self._skip:
                continue
            elif kind == b"P":
                name, sql = body.split(b"\0")[:2]
                table = re.search(r"FROM (\w+)", sql.decode())[1]
                if self._failed:
                    self._refuse(stream, "25P02", "current transaction is aborted")
                elif table not in self.tables:
                    self.refused.append(table)
                    self._refuse(stream, "42501", f"permission denied for table {table}")
                else:
                    statements[name] = self.tables[table]
                    self._send(stream, b"1")
            elif kind == b"D":
                self._send(stream, b"t", struct.pack("!H", 0))
                self._send(stream, b"T", struct.pack("!H", 1) + b"r\0" + struct.pack("!IHIhih", 0, 0, 25, -1, -1, 1))
            elif kind == b"B":
                bound = statements[body.split(b"\0")[1]]
                self._send(stream, b"2")
            elif kind == b"E":
                for row in bound:
                    cell = json.dumps(row).encode()
                    self._send(stream, b"D", struct.pack("!Hi", 1, len(cell)) + cell)
                self._send(stream, b"C", f"SELECT {len(bound)}\0".encode())
            elif kind == b"C":
                self._send(stream, b"3")


class TestDBSSOTMaterialize(unittest.TestCase):
    def test_an_unreadable_table_costs_no_other_table(self):
        """One refused read must not abort the transaction for the reads after it, and what the
        database does not give is completed from the vendor file."""
        database = _Database({
            "config_kv": [{"scope": "routing", "key": "domains", "value": {"files": {"desc": "Files", "verbs": ["b", "a"]}}}],
            "domain_verb": [{"domain": "files", "description": "Files", "verb_name": name} for name in ("a", "b", "c")],
            "verb": [{"name": "find_file", "sig": "find_file <query>", "desc": "Find files"}],
        })
        with database:
            done = _run_tool("materialize-config-toml.py", env=database.env())
        self.assertIsNone(database.fault)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(database.refused, ["package_set"])
        self.assertNotIn("falling back", done.stderr)
        cfg = tomllib.loads(done.stdout)
        self.assertEqual(cfg["routing"]["domains"]["files"]["verbs"], ["b", "a", "c"])
        self.assertEqual(list(cfg["verbs"]), ["find_file"])
        self.assertEqual(len(cfg), _VENDOR_TABLES)
        self.assertGreaterEqual(len(cfg["packages"]), 53)
        self.assertIn("sections", cfg["packages"]["dev_overlay"])

    def test_is_db_authoritative_preserves_packages_and_tables(self):
        """Verify mios_toml.load_merged() preserves every vendor table and package set when db authoritative."""
        old_auth = mios_db_config.is_db_authoritative
        old_load = mios_db_config.load_db_config
        try:
            mios_db_config.is_db_authoritative = lambda: True
            mios_db_config.load_db_config = lambda: {
                "ports": {"categories": {"forge": {"base": 9200, "stride": 10, "members": ["forge_http"]}}},
                "packages": {},
            }
            mios_toml.clear_cache()
            merged = mios_toml.load_merged()
            self.assertEqual(len(merged), _VENDOR_TABLES)
            self.assertIn("packages", merged)
            self.assertGreaterEqual(len(merged["packages"]), 53)
            self.assertIn("dev_overlay", merged["packages"])
            self.assertIn("sections", merged["packages"]["dev_overlay"])
            self.assertEqual(merged["ports"]["forge_http"], 9200)
        finally:
            mios_db_config.is_db_authoritative = old_auth
            mios_db_config.load_db_config = old_load
            mios_toml.clear_cache()


class TestNativeResolverDBOverlay(unittest.TestCase):
    """The optional native baseline must obey the same DB precedence as TOML."""

    def setUp(self):
        mios_toml.clear_cache()
        self.addCleanup(mios_toml.clear_cache)
        self.vendor = {
            "ports": {"categories": {"forge": {
                "base": 8400, "stride": 10, "members": ["forge_http"],
            }}},
            "packages": {"dev_overlay": {"sections": ["editor"]}},
            "vendor_only": {"keep": True},
        }

    def test_database_overlay_after_native_or_file_baseline(self):
        for native in (True, False):
            for packages in ({}, {"db_only": {"sections": ["shell"]}}, None):
                with self.subTest(native=native, packages=packages):
                    baseline = copy.deepcopy(self.vendor)
                    database = {
                        "ports": {"categories": {"forge": {"base": 9200}}},
                        "packages": packages,
                    }
                    mios_toml.clear_cache()
                    with patch.object(mios_toml, "_native_resolver_json", return_value={"merged": baseline} if native else None), \
                         patch.object(mios_toml, "layer_paths", return_value=["fixture"]), \
                         patch.object(mios_toml, "_load_one", return_value=baseline) as read_layer, \
                         patch.object(mios_db_config, "is_db_authoritative", return_value=True), \
                         patch.object(mios_db_config, "load_db_config", return_value=database) as read_db:
                        merged = mios_toml.load_merged()
                        self.assertEqual(merged["ports"]["forge_http"], 9200)
                        self.assertEqual(merged["packages"]["dev_overlay"], self.vendor["packages"]["dev_overlay"])
                        self.assertTrue(merged["vendor_only"]["keep"])
                        if packages:
                            self.assertIn("db_only", merged["packages"])
                        self.assertIs(mios_toml.load_merged(), merged)
                        read_db.assert_called_once_with()
                        self.assertEqual(read_layer.call_count, 0 if native else 1)

    def test_native_baseline_when_database_disabled_or_unavailable(self):
        for authoritative, database in ((False, {}), (True, {}), (True, OSError("offline fixture"))):
            with self.subTest(authoritative=authoritative, database=database):
                mios_toml.clear_cache()
                with patch.object(mios_toml, "_native_resolver_json", return_value={"merged": copy.deepcopy(self.vendor)}), \
                     patch.object(mios_db_config, "is_db_authoritative", return_value=authoritative), \
                     patch.object(mios_db_config, "load_db_config", return_value=database, side_effect=database if isinstance(database, Exception) else None) as read_db:
                    merged = mios_toml.load_merged()
                    self.assertEqual(merged["ports"]["forge_http"], 8400)
                    self.assertTrue(merged["vendor_only"]["keep"])
                    self.assertEqual(read_db.call_count, int(authoritative))

    def test_explicit_layers_bypass_native_database_and_cache(self):
        mios_toml._LOAD_MERGED_CACHE = {"cached": True}
        with patch.object(mios_toml, "_native_resolver_json", side_effect=AssertionError("unexpected native read")), \
             patch.object(mios_db_config, "is_db_authoritative", side_effect=AssertionError("unexpected DB read")) as read_db, \
             patch.object(mios_toml, "_load_one", return_value=self.vendor) as read_layer:
            merged = mios_toml.load_merged(layers=["explicit"])
            self.assertEqual(merged["ports"]["forge_http"], 8400)
            self.assertNotIn("cached", merged)
            read_layer.assert_called_once_with("explicit")
            read_db.assert_not_called()
            self.assertEqual(mios_toml._LOAD_MERGED_CACHE, {"cached": True})


# ======================================================================
# from tests/test-pg-events.py
# ======================================================================
_AGENT_PIPE_DIR = os.path.join(_ROOT, "usr", "lib", "mios", "agent-pipe")
if _AGENT_PIPE_DIR not in sys.path:
    sys.path.insert(0, _AGENT_PIPE_DIR)
from mios_pg_events import EventBus, AgentEvent


class TestPgEvents(unittest.TestCase):
    """Tests for task_286: mios_pg_events -- PostgreSQL LISTEN/NOTIFY event bus."""

    def test_inject_and_dispatch(self):
        """Injected events are dispatched to subscribers within SLA."""
        bus = EventBus(dry_run=True)
        received = []

        async def handler(evt: AgentEvent):
            received.append(evt)

        bus.subscribe(handler)
        bus.inject({"table": "tasks", "op": "INSERT", "row_id": 42})
        events = asyncio.run(bus.run_once(timeout_s=0.1))
        self.assertEqual(len(events), 1)
        self.assertEqual(received[0].payload["table"], "tasks")
        self.assertEqual(received[0].payload["row_id"], 42)

    def test_multiple_subscribers(self):
        """Multiple handlers all receive each event."""
        bus = EventBus(dry_run=True)
        counts = [0, 0]

        async def h1(evt):
            counts[0] += 1

        async def h2(evt):
            counts[1] += 1

        bus.subscribe(h1)
        bus.subscribe(h2)
        bus.inject({"op": "NOTIFY"})
        asyncio.run(bus.run_once())
        self.assertEqual(counts, [1, 1], f"Expected [1,1] got {counts}")

    def test_no_events_returns_empty(self):
        """run_once() with no injected events returns empty list quickly."""
        bus = EventBus(dry_run=True)
        events = asyncio.run(bus.run_once(timeout_s=0.05))
        self.assertEqual(events, [])


# ======================================================================
# from tests/test-pg-vacuum.py
# ======================================================================
_DB_LIBEXEC_DIR = os.path.join(_ROOT, "usr", "libexec", "mios", "db")
if _DB_LIBEXEC_DIR not in sys.path:
    sys.path.insert(0, _DB_LIBEXEC_DIR)
from pg_vacuum_tuner import PGVacuumTuner


class TestPGVacuumTuner(unittest.TestCase):
    """Unit tests for MiOS PostgreSQL autovacuum tuner and pg_cron HNSW reindexer."""

    def setUp(self):
        self.tuner = PGVacuumTuner(dry_run=True)

    def test_render_pg_conf(self):
        conf = self.tuner.render_pg_conf()
        self.assertIn("autovacuum = on", conf)
        self.assertIn("autovacuum_vacuum_scale_factor = 0.05", conf)
        self.assertIn("wal_compression = 'zstd'", conf)
        self.assertIn("max_parallel_maintenance_workers = 4", conf)

    def test_render_pg_cron_reindex_sql(self):
        sql = self.tuner.render_pg_cron_reindex_sql()
        self.assertIn("REINDEX TABLE CONCURRENTLY", sql)
        self.assertIn("system_logs_rag", sql)
        self.assertIn("agent_memories", sql)
        self.assertIn("0 3 * * *", sql)


# ======================================================================
# from tests/test-pgvector-hnsw.py
# ======================================================================
_AI_LIB_DIR = os.path.join(_ROOT, "usr", "lib", "mios", "ai")
if _AI_LIB_DIR not in sys.path:
    sys.path.insert(0, _AI_LIB_DIR)
from pgvector_hnsw import MAX_KNN_SEARCH_MS, MIN_RECALL_ACCURACY_PCT, PgVectorHNSWManager


class TestPgVectorHNSW(unittest.TestCase):
    """Automated unit test suite for MiOS PgVector HNSW Manager."""

    def setUp(self):
        self.mgr = PgVectorHNSWManager(dry_run=True)

    def test_schema_sql_specifies_halfvec_and_partitioning(self):
        """Test generated SQL uses halfvec(1536) and partitioned tables."""
        sql = self.mgr.generate_partition_schema_sql()
        self.assertIn("halfvec(1536)", sql)
        self.assertIn("PARTITION BY LIST", sql)
        self.assertIn("USING hnsw", sql)

    def test_sub_5ms_knn_search_latency_and_high_recall(self):
        """Test kNN search executes in <5ms with >98% recall accuracy."""
        res = self.mgr.execute_knn_query("test_vec_01", k=10)
        self.assertLess(res.search_latency_ms, MAX_KNN_SEARCH_MS)
        self.assertGreaterEqual(res.recall_accuracy_pct, MIN_RECALL_ACCURACY_PCT)
        self.assertGreaterEqual(res.memory_reduction_pct, 70.0)


# ======================================================================
# from tests/test-pgvector-optimize.py
# ======================================================================
class TestPgVectorOptimize(unittest.TestCase):
    """Validates dead tuple statistics retrieval, concurrent index reindexing, and full optimization cycle.

    Which client the program starts is tested here; the statements, the settings and the failures of that
    client are tested in the Rust module, port::mios_pgvector_optimize."""

    _LOGIN = ("--db", "mios", "--host", "127.0.0.1", "--port", "5432", "--user", "postgres")

    def _run(self, *args, env=None):
        done = _run_tool("mios-pgvector-optimize.py", "--mock", "--json", *args, env=env)
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_dead_tuple_discovery(self):
        stats = self._run(*self._LOGIN)["dead_tuple_stats"]
        self.assertIsInstance(stats, list)
        self.assertGreater(len(stats), 0)
        table_names = [s["table_name"] for s in stats]
        self.assertIn("knowledge", table_names)
        self.assertIn("agent_memory", table_names)
        for entry in stats:
            self.assertIn("live_tuples", entry)
            self.assertIn("dead_tuples", entry)
            self.assertIn("dead_tuple_pct", entry)

    def test_vector_index_discovery(self):
        indexes = self._run(*self._LOGIN)["reindex_details"]
        self.assertIsInstance(indexes, list)
        self.assertGreater(len(indexes), 0)
        index_names = [i["index_name"] for i in indexes]
        self.assertIn("knowledge_emb_hnsw", index_names)
        self.assertIn("agent_memory_emb_hnsw", index_names)
        for idx in indexes:
            self.assertEqual(idx["index_type"], "hnsw")

    def test_vacuum_analyze_tables(self):
        results = self._run(*self._LOGIN, "--parallel", "4", "--tables", "knowledge", "agent_memory")["vacuum_details"]
        self.assertEqual(len(results), 2)
        for res in results:
            self.assertEqual(res["status"], "success")
            self.assertIn("VACUUM (ANALYZE, PARALLEL 4)", res["command"])
            self.assertIsNone(res["error"])

    def test_concurrent_reindex_invariant(self):
        """Invariant check: Reindex operations MUST be CONCURRENT to avoid blocking read queries."""
        results = self._run(*self._LOGIN)["reindex_details"]
        self.assertGreater(len(results), 0)
        for res in results:
            self.assertEqual(res["status"], "success")
            self.assertTrue(
                res["command"].startswith("REINDEX INDEX CONCURRENTLY "),
                f"Command '{res['command']}' violates non-blocking concurrency invariant!",
            )

    def test_full_optimization_report(self):
        report = self._run(*self._LOGIN)
        self.assertEqual(report["status"], "completed")
        self.assertEqual(report["database"], "mios")
        self.assertGreater(report["tables_vacuumed"], 0)
        self.assertGreater(report["indexes_reindexed"], 0)
        self.assertIn("dead_tuple_stats", report)
        self.assertIn("total_elapsed_ms", report)

    def test_dry_run_mode(self):
        report = self._run(*self._LOGIN, "--parallel", "2", "--dry-run")
        self.assertEqual(report["status"], "completed")
        self.assertTrue(report["dry_run"])
        for v in report["vacuum_details"]:
            self.assertEqual(v["status"], "dry_run")
        for r in report["reindex_details"]:
            self.assertEqual(r["status"], "dry_run")

    def _live_root(self, *, client):
        """A system root whose every executable logs its own path and input, and the settings that select it."""
        root = tempfile.mkdtemp(prefix="mios-optimize-root-")
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        log = os.path.join(root, "log")
        decoys = [os.path.join(root, "usr", "bin", name) for name in ("psql", "podman", "docker", "vacuumdb",
                                                                      "reindexdb", "mios-pg-query")]
        shared = os.path.join(root, "usr", "libexec", "mios", "mios-pg-query")
        for path in decoys + ([shared] if client else []):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(f"#!/bin/sh\nsql=$(cat)\nprintf '%s\\t%s\\n' \"$0 $*\" \"$(echo $sql)\" >> '{log}'\n"
                         "case \"$sql\" in *pg_index*) printf 'i1\\tknowledge\\thnsw\\n';; esac\n")
            os.chmod(path, 0o755)
        env = {"MIOS_ROOT": root, "PATH": os.path.join(root, "usr", "bin") + os.pathsep + os.environ["PATH"]}
        return shared, log, env

    def test_no_host_psql_client_is_needed(self):
        """MiOS ships no psql: a live run starts the shared client, and nothing else, for every statement."""
        shared, log, env = self._live_root(client=True)
        done = _run_tool("mios-pgvector-optimize.py", "--json", *self._LOGIN, "--parallel", "4",
                         "--tables", "knowledge", env=env)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout)["status"], "completed")
        with open(log, encoding="utf-8") as fh:
            started, sent = zip(*(line.rstrip("\n").split("\t") for line in fh))
        self.assertEqual(started, (shared + " ",) * 4)
        self.assertIn("pg_stat_user_tables", sent[0])
        self.assertEqual(sent[1], "VACUUM (ANALYZE, PARALLEL 4) knowledge;")
        self.assertIn("pg_index", sent[2])
        self.assertEqual(sent[3], "REINDEX INDEX CONCURRENTLY i1;")

    def test_a_missing_shared_client_is_fatal_and_never_replaced(self):
        shared, log, env = self._live_root(client=False)
        done = _run_tool("mios-pgvector-optimize.py", *self._LOGIN, env=env)
        self.assertEqual((done.returncode, done.stdout), (1, ""))
        self.assertIn(f"canonical mios-pg-query transport is missing: {shared}\n", done.stderr)
        self.assertFalse(os.path.exists(log), "another client was started instead")

    def test_the_shared_client_is_the_installed_one_by_default(self):
        installed = "/usr/libexec/mios/mios-pg-query"
        if os.path.exists(installed):
            self.skipTest(f"{installed} is installed here, and a live run would start it")
        done = _run_tool("mios-pgvector-optimize.py", *self._LOGIN)
        self.assertEqual((done.returncode, done.stdout), (1, ""))
        self.assertIn(f"canonical mios-pg-query transport is missing: {installed}\n", done.stderr)

    def test_defaults_match_pgvector_quadlet(self):
        """The Quadlet creates role/db [pgvector].user/.db and listens on [ports].pgvector: no postgres default."""
        report = self._run()
        with tempfile.TemporaryDirectory(prefix="mios-db-home-") as home, \
             patch.dict(os.environ, {"HOME": home, "MIOS_HOST_TOML": os.path.join(home, "no-host.toml")}):
            mios_toml.clear_cache()
            self.addCleanup(mios_toml.clear_cache)
            ssot = mios_toml.load_merged()
        self.assertEqual(report["database"], ssot["pgvector"]["db"])
        self.assertEqual(report["port"], int(ssot["ports"]["pgvector"]))
        # The report does not name the role; the Rust tests show that it is [pgvector].user.
        self.assertTrue(ssot["pgvector"]["user"])
        self.assertNotEqual(ssot["pgvector"]["user"], "postgres")

    def test_invalid_layered_ssot_never_falls_back_to_vendor_identity(self):
        with tempfile.TemporaryDirectory(prefix="mios-broken-ssot-") as tmpdir:
            broken = os.path.join(tmpdir, "mios.toml")
            with open(broken, "w", encoding="utf-8") as fh:
                fh.write('[pgvector]\nuser = "fixture-secret\n')
            done = _run_tool("mios-pgvector-optimize.py", "--mock", env={"MIOS_VENDOR_TOML": broken})
        self.assertEqual((done.returncode, done.stdout), (1, ""))
        self.assertIn("layered SSOT", done.stderr)
        self.assertNotIn("fixture-secret", done.stderr)

    def test_explicit_arguments_then_canonical_environment_override_ssot(self):
        env = {"MIOS_PGVECTOR_DB": "env-db", "MIOS_PGVECTOR_HOST": "127.0.0.8", "MIOS_PGVECTOR_USER": "env-user",
               "MIOS_PORTS_PGVECTOR": "32110", "MIOS_PG_PORT": "5432"}
        found = lambda report: (report["database"], report["host"], report["port"])
        self.assertEqual(found(self._run(env=env)), ("env-db", "127.0.0.8", 32110))
        explicit = self._run("--db", "explicit-db", "--host", "127.0.0.9", "--user", "explicit-user",
                             "--port", "32111", env=env)
        self.assertEqual(found(explicit), ("explicit-db", "127.0.0.9", 32111))


def main() -> int:
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
