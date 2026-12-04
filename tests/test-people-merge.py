#!/usr/bin/env python3
# AI-hint: Rehearses moving the people of three machines into one login database, on real PostgreSQL databases made from the shipped schema: dump, compare, load, go back.
# AI-related: usr/libexec/mios/db/mios-people-merge.py, tests/with-postgres.sh, usr/share/mios/postgres/schema-init.sql
"""tests/with-postgres.sh '$PY tests/test-people-merge.py'"""
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
MERGE = ROOT / "usr/libexec/mios/db/mios-people-merge.py"
EXPORT = "SELECT jsonb_agg(to_jsonb(a)) FROM account a"
TMP = pathlib.Path(tempfile.mkdtemp(prefix="people-merge-"))
PORT = "6100"
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


def run(*cmd, ok=True, **kw):
    done = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)
    if ok and done.returncode:
        sys.exit(f"{cmd[0]}: {done.stderr[-2000:]}")
    return done


def psql(db, sql, ok=True):
    return run("psql", "-h", TMP, "-p", PORT, "-U", "postgres", "-d", db, "-XAtqv", "ON_ERROR_STOP=1", input=sql, ok=ok)


def merge(*take):
    files = [f"{m}={TMP}/{m}.json" for m in MACHINES]
    return run(sys.executable, MERGE, *files, *(x for t in take for x in ("--take", t)), ok=False)


# The owner has another password on each machine, as today. The names without a password belong to programs and data.
MACHINES = {
    "b550": "('user', 'user', 1000, true, true, '$6$b$x', NULL), ('mios', 'system', 860, false, true, NULL, NULL), ('research', 'user', NULL, false, true, NULL, NULL)",
    "x570": "('user', 'user', 1000, true, true, '$6$x$y', NULL), ('anna', 'user', 2001, false, true, '$6$a$a', '{\"services\": [\"open-webui\"]}'),"
            " ('old', 'user', 2002, false, false, '$6$o$o', NULL), ('it''s', 'service', NULL, false, true, NULL, NULL)",
    "x870e": "('user', 'user', 1000, true, true, '$6$z$z', NULL), ('anna', 'user', 2001, false, false, '$6$a$a', '{\"services\": [\"open-webui\"]}'),"
             " ('bert', 'user', 2001, false, true, NULL, '{\"tailscale\": \"bert@example.com\"}')",
}


def test():
    run("initdb", "-D", TMP / "data", "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C")
    run("pg_ctl", "-D", TMP / "data", "-o", f"-p {PORT} -k {TMP} -c listen_addresses=", "-l", TMP / "log", "-w", "start")
    for db in (*MACHINES, "login", "back"):
        run("createdb", "-h", TMP, "-p", PORT, "-U", "postgres", db)
        if db != "back":
            run("psql", "-h", TMP, "-p", PORT, "-U", "postgres", "-d", db, "-Xqf", ROOT / "usr/share/mios/postgres/schema-init.sql", ok=False)
    for db, rows in MACHINES.items():
        psql(db, f"INSERT INTO account (name, kind, uid, is_admin, enabled, password_hash, meta) VALUES {rows}")
        (TMP / f"{db}.json").write_text(psql(db, EXPORT).stdout)
        run("pg_dump", "-h", TMP, "-p", PORT, "-U", "postgres", "-Fc", "-f", TMP / f"{db}.dump", db)
    before = {db: psql(db, EXPORT).stdout for db in MACHINES}

    got = merge()
    check("nothing is written while the machines disagree", got.returncode == 1 and got.stdout == "", got)
    for who, why in (("user", "password_hash"), ("anna", "enabled"), ("old", "only on x570"), ("bert", "only on x870e")):
        check(f"it asks about {who} ({why})", any(line.startswith(f"DECIDE  {who}:") and why in line for line in got.stderr.splitlines()), got.stderr)
    check("no password hash is shown", "$6$" not in got.stderr, got.stderr)
    check("names of programs and data are no question", not any(n in got.stderr for n in ("research", "it's", "mios:")), got.stderr)
    got = merge("user=b550", "anna=x570", "old=x570", "bert=x870e")
    check("two people with one user number are a question", got.returncode == 1 and "same user number 2001" in got.stderr, got.stderr)

    got = merge("user=b550", "anna=x870e", "old=x570", "bert=nobody")
    check("with every answer given it prints the SQL", got.returncode == 0, got.stderr)
    psql("login", got.stdout)
    rows = json.loads(psql("login", EXPORT).stdout)
    check("the new database has exactly the chosen people", {r["name"]: (r["enabled"], r["password_hash"]) for r in rows} == {
        "user": (True, "$6$b$x"), "anna": (False, "$6$a$a"), "old": (False, "$6$o$o")}, rows)
    again = psql("login", got.stdout, ok=False)
    check("loading it again changes nothing", again.returncode != 0 and json.loads(psql("login", EXPORT).stdout) == rows, again)
    check("the three machines' own databases are unchanged", before == {db: psql(db, EXPORT).stdout for db in MACHINES})

    run("pg_restore", "-h", TMP, "-p", PORT, "-U", "postgres", "-d", "back", TMP / "x570.dump")
    check("going back: the dump brings a machine's people back", psql("back", EXPORT).stdout == before["x570"])


if __name__ == "__main__":
    if not shutil.which("initdb"):
        print("NOT RUN: there is no PostgreSQL server here. Use tests/with-postgres.sh")
        sys.exit(77)
    try:
        test()
    finally:
        subprocess.run(["pg_ctl", "-D", str(TMP / "data"), "-m", "immediate", "stop"], capture_output=True)
    print(f"{len(failed)} failed")
    sys.exit(bool(failed))
