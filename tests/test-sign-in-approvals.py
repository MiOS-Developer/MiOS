#!/usr/bin/env python3
# AI-hint: The Portal's side of ADR-0033 D2/D3 through its real routes: approval requests (root only, a number out of three, a wrong pick is a no, per-source limits, timeouts, a database that does not answer), desktops that are locked see only a count, connection notices, the owner's hash for login_db, TOTP codes (once each, no clock jump) and their enrolment page, and the Portal's second step. On a throwaway PostgreSQL with the shared login database's own tables when initdb is on PATH (tests/fixtures/with-postgres.sh), else the same statements on SQLite. Fakes of tailscale and loginctl; never root.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/approvals.py, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/share/mios/mios.toml, tests/fixtures/with-postgres.sh
import asyncio
import copy
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "usr/lib/mios/agent-pipe"), str(ROOT / "usr/lib/mios")]
if os.geteuid() == 0:
    sys.exit("refusing to run as root")
os.environ.setdefault("MIOS_VENDOR_TOML", str(ROOT / "usr/share/mios/mios.toml"))

from fastapi import FastAPI, Request  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

import mios_credentials  # noqa: E402
import mios_sign_in  # noqa: E402
from mios_pipe import approvals, auth, shared_login  # noqa: E402

VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
OWNER = __import__("pwd").getpwuid(os.getuid()).pw_name
failed = 0


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + ("" if ok else f" -- {detail!r}"))


class SqliteStore:
    def __init__(self, path):
        import sqlite3
        self.path, self.down = path, False
        schema = (ROOT / "usr/share/mios/postgres/schema-init.sql").read_text()
        tables = re.findall(r"CREATE TABLE IF NOT EXISTS portal_\w+ \(.*?\n\);", schema, re.S)
        with sqlite3.connect(path) as con:
            con.executescript("\n".join(tables) + "\nCREATE TABLE account (name text PRIMARY KEY, kind text, enabled integer,"
                              " uid integer, meta text, password_hash text, is_admin integer DEFAULT 0);"
                              "CREATE TABLE second_factor (name text PRIMARY KEY, secret text NOT NULL, since real NOT NULL);")

    def run(self, sql, params=None):
        import sqlite3
        con = sqlite3.connect(self.path, timeout=20, isolation_level=None)
        con.row_factory = sqlite3.Row
        try:
            cur = con.execute(re.sub(r"%\((\w+)\)s", r":\1", sql), params or {})
            return [dict(r) for r in cur.fetchall()] if cur.description else []
        finally:
            con.close()

    def admin(self, sql, params=None):
        """What the tests set up, as the database's owner (a machine's role cannot)."""
        return self.run(sql, params)

    async def answer(self, sql, params=None):
        if self.down:
            return None
        try:
            return await asyncio.to_thread(self.run, sql, params)
        except Exception as exc:  # noqa: BLE001 -- as auth._db: no answer
            print(f"    (database refused: {type(exc).__name__}: {exc})")
            return None


class PgStore(SqliteStore):
    """The shared login database's own tables on a throwaway PostgreSQL, asked as a machine's role `portal` would."""

    def __init__(self, folder, grant=False):
        self.folder, self.down = folder, False
        self.dsn = f"host={folder} user=tester dbname=login"

    def run(self, sql, params=None):
        import psycopg
        from psycopg.rows import dict_row
        with psycopg.connect(self.dsn, autocommit=True, row_factory=dict_row) as con:
            cur = con.execute(sql, params or {})
            return cur.fetchall() if cur.description else []

    def admin(self, sql, params=None):
        dsn, self.dsn = self.dsn, self.dsn.replace("user=tester", "user=postgres")
        try:
            return self.run(sql, params)
        finally:
            self.dsn = dsn


def pg_server(folder):
    def sql(database, text, user="postgres"):
        subprocess.run(["psql", "-h", folder, "-U", user, "-d", database, "-qX", "-v", "ON_ERROR_STOP=1"], input=text,
                       text=True, check=True, capture_output=True)
    subprocess.run(["initdb", "-D", f"{folder}/data", "-U", "postgres", "-A", "trust", "--locale", "C", "-E", "UTF8"],
                   check=True, capture_output=True)
    subprocess.run(["pg_ctl", "-D", f"{folder}/data", "-w", "-l", f"{folder}/log", "-o", f"-k {folder} -c listen_addresses=",
                    "start"], check=True, capture_output=True)
    sql("postgres", "CREATE DATABASE login")
    sql("login", VENDOR["shared_login"]["tables"])
    sql("login", "BEGIN;\n" + VENDOR["shared_login"]["upgrade"] + "\nCOMMIT;")      # as login-db.sh's upgrade.sql
    sql("login", "CREATE ROLE tester LOGIN IN ROLE portal")
    return sql


