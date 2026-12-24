#!/usr/bin/env python3
# AI-hint: Consolidated database test suite: backup/retention, db doctor/corruption, migrations/rollback, SSOT materialization, PG events, streaming replica, autovacuum tuner, pgvector halfvec HNSW, and pgvector vacuum/reindexing.
# AI-related: usr/libexec/mios/db/, usr/lib/mios/ai/pgvector_hnsw.py, tests/test-db.py
"""Consolidated MiOS database tests (backup, doctor, migrate, ssot materialize, events, replica, vacuum, hnsw, optimize)."""

from __future__ import annotations

import asyncio
import copy
import decimal
import importlib.util
import json
import os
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


def _jsonb(value):
    """`value` as PostgreSQL prints a jsonb: a number is never in exponent form."""
    if isinstance(value, dict):
        return "{" + ", ".join(f"{json.dumps(k)}: {_jsonb(v)}" for k, v in value.items()) + "}"
    if isinstance(value, list):
        return "[" + ", ".join(map(_jsonb, value)) + "]"
    if isinstance(value, float):
        return format(decimal.Decimal(repr(value)), "f")
    return json.dumps(value)


class _Database:
    """A PostgreSQL server on a loopback port that answers the materializer's four queries from `data`.

    It speaks the v3 wire protocol, refuses every statement of an aborted transaction, and keeps the text
    of each statement in `queries`. A table in `unreadable` is refused."""

    _TEXT, _BOOL, _JSONB = 25, 16, 3802
    _COLUMNS = {"config_kv": (_TEXT,) * 3, "package_set": (_TEXT, _JSONB, _BOOL, _TEXT),
                "domain_verb": (_TEXT,) * 3, "verb": (_TEXT,) * 2}

    def __init__(self, data, unreadable=()):
        self.data, self.unreadable, self.queries, self.fault = data, unreadable, [], None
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
        statements, bound = {}, (None, None)
        while kind := stream.read(1):
            body = stream.read(struct.unpack("!I", stream.read(4))[0] - 4)
            if kind == b"X":
                return
            if kind == b"S":
                self._skip = False
                self._ready(stream)
            elif kind == b"Q":
                sql = body[:-1].decode()
                self.queries.append(sql)
                if sql.startswith("ROLLBACK"):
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
                sql = sql.decode()
                self.queries.append(sql)
                table = sql.split("FROM ")[1].split()[0]
                if self._failed:
                    self._refuse(stream, "25P02", "current transaction is aborted")
                elif table in self.unreadable:
                    self._refuse(stream, "42501", f"permission denied for table {table}")
                else:
                    statements[name] = (table, "$1" in sql)
                    self._send(stream, b"1")
            elif kind == b"D":
                table, layered = statements[body[1:-1]]
                self._send(stream, b"t", struct.pack("!HI", 1, 20) if layered else struct.pack("!H", 0))
                columns = self._COLUMNS[table]
                self._send(stream, b"T", struct.pack("!H", len(columns)) + b"".join(
                    b"c\0" + struct.pack("!IHIhih", 0, 0, oid, -1, -1, 1) for oid in columns))
            elif kind == b"B":
                _portal, name = body.split(b"\0")[:2]
                table, layered = statements[name]
                # The one parameter is a layer number: a bigint in binary, or NULL.
                at = len(_portal) + len(name) + 2
                formats = struct.unpack_from("!H", body, at)[0]
                at += 2 + 2 * formats + 2
                layer = None
                if layered and struct.unpack_from("!i", body, at)[0] == 8:
                    layer = struct.unpack_from("!q", body, at + 4)[0]
                bound = (table, layer)
                self._send(stream, b"2")
            elif kind == b"E":
                rows = self._rows(*bound)
                for row in rows:
                    self._send(stream, b"D", struct.pack("!H", len(row)) + b"".join(
                        struct.pack("!i", -1) if cell is None else struct.pack("!i", len(cell)) + cell for cell in row))
                self._send(stream, b"C", f"SELECT {len(rows)}\0".encode())
            elif kind == b"C":
                self._send(stream, b"3")

    def _rows(self, table, layer):
        """The rows of `table` in the order the queries ask for, each cell in PostgreSQL's binary form."""
        text = lambda value: None if value is None else value.encode()
        rows = self.data.get(table, [])
        if table == "config_kv":
            rows = sorted((row for row in rows if layer in (None, row[3])), key=lambda row: (row[3], row[0], row[1]))
            return [(text(scope), text(key), text(_jsonb(value))) for scope, key, value, _layer in rows]
        if table == "package_set":
            rows = sorted((row for row in rows if layer in (None, row[4])), key=lambda row: (row[4], row[0]))
            return [(text(name), b"\x01" + text(_jsonb(pkgs)), bytes([enable]), text(image))
                    for name, _desc, pkgs, enable, _layer, image in rows]
        if table == "domain_verb":
            return sorted((text(domain), text(desc), text(verb)) for domain, desc, verbs in rows for verb in verbs)
        keys = ("sig", "desc", "tier", "permission", "cmd", "params", "section", "examples", "model_name", "hidden",
                "aliases", "conflict_group", "parallel_limit", "max_result_chars")
        return [(text(row[0]), text(_jsonb(dict(zip(keys, row[1:]))))) for row in sorted(rows, key=lambda row: row[0])]


