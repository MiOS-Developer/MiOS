#!/usr/bin/env python3
# AI-hint: Makes the files with which PostgreSQL (mios-pgvector) decides who may connect and what they may do, from [pgvector.signin] in mios.toml. Every kind of installation uses it, so they all end up the same.
# AI-related: usr/share/mios/mios.toml [pgvector.signin], usr/lib/mios/mios_db_login.py, usr/share/containers/systemd/mios-pgvector.container, tests/test-database-signin.py, tests/fixtures/database-signin.sh
# AI-functions: files, rights, main
"""usage: mios-db-signin.py <folder>       mios-pgvector.service runs it at every start and reload

    pg_hba.conf, pg_ident.conf   who may connect, and as whom
    passwd                       the names of the Linux accounts, for the server's container
    roles.sql                    what each login may do
    logins                       which programs use their own login (mios_db_login.py)
    first.env                    a random password for a new database, which nothing uses afterwards
"""
import os
import pathlib
import pwd
import secrets
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_toml  # noqa: E402


def rights(roles):
    """The SQL that gives every role exactly the rights in mios.toml. A table that does not exist yet is left out."""
    def table(name, columns, rows):
        return f"CREATE TEMP TABLE {name} ({columns}) ON COMMIT DROP;\nINSERT INTO {name} VALUES\n  " + ",\n  ".join(
            "('" + "', '".join(row) + "')" for row in rows) + ";\n"
    return "\\set ON_ERROR_STOP on\nBEGIN;\nREVOKE CREATE ON SCHEMA public FROM PUBLIC;\n" + table(
        "login", "role text, may text, rows text",
        [(name, "LOGIN" if "account" in role else "NOLOGIN", role.get("with", "NOBYPASSRLS")) for name, role in roles.items()]
    ) + table("groups", "role text, member text", [(group, name) for name, role in roles.items() for group in role.get("in", [])]
    ) + table("rights", "role text, may text, tab text",
              [(name, may, tab) for name, role in roles.items() for text in role.get("may", [])
               for may, _, tabs in [text.partition(" ON ")] for tab in tabs.split(", ")]
    ) + """SELECT format('CREATE ROLE %I', role) FROM login WHERE to_regrole(role) IS NULL \\gexec
SELECT format('ALTER ROLE %I %s %s', role, may, rows) FROM login \\gexec
SELECT format('REVOKE ALL ON ALL %s IN SCHEMA %I FROM %I', kind, nspname, role) FROM login, unnest(ARRAY['TABLES', 'SEQUENCES']) kind, pg_namespace
  WHERE nspname IN ('public', 'mios_identity', 'mios_security') \\gexec
SELECT format('REVOKE %s FROM %s', roleid::regrole, member::regrole) FROM pg_auth_members JOIN login ON member = to_regrole(role) \\gexec
SELECT format('GRANT %I TO %I', role, member) FROM groups \\gexec
SELECT format('GRANT %s ON %s TO %I', may, tab, role) FROM rights WHERE to_regclass(tab) IS NOT NULL \\gexec
-- The numbers of new rows
SELECT DISTINCT format('GRANT USAGE ON SEQUENCE %s TO %I', objid::regclass, role) FROM rights
  JOIN pg_depend ON refobjid = to_regclass(tab) AND deptype = 'a' JOIN pg_class s ON s.oid = objid AND relkind = 'S' WHERE may LIKE '%INSERT%' \\gexec
COMMIT;
"""


def files(folder):
    view = mios_toml.base_view()
    signin, admin = view["pgvector"]["signin"], view["pgvector"]["user"]
    server, operator = view["services"]["pgvector"]["user"], view["identity"]["username"]
    roles = {name: role | {"account": operator} if role.get("account") == "operator" else role
             for name, role in signin["roles"].items()}
    users = [(name, role) for name, role in roles.items() if "account" in role]
    mine = [(name, role) for name, role in users if signin["closed"] or name in signin["moved"]]
    people = []
    for account in dict.fromkeys(["root", server, *(role["account"] for _, role in users)]):
        try:
            people.append("{0}:x:{2}:{3}::/:/usr/sbin/nologin".format(*pwd.getpwnam(account)))
        except KeyError:
            print(f"This machine has no account {account}, so its programs cannot connect.", file=sys.stderr)
    without_proof = [] if signin["closed"] else signin["connections_without_proof"]
    closing = f'ALTER ROLE "{admin}" PASSWORD NULL;\n' if signin["closed"] else ""
    made = {
        "pg_hba.conf": signin["connections"] + without_proof,
        "pg_ident.conf": [f"mios  {account}  all" for account in ("root", server)]
        + [f"mios  {role['account']}  {name}" for name, role in users],
        "passwd": people,
        "roles.sql": [rights({n: r for n, r in roles.items() if n != admin}) + closing],
        "logins": [f"{role['account']} {service} {name}" for name, role in mine for service in role.get("services", ["*"])],
        "first.env": [f"POSTGRES_PASSWORD={secrets.token_urlsafe(32)}"],
    }
    for name, lines in made.items():        # written in place: the container has passwd mounted as a single file
        with open(os.open(f"{folder}/{name}", os.O_WRONLY | os.O_CREAT, 0o600 if name == "first.env" else 0o644), "w",
                  encoding="utf-8", newline="\n") as f:
            f.truncate()
            f.write("\n".join(lines) + "\n")
    return pwd.getpwnam(server)


def main():
    if len(sys.argv) != 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    server = files(sys.argv[1])
    socket = pathlib.Path(sys.argv[1], "socket")        # the only place the server may write
    if not socket.exists():
        socket.mkdir(0o755)
        os.chown(socket, server.pw_uid, server.pw_gid)


if __name__ == "__main__":
    main()
