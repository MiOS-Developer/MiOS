#!/usr/bin/env python3
# AI-hint: The people of mios.toml in a real PostgreSQL login database: mios-people adds, updates and switches off rows through mios-pg-query with its own column rights, never deletes one, never reaches the owner, a service, a program's row or a password column; mios-first-password writes a first password hash once.
# AI-related: usr/libexec/mios/mios-people, usr/libexec/mios/mios-first-password, usr/libexec/mios/mios-pg-query, usr/share/mios/postgres/schema-init.sql, usr/share/mios/mios.toml [pgvector.signin.roles], tests/fixtures/with-postgres.sh
"""usage: tests/fixtures/with-postgres.sh '$PY tests/test-people-db.py'

A throwaway server in a temporary folder, no network, made-up people and a made-up hash only."""
import atexit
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
# What mios-first-password sends, each on one line: its Rust test finds them here.
FIRST_PASSWORD_STATE = "SELECT coalesce(jsonb_agg(jsonb_build_object('enabled', enabled, 'first', password_hash IS NULL)), '[]') FROM account WHERE name = $1::text AND kind = 'user' AND coalesce(uid, 0) <> 1000"
FIRST_PASSWORD_SAVE = "UPDATE account SET password_hash = $1::text WHERE name = $2::text AND kind = 'user' AND enabled AND password_hash IS NULL AND coalesce(uid, 0) <> 1000 RETURNING name"

QUERY = str(ROOT / "usr/libexec/mios/mios-pg-query")
PEOPLE = [str(ROOT / "tools/lib/miosd.sh"), "mios-people"]
SENT = TMP / "sent"         # every envelope mios-people gave to mios-pg-query, one a line
PORT = "5432"
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


def psql(sql, user="postgres"):
    done = subprocess.run(["psql", "-h", str(TMP), "-p", PORT, "-U", user, "-d", "mios", "-XAtqc", sql],
                          capture_output=True, text=True)
    return done.stdout.strip() if done.returncode == 0 else "error: " + done.stderr.strip()


def env_for(user):
    return {**os.environ, "MIOS_PGVECTOR_HOST": str(TMP), "MIOS_PORTS_PGVECTOR": PORT, "MIOS_PG_PORT": PORT,
            "MIOS_PGVECTOR_USER": user, "MIOS_PGVECTOR_DB": "mios"}


def program(path, body):
    path.parent.mkdir(exist_ok=True)
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)


def people(users):
    """(lines, exit status) of a pass of mios-people, as its own database role, with these [users]."""
    host = TMP / "host.toml"
    host.write_text("".join(f"[users.{name}]\n" + "".join(f"{key} = {json.dumps(value)}\n" for key, value in entry.items())
                            for name, entry in users.items()))
    none = str(TMP / "none")
    env = {**env_for("mios_people"), "PATH": f"{TMP / 'bin'}:{os.environ['PATH']}", "MIOS_PG_QUERY_BIN": str(TMP / "bin/query"),
           "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"), "MIOS_VENDOR_TOML_D": none, "MIOS_HOST_TOML": str(host),
           "MIOS_HOST_TOML_D": none, "MIOS_USER_TOML": none, "MIOS_USER_TOML_D": none}
    done = subprocess.run(PEOPLE, env=env, capture_output=True, text=True, timeout=60)
    if done.returncode == 127:
        print(done.stderr.strip())
        sys.exit(77)
    return (done.stdout + done.stderr).splitlines(), done.returncode


def execute(envelope, user="mios_people"):
    """What mios-pg-query answers this role."""
    return subprocess.run([QUERY, "--exec-json"], input=json.dumps(envelope), env=env_for(user), capture_output=True,
                          text=True, timeout=30)


