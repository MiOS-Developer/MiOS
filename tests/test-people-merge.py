#!/usr/bin/env python3
# AI-hint: Rehearses moving the people of three machines into one login database, on real PostgreSQL databases made from the shipped schema: dump, compare, load, go back.
# AI-related: usr/libexec/mios/db/mios-people-merge.py, tests/fixtures/with-postgres.sh, usr/share/mios/postgres/schema-init.sql
"""tests/fixtures/with-postgres.sh '$PY tests/test-people-merge.py'"""
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

if os.geteuid() == 0:       # as in CI; PostgreSQL refuses to run as root
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
ROOT = pathlib.Path(__file__).resolve().parent.parent
MERGE = ROOT / "usr/libexec/mios/db/mios-people-merge.py"
EXPORT = "SELECT jsonb_agg(to_jsonb(a)) FROM account a"
TMP = pathlib.Path(tempfile.mkdtemp(prefix="people-merge-"))
PORT = "6100"
failed = []
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")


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
COLUMNS = ("name", "kind", "uid", "is_admin", "enabled", "password_hash", "groups", "meta")
MACHINES = {
    "b550": [("user", "user", 1000, True, True, "$6$b$x", None, None), ("mios", "system", 860, False, True, None, None, None),
             ("research", "user", None, False, True, None, None, None), ("carl", "user", 2005, False, True, "$6$c$c", None, None)],
    "x570": [("user", "user", 1000, True, True, "$6$x$y", None, None), ("anna", "user", 2001, False, True, "$6$a$a", None, {"services": ["open-webui"]}),
             ("old", "user", 2002, False, False, "$6$o$o", None, None), ("it's", "service", None, False, True, None, None, None),
             ("carl", "user", 2005, False, True, "$6$c$c", "wheel", None)],
    "x870e": [("user", "user", 1000, True, True, "$6$z$z", None, None), ("anna", "user", 2001, False, False, "$6$a$a", None, {"services": ["open-webui"]}),
              ("bert", "user", 2001, False, True, None, None, {"tailscale": "bert@example.com"})],
}
ANSWERS = ("user=b550", "anna=x870e", "carl=b550", "old=x570", "bert=nobody")


def compare():
    """The comparison reads files only, so this part needs no PostgreSQL."""
    for db, people in MACHINES.items():
        (TMP / f"{db}.json").write_text(json.dumps([dict(zip(COLUMNS, row)) for row in people]))
    got = merge()
    check("nothing is written while the machines disagree", got.returncode == 1 and got.stdout == "", got)
    for who, why in (("user", "password_hash"), ("anna", "enabled"), ("carl", "groups"), ("old", "only on x570"), ("bert", "only on x870e")):
        check(f"it asks about {who} ({why})", any(line.startswith(f"DECIDE  {who}:") and why in line for line in got.stderr.splitlines()), got.stderr)
    check("no password hash is shown", "$6$" not in got.stderr, got.stderr)
    check("names of programs and data are no question", not any(n in got.stderr for n in ("research", "it's", "mios:")), got.stderr)
    got = merge("user=b550", "anna=x570", "carl=b550", "old=x570", "bert=x870e")
    check("two people with one user number are a question", got.returncode == 1 and "same user number 2001" in got.stderr, got.stderr)
    got = merge("user=nobody", "anna=x570", "carl=b550", "old=x570", "bert=nobody")
    check("the owner's administrator login cannot be left out", got.returncode == 1 and got.stdout == "" and "administrator" in got.stderr, got)
    got = merge("user=b550", "anna=b550", "carl=b550", "old=x570", "bert=nobody")
    check("a machine that does not know the person is no answer", got.returncode == 1 and "anna: not on b550" in got.stderr, got.stderr)
    got = merge(*ANSWERS)
    check("with every answer given it prints the SQL", got.returncode == 0 and got.stdout.startswith("BEGIN;"), got)


def rehearse():
    """The whole move on throwaway databases: dump, load, sign out, go back."""
    run("initdb", "-D", TMP / "data", "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C")
    run("pg_ctl", "-D", TMP / "data", "-o", f"-p {PORT} -k {TMP} -c listen_addresses=", "-l", TMP / "log", "-w", "start")
    run(sys.executable, ROOT / "usr/libexec/mios/db/mios-login-db.py", "files", TMP)
    for db in (*MACHINES, "login", "back"):
        run("createdb", "-h", TMP, "-p", PORT, "-U", "postgres", db)
        if db != "back":
            tables = TMP / "tables.sql" if db == "login" else ROOT / "usr/share/mios/postgres/schema-init.sql"
            run("psql", "-h", TMP, "-p", PORT, "-U", "postgres", "-d", db, "-Xqf", tables, ok=False)
    for db, people in MACHINES.items():
        one = json.dumps([dict(zip(COLUMNS, row)) for row in people]).replace("'", "''")
        psql(db, f"INSERT INTO account ({', '.join(COLUMNS)}) SELECT {', '.join(COLUMNS)} FROM jsonb_populate_recordset(NULL::account, '{one}')")
        psql(db, "INSERT INTO portal_session VALUES ('t', 't', '', 'user', 'x', 9e9)")
        run("pg_dump", "-h", TMP, "-p", PORT, "-U", "postgres", "-Fc", "-f", TMP / f"{db}.dump", db)
        (TMP / f"{db}.json").write_text(psql(db, EXPORT).stdout)
    before = {db: psql(db, EXPORT).stdout for db in MACHINES}
    got = merge(*ANSWERS)
    check("the exports of real databases can be compared too", got.returncode == 0, got.stderr)
    psql("login", got.stdout)
    loaded = json.loads(psql("login", EXPORT).stdout)
    check("the new database has exactly the chosen people", {r["name"]: (r["enabled"], r["password_hash"]) for r in loaded} == {
        "user": (True, "$6$b$x"), "anna": (False, "$6$a$a"), "carl": (True, "$6$c$c"), "old": (False, "$6$o$o")}, loaded)
    again = psql("login", got.stdout, ok=False)
    check("loading it again changes nothing", again.returncode != 0 and json.loads(psql("login", EXPORT).stdout) == loaded, again)
    check("everybody is signed out in the new database", psql("login", "SELECT count(*) FROM portal_session").stdout.strip() == "0")
    check("the three machines' own databases are unchanged", before == {db: psql(db, EXPORT).stdout for db in MACHINES})
    run("pg_restore", "-h", TMP, "-p", PORT, "-U", "postgres", "-d", "back", TMP / "x570.dump")
    check("going back: the dump brings a machine's people back", psql("back", EXPORT).stdout == before["x570"])


if __name__ == "__main__":
    compare()
    if shutil.which("initdb"):
        try:
            rehearse()
        finally:
            subprocess.run(["pg_ctl", "-D", str(TMP / "data"), "-m", "immediate", "stop"], capture_output=True)
    else:
        print("NOT RUN: the rehearsal on real databases. Use tests/fixtures/with-postgres.sh")
    print(f"{len(failed)} failed")
    sys.exit(bool(failed) or (0 if shutil.which("initdb") else 77))
