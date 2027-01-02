#!/usr/bin/env python3
# AI-hint: Automated pg_dump and zstd snapshot generator with rolling retention for pgvector.
# AI-related: usr/lib/systemd/system/mios-backup-pgvector.service, tests/test-db.py, usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md
"""
Automated PostgreSQL+pgvector Backup & zstd Snapshot Engine.
Dumps database state via pg_dump, compresses with zstd, and enforces rolling retention.
"""

from __future__ import annotations

import argparse
import datetime
import os
import shutil
import subprocess
import sys
import tempfile
import time
from typing import List, Tuple

sys.path.insert(0, os.path.join(os.path.dirname(os.path.realpath(__file__)), "..", "..", "..", "lib", "mios"))
import mios_db_login  # noqa: E402

_LOGIN = mios_db_login.login()
DEFAULT_PG_HOST, DEFAULT_PG_PORT = _LOGIN["host"], _LOGIN["port"]
DEFAULT_PG_USER, DEFAULT_PG_DB = _LOGIN["user"], _LOGIN["dbname"]
DEFAULT_PG_CONTAINER = os.environ.get("MIOS_PGVECTOR_CONTAINER") or "mios-pgvector"

def generate_backup_filename(db_name: str = DEFAULT_PG_DB) -> str:
    timestamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d_%H%M%SZ")
    return f"{db_name}_backup_{timestamp}.sql.zst"

def execute_backup(
    db_name: str = DEFAULT_PG_DB,
    host: str = DEFAULT_PG_HOST,
    port: int = DEFAULT_PG_PORT,
    user: str = DEFAULT_PG_USER,
    output_dir: str = "/var/lib/mios/backups/pgvector",
    zstd_level: int = 3,
    mock: bool = False,
    container: str = DEFAULT_PG_CONTAINER,
    attempts: int = 6,
    retry_wait_s: int = 60,
) -> str:
    if not os.path.isdir(output_dir): raise RuntimeError("backup directory is not provisioned by tmpfiles")
    filename = generate_backup_filename(db_name)
    target_path = os.path.join(output_dir, filename)

    if mock:
        with open(target_path, "wb") as f:
            f.write(b"MOCK_ZSTD_POSTGRES_PGVECTOR_DUMP_DATA\x28\xb5\x2f\xfd")
        return target_path

    pg_dump = shutil.which("pg_dump")
    podman = shutil.which("podman")
    zstd = shutil.which("zstd")

    if not zstd or (not pg_dump and not podman):
        raise RuntimeError("zstd and either pg_dump or podman binary are required on system PATH")

    if pg_dump:
        dump_cmd = [pg_dump, "-h", host, "-p", str(port), "-U", user, "-d", db_name, "--clean", "--if-exists"]
    else:
        dump_cmd = [
            podman,
            "exec",
            container,
            "pg_dump",
            "-h",
            host,
            "-p",
            str(port),
            "-U",
            user,
            "--no-password",
            "-d",
            db_name,
            "--clean",
            "--if-exists",
        ]
    # Written under a hidden name and published only when both programs succeeded: a failed pg_dump still
    # gives zstd an empty input, and its few-byte output must never sit among the real snapshots.
    partial = os.path.join(output_dir, f".{filename}.partial")
    zstd_cmd = [zstd, f"-{zstd_level}", "--check", "-q", "-f", "-T0", "-o", partial]

    for attempt in range(1, max(1, attempts) + 1):
        try:
            _dump_once(dump_cmd, zstd_cmd, partial, target_path)
            return target_path
        except RuntimeError as e:
            if attempt >= attempts or not any(m in str(e) for m in _SLOTS_FULL):
                raise
            sys.stderr.write(f"[mios-backup-pgvector] no free database connection (attempt {attempt}/{attempts}); "
                             f"held by: {connection_holders() or 'unknown'}; retrying in {retry_wait_s}s\n")
            time.sleep(retry_wait_s)
    return target_path


# pg_dump's words when every ordinary connection slot is taken.
_SLOTS_FULL = ("remaining connection slots are reserved", "too many clients already")