def last_sent():
    return json.loads(SENT.read_text().splitlines()[-1])["statements"][0]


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

    program(TMP / "bin/tailscale", """echo '{"Self": {"DNSName": "mios-x570.example.ts.net."}}'""")
    program(TMP / "bin/query", f"[ \"$1\" = --exec-json ] || exec {QUERY} \"$@\"\n"
            f"envelope=$(cat); printf '%s\\n' \"$envelope\" >> {SENT}; printf '%s' \"$envelope\" | {QUERY} --exec-json")
    gaboo = {"display": "Gaboo", "uid": 2000, "machines": ["*"], "os": ["linux", "windows"]}

    lines, status = people({"gaboo": gaboo})
    check("a pass adds gaboo", status == 0 and lines[0].startswith("add gaboo"), (status, lines))
    row = psql("SELECT kind, uid, is_admin, os_targets, enabled, password_hash IS NULL, meta->>'source', meta->'services' "
               "FROM account WHERE name = 'gaboo'")
    check("as a person who is no administrator, with no password", row == 'user|2000|f|both|t|t|mios.toml|["portal", "open-webui"]', row)
    lines, status = people({"gaboo": gaboo})
    check("a second pass changes nothing", (status, lines) == (0, ["Nothing to change"]), (status, lines))

    lines, status = people({"gaboo": {**gaboo, "admin": True}})
    lines, status = people({"gaboo": {**gaboo, "display": "Gaboo B"}})
    update = last_sent()
    check("a change is updated", status == 0 and psql("SELECT display, uid, is_admin FROM account WHERE name = 'gaboo'") == "Gaboo B|2000|f",
          (status, lines))
    lines, status = people({"gaboo": {**gaboo, "uid": 2001}})
    check("the number is kept", status == 5 and psql("SELECT uid FROM account WHERE name = 'gaboo'") == "2000", (status, lines))

    lines, status = people({})
    disable = last_sent()
    check("removed is switched off, the row stays",
          psql("SELECT enabled, uid FROM account WHERE name = 'gaboo'") == "f|2000" and status == 0, (status, lines))
    others = psql("SELECT string_agg(name || ':' || enabled || ':' || coalesce(uid::text, '-'), ',' ORDER BY name) FROM account "
                  "WHERE name <> 'gaboo'")
    check("the owner, the service, the program's row and a row mios.toml never made are as they were",
          others == "anna:true:2001,mios-ai:true:-,mios-cli-1a2b3c:true:-,user:true:1000", others)

    check("the statements are the ones for gaboo", update["params"][0] == disable["params"][0] == "gaboo"
          and "is_admin" in update["sql"] and "enabled = false" in disable["sql"], (update, disable))

    def aimed_at(statement, name, uid="2000"):
        """The program's own statement with another person's name and number."""
        return {"sql": statement["sql"], "params": [{"gaboo": name, "2000": uid}.get(p, p) for p in statement["params"]]}
    done = execute({"statements": [*(aimed_at(disable, name) for name in ("user", "mios-ai", "mios-cli-1a2b3c")),
                                   aimed_at(update, "user", "1000")]})
    check("the SQL itself refuses the owner, a service and a program's row",
          done.returncode == 0 and psql("SELECT count(*) FROM account WHERE enabled AND name IN ('user', 'mios-ai', 'mios-cli-1a2b3c')") == "3"
          and psql("SELECT is_admin, display FROM account WHERE name = 'user'") == "t|MiOS Operator", done.stderr)
    done = execute({"sql": "UPDATE account SET password_hash = $1::text WHERE name = $2::text", "params": ["$6$x$y", "gaboo"]})
    check("mios_people cannot write a password", done.returncode and "permission denied" in done.stderr, done.stderr)
    done = execute({"sql": "DELETE FROM account WHERE name = $1::text", "params": ["gaboo"]})
    check("nor delete a row", done.returncode and "permission denied" in done.stderr, done.stderr)

    lines, status = people({"gaboo": gaboo})
    check("declared again, gaboo is back with the same number",
          psql("SELECT enabled, uid FROM account WHERE name = 'gaboo'") == "t|2000", (status, lines))

    def save(name, hashed):
        done = execute({"sql": FIRST_PASSWORD_SAVE, "params": [hashed, name]}, "postgres")
        return done.returncode == 0 and done.stdout.strip() == name
    check("the person's first password is saved once", save("gaboo", "$6$fakesalt$fakefirst")
          and not save("gaboo", "$6$fakesalt$fakesecond")
          and psql("SELECT password_hash = '$6$fakesalt$fakefirst' FROM account WHERE name = 'gaboo'") == "t")
    check("never for the owner", not save("user", "$6$fakesalt$fakeowner")
          and psql("SELECT password_hash = '$6$fakesalt$fakehash' FROM account WHERE name = 'user'") == "t")
    state = json.loads(execute({"sql": FIRST_PASSWORD_STATE, "params": ["gaboo"]}, "postgres").stdout)
    check("its state says only whether there is one", state == [{"enabled": True, "first": False}], state)
    lines, status = people({"gaboo": gaboo})
    check("a pass after it leaves the password alone", (status, lines) == (0, ["Nothing to change"])
          and psql("SELECT password_hash = '$6$fakesalt$fakefirst' FROM account WHERE name = 'gaboo'") == "t", (status, lines))

    print(f"{len(failed)} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