def _nothing_listens():
    """The settings of a database that is down: a loopback port with no server."""
    with socket.create_server(("127.0.0.1", 0)) as closed:
        port = closed.getsockname()[1]
    return {"MIOS_PGVECTOR_HOST": "127.0.0.1", "MIOS_PORTS_PGVECTOR": str(port)}


class _Materializer(unittest.TestCase):
    def _run(self, database, *args, expect=0):
        with database:
            done = _run_tool("materialize-config-toml.py", *args, env=database.env())
        self.assertIsNone(database.fault)
        self.assertEqual(done.returncode, expect, done.stderr)
        return done

    def _text(self, data, *args):
        """What the tool prints for a reader: the database, completed with the vendor file."""
        done = self._run(_Database(data), *args)
        self.assertNotIn("falling back", done.stderr)
        return done.stdout

    def _config(self, data, *args):
        return tomllib.loads(self._text(data, *args))


class TestDBSSOTMaterialize(_Materializer):
    """Validates TOML key escaping, value formatting, list/dict serialization, and integrity."""

    def _lines(self, table):
        """The lines of `table`, written to the database as [fixture], in the tool's TOML."""
        text = self._text({"config_kv": [("fixture", key, value, 0) for key, value in table.items()]})
        return text.split("[fixture]\n")[1].split("\n\n")[0].splitlines()

    def test_key_escaping(self):
        self.assertEqual(self._lines({"simple_key": 1}), ["simple_key = 1"])
        self.assertEqual(self._lines({"hyphen-key-123": 1}), ["hyphen-key-123 = 1"])
        self.assertEqual(self._lines({"dotted.key": 1}), ['"dotted.key" = 1'])
        self.assertEqual(self._lines({"space key": 1}), ['"space key" = 1'])

    def test_value_formatting(self):
        self.assertEqual(self._lines({"a": True, "b": False, "c": 8600, "d": "test_val", "e": ["a", "b", 123],
                                      "f": [{"port": 8640, "host": "127.0.0.1"}]}),
                         ["a = true", "b = false", "c = 8600", 'd = "test_val"', 'e = ["a", "b", 123]',
                          'f = [{host = "127.0.0.1", port = 8640}]'])

    def _sample_db_data(self):
        return {
            "config_kv": [
                ("ports", "forge_http", 8080, 0),
                ("ports", "forge_http", 9090, 1),
                ("identity", "username", "mios", 0),
                ("identity", "username", "", 1),
                ("packages", "sections", ["base", "security", "dev_overlay"], 0),
                ("verbs", "_defaults", {"tier": "common", "permission": "read"}, 0),
            ],
            "package_set": [
                ("base", "System", ["audit", "firewalld"], True, 0, ""),
                ("security", "Sec", ["fapolicyd", "usbguard"], True, 0, ""),
                ("dev_overlay", "Dev", json.dumps(["base", "security", "utils"]), True, 0, ""),
            ],
            "domain_verb": [
                ("fs", "Filesystem verbs", ["find_file", "file_edit"]),
            ],
            "verb": [
                ("find_file", "find_file <query>", "Find files", "common", "read", "mios-find",
                 json.dumps({"query": {"type": "string", "desc": "Search pattern"}}),
                 "filesystem", json.dumps(["find_file foo"]), "qwen", False,
                 json.dumps(["ff", "locate"]), "fs_read", 2, 1000),
            ]
        }

    def test_materialize_roundtrip_complete(self):
        """Asserts that every vendor section is retained and packages contains all package sub-tables."""
        parsed = self._config(self._sample_db_data(), "--merged")

        self.assertEqual(len(parsed), _VENDOR_TABLES, f"Expected {_VENDOR_TABLES} top-level tables, got {len(parsed)}")
        self.assertIn("packages", parsed)
        self.assertGreaterEqual(len(parsed["packages"]), 53, "Packages must retain all 53 package entries")
        self.assertIn("base", parsed["packages"])
        self.assertEqual(parsed["packages"]["base"]["pkgs"], ["audit", "firewalld"])
        self.assertIn("dev_overlay", parsed["packages"])
        self.assertIn("sections", parsed["packages"]["dev_overlay"])
        self.assertEqual(parsed["packages"]["dev_overlay"]["sections"], ["base", "security", "utils"])

    def test_materialize_layering_override(self):
        """Seed Layer 0 with forge_http = 8080 and Layer 1 with forge_http = 9090; assert 9090."""
        cfg = self._config(self._sample_db_data())
        self.assertEqual(cfg["ports"]["forge_http"], 9090)

    def test_json_string_scalars_preserve_type_and_content(self):
        values = ["1.0", "42", "true", "null", '{"nested":true}', "[1,2]", "", 'quoted "text"']
        database = _Database({"config_kv": [("a2a", f"value_{index}", value, 0)
                                            for index, value in enumerate(values)]})
        parsed = tomllib.loads(self._run(database).stdout)
        self.assertIn("value::text", next(sql for sql in database.queries if "FROM config_kv" in sql))
        for index, value in enumerate(values):
            actual = parsed["a2a"][f"value_{index}"]
            self.assertIsInstance(actual, str)
            self.assertEqual(value, actual)

    def test_materialize_layer_specific(self):
        """Asserts layer-specific materialization with --layer 0 vs --layer 1."""
        cfg_0 = self._config(self._sample_db_data(), "--layer", "0")
        self.assertEqual(cfg_0["ports"]["forge_http"], 8080)
        cfg_1 = self._config(self._sample_db_data(), "--layer", "1")
        self.assertEqual(cfg_1["ports"]["forge_http"], 9090)

    def test_materialize_empty_string_no_clobber(self):
        """Seed Layer 0 with username = 'mios' and Layer 1 with username = ''; assert 'mios' retained."""
        cfg = self._config(self._sample_db_data())
        self.assertEqual(cfg["identity"]["username"], "mios")

    def test_verbs_no_crash_on_empty_or_string_defaults(self):
        """Verify verbs serialize cleanly without AttributeError when _defaults is string-valued."""
        bad_defaults_data = {
            "config_kv": [
                ("verbs", "_defaults", "{}", 0),
            ],
            "verb": [
                ("simple_verb", "simple()", "Simple test verb", "common", "read", "echo 1",
                 None, None, None, None, False, None, None, 0, 0),
            ]
        }
        cfg = self._config(bad_defaults_data)
        self.assertIn("verbs", cfg)
        self.assertIn("simple_verb", cfg["verbs"])

    def test_verb_fields_retention(self):
        """Verify all verb metadata fields are retained upon materialization."""
        cfg = self._config(self._sample_db_data())
        self.assertIn("verbs", cfg)
        self.assertIn("find_file", cfg["verbs"])
        v = cfg["verbs"]["find_file"]
        self.assertEqual(v["cmd"], "mios-find")
        self.assertEqual(v["sig"], "find_file <query>")
        self.assertEqual(v["desc"], "Find files")
        self.assertEqual(v["section"], "filesystem")
        self.assertEqual(v["examples"], ["find_file foo"])
        self.assertEqual(v["model_name"], "qwen")
        self.assertEqual(v["hidden_aliases"], ["ff", "locate"])
        self.assertEqual(v["conflict_group"], "fs_read")
        self.assertEqual(v["parallel_limit"], 2)
        self.assertEqual(v["max_result_chars"], 1000)
        self.assertIn("params", v)
        self.assertIn("query", v["params"])

    def test_materialize_offline_fallback(self):
        """Verify graceful fallback to the mios.toml files produces TOML with every vendor table."""
        done = _run_tool("materialize-config-toml.py", "--merged", env=_nothing_listens())
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("falling back to the mios.toml files", done.stderr)
        fallback_toml = done.stdout
        self.assertGreater(len(fallback_toml), 1000)
        parsed = tomllib.loads(fallback_toml)
        self.assertEqual(len(parsed), _VENDOR_TABLES)
        self.assertIn("packages", parsed)
        self.assertGreaterEqual(len(parsed["packages"]), 53)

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


