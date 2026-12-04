#!/usr/bin/env python3
# AI-hint: Makes the files of the shared login database from [shared_login] in mios.toml, and this machine's own certificate. Every kind of installation uses it, so they all end up the same.
# AI-related: usr/share/mios/mios.toml [shared_login], usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, tests/test-login-files.py, tests/test-shared-login.py
# AI-functions: files, certificate, first_account, main
"""Everything the shared login database is made of comes from [shared_login] in mios.toml.

    mios-login-db.py files <folder>                 tables.sql, pg_hba.conf and postgresql.conf
    mios-login-db.py certificate <folder> <name>    this machine's own key and certificate, made once
    mios-login-db.py first-account                  the SQL for the owner of a new database; reads a password hash
"""
import os
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_toml  # noqa: E402


def files(folder):
    login = mios_toml.base_view()["shared_login"]
    settings = "".join(f"{name} = '{value}'\n" for name, value in login["settings"].items())
    for name, text in (("tables.sql", login["tables"]), ("pg_hba.conf", "\n".join(login["connections"]) + "\n"),
                       ("postgresql.conf", settings)):
        pathlib.Path(folder, name).write_text(text, encoding="utf-8", newline="\n")


def certificate(folder, name):
    """Nobody signs it: the machines know each other's certificates. It cannot sign others."""
    key, crt = pathlib.Path(folder, "key"), pathlib.Path(folder, "crt")
    if crt.exists():
        return
    days = mios_toml.base_view()["shared_login"]["certificate_days"]
    os.umask(0o077)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", str(days),
                    "-subj", f"/CN={name}", "-addext", f"subjectAltName=DNS:{name}", "-addext", "basicConstraints=critical,CA:FALSE",
                    "-keyout", key, "-out", crt], check=True, capture_output=True)


def first_account():
    person = mios_toml.base_view()["identity"]
    values = [str(v).replace("'", "''") for v in (person["username"], person.get("fullname") or person["username"], sys.stdin.read().strip())]
    print("INSERT INTO account (name, display, uid, is_admin, os_targets, password_hash) VALUES"
          " ('{}', '{}', 1000, true, 'both', '{}');".format(*values))


def main():
    match sys.argv[1:]:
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
