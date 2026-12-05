#!/usr/bin/env python3
# AI-hint: The people of mios.toml in a real PostgreSQL login database: mios-people adds, updates and switches off rows through mios-pg-query with its own column rights, never deletes one, never reaches the owner, a service, a program's row or a password column; mios-first-password writes a first password hash once.
# AI-related: usr/lib/mios/mios_people.py, usr/libexec/mios/mios-people, usr/libexec/mios/mios-first-password, usr/libexec/mios/mios-pg-query, usr/share/mios/postgres/schema-init.sql, usr/share/mios/mios.toml [pgvector.signin.roles], tests/fixtures/with-postgres.sh
"""usage: tests/fixtures/with-postgres.sh '$PY tests/test-people-db.py'

A throwaway server in a temporary folder, no network, made-up people and a made-up hash only."""
import atexit
import copy
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

if os.geteuid() == 0:       # as in CI; PostgreSQL refuses to run as root
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
ROOT = pathlib.Path(__file__).resolve().parent.parent
TMP = pathlib.Path(tempfile.mkdtemp(prefix="people-db-"))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_people  # noqa: E402
import mios_toml  # noqa: E402

QUERY = str(ROOT / "usr/libexec/mios/mios-pg-query")
PORT = "5432"
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


def load(name, path):
    spec = importlib.util.spec_from_loader(name, importlib.machinery.SourceFileLoader(name, str(path)))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def psql(sql, user="postgres"):
    done = subprocess.run(["psql", "-h", str(TMP), "-p", PORT, "-U", user, "-d", "mios", "-XAtqc", sql],
                          capture_output=True, text=True)
    return done.stdout.strip() if done.returncode == 0 else "error: " + done.stderr.strip()


def env_for(user):
    return {**os.environ, "MIOS_PGVECTOR_HOST": str(TMP), "MIOS_PORTS_PGVECTOR": PORT, "MIOS_PG_PORT": PORT,
            "MIOS_PGVECTOR_USER": user, "MIOS_PGVECTOR_DB": "mios"}


def as_role(user):
    """read and write of mios_people, through mios-pg-query, as this database role."""
    def read():
        before = dict(os.environ)
        os.environ.update(env_for(user))
        try:
            return mios_people.read_rows(QUERY)
        finally:
            os.environ.clear()
            os.environ.update(before)

    def write(stmts):
        done = subprocess.run([QUERY, "--exec-json"], input=json.dumps({"statements": stmts}), env=env_for(user),
                              capture_output=True, text=True, timeout=30)
        return done.returncode == 0, done.stderr.strip()
    return read, write