class TestAuthorityInversion(_Materializer):
    """task_3236: the database is the authority and mios.toml is its atomically replaced,
    drift-gated artifact (materialize-config-toml.py --output / --check)."""

    _VERB = ("find_file", "find_file <query>", "Find files", "common", "read", "mios-find",
             {}, None, None, None, False, None, None, 0, 0)

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-authority-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.artifact = os.path.join(self.tmp, "mios.toml")

    def _db(self, **extra):
        data = {
            "config_kv": [
                ("ports", "forge_http", 8080, 0),
                ("security", "secret_keys", {"keys": ["MIOS_IDENTITY_DEFAULT_PASSWORD"]}, 0),
                ("identity", "username", "mios", 0),
                ("routing", "domains", {
                    "files": {"desc": "Files", "verbs": ["text_view", "find_file", "retired"]},
                    "ghost": {"desc": "No rows", "verbs": ["find_file"]},
                }, 0),
                ("verbs", "_defaults", {"tier": "common", "permission": "read"}, 0),
                ("verbs", "find_file", {
                    "sig": "find_file <query>", "desc": "Find files", "cmd": "mios-find",
                    "tier": "common", "sandbox_profile": "ro", "surface": ["cli"],
                }, 0),
                ("packages", "sections", ["base"], 0),
                ("packages", "base", {
                    "enable": True, "pkgs": ["audit"], "requires_sections": ["security"]}, 0),
            ],
            "package_set": [("base", "System", ["audit", "firewalld"], True, 0, "")],
            "domain_verb": [("files", "Files", ["find_file", "list_dir", "text_view"])],
            "verb": [self._VERB],
        }
        data.update(extra)
        return data

    def _artifact(self, option, data=None, unreadable=(), expect=0):
        """Run --output or --check on the artifact; returns what the tool logged."""
        return self._run(_Database(self._db() if data is None else data, unreadable), option, self.artifact,
                         expect=expect).stderr

    def _strict(self, data=None):
        """The document --output writes to a new file: only what the database holds."""
        if os.path.exists(self.artifact):
            os.unlink(self.artifact)
        self._artifact("--output", data)
        return self._load()

    def _read(self):
        with open(self.artifact, "rb") as fh:
            return fh.read()

    def _write(self, text, mode=0o640):
        with open(self.artifact, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.chmod(self.artifact, mode)

    def _load(self):
        with open(self.artifact, "rb") as fh:
            return tomllib.load(fh)

    def test_emitter_escapes_every_character_toml_forbids(self):
        doc = {"t": {"dotted.key": "tab\there", "ctl": "bell\x07 del\x7f nul\x00", "q": 'a "b" \\ c',
                     "nl": "one\ntwo\r\n", "uni": "caf\u00e9 \u2713", "f": 1e-07, "big": 1e+20,
                     "list": [{"a": 1, "b": [True, 2.5, "x"]}], "empty": {}}}
        self.assertEqual(self._strict({"config_kv": [("t", key, value, 0) for key, value in doc["t"].items()]}), doc)

    def test_null_is_omitted_and_unrepresentable_values_raise(self):
        self.assertEqual(self._strict({"config_kv": [("t", "a", None, 0), ("t", "b", 1, 0)]}), {"t": {"b": 1}})
        before = self._read()
        self.assertIn("ERROR", self._artifact("--output", {"config_kv": [("t", "a", [1, None], 0)]}, expect=1))
        self.assertEqual(self._read(), before)

    def test_strict_reads_the_database_only(self):
        cfg = self._strict()
        self.assertEqual(sorted(cfg), ["identity", "packages", "ports", "routing", "security", "verbs"])
        # Best-effort mode still restores every vendor table for a sparse database.
        loose = self._config(self._db())
        self.assertEqual(len(loose), _VENDOR_TABLES)

    def test_verb_fields_without_a_column_survive_and_the_table_wins_its_columns(self):
        cfg = self._strict()
        self.assertEqual(cfg["verbs"]["find_file"], {
            "sig": "find_file <query>", "desc": "Find files", "cmd": "mios-find",
            "tier": "common", "sandbox_profile": "ro", "surface": ["cli"]})
        edited = list(self._VERB)
        edited[3], edited[5] = "advanced", None
        cfg = self._strict(self._db(verb=[tuple(edited)]))
        self.assertEqual(cfg["verbs"]["find_file"], {
            "sig": "find_file <query>", "desc": "Find files",
            "tier": "advanced", "sandbox_profile": "ro", "surface": ["cli"]})
        # A verb deleted from the table is gone, whatever config_kv still says about it.
        cfg = self._strict(self._db(verb=[]))
        self.assertNotIn("find_file", cfg["verbs"])

    def test_domain_verb_decides_membership_and_keeps_written_order(self):
        cfg = self._strict()
        self.assertEqual(cfg["routing"]["domains"],
                         {"files": {"desc": "Files", "verbs": ["text_view", "find_file", "list_dir"]}})

    def test_package_set_overlays_the_written_table(self):
        cfg = self._strict()
        self.assertEqual(cfg["packages"]["base"], {
            "enable": True, "pkgs": ["audit", "firewalld"], "requires_sections": ["security"]})
        self.assertEqual(cfg["packages"]["sections"], ["base"])

    def test_output_replaces_atomically_and_keeps_mode_and_credentials(self):
        self._write('[identity]\ndefault_password = "s3cret"\nusername = "stale"\n')
        self._artifact("--output")
        doc = self._load()
        self.assertEqual(doc["identity"], {"default_password": "s3cret", "username": "mios"})
        self.assertEqual(doc["ports"]["forge_http"], 8080)
        self.assertEqual(os.stat(self.artifact).st_mode & 0o777, 0o640)
        self.assertEqual(os.listdir(self.tmp), ["mios.toml"])
        inode = os.stat(self.artifact).st_ino
        self._artifact("--output")
        self.assertEqual(os.stat(self.artifact).st_ino, inode, "an unchanged database must not rewrite the file")

    def test_output_creates_a_missing_artifact(self):
        self._artifact("--output")
        self.assertEqual(self._load()["ports"]["forge_http"], 8080)
        self.assertEqual(os.stat(self.artifact).st_mode & 0o777, 0o644)

    def test_check_gates_drift_and_names_keys_not_values(self):
        self._artifact("--output")
        self._artifact("--check")
        before = self._read()
        db = self._db()
        db["config_kv"][0] = ("ports", "forge_http", 9191, 0)
        report = self._artifact("--check", db, expect=1)
        self.assertIn("drift: ports.forge_http (file integer -> database integer)", report)
        self.assertNotIn("9191", report)
        self.assertNotIn("8080", report)
        self.assertEqual(self._read(), before, "--check must never write")
        os.unlink(self.artifact)
        self.assertIn("ERROR", self._artifact("--check", expect=1))

    def test_diff_is_type_strict(self):
        self._write("[a]\nb = 1\nc = true\nd = [1, 2]\n")
        data = {"config_kv": [("a", "b", 1.0, 0), ("a", "c", 1, 0), ("a", "d", [1, 2], 0)]}
        drift = [line.split("drift: ")[1] for line in self._artifact("--check", data, expect=1).splitlines()
                 if "drift: " in line]
        self.assertEqual(drift, ["a.b (file integer -> database float)", "a.c (file boolean -> database integer)"])
        self._write("[a]\nd = [1, 2]\n")
        self.assertNotIn("drift", self._artifact("--check", {"config_kv": [("a", "d", [1, 2], 0)]}))

    def test_unreadable_table_never_reaches_the_artifact(self):
        self._write('[ports]\nforge_http = 1\n')
        before = self._read()
        self.assertIn("ERROR", self._artifact("--output", unreadable=("verb",), expect=1))
        self.assertEqual(self._read(), before)
        self.assertEqual(os.listdir(self.tmp), ["mios.toml"])
        # Without --output the same failure is tolerated: stdout is for reading, not for the artifact.
        done = self._run(_Database(self._db(), unreadable=("verb",)))
        self.assertNotIn("falling back", done.stderr)
        self.assertEqual(tomllib.loads(done.stdout)["ports"]["forge_http"], 8080)

    def test_best_effort_queries_are_isolated_in_savepoints(self):
        """One unreadable table must not abort the transaction for the tables read after it
        (PostgreSQL refuses every later statement of an aborted transaction)."""
        savepoints = lambda database: sum(sql.startswith("SAVEPOINT") for sql in database.queries)
        database = _Database(self._db(), unreadable=("package_set",))
        cfg = tomllib.loads(self._run(database).stdout)
        self.assertEqual(savepoints(database), 3, "package_set, domain_verb and verb each get a savepoint")
        self.assertEqual(cfg["routing"]["domains"]["files"]["verbs"], ["text_view", "find_file", "list_dir"])
        self.assertEqual(list(cfg["verbs"]), ["_defaults", "find_file"])
        database = _Database(self._db())
        self._run(database, "--output", self.artifact)
        self.assertEqual(savepoints(database), 0, "strict mode fails as a whole; it needs no savepoint")

    def test_unreachable_database_is_degraded_not_a_file_fallback(self):
        self._write('[ports]\nforge_http = 1\n')
        before = self._read()

        for flag in ("--output", "--check"):
            done = _run_tool("materialize-config-toml.py", flag, self.artifact, env=_nothing_listens())
            self.assertEqual(done.returncode, 2, done.stderr)
            self.assertIn("ERROR: DEGRADED", done.stderr)
        self.assertEqual(self._read(), before)

    def test_empty_database_never_empties_the_artifact(self):
        self._write('[ports]\nforge_http = 1\n')
        self.assertIn("ERROR", self._artifact("--output", {}, expect=1))
        self.assertEqual(self._load(), {"ports": {"forge_http": 1}})

    def test_write_atomic_replaces_a_symlink_target_not_the_link(self):
        real = os.path.join(self.tmp, "real.toml")
        with open(real, "w", encoding="utf-8") as fh:
            fh.write("old = 1\n")
        os.symlink(real, self.artifact)
        self._artifact("--output", {"config_kv": [("t", "new", 2, 0)]})
        self.assertTrue(os.path.islink(self.artifact))
        with open(real, encoding="utf-8") as fh:
            self.assertEqual(fh.read(), "[t]\nnew = 2\n")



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
