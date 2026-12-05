#!/usr/bin/env python3
# AI-hint: Keeps the newest nightly dump of this machine's own database (mios-pgvector) in the shared login database, table machine_copy, as the last [pgvector].copies per machine, and writes one back to a file to restore a lost machine on another. Only reads the dump file; never touches the running mios-pgvector.
# AI-related: usr/share/mios/mios.toml [pgvector], [shared_login], usr/lib/systemd/system/mios-pgvector-copy.service, usr/lib/systemd/system/mios-pgvector-backup.service, usr/lib/mios/mios_db_login.py, tests/test-login-db-copy.py
# AI-functions: newest_dump, connect, store, restore, listing, main
"""The machine's own database stays on the machine; a copy of its nightly dump goes to the shared login database, which
every machine holds. It signs in as this machine, so it can add and remove only this machine's copies, and read all.

    mios-pgvector-copy.py store                              the newest dump of [pgvector].backup_dir (mios-pgvector-copy.service)
    mios-pgvector-copy.py list                               the copies of every machine
    mios-pgvector-copy.py restore <machine> [<time>] [<file>]
                                                             writes that machine's newest copy (or the one taken at <time>) to
                                                             a file, by default ./<machine>-mios-pgvector-<time>.sql.gz

Nothing happens while [shared_login].machines is empty. MIOS_LOGIN_FOLDER names another login folder (tests).
"""
import datetime
import os
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_db_login  # noqa: E402
import mios_toml  # noqa: E402

NAME = re.compile(r"^mios-pgvector-(\d{8}T\d{6}Z)\.sql\.gz$")       # as mios-pgvector-backup.service names them
STAMP = "%Y%m%dT%H%M%SZ"


def newest_dump(folder):
    """(path, time taken) of the newest finished dump, or None."""
    found = sorted((m.group(1), p) for p in pathlib.Path(folder).glob("mios-pgvector-*.sql.gz") if (m := NAME.match(p.name)))
    if not found:
        return None
    stamp, path = found[-1]
    return path, datetime.datetime.strptime(stamp, STAMP).replace(tzinfo=datetime.timezone.utc)


def connect(view, folder, writable):
    """A connection as this machine to the server in charge, or with writable=False to any that answers."""
    import psycopg2
    fallback, why = None, ""
    for link in mios_db_login.shared(view, folder).values():
        try:
            conn = psycopg2.connect(f"{link} sslkey={folder}/key connect_timeout=3")
        except psycopg2.Error as e:
            why = str(e).strip().splitlines()[0] if str(e).strip() else type(e).__name__
            continue
        with conn.cursor() as cur:
            cur.execute("SELECT pg_is_in_recovery()")
            if not cur.fetchone()[0]:
                if fallback:
                    fallback.close()
                return conn
        if writable or fallback:
            conn.close()
        else:
            fallback = conn
    if fallback:
        return fallback
    sys.exit("No machine of [shared_login].machines answers" + (" as the one in charge" if writable else "") + (f" ({why})." if why else "."))


def store(view, folder):
    login, pgvector = view["shared_login"], view["pgvector"]
    dump = newest_dump(pgvector["backup_dir"])
    if dump is None:
        print(f"There is no dump in {pgvector['backup_dir']} yet (mios-pgvector-backup.service makes them).")
        return
    path, taken = dump
    data = path.read_bytes()            # the only thing of mios-pgvector this program reads
    conn = connect(view, folder, writable=True)
    import psycopg2
    with conn, conn.cursor() as cur:
        cur.execute("INSERT INTO machine_copy (machine, taken, dump) VALUES (current_user, %s, %s) ON CONFLICT DO NOTHING",
                    (taken, psycopg2.Binary(data)))
        added = cur.rowcount
        cur.execute("DELETE FROM machine_copy WHERE machine = current_user AND taken NOT IN"
                    " (SELECT taken FROM machine_copy WHERE machine = current_user ORDER BY taken DESC LIMIT %s)",
                    (int(pgvector["copies"]),))
        removed = cur.rowcount
    conn.close()
    print(f"{path.name} ({len(data)} bytes) {'is stored' if added else 'was stored before'} as {login['machine']}'s copy; "
          f"{removed} older {'copy' if removed == 1 else 'copies'} removed, {pgvector['copies']} kept.")


def listing(view, folder):
    conn = connect(view, folder, writable=False)
    with conn, conn.cursor() as cur:
        cur.execute("SELECT machine, taken, octet_length(dump) FROM machine_copy ORDER BY machine, taken DESC")
        rows = cur.fetchall()
    conn.close()
    for machine, taken, size in rows:
        print(f"{machine}\t{taken.astimezone(datetime.timezone.utc).strftime(STAMP)}\t{size} bytes")
    if not rows:
        print("No machine has stored a copy yet.")


def restore(view, folder, machine, when=None, target=None):
    conn = connect(view, folder, writable=False)
    with conn, conn.cursor() as cur:
        if when:
            taken = datetime.datetime.strptime(when, STAMP).replace(tzinfo=datetime.timezone.utc) if re.fullmatch(r"\d{8}T\d{6}Z", when) else when
            cur.execute("SELECT taken, dump FROM machine_copy WHERE machine = %s AND taken = %s::timestamptz", (machine, taken))
        else:
            cur.execute("SELECT taken, dump FROM machine_copy WHERE machine = %s ORDER BY taken DESC LIMIT 1", (machine,))
        row = cur.fetchone()
    conn.close()
    if row is None:
        sys.exit(f"There is no copy of {machine}" + (f" taken at {when}." if when else "."))
    taken, dump = row
    stamp = taken.astimezone(datetime.timezone.utc).strftime(STAMP)
    target = pathlib.Path(target or f"{machine}-mios-pgvector-{stamp}.sql.gz")
    before = os.umask(0o077)            # it holds that machine's memory
    try:
        with open(target, "xb") as f:
            f.write(bytes(dump))
    finally:
        os.umask(before)
    print(f"{target}: {machine}'s dump of {stamp}. Load it into an empty mios-pgvector with:\n"
          f"  gunzip -c {target} | sudo podman exec -i mios-pgvector psql -U {view['pgvector']['user']} -d {view['pgvector']['db']}")


def main():
    view = mios_toml.derive_ports(mios_toml.base_view())
    folder = os.environ.get("MIOS_LOGIN_FOLDER") or mios_db_login.SHARED
    if not (view.get("shared_login") or {}).get("machines"):
        print("[shared_login].machines is empty: there is no shared database to keep copies in.")
        return
    match sys.argv[1:]:
        case ["store"]:
            store(view, folder)
        case ["list"]:
            listing(view, folder)
        case ["restore", machine, *rest] if len(rest) < 3:
            restore(view, folder, machine, *rest)
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
