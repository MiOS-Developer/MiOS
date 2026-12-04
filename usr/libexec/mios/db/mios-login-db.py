#!/usr/bin/env python3
# AI-hint: Makes the files of the shared login database from [shared_login] in mios.toml, and this machine's own certificate. Every kind of installation uses it, so they all end up the same.
# AI-related: usr/share/mios/mios.toml [shared_login], usr/share/mios/postgres/login-db.sh, usr/lib/mios/mios_db_login.py, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py
# AI-functions: files, certificate, first_account, server, main
"""Everything the shared login database is made of comes from [shared_login] in mios.toml.

    mios-login-db.py server [<folder>]              all of it; mios-login-db.service runs this at every start
    mios-login-db.py first-account                  the SQL for the owner of a new database; reads a password hash
    mios-login-db.py files <folder>                 only tables.sql, pg_hba.conf and postgresql.conf
    mios-login-db.py certificate <folder> <name>    only a machine's own key and certificate, made once
"""
import os
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_db_login  # noqa: E402
import mios_toml  # noqa: E402

INSIDE = "/login"       # the folder, as the container sees it


def write(folder, name, text):
    pathlib.Path(folder, name).write_text(text, encoding="utf-8", newline="\n")


def settings(values):
    return "".join(f"{name} = '{value}'\n" for name, value in values.items())


def files(folder):
    login = mios_toml.base_view()["shared_login"]
    write(folder, "tables.sql", login["tables"])
    write(folder, "pg_hba.conf", "\n".join(login["connections"]) + "\n")
    write(folder, "postgresql.conf", settings(login["settings"]))


def certificate(folder, name):
    """Nobody signs it: the machines know each other's certificates. It cannot sign others."""
    key, crt = pathlib.Path(folder, "key"), pathlib.Path(folder, "crt")
    if crt.exists():
        return
    days = mios_toml.base_view()["shared_login"]["certificate_days"]
    before = os.umask(0o077)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", str(days),
                    "-subj", f"/CN={name}", "-addext", f"subjectAltName=DNS:{name}", "-addext", "basicConstraints=critical,CA:FALSE",
                    "-keyout", key, "-out", crt], check=True, capture_output=True)
    os.umask(before)
    crt.chmod(0o644)


def server(folder=mios_db_login.SHARED, inside=INSIDE):
    """The folder of the server on this machine. Only root and the server read the key; the server writes in server/ alone."""
    view = mios_toml.derive_ports(mios_toml.base_view())
    login, account, folder = view["shared_login"], view["services"]["pgvector"], pathlib.Path(folder)
    me, machines = login["machine"], login["machines"]
    if me not in machines:
        sys.exit("[shared_login] does not say which of its machines this one is.")
    (folder / "known").mkdir(parents=True, exist_ok=True)
    (folder / "server").mkdir(exist_ok=True)
    certificate(folder, me)
    (folder / "server").chmod(0o700)
    if os.geteuid() == 0:
        (folder / "key").chmod(0o640)
        os.chown(folder / "server", account["uid"], account["gid"])
        os.chown(folder / "key", 0, account["gid"])
    files(folder)
    with open(folder / "postgresql.conf", "a", encoding="utf-8", newline="\n") as f:
        f.write(settings({"port": view["ports"]["login_db"], "unix_socket_directories": f"{inside}/server", "hba_file": f"{inside}/pg_hba.conf",
                          "ssl_cert_file": f"{inside}/crt", "ssl_key_file": f"{inside}/key", "ssl_ca_file": f"{inside}/machines"}))
    write(folder, "machines", "".join(crt.read_text() for crt in (folder / "crt", *sorted((folder / "known").glob("*.crt")))))
    write(folder, "others", "".join(f"{link} sslkey={inside}/key\n" for name, link in mios_db_login.shared(view, inside).items() if name != me))
    # A copy cannot run it, and has the roles from the server in charge.
    write(folder, "machines.sql", "SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\n" + "".join(
        f"SELECT 'CREATE ROLE \"{name}\" LOGIN REPLICATION IN ROLE portal' WHERE to_regrole('\"{name}\"') IS NULL \\gexec\n" for name in machines) + "\\endif\n")


def first_account():
    person = mios_toml.base_view()["identity"]
    values = [str(v).replace("'", "''") for v in (person["username"], person.get("fullname") or person["username"], sys.stdin.read().strip())]
    print("INSERT INTO account (name, display, uid, is_admin, os_targets, password_hash) VALUES"
          " ('{}', '{}', 1000, true, 'both', '{}');".format(*values))


def main():
    match sys.argv[1:]:
        case ["server", *folders] if len(folders) < 3:
            server(*folders)
        case ["files", folder]:
            files(folder)
        case ["certificate", folder, name]:
            certificate(folder, name)
        case ["first-account"]:
            first_account()
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