def main():
    subprocess.run(["initdb", "-D", str(TMP / "data"), "-U", "postgres", "--auth=trust", "-E", "UTF8"],
                   check=True, capture_output=True)
    server = subprocess.Popen(["postgres", "-D", str(TMP / "data"), "-k", str(TMP), "-c", "listen_addresses=", "-p", PORT],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    atexit.register(server.terminate)
    for _ in range(100):
        if subprocess.run(["pg_isready", "-h", str(TMP), "-p", PORT], capture_output=True).returncode == 0:
            break
        time.sleep(0.2)
    subprocess.run(["createdb", "-h", str(TMP), "-p", PORT, "-U", "postgres", "mios"], check=True)

    # The account table exactly as the shipped schema makes it.
    schema = (ROOT / "usr/share/mios/postgres/schema-init.sql").read_text()
    table = re.search(r"CREATE TABLE IF NOT EXISTS account \(.*?\n\);", schema, re.S).group(0)
    alters = re.findall(r"^ALTER TABLE account ADD COLUMN IF NOT EXISTS .*?;", schema, re.M)
    check("the shipped account table is made", psql(table + "\n" + "\n".join(alters)) == "", psql("SELECT 1"))
    # mios_people's rights exactly as mios-db-signin grants them ([pgvector.signin.roles]).
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        vendor = tomllib.load(f)
    role = vendor["pgvector"]["signin"]["roles"]["mios_people"]
    grants = ["CREATE ROLE mios_people LOGIN"] + [
        f"GRANT {may} ON {tab} TO mios_people" for text in role["may"] for may, _, tabs in [text.partition(" ON ")]
        for tab in tabs.split(", ")]
    check("mios_people gets its column rights", psql(";\n".join(grants) + ";") == "", psql(";".join(grants)))
    psql("INSERT INTO account (name, kind, display, uid, is_admin, os_targets, password_hash) VALUES "
         "('user', 'user', 'MiOS Operator', 1000, true, 'both', '$6$fakesalt$fakehash'),"
         "('mios-ai', 'service', NULL, NULL, false, 'none', NULL),"
         "('mios-cli-1a2b3c', 'user', NULL, NULL, false, 'both', NULL),"
         "('anna', 'user', 'Anna', 2001, false, 'both', NULL)")      # a person mios.toml never declared

    people_cli = load("mios_people_cli", ROOT / "usr/libexec/mios/mios-people")
    read, write = as_role("mios_people")
    data = copy.deepcopy(vendor)
    mios_toml.deep_merge(data, {"users": {"gaboo": {"display": "Gaboo", "uid": 2000, "machines": ["*"], "os": ["linux", "windows"]}}})

    lines, status = people_cli.run(data, False, read=read, machine="mios-x570", write=write)
    check("a pass adds gaboo", status == 0 and lines[0].startswith("add gaboo"), (status, lines))
    row = psql("SELECT kind, uid, is_admin, os_targets, enabled, password_hash IS NULL, meta->>'source', meta->'services' "
               "FROM account WHERE name = 'gaboo'")
    check("as a person who is no administrator, with no password", row == 'user|2000|f|both|t|t|mios.toml|["portal", "open-webui"]', row)
    lines, status = people_cli.run(data, False, read=read, machine="mios-x570", write=write)
    check("a second pass changes nothing", (status, lines) == (0, ["Nothing to change"]), (status, lines))

    data2 = copy.deepcopy(data)
    data2["users"]["gaboo"]["display"] = "Gaboo B"
    lines, status = people_cli.run(data2, False, read=read, machine="mios-x570", write=write)
    check("a change is updated", status == 0 and psql("SELECT display, uid FROM account WHERE name = 'gaboo'") == "Gaboo B|2000",
          (status, lines))
    data3 = copy.deepcopy(data)
    data3["users"]["gaboo"]["uid"] = 2001
    lines, status = people_cli.run(data3, False, read=read, machine="mios-x570", write=write)
    check("the number is kept", status == 5 and psql("SELECT uid FROM account WHERE name = 'gaboo'") == "2000", (status, lines))

    lines, status = people_cli.run(vendor, False, read=read, machine="mios-x570", write=write)
    check("removed is switched off, the row stays",
          psql("SELECT enabled, uid FROM account WHERE name = 'gaboo'") == "f|2000" and status == 0, (status, lines))
    others = psql("SELECT string_agg(name || ':' || enabled || ':' || coalesce(uid::text, '-'), ',' ORDER BY name) FROM account "
                  "WHERE name <> 'gaboo'")
    check("the owner, the service, the program's row and a row mios.toml never made are as they were",
          others == "anna:true:2001,mios-ai:true:-,mios-cli-1a2b3c:true:-,user:true:1000", others)

    cfg = mios_people.settings(vendor)
    ok, _ = write(mios_people.statements([("disable", "user"), ("disable", "mios-ai"), ("disable", "mios-cli-1a2b3c"),
                                          ("update", "user", {"is_admin": False}, 1000)], cfg))
    check("the SQL itself refuses the owner, a service and a program's row",
          ok and psql("SELECT count(*) FROM account WHERE enabled AND name IN ('user', 'mios-ai', 'mios-cli-1a2b3c')") == "3"
          and psql("SELECT is_admin FROM account WHERE name = 'user'") == "t")
    ok, why = write([{"sql": "UPDATE account SET password_hash = $1::text WHERE name = $2::text", "params": ["$6$x$y", "gaboo"]}])
    check("mios_people cannot write a password", not ok and "permission denied" in why, why)
    ok, why = write([{"sql": "DELETE FROM account WHERE name = $1::text", "params": ["gaboo"]}])
    check("nor delete a row", not ok and "permission denied" in why, why)

    lines, status = people_cli.run(data, False, read=read, machine="mios-x570", write=write)
    check("declared again, gaboo is back with the same number",
          psql("SELECT enabled, uid FROM account WHERE name = 'gaboo'") == "t|2000", (status, lines))

    first = load("mios_first_password", ROOT / "usr/libexec/mios/mios-first-password")
    _read, owner_write = as_role("postgres")

    def query(sql, params):
        return subprocess.run([QUERY, "--exec-json"], input=json.dumps({"sql": sql, "params": params}),
                              env=env_for("postgres"), capture_output=True, text=True, timeout=30)
    check("the person's first password is saved once", first.save("gaboo", "$6$fakesalt$fakefirst", query=query)
          and not first.save("gaboo", "$6$fakesalt$fakesecond", query=query)
          and psql("SELECT password_hash = '$6$fakesalt$fakefirst' FROM account WHERE name = 'gaboo'") == "t")
    check("never for the owner", not first.save("user", "$6$fakesalt$fakeowner", query=query)
          and psql("SELECT password_hash = '$6$fakesalt$fakehash' FROM account WHERE name = 'user'") == "t")
    state = json.loads(query(first.SQL_STATE, ["gaboo"]).stdout)
    check("its state says only whether there is one", state == [{"enabled": True, "first": False}], state)
    lines, status = people_cli.run(data, False, read=read, machine="mios-x570", write=write)
    check("a pass after it leaves the password alone", (status, lines) == (0, ["Nothing to change"])
          and psql("SELECT password_hash = '$6$fakesalt$fakefirst' FROM account WHERE name = 'gaboo'") == "t", (status, lines))

    print(f"{len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