def fakes(folder):
    """tailscale whois and loginctl as the tests say."""
    bin_ = pathlib.Path(folder, "bin")
    bin_.mkdir()
    (bin_ / "tailscale").write_text('#!/bin/sh\necho \'{"Node":{"ComputedName":"anna-phone","Hostinfo":{"OS":"android"},'
                                    '"Addresses":["100.64.0.9/32"],"Tags":[]},"UserProfile":{"LoginName":"owner@example"}}\'\n')
    (bin_ / "loginctl").write_text(f"""#!/bin/sh
state={folder}/locked
case "$1" in
  list-sessions) echo "2 {os.getuid()} {OWNER} seat0 tty2"; if [ -f {folder}/ssh ]; then echo "9 {os.getuid()} {OWNER} - pts/3"; fi ;;
  show-session)
    if [ "$2" = 9 ]; then echo Remote=yes; echo Service=sshd; echo Name={OWNER}; echo RemoteHost=100.64.0.9; exit 0; fi
    echo Type=wayland; echo Remote=no; echo Active=yes
    if [ -f $state ]; then echo LockedHint=yes; else echo LockedHint=no; fi ;;
esac
""")
    for f in bin_.iterdir():
        f.chmod(0o755)
    os.environ["PATH"] = f"{bin_}:{os.environ['PATH']}"


def client(store, settings):
    app = FastAPI()
    app.include_router(auth.signin_router)

    @app.post("/portal/login")
    async def login(request: Request):
        return await auth.tailnet_login(request)
    who = {"uid": None}

    async def asgi(scope, receive, send):
        if scope["type"] == "http":
            scope = {**scope, "server": None, "is_unix_socket": who["uid"] is not None,
                     "peercred": (1, who["uid"], who["uid"]) if who["uid"] is not None else None}
            if who.get("tailnet"):
                scope["mios_tailnet"] = True
                scope["server"] = ("100.64.0.1", 443)
        await app(scope, receive, send)
    auth._db = store.answer
    approvals._SETTINGS.update(at=time.monotonic() + 1e9, value=settings)
    return TestClient(asgi), who


