#!/usr/bin/env python3
# AI-hint: The questions of the sign-in (mios_pipe/people.py) on a real PostgreSQL, with the tables of the shared login database and of a machine's own one. It starts its own server; without initdb on PATH it is skipped.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/people.py, usr/share/mios/mios.toml [shared_login], usr/share/mios/postgres/schema-init.sql
import asyncio
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
if not shutil.which("initdb"):
    print("SKIPPED: no PostgreSQL server programs here (initdb)")
    sys.exit(0)
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
from mios_pipe import people, shared_login  # noqa: E402

failed = 0


def check(name, got, want):
    global failed
    failed += got != want
    print(f"[{'PASS' if got == want else 'FAIL'}] {name}" + (f" -- {got!r}, not {want!r}" if got != want else ""))


async def ask(question, **values):
    return await people.ask(question, **values)


async def questions(label):
    """Every question once, in the order of a real sign-in."""
    import mios_credentials
    stored = mios_credentials._sha512_crypt("own")
    await shared_login.ask("DELETE FROM account")
    await shared_login.ask("INSERT INTO account (name, kind, uid, is_admin, password_hash) VALUES ('owner', 'user', 1000, true, %(h)s)", {"h": stored})
    check(f"{label}: a wrong password", await ask("log_in", token="a", user="owner", password="no", device="", ttl=60), False)
    check(f"{label}: the right one", await ask("log_in", token="a", user="owner", password="own", device="a laptop", ttl=9999999), True)
    check(f"{label}: who is signed in", await ask("session", token="a"), {"id": "a", "username": "owner", "uid": 1000, "is_admin": True})
    check(f"{label}: a program registers", await ask("add_program", program="p", callbacks=["http://localhost/"]), True)
    check(f"{label}: its callbacks", await ask("callbacks", program="p"), ["http://localhost/"])
    service = "https://ai.example/mcp"
    code = dict(code="c", program="p", callback="http://localhost/", service=service, proof="x")
    check(f"{label}: the person allows it", await ask("allow_program", login="a", **code), True)
    lasts = await ask("program_token", token="t", ttl=600, **code)
    check(f"{label}: its token lasts as long as a password login", lasts in (599, 600), True)
    check(f"{label}: the code works once", await ask("program_token", token="u", ttl=600, **code), 0)
    check(f"{label}: the token is for its service", [bool(await ask("session", token="t", service=s)) for s in ("ai.example/mcp", "")], [True, False])
    check(f"{label}: a device asks", await ask("add_device", number="n", secret="s", device="a phone"), True)
    check(f"{label}: and waits", await ask("let_in", number="n", secret="s", token="b", ttl=60), "waits")
    found = await ask("devices", login="a", number="n")
    check(f"{label}: the person sees which one", found["asks"], {"device": "a phone", "secret": "s"})
    check(f"{label}: and allows it", (await ask("devices", login="a", number="n", allow="s"))["allowed"], "a phone")
    check(f"{label}: it is in", [await ask("let_in", number="n", secret="s", token="b", ttl=60), bool(await ask("session", token="b"))], ["in", True])
    check(f"{label}: it is locked", [d["device"] for d in (await ask("devices", uid=1000, end="b"))["devices"]], ["a laptop"])
    check(f"{label}: logging out ends the program's token too",
          [await ask("log_out", token="a"), await ask("session", token="t", service="ai.example/mcp")], [True, {}])


def main():
    with tempfile.TemporaryDirectory() as folder:
        def sql(database, text):
            subprocess.run(["psql", "-h", folder, "-U", "postgres", "-d", database, "-qX", "-v", "ON_ERROR_STOP=1"], input=text, text=True, check=True)
        subprocess.run(["initdb", "-D", f"{folder}/data", "-U", "postgres", "-A", "trust", "--locale", "C", "-E", "UTF8"], check=True, capture_output=True)
        subprocess.run(["pg_ctl", "-D", f"{folder}/data", "-w", "-l", f"{folder}/log", "-o", f"-k {folder} -c listen_addresses=", "start"], check=True, capture_output=True)
        try:
            own = (ROOT / "usr/share/mios/postgres/schema-init.sql").read_text(encoding="utf-8")
            own = "\n".join(re.findall(r"^CREATE TABLE IF NOT EXISTS account \(.*?^\);|^ALTER TABLE (?:IF EXISTS )?account .*?;", own, re.S | re.M)) + "\n" + own[own.index("CREATE TABLE IF NOT EXISTS portal_client"):own.index("device text;\n") + 13]
            sql("postgres", "CREATE DATABASE login; CREATE DATABASE own; CREATE DATABASE old")
            sql("login", tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["shared_login"]["tables"])
            sql("own", own + own)       # at every start
            sql("old", own.replace(",\n    device   text\n", "\n").replace("ALTER TABLE", "-- ALTER TABLE") + own)      # a machine that had the tables before
            for database in ("login", "own", "old"):
                shared_login.SERVERS[:] = [f"host={folder} user=postgres dbname={database}"]
                asyncio.run(questions(database))
                shared_login._free.clear()
        finally:
            subprocess.run(["pg_ctl", "-D", f"{folder}/data", "-m", "immediate", "stop"], capture_output=True)
            time.sleep(0.2)
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
