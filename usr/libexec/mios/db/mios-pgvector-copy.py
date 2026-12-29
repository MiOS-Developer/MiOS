#!/usr/bin/env python3
# AI-hint: Transfer a finished nightly dump in bounded chunks through the shared login database.
# AI-related: usr/share/mios/mios.toml [pgvector], [shared_login], usr/lib/systemd/system/mios-pgvector-copy.service, usr/lib/systemd/system/mios-pgvector-backup.service, usr/lib/mios/mios_db_login.py, tests/test-login-db-copy.py
# AI-functions: connect, stream, store, restore, main
"""mios-pgvector-copy.py store | list | restore MACHINE [TIME [FILE]]"""
import datetime
import hashlib
import os
import pathlib
import re
import sys
import tempfile
from contextlib import closing

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_db_login  # noqa: E402
import mios_toml  # noqa: E402

STAMP = "%Y%m%dT%H%M%SZ"
BLOCK = 1048576  # format 2, machine_copy_chunk.payload
INFO = "SELECT taken, coalesce(total_bytes, octet_length(dump)), sha256 FROM machine_copy WHERE machine=%s "

def connect(view, folder, writable):
    import psycopg2
    links = mios_db_login.shared(view, folder).values()
    for mode in (["read-write"] if writable else ["read-write", "any"]):
        for link in links:
            try:
                return psycopg2.connect(link, sslkey=f"{folder}/key", connect_timeout=3, target_session_attrs=mode)
            except psycopg2.Error:
                continue
    sys.exit("No eligible shared login database is available.")

def stream(cur, machine, row, out=None):
    taken, size, expected = row
    key, digest = (machine, taken), hashlib.sha256()
    # Large compressed TOAST slices can require decompressing the entire prefix.
    if expected is not None:
        cur.execute("SELECT count(*) FROM machine_copy_chunk WHERE machine=%s AND taken=%s", key)
        if cur.fetchone()[0] != (size + BLOCK - 1) // BLOCK:
            raise ValueError("invalid chunk count")
    for offset in range(0, size, BLOCK):
        if expected is None:
            cur.execute("SELECT substring(dump FROM %s FOR %s) FROM machine_copy WHERE machine=%s AND taken=%s "
                        "AND (octet_length(dump)<=%s OR pg_column_compression(dump) IS NULL)", (offset + 1, BLOCK, *key, BLOCK))
        else:
            cur.execute("SELECT payload FROM machine_copy_chunk WHERE machine=%s AND taken=%s AND ordinal=%s",
                        (*key, offset // BLOCK))
        part = cur.fetchone()
        if not part or len(part[0]) != min(BLOCK, size - offset):
            raise ValueError("incomplete copy or large compressed legacy bytea requiring offline recovery")
        digest.update(part[0])
        if out is not None:
            out.write(part[0])
    if expected is not None and digest.digest() != bytes(expected):
        raise ValueError("machine copy digest mismatch")
    return digest.digest()

def store(view, folder):
    pg, machine = view["pgvector"], view["shared_login"]["machine"]
    path = max((p for p in pathlib.Path(pg["backup_dir"]).glob("mios-pgvector-*.sql.gz")
                if re.fullmatch(r"mios-pgvector-\d{8}T\d{6}Z\.sql\.gz", p.name)), default=None)
    if not path:
        print(f"There is no dump in {pg['backup_dir']} yet.")
        return
    taken = datetime.datetime.strptime(path.name.removeprefix("mios-pgvector-").removesuffix(".sql.gz"), STAMP).replace(tzinfo=datetime.timezone.utc)
    keep, size = int(pg["copies"]), path.stat().st_size
    if min(keep, size) < 1:
        raise ValueError("empty dump or invalid retention")
    with path.open("rb") as src, closing(connect(view, folder, True)) as conn, conn.cursor() as cur:
        digest = hashlib.file_digest(src, "sha256").digest()
        src.seek(0)
        with conn:
            # Session lock spans publication and the separate retention commit.
            cur.execute("SELECT current_user, pg_advisory_lock(hashtextextended(current_user::text, 0))")
            if cur.fetchone()[0] != machine:
                raise ValueError("wrong machine identity")
            cur.execute("INSERT INTO machine_copy(machine,taken,copy_version,total_bytes,sha256) "
                        "VALUES(current_user,%s,2,%s,%s) ON CONFLICT DO NOTHING", (taken, size, digest))
            added = cur.rowcount
            if added:
                for pos in range(0, size, BLOCK):
                    cur.execute("INSERT INTO machine_copy_chunk VALUES(current_user,%s,%s,%s)",
                                (taken, pos // BLOCK, src.read(BLOCK)))
                if src.read(1):
                    raise ValueError("dump grew during transfer")
            cur.execute(INFO + "AND taken=%s", (machine, taken))
            row = cur.fetchone()
            if not row or row[1] != size or stream(cur, machine, row) != digest:
                raise ValueError("conflicting machine copy")
        with conn:
            cur.execute("DELETE FROM machine_copy WHERE machine=current_user AND taken NOT IN "
                        "(SELECT taken FROM machine_copy WHERE machine=current_user ORDER BY taken DESC LIMIT %s)", (keep,))
        print(f"{path.name} ({size} bytes) {'is stored' if added else 'was stored before'} as {machine}'s copy; "
              f"{cur.rowcount} older copies removed, {keep} kept.")

def restore(view, folder, machine, when=None, target=None):
    if when and re.fullmatch(r"\d{8}T\d{6}Z", when):
        when = datetime.datetime.strptime(when, STAMP).replace(tzinfo=datetime.timezone.utc)
    with closing(connect(view, folder, False)) as conn, conn, conn.cursor() as cur:
        cur.execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        cur.execute(INFO + "AND (%s::timestamptz IS NULL OR taken=%s) ORDER BY taken DESC LIMIT 1", (machine, when, when))
        row = cur.fetchone()
        if not row:
            sys.exit(f"There is no copy of {machine}.")
        stamp = row[0].astimezone(datetime.timezone.utc).strftime(STAMP)
        target = pathlib.Path(target or f"{machine}-mios-pgvector-{stamp}.sql.gz")
        with tempfile.NamedTemporaryFile(dir=target.parent) as out:
            stream(cur, machine, row, out)
            out.flush()
            os.fsync(out.fileno())
            os.link(out.name, target)
    pg = view["pgvector"]
    print(f"{target}: {machine}'s dump of {stamp}. Load it into an empty mios-pgvector with:\n"
          f"  gunzip -c {target} | sudo podman exec -i mios-pgvector psql -U {pg['user']} -d {pg['db']}")

def main():
    view = mios_toml.derive_ports(mios_toml.base_view())
    folder = os.environ.get("MIOS_LOGIN_FOLDER") or mios_db_login.SHARED
    if not (view.get("shared_login") or {}).get("machines"):
        return print("[shared_login].machines is empty: there is no shared database to keep copies in.")
    match sys.argv[1:]:
        case ["store"]:
            store(view, folder)
        case ["list"]:
            with closing(connect(view, folder, False)) as conn, conn, conn.cursor("copies") as cur:
                cur.execute("SELECT machine,taken,coalesce(total_bytes,octet_length(dump)) FROM machine_copy ORDER BY machine,taken DESC")
                seen = 0
                for seen, (machine, taken, size) in enumerate(cur, 1):
                    print(f"{machine}\t{taken.astimezone(datetime.timezone.utc).strftime(STAMP)}\t{size} bytes")
                if not seen:
                    print("No machine has stored a copy yet.")
        case ["restore", machine, *rest] if len(rest) < 3:
            restore(view, folder, machine, *rest)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