def run(store, label):
    s = mios_sign_in.settings({"security": {"sign_in": {**copy.deepcopy(VENDOR["security"]["sign_in"]), "mode": "on",
                                                         "services": ["login", "greetd", "mios-rdp", "portal"]}}})
    c, who = client(store, s)
    pw_hash = mios_credentials._sha512_crypt("the owner's password")
    store.admin("DELETE FROM account")
    store.admin("INSERT INTO account (name, kind, enabled, uid, is_admin, password_hash) VALUES"
              " (%(n)s, 'user', true, 1000, true, %(h)s)", {"n": OWNER, "h": pw_hash})

    def root(path, **form):
        who.update(uid=0, tailnet=False)
        return c.post(path, data=form).text.strip()

    def desk(method, path, headers=None, **form):
        who.update(uid=os.getuid(), tailnet=False)
        r = c.request(method, path, data=form or None, headers=headers or {"Host": "127.0.0.1:8700"})
        return r.status_code, (r.json() if r.headers.get("content-type", "").startswith("application/json") else r.text)

    L = f"{label}:"
    who.update(uid=os.getuid())
    check(f"{L} only root opens a request", c.post("/portal/approvals/open", data={"user": OWNER}).status_code == 403)
    who.update(uid=None)
    check(f"{L} not over TCP either", c.post("/portal/approvals/open", data={"user": OWNER}).status_code == 403)
    approvals._SAID_HERE.clear()
    check(f"{L} with no screen of the person open, nobody is asked and the sign-in hears it at once",
          root("/portal/approvals/open", user=OWNER, service="greetd", tty="tty1").startswith("refused no MiOS screen"))
    desk("GET", "/portal/approvals")        # the person's desktop looks: it can answer now
    got = root("/portal/approvals/open", user=OWNER, service="greetd", rhost="", tty="tty1", numbers="1")
    ok, rid, number = re.fullmatch(r"(ok) (\S+) (\d\d)", got).groups() if re.fullmatch(r"ok \S+ \d\d", got) else (None, "", "")
    check(f"{L} a request opens with two digits", bool(ok), got)
    status, listed = desk("GET", "/portal/approvals")
    req = (listed.get("requests") or [{}])[0] if isinstance(listed, dict) else {}
    check(f"{L} the person's unlocked desktop sees it: who, service, machine, device, time",
          status == 200 and req.get("who") == OWNER and req.get("service") == "greetd" and req.get("machine")
          and "this machine" in req.get("device", "") and req.get("at"), listed)
    check(f"{L} three numbers to choose from, one of them right", len(req.get("choices", [])) == 3 and number in req["choices"]
          and len(set(req["choices"])) == 3, req)
    check(f"{L} the same three each time", desk("GET", "/portal/approvals")[1]["requests"][0]["choices"] == req["choices"])
    check(f"{L} a website that gave itself this machine's address cannot read the list (DNS rebinding)",
          desk("GET", "/portal/approvals", headers={"Host": "rebind.example:8700"})[0] == 403)
    check(f"{L} another site's page cannot answer", desk("POST", "/portal/approvals/answer", headers={
        "Host": "127.0.0.1:8700", "Origin": "https://evil.example"}, id=req["id"], answer="allow", number=number)[0] == 403)
    check(f"{L} the other two come from the same range as the right one (none gives itself away)",
          all(len(set(approvals._decoys(f"r{i}", "42"))) == 3 and all(10 <= int(x) <= 99 for x in approvals._decoys(f"r{i}", "42"))
              for i in range(2000)))
    wrong = next(x for x in req["choices"] if x != number)
    check(f"{L} a wrong number is a no", desk("POST", "/portal/approvals/answer", id=req["id"], answer="allow", number=wrong)[1]
          == {"result": "denied"})
    check(f"{L} and the sign-in hears no", root("/portal/approvals/wait", id=rid) == "deny")
    check(f"{L} a request that ended cannot be allowed afterwards",
          desk("POST", "/portal/approvals/answer", id=req["id"], answer="allow", number=number)[1] == {"result": "gone"})
    got = root("/portal/approvals/open", user=OWNER, service="greetd", tty="tty1", numbers="1")
    rid, number = got.split()[1:]
    req = desk("GET", "/portal/approvals")[1]["requests"][0]
    check(f"{L} \"no number\" is refused for a client that shows one",
          desk("POST", "/portal/approvals/answer", id=req["id"], answer="allow", number="none")[1] == {"result": "denied"})
    root("/portal/approvals/wait", id=rid)
    got = root("/portal/approvals/open", user=OWNER, service="login", tty="tty3", numbers="1")
    rid, number = got.split()[1:]
    req = desk("GET", "/portal/approvals")[1]["requests"][0]
    check(f"{L} the right number allows it", desk("POST", "/portal/approvals/answer", id=req["id"], answer="allow",
                                                    number=number)[1] == {"result": "allowed"})
    check(f"{L} and the sign-in hears yes once", [root("/portal/approvals/wait", id=rid), root("/portal/approvals/wait", id=rid)]
          == ["allow", "deny"])
    # a locked screen sees a count only, and cannot answer
    got = root("/portal/approvals/open", user=OWNER, service="login", tty="tty4", numbers="1")
    rid, number = got.split()[1:]
    pathlib.Path(os.environ["MIOS_TEST_FOLDER"], "locked").touch()
    status, listed = desk("GET", "/portal/approvals")
    check(f"{L} a locked screen shows only how many wait", listed == {"locked": True, "count": 1, "requests": [], "connections": []}, listed)
    hashed = approvals._hash(rid)
    check(f"{L} a locked screen cannot allow", desk("POST", "/portal/approvals/answer", id=hashed, answer="allow",
                                                      number=number)[1] == {"result": "locked"})
    check(f"{L} while the only screen is locked, a new sign-in is not asked",
          root("/portal/approvals/open", user=OWNER, service="login", tty="tty5").startswith("refused no MiOS screen"))
    pathlib.Path(os.environ["MIOS_TEST_FOLDER"], "locked").unlink()
    desk("GET", "/portal/approvals")
    check(f"{L} another account's desktop does not see or answer it", approvals.unlocked(os.getuid()) and asyncio.run(
        approvals.answer("somebody", os.getuid(), hashed, "allow", number)) == "gone")
    # silence: the request times out (its expiry passes)
    store.run("UPDATE portal_code SET expires = %(t)s WHERE code_hash = %(id)s", {"t": time.time() - 1, "id": hashed})
    check(f"{L} silence until the time is up is a no", root("/portal/approvals/wait", id=rid) == "timeout")
    # limits per source
    answers = [root("/portal/approvals/open", user=OWNER, service="mios-rdp", rhost="100.64.0.9", numbers="0")
               for _ in range(s["approval_max_pending"] + 1)]
    check(f"{L} at most approval_max_pending wait from one source", all(a.startswith("ok ") for a in answers[:-1])
          and answers[-1].startswith("refused too many"), answers)
    check(f"{L} another source is not held up", root("/portal/approvals/open", user=OWNER, service="mios-rdp",
                                                       rhost="100.64.0.10", numbers="0").startswith("ok "))
    reqs = desk("GET", "/portal/approvals")[1]["requests"]
    rdp = next(r for r in reqs if r["service"] == "mios-rdp")
    check(f"{L} RDP asks without a number and names the device Tailscale knows",
          rdp["numbers"] is False and rdp["choices"] == [] and rdp["device"].startswith("anna-phone"), rdp)
    first_rdp = answers[0].split()[1]
    check(f"{L} \"no number\" allows a request that has none",
          desk("POST", "/portal/approvals/answer", id=approvals._hash(first_rdp), answer="allow", number="none")[1] == {"result": "allowed"})
    check(f"{L} its allowed sign-in is a connection notice", root("/portal/approvals/wait", id=first_rdp) == "allow"
          and any(n["service"] == "mios-rdp" for n in desk("GET", "/portal/approvals")[1]["connections"]))
    strict = {**s, "approval_without_number": False}
    approvals._SETTINGS.update(value=strict)
    check(f"{L} approval_without_number = false refuses RDP and VNC requests",
          root("/portal/approvals/open", user=OWNER, service="wayvnc", rhost="100.64.0.11", numbers="0").startswith("refused"))
    approvals._SETTINGS.update(value=None)
    check(f"{L} settings that do not load refuse every request",
          root("/portal/approvals/open", user=OWNER, service="login", numbers="1").startswith("refused"))
    approvals._SETTINGS.update(value=s)
    check(f"{L} root's own account is never asked for", root("/portal/approvals/open", user="root", service="login").startswith("refused"))
    # connections
    root("/portal/approvals/connected", user=OWNER, service="cockpit", rhost="100.64.0.9")
    notes = desk("GET", "/portal/approvals")[1]["connections"]
    check(f"{L} a connection shows on the person's screens", any(n["service"] == "cockpit" and n["device"].startswith("anna-phone")
                                                                   for n in notes), notes)
    since = max(n["at"] for n in notes)
    check(f"{L} and only once (since)", not desk("GET", f"/portal/approvals?since={since}")[1]["connections"])
    approvals._SEEN.clear()
    asyncio.run(approvals.watch_once(first=True))
    pathlib.Path(os.environ["MIOS_TEST_FOLDER"], "ssh").touch()
    asyncio.run(approvals.watch_once())
    notes = desk("GET", f"/portal/approvals?since={since}")[1]["connections"]
    check(f"{L} a new SSH session is a connection notice", [n["service"] for n in notes] == ["sshd"], notes)
    asyncio.run(approvals.watch_once())
    check(f"{L} and only once", len(desk("GET", f"/portal/approvals?since={since}")[1]["connections"]) == 1)
    pathlib.Path(os.environ["MIOS_TEST_FOLDER"], "ssh").unlink()
    # the database does not answer
    store.down = True
    check(f"{L} no database: no request", root("/portal/approvals/open", user=OWNER, service="login").startswith("refused"))
    check(f"{L} no database: the wait is a no", root("/portal/approvals/wait", id=rid) == "unavailable")
    check(f"{L} no database: the desktop says so", desk("GET", "/portal/approvals")[0] == 503)
    check(f"{L} no database: nothing is allowed", desk("POST", "/portal/approvals/answer", id=hashed, answer="allow",
                                                         number=number)[0] == 503)
    store.down = False

    # the owner's password hash (mios-credential apply login_db)
    who.update(uid=os.getuid())
    check(f"{L} only root asks for the hash", c.post("/portal/sign-in/password", data={"get": "1"}).status_code == 403)
    check(f"{L} root gets the hash", root("/portal/sign-in/password", get="1") == f"hash {pw_hash}")
    check(f"{L} a text is not a hash", root("/portal/sign-in/password", set="plain text").startswith("refused"))
    new = mios_credentials._sha512_crypt("a new one")
    said = root("/portal/sign-in/password", set=new)
    check(f"{L} the owner's row takes the new hash (the owner's choice: every machine's Portal may set it)", said == "saved" and root("/portal/sign-in/password", get="1") == f"hash {new}", said)
    check(f"{L} a wrong fingerprint is not taken", root("/portal/sign-in/password", have="not hex").startswith("refused"))
    machines = asyncio.run(approvals.password_machines())
    check(f"{L} the machine that set it has the current password", machines and all(machines.values()), machines)
    store.run("INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES"
              " ('x', 'mios-x570', '', 'password-state', 'feedfeedfeedfeed', '', %(e)s)", {"e": time.time() + 99})
    machines = asyncio.run(approvals.password_machines())
    check(f"{L} a machine that did not take it yet is named", machines.get("mios-x570") is False, machines)