def connection_holders(ps_output: str | None = None) -> str:
    """Who holds the database's connections, from PostgreSQL's process titles: no connection is needed to read them.

    A backend's title is "postgres: <user> <db> <client> <state>"; counted by user, db and client host."""
    if ps_output is None:
        try:
            ps_output = subprocess.run(["ps", "-eo", "args="], capture_output=True, text=True, timeout=10).stdout
        except (OSError, subprocess.SubprocessError):
            return ""
    counts: dict = {}
    for line in ps_output.splitlines():
        words = line.split()
        if len(words) < 4 or words[0] != "postgres:" or words[1].endswith("process") or words[1] in (
                "checkpointer", "background", "walwriter", "autovacuum", "logical", "archiver", "startup", "walreceiver",
                "walsender", "walsummarizer", "io", "parallel", "stats"):
            continue
        client = words[3].split("(")[0] or "local"
        key = f"{words[1]}@{words[2]} from {client}"
        counts[key] = counts.get(key, 0) + 1
    return ", ".join(f"{k} x{n}" for k, n in sorted(counts.items(), key=lambda kv: -kv[1])[:8])


def _dump_once(dump_cmd, zstd_cmd, partial, target_path):
    try:
        with tempfile.TemporaryFile() as err1f:  # pg_dump's errors go to a file: an unread pipe can stall it
            p1 = subprocess.Popen(dump_cmd, stdout=subprocess.PIPE, stderr=err1f)
            p2 = subprocess.Popen(zstd_cmd, stdin=p1.stdout, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            if p1.stdout:
                p1.stdout.close()
            _, err2 = p2.communicate()
            p1.wait()
            err1f.seek(0)
            err1 = err1f.read()
        if p1.returncode != 0:
            raise RuntimeError(f"pg_dump failed: {err1.decode('utf-8', errors='ignore').strip()}")
        if p2.returncode != 0:
            raise RuntimeError(f"zstd compression failed: {err2.decode('utf-8', errors='ignore').strip()}")
        os.replace(partial, target_path)
    finally:
        if os.path.exists(partial):
            os.remove(partial)

def enforce_retention(
    output_dir: str = "/var/lib/mios/backups/pgvector",
    retention_days: int = 7,
) -> List[str]:
    """Removes snapshot archives older than retention_days; returns list of deleted files."""
    if not os.path.exists(output_dir):
        return []

    cutoff_time = time.time() - (retention_days * 86400)
    deleted = []

    for entry in os.listdir(output_dir):
        if entry.endswith(".sql.zst") or entry.endswith(".sql.zst.partial"):
            file_path = os.path.join(output_dir, entry)
            if os.path.isfile(file_path):
                stat = os.stat(file_path)
                if stat.st_mtime < cutoff_time:
                    os.remove(file_path)
                    deleted.append(file_path)

    return deleted

def main() -> int:
    parser = argparse.ArgumentParser(description="MiOS pgvector zstd backup engine")
    parser.add_argument("--db", default=DEFAULT_PG_DB, help="Database name")
    parser.add_argument("--host", default=DEFAULT_PG_HOST, help="PostgreSQL host")
    parser.add_argument("--port", type=int, default=DEFAULT_PG_PORT, help="PostgreSQL port")
    parser.add_argument("--user", default=DEFAULT_PG_USER, help="PostgreSQL user")
    parser.add_argument("--container", default=DEFAULT_PG_CONTAINER, help="Podman container fallback when host pg_dump is absent")
    parser.add_argument("--output-dir", default="/var/lib/mios/backups/pgvector", help="Backup storage directory")
    parser.add_argument("--retention-days", type=int, default=7, help="Retention period in days")
    parser.add_argument("--mock", action="store_true", help="Generate mock snapshot for testing")
    parser.add_argument("--attempts", type=int, default=6, help="Tries while every connection slot is taken")
    parser.add_argument("--retry-wait", type=int, default=60, help="Seconds between those tries")

    args = parser.parse_args()

    try:
        backup_path = execute_backup(
            db_name=args.db,
            host=args.host,
            port=args.port,
            user=args.user,
            output_dir=args.output_dir,
            mock=args.mock,
            container=args.container,
            attempts=args.attempts,
            retry_wait_s=args.retry_wait,
        )
        print(f"[mios-backup-pgvector] Snapshot written: {backup_path}")
        deleted = enforce_retention(output_dir=args.output_dir, retention_days=args.retention_days)
        if deleted:
            print(f"[mios-backup-pgvector] Purged {len(deleted)} expired snapshots")
        return 0
    except Exception as e:
        sys.stderr.write(f"[mios-backup-pgvector] Error: {e}\n")
        return 1

if __name__ == "__main__":
    sys.exit(main())