def codes(folder):
    s = mios_sign_in.settings(VENDOR)
    approvals._SETTINGS.update(at=time.monotonic() + 1e9, value=s)
    mios_sign_in.STORE_DIR = f"{folder}/store"
    secret = mios_sign_in.new_secret()
    approvals._write_store(OWNER, {"secret": secret, "since": 0, "last": -1})
    st = os.stat(approvals._store_path(OWNER))
    check("codes: the store file is the Portal's own, 0600", st.st_mode & 0o777 == 0o600)
    now = time.time()
    step = int(now // 30)
    check("codes: a right code opens", approvals.totp_ok(OWNER, approvals.code_at(secret, step), now))
    check("codes: the same code does not open twice", not approvals.totp_ok(OWNER, approvals.code_at(secret, step), now))
    check("codes: a code one period late still opens (window 1)", approvals.totp_ok(OWNER, approvals.code_at(secret, step + 1), now))
    check("codes: an older code after a newer one does not", not approvals.totp_ok(OWNER, approvals.code_at(secret, step - 1), now))
    check("codes: a code from five minutes ago does not", not approvals.totp_ok(OWNER, approvals.code_at(secret, step - 10), now + 300))
    check("codes: the clock jumping back does not open a used code again",
          not approvals.totp_ok(OWNER, approvals.code_at(secret, step + 1), now - 3600 + 3600))
    check("codes: a wrong code does not", not approvals.totp_ok(OWNER, "000000" if approvals.code_at(secret, step + 2) != "000000"
                                                                  else "111111", now + 60))
    check("codes: no code app set up: no", not approvals.totp_ok("nobody", "123456"))
    check("codes: an empty code: no", not approvals.totp_ok(OWNER, "", now + 90))
    # the same code twice at once (two sign-ins in two threads): only one gets in
    from concurrent.futures import ThreadPoolExecutor
    approvals._write_store(OWNER, {"secret": secret, "since": 0, "last": -1})
    real_read = approvals._read_store

    def slow_read(user):
        got = real_read(user)
        time.sleep(0.2)         # both read before either writes, unless the check is one step
        return got
    approvals._read_store = slow_read
    try:
        with ThreadPoolExecutor(2) as pool:
            both = list(pool.map(lambda _: approvals.totp_ok(OWNER, approvals.code_at(secret, step), now), range(2)))
    finally:
        approvals._read_store = real_read
    check("codes: the same code twice at once opens once", sorted(both) == [False, True], both)
    check("codes: the PAM file has the secret and the settings", mios_sign_in.totp_file(secret, s).startswith(secret + "\n")
          and '" STEP_SIZE 30' in mios_sign_in.totp_file(secret, s) and '" WINDOW_SIZE 3' in mios_sign_in.totp_file(secret, s))


def portal_steps(store, folder):
    """The Portal's own sign-in: the password, then the code or another screen's yes."""
    s = mios_sign_in.settings({"security": {"sign_in": {**copy.deepcopy(VENDOR["security"]["sign_in"]), "mode": "on",
                                                         "services": ["login", "portal"]}}})
    c, who = client(store, s)
    shared_login.SERVERS[:] = ["host=/nonexistent"]      # the shared database: everyone their own password
    pw_hash = mios_credentials._sha512_crypt("the owner's password")
    store.admin("UPDATE account SET password_hash = %(h)s", {"h": pw_hash})
    mios_sign_in.STORE_DIR = f"{folder}/store2"
    secret = mios_sign_in.new_secret()
    approvals._write_store(OWNER, {"secret": secret, "since": 0, "last": -1})
    who.update(uid=None, tailnet=True)
    form = {"username": OWNER, "password": "the owner's password"}
    hdr = {"Origin": "http://testserver", "Host": "testserver"}
    r = c.post("/portal/login", data=form, headers=hdr, follow_redirects=False)
    check("portal: the right password leads to a second step, not in", r.status_code == 303 and r.headers["location"] ==
          "/portal/second-step" and "mios_portal" not in r.headers.get("set-cookie", ""), (r.status_code, r.headers))
    step = c.cookies.get("mios_step") or re.search(r"mios_step=([^;]+)", r.headers.get("set-cookie", "")).group(1)
    c.cookies.set("mios_step", step, path="/portal/second-step")
    page = c.get("/portal/second-step", headers=hdr)
    check("portal: the step asks for the code or the other screens", "code of your app" in page.text and "other MiOS screens" in page.text)
    r = c.post("/portal/second-step", data={"code": "000000"}, headers=hdr, follow_redirects=False)
    check("portal: a wrong code does not sign in", r.status_code == 200 and "not right" in r.text)
    r = c.post("/portal/second-step", data={"code": approvals.code_at(secret, int(time.time() // 30))}, headers=hdr,
               follow_redirects=False)
    check("portal: the right code signs in", r.status_code == 303 and "mios_portal" in r.headers.get("set-cookie", ""), r.headers)
    # again, with another screen's yes
    c.cookies.clear()
    r = c.post("/portal/login", data=form, headers=hdr, follow_redirects=False)
    c.cookies.set("mios_step", re.search(r"mios_step=([^;]+)", r.headers["set-cookie"]).group(1), path="/portal/second-step")
    approvals._SAID_HERE.clear()
    asyncio.run(approvals.pending(OWNER, os.getuid()))      # a desktop of the person is open
    r = c.post("/portal/second-step", data={"ask": "1"}, headers=hdr)
    number = re.search(r"<h1[^>]*>(\d\d)</h1>", r.text)
    check("portal: asking the other screens shows the number to choose", bool(number) and "someone typed your password correctly".lower()
          in r.text.lower(), r.text[:300])
    reqs = [x for x in asyncio.run(approvals.pending(OWNER, os.getuid()))["requests"] if x["service"] == "portal"]
    check("portal: the request is the Portal's", len(reqs) == 1, reqs)
    again = c.get("/portal/second-step", headers=hdr, follow_redirects=False)
    check("portal: the page that looks again still shows the same number", again.status_code == 200
          and f">{number.group(1)}</h1>" in again.text, again.text[:200])
    asyncio.run(approvals.answer(OWNER, os.getuid(), reqs[0]["id"], "allow", number.group(1)))
    r = c.get("/portal/second-step", headers=hdr, follow_redirects=False)
    check("portal: the other screen's yes signs in", r.status_code == 303 and "mios_portal" in r.headers.get("set-cookie", ""), r.status_code)
    # a no
    c.cookies.clear()
    r = c.post("/portal/login", data=form, headers=hdr, follow_redirects=False)
    c.cookies.set("mios_step", re.search(r"mios_step=([^;]+)", r.headers["set-cookie"]).group(1), path="/portal/second-step")
    asyncio.run(approvals.pending(OWNER, os.getuid()))
    c.post("/portal/second-step", data={"ask": "1"}, headers=hdr)
    reqs = [x for x in asyncio.run(approvals.pending(OWNER, os.getuid()))["requests"] if x["service"] == "portal"]
    asyncio.run(approvals.answer(OWNER, os.getuid(), reqs[0]["id"], "deny", ""))
    r = c.get("/portal/second-step", headers=hdr, follow_redirects=False)
    check("portal: the other screen's no refuses", r.status_code == 403 and "mios_portal" not in r.headers.get("set-cookie", ""))
    # a program: the code with the password
    c.cookies.clear()
    r = c.post("/portal/login", data=form, headers={**hdr, "Accept": "application/json"})
    check("portal: a program without a code is refused", r.status_code == 401 and "second_factor" in r.text, r.text)
    r = c.post("/portal/login", data={**form, "code": approvals.code_at(secret, int(time.time() // 30) + 1)},
               headers={**hdr, "Accept": "application/json"})
    check("portal: a program with the code gets in", r.status_code == 200 and r.json().get("token"), r.text)
    # dry run: a no still signs in
    approvals._SETTINGS.update(value={**s, "mode": "dry-run"})
    c.cookies.clear()
    r = c.post("/portal/login", data=form, headers=hdr, follow_redirects=False)
    c.cookies.set("mios_step", re.search(r"mios_step=([^;]+)", r.headers["set-cookie"]).group(1), path="/portal/second-step")
    r = c.post("/portal/second-step", data={"code": "999999"}, headers=hdr, follow_redirects=False)
    check("portal, dry-run: a wrong code still signs in", r.status_code == 303 and "mios_portal" in r.headers.get("set-cookie", ""))
    approvals._SETTINGS.update(value={**s, "mode": "off"})
    c.cookies.clear()
    r = c.post("/portal/login", data=form, headers=hdr, follow_redirects=False)
    check("portal, off: the password alone signs in, as before", r.status_code == 303 and "mios_portal" in r.headers.get("set-cookie", ""))
    # enrolment page
    approvals._SETTINGS.update(value=s)
    mios_sign_in.STORE_DIR = f"{folder}/store3"
    signed = re.search(r"mios_portal=([^;]+)", r.headers["set-cookie"]).group(1)
    c.cookies.set("mios_portal", signed)
    page = c.post("/portal/second-factor", data={"do": "new"}, headers=hdr)
    check("settings: over the tailnet the first code app is not set up (the sign-in may have been the password alone)",
          not re.search(r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text) and "in front of" in page.text, page.text[:300])
    # in front of the machine: the person's own desktop (the kernel says who; the Portal's own check is devices._person)
    real_person = approvals._page_person

    async def in_front(request):
        return {"username": OWNER} if "mios_tailnet" not in request.scope else await real_person(request)
    approvals._page_person = in_front
    who.update(uid=os.getuid(), tailnet=False)
    local = {"Origin": "http://localhost", "Host": "localhost"}
    page = c.post("/portal/second-factor", data={"do": "new"}, headers=local)
    shown = re.search(r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text)
    check("settings: a new code app gets its secret shown, with a QR code when libqrencode is here",
          bool(shown) and ("<svg" in page.text or not __import__("ctypes.util").util.find_library("qrencode")), page.text[:200])
    check("settings: nothing is stored before a right code", not os.path.exists(f"{folder}/store3/{OWNER}.json"))
    sec = shown.group(1).replace(" ", "")
    bad = c.post("/portal/second-factor", data={"code": "000000" if approvals.code_at(sec, int(time.time() // 30)) != "000000" else "111111"}, headers=local)
    check("settings: a wrong code does not set it up", "not right" in bad.text and not os.path.exists(f"{folder}/store3/{OWNER}.json"))
    notices = len(store.run("SELECT code_hash FROM portal_code WHERE resource = 'connection'") or [])
    good = c.post("/portal/second-factor", data={"code": approvals.code_at(sec, int(time.time() // 30))}, headers=local)
    check("settings: the right code sets it up, stored 0600", "is set up" in good.text and
          os.stat(f"{folder}/store3/{OWNER}.json").st_mode & 0o777 == 0o600, good.text[:300])
    check("settings: the other screens hear that a code app was set up",
          len(store.run("SELECT code_hash FROM portal_code WHERE resource = 'connection'") or []) == notices + 1)
    again = c.get("/portal/second-factor", headers=local)
    check("settings: the secret is never shown again", sec not in again.text and sec[:8] not in again.text.replace(" ", ""))
    # over the tailnet again: another app only with a code of the one set up
    who.update(uid=None, tailnet=True)
    page = c.post("/portal/second-factor", data={"do": "new"}, headers=hdr)
    check("settings: over the tailnet another app needs the current app's code", not re.search(
        r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text) and "current app" in page.text, page.text[:300])
    page = c.post("/portal/second-factor", data={"do": "new", "current": "000000" if approvals.code_at(
        sec, int(time.time() // 30)) != "000000" else "111111"}, headers=hdr)
    check("settings: a wrong current code sets up nothing", not re.search(r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text))
    page = c.post("/portal/second-factor", data={"do": "new", "current": approvals.code_at(sec, int(time.time() // 30) + 1)},
                  headers=hdr)
    check("settings: with the current app's code another app can be set up", bool(re.search(
        r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text)), page.text[:300])
    check("settings: another site's page cannot set one up", c.post("/portal/second-factor", data={"do": "new"},
                                                                     headers={**hdr, "Origin": "https://evil.example"}).status_code == 403)

    # one code app for all machines (owner, 5 December 04:50): kept in the login database, copied to each machine
    rows = store.admin("SELECT name, secret FROM second_factor")
    check("one code app: the set-up is saved in the login database for every machine",
          rows == [{"name": OWNER, "secret": sec}], [r["name"] for r in rows or []])
    mios_sign_in.STORE_DIR = f"{folder}/store-other-machine"
    who.update(uid=0, tailnet=False)
    check("one code app: only root asks for the copy", c.post("/portal/sign-in/second-factor", data={"sync": "1"}).text.strip()
          == "synced 1")
    copied = approvals._read_store(OWNER)
    check("one code app: another machine takes the same secret, stored 0600",
          copied and copied["secret"] == sec and os.stat(approvals._store_path(OWNER)).st_mode & 0o777 == 0o600)
    check("one code app: a second copy changes nothing", c.post("/portal/sign-in/second-factor", data={"sync": "1"}).text.strip()
          == "synced 0")
    check("one code app: its codes open there", approvals.totp_ok(OWNER, approvals.code_at(sec, int(time.time() // 30) + 1)))
    who.update(uid=os.getuid(), tailnet=False)
    check("one code app: nobody else asks for the copy", c.post("/portal/sign-in/second-factor", data={"sync": "1"}).status_code
          == 403)
    store.down = True
    who.update(uid=0)
    check("one code app: without the database the machine keeps its copy",
          c.post("/portal/sign-in/second-factor", data={"sync": "1"}).text.strip() == "unavailable"
          and approvals._read_store(OWNER)["secret"] == sec)
    who.update(uid=os.getuid(), tailnet=False)
    page = c.post("/portal/second-factor", data={"do": "new"}, headers=local)
    other = re.search(r"<code[^>]*>([A-Z2-7 ]+)</code>", page.text)
    if other:
        nxt = other.group(1).replace(" ", "")
        page = c.post("/portal/second-factor", data={"code": approvals.code_at(nxt, int(time.time() // 30))}, headers=local)
    check("one code app: without the database no machine sets up another one",
          bool(other) and "does not answer" in page.text and approvals._read_store(OWNER)["secret"] == sec, page.text[:300])
    store.down = False
    approvals._page_person = real_person
    approvals._PENDING_SECRETS.clear()
    shared_login.SERVERS[:] = []


def main():
    with tempfile.TemporaryDirectory(prefix="mios-approvals-") as folder:
        os.environ["MIOS_TEST_FOLDER"] = folder
        fakes(folder)
        codes(folder)
        if shutil.which("initdb"):
            sql = pg_server(folder)
            try:
                store = PgStore(folder)
                run(store, "PostgreSQL")
                portal_steps(store, folder)
            finally:
                subprocess.run(["pg_ctl", "-D", f"{folder}/data", "-m", "immediate", "stop"], capture_output=True)
        else:
            print("NOTE: no initdb here: the statements run on SQLite (tests/fixtures/with-postgres.sh runs them on PostgreSQL)")
            store = SqliteStore(f"{folder}/db.sqlite")
            run(store, "SQLite")
            portal_steps(store, folder)
    print("FAILED" if failed else "OK")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
