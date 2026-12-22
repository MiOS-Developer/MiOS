#!/usr/bin/env python3
# AI-hint: One login on several machines, against real PostgreSQL servers: it continues on another machine, ends everywhere at once, and a machine that is cut off refuses.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, usr/lib/mios/agent-pipe/mios_pipe/auth.py, tests/fixtures/with-postgres.sh
"""Three machines, each with its own PostgreSQL server and certificate; a and b also run the Portal.

    tests/fixtures/with-postgres.sh '$PY tests/test-shared-login.py'             every check must pass
    tests/fixtures/with-postgres.sh '$PY tests/test-shared-login.py without'     each protection taken away: its check must fail
"""
import asyncio
import base64
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import suppress
from urllib.parse import parse_qs, urlencode, urlsplit

if os.geteuid() == 0:       # as in CI; PostgreSQL refuses to run as root
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
ROOT = pathlib.Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
LOGIN_DB = [str(ROOT / "tools/lib/miosd.sh"), "mios-login-db.py"]       # makes the files a real machine has, from mios.toml
TMP = pathlib.Path(tempfile.mkdtemp(prefix="shared-login-"))
NAMES = ("a", "b", "c")
AI = "ai.tail0000.ts.net/mcp"        # a service is its address, with its path
failed = []
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok and detail != "" else ""), flush=True)
    if not ok:
        failed.append(name)


def run(*cmd, **kw):
    done = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)
    if done.returncode:
        sys.exit(f"{' '.join(map(str, cmd))[:200]}\n{done.stdout[-1500:]}{done.stderr[-1500:]}")
    return done.stdout.strip()


def wait(what, until, seconds=60):
    end = time.time() + seconds
    while not until():
        if time.time() > end:
            sys.exit(f"gave up waiting: {what}")
        time.sleep(0.1)


class Cable:
    """The way from machine `at` to the server of machine `to`. Cut, it swallows everything, as a lost network does."""

    def __init__(self, port):
        self.to, self.cut, self.open = port, False, []
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.port = self.listener.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            near = self.listener.accept()[0]
            if self.cut:
                threading.Thread(target=self.swallow, args=(near,), daemon=True).start()
                continue
            try:
                far = socket.create_connection(("127.0.0.1", self.to))
            except OSError:
                near.close()
                continue
            self.open += [near, far]
            for x, y in ((near, far), (far, near)):
                threading.Thread(target=self.pump, args=(x, y), daemon=True).start()

    def swallow(self, conn):
        while conn.recv(65536):
            pass

    def pump(self, x, y):
        try:
            while data := x.recv(65536):
                if not self.cut:
                    y.sendall(data)
            y.shutdown(socket.SHUT_WR)
        except OSError:
            x.close()

    def drop(self):
        """Breaks every connection that is open now."""
        for conn in self.open:
            with suppress(OSError):
                conn.shutdown(socket.SHUT_RDWR)


class Server:
    """One machine's PostgreSQL. The machines know each other by certificate and confirm each other's saves."""
    all = {}

    def __init__(self, name):
        self.name, self.dir = name, TMP / name
        self.data, self.confirmer = self.dir / "data", ""       # the one machine whose copy confirms saves here
        self.dir.mkdir()
        with socket.create_server(("127.0.0.1", 0)) as s:
            self.port = s.getsockname()[1]
        run(*LOGIN_DB, "certificate", self.dir, name)
        Server.all[name] = self

    def link(self, other):
        """How this machine reaches the login database on another one: encrypted, with both certificates checked."""
        port = cables[self.name, other.name].port if self is not other else other.port
        return (f"host={other.name} hostaddr=127.0.0.1 port={port} dbname=login user={self.name} sslmode=verify-full"
                f" sslcert={self.dir}/crt sslkey={self.dir}/key sslrootcert={TMP}/machines")

    def configure(self, **more):
        options = {"listen_addresses": "127.0.0.1", "port": self.port, "unix_socket_directories": self.dir,
                   "ssl_cert_file": self.dir / "crt", "ssl_key_file": self.dir / "key", "ssl_ca_file": TMP / "machines",
                   "shared_buffers": "16MB", "max_connections": 60, "wal_sender_timeout": "5s", "wal_receiver_timeout": "5s",
                   "wal_retrieve_retry_interval": "1s", "wal_log_hints": "on", "cluster_name": self.name,
                   "synchronous_standby_names": self.confirmer, **more}
        (self.data / "postgresql.conf").write_text((TMP / "postgresql.conf").read_text() + "".join(f"{k} = '{v}'\n" for k, v in options.items()))
        (self.data / "pg_hba.conf").write_text((TMP / "pg_hba.conf").read_text() + "hostssl replication all all cert\n")

    def start(self):
        run("pg_ctl", "-D", self.data, "-l", self.dir / "log", "-w", "start")

    def psql(self, sql, db="login"):
        return run("psql", "-h", self.dir, "-p", self.port, "-U", "postgres", "-d", db, "-XAtqv", "ON_ERROR_STOP=1", "-c", sql)

    def copy_of(self, other):
        """Becomes a copy of other, which from then on confirms its saves."""
        run("pg_basebackup", "-D", self.data, "-c", "fast", "-X", "stream", "-d", self.link(other).replace("dbname=login", "dbname=replication"))
        (self.data / "standby.signal").touch()
        (self.data / "postgresql.auto.conf").write_text("")
        self.configure(primary_conninfo=self.follow(other))
        self.start()

    def follow(self, other):
        return f"{self.link(other)} application_name={self.name}".replace("dbname=login ", "")

    def pid(self):
        return int((self.data / "postmaster.pid").read_text().split()[0])


def split(name, cut=True):
    """Takes one machine off the network, or puts it back."""
    for ends, cable in cables.items():
        if name in ends:
            cable.cut = cut


def confirm(server, copy):
    """From now on only this copy confirms the server's saves, so only it may take over later."""
    server.confirmer = copy.name
    server.configure()
    server.psql("SELECT pg_reload_conf()")
    wait("the copy confirms saves", lambda: server.psql("SELECT application_name FROM pg_stat_replication WHERE sync_state = 'sync'") == copy.name)


def take_over(new, other):
    """The copy that confirmed the old server's saves stops doing so. Only then it goes on, confirmed by the other machine."""
    new.configure(primary_conninfo="")
    new.psql("SELECT pg_reload_conf()")
    wait("the old server is let go", lambda: new.psql("SELECT count(*) FROM pg_stat_wal_receiver") == "0")
    new.psql("SELECT pg_promote()")
    other.configure(primary_conninfo=other.follow(new))
    other.psql("SELECT pg_reload_conf()")
    confirm(new, other)


class Portal:
    """A real agent-pipe on one machine."""

    def __init__(self, name, without):
        servers = [Server.all[name].link(s) for s in (Server.all[name], *(s for s in Server.all.values() if s.name != name))]
        env = {**os.environ, "MIOS_TOML": str(ROOT / "usr/share/mios/mios.toml"), "PYTHONPATH": str(PIPE)}
        self.name, self.log = name, open(TMP / f"portal-{name}.log", "w")
        self.proc = subprocess.Popen([sys.executable, __file__, "--portal", json.dumps(servers), without], env=env,
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True)

    def ready(self):
        for line in self.proc.stdout:
            if line.startswith("READY "):
                self.local, self.tailnet = json.loads(line[6:])
                threading.Thread(target=self.proc.stdout.read, daemon=True).start()
                return self
        sys.exit(f"the Portal on {self.name} did not start\n" + (TMP / f"portal-{self.name}.log").read_text()[-3000:])

    def ask(self, path, method="GET", body=None, local=False, **headers):
        import http.client
        headers = {"Host": "127.0.0.1", "Connection": "close", "Content-Length": len(body or ""), **headers}
        with socket.create_connection(("127.0.0.1", self.local if local else self.tailnet), 60) as conn:
            lines = [f"{method} {path} HTTP/1.1", *(f"{k.replace('_', '-')}: {v}" for k, v in headers.items()), "", body or ""]
            conn.sendall("\r\n".join(lines).encode())
            answer = http.client.HTTPResponse(conn, method=method)
            answer.begin()
            return answer.status, dict(answer.getheaders()), answer.read().decode()

    def login(self, user="owner", password="owner's password"):
        status, _, body = self.ask("/portal/login", "POST", urlencode({"username": user, "password": password}), Accept="application/json")
        return json.loads(body)["token"] if status == 200 else status

    def who(self, token, host=""):
        """The status a service on this machine gets when it asks about a token."""
        return self.ask("/portal/session" + (f"?host={host}" if host else ""), local=True, Authorization=f"Bearer {token}")[0]

    def who_then(self, token):
        """The same after another server took over: the first question may still go to the old one, and is refused."""
        got = self.who(token)
        return self.who(token) if got == 503 else got

    def register(self):
        return json.loads(self.ask("/portal/register", "POST", json.dumps({"redirect_uris": ["http://127.0.0.1/cb"]}))[2]).get("client_id", "")

    def allow(self, token, client):
        """The code a program gets when the person allows it."""
        page = "/portal/authorize?" + urlencode({**PROGRAM, "client_id": client, "response_type": "code", "code_challenge_method": "S256",
                                                 "code_challenge": base64.urlsafe_b64encode(hashlib.sha256(PROOF.encode()).digest()).rstrip(b"=").decode()})
        status, headers, _ = self.ask(page, "POST", Cookie=f"mios_portal={token}")
        return parse_qs(urlsplit(headers.get("location", "")).query).get("code", [f"none, status {status}"])[0]

    def exchange(self, client, code):
        status, _, body = self.ask("/portal/token", "POST", urlencode(
            {**PROGRAM, "grant_type": "authorization_code", "client_id": client, "code": code, "code_verifier": PROOF}))
        return json.loads(body).get("access_token", "") if status == 200 else ""


PROOF = "p" * 43
PROGRAM = {"redirect_uri": "http://127.0.0.1/cb", "resource": f"https://{AI}"}


def load_shared_login(without):
    """The module as it is shipped, without one protection."""
    sys.path[:0] = [str(PIPE), str(ROOT / "usr/lib/mios")]
    from mios_pipe import shared_login
    if without == "changes-sent-once":          # whatever went wrong, the next server or connection gets the same change
        shared_login._NothingSaved = Exception
    if without == "save-after-reading":         # any server counts, also one that cannot save
        shared_login._SAVE = "SELECT 1"
    if without in ("interrupted-saves-refused", "read-only-questions"):
        connect = shared_login._connect

        async def loose(server):
            conn = await connect(server)
            execute = conn.execute
            if without == "read-only-questions":
                conn.execute = lambda sql, *params: execute(sql.replace("BEGIN READ ONLY", "BEGIN"), *params)
            else:
                conn.warnings = type("Deaf", (list,), {"append": lambda *_: None})()
            return conn
        shared_login._connect = loose
    return shared_login


def ask(link, sql, without=""):
    """One question from this process, to one server."""
    shared_login = load_shared_login(without)
    shared_login.SERVERS[:], shared_login._free = [link], {}
    return asyncio.run(shared_login.ask(sql))


def portal_process(servers, without):
    import importlib.util
    from unittest import mock
    if not importlib.util.find_spec("smolagents"):      # the login does not use it, and the container has none
        sys.modules["smolagents"] = mock.MagicMock()
    shared_login = load_shared_login(without)
    import test_mios_portal
    from mios_pipe import auth
    answer = ask_servers = shared_login.ask
    if without == "single-step-code":       # a code is looked up first and deleted later
        async def answer(sql, params=None):
            if sql.startswith("DELETE FROM portal_code WHERE code_hash"):
                found = await ask_servers(sql.replace("DELETE", "SELECT client_id, redirect_uri, resource, challenge, login, expires").split(" RETURNING")[0], params)
                await asyncio.sleep(1)
                await ask_servers(sql.split(" RETURNING")[0], params)
                return found
            return await ask_servers(sql, params)
    with test_mios_portal._LiveAgentPipe(shared=True) as pipe:
        shared_login.SERVERS[:] = json.loads(servers)
        shared_login.ask = answer
        if without == "shared-database":    # as without [shared_login].machines: every machine has its own
            shared_login.SERVERS[1:] = []
        if without == "random-tokens":      # every machine signs its tokens, and only takes its own
            auth._db, auth.shared_login = answer, mock.Mock(enabled=lambda: False)
            pipe.apply.append("portal")
        print("READY", json.dumps([pipe.local, pipe.tailnet]), flush=True)
        sys.stdin.read()


def start_machines(confirmed):
    """a is in charge; b and c hold copies, and b confirms its saves."""
    run(*LOGIN_DB, "files", TMP)
    a, b, c = (Server(name) for name in NAMES)
    (TMP / "machines").write_text("".join((s.dir / "crt").read_text() for s in (a, b, c)))
    cables.update({(x.name, y.name): Cable(y.port) for x in (a, b, c) for y in (a, b, c) if x is not y})
    run("initdb", "-D", a.data, "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C", "--wal-segsize", "4")
    a.configure()
    a.start()
    a.psql("CREATE DATABASE login", "postgres")
    run("psql", "-h", a.dir, "-p", a.port, "-U", "postgres", "-d", "login", "-Xqv", "ON_ERROR_STOP=1", "-f", TMP / "tables.sql")
    for name in NAMES:
        a.psql(f"CREATE ROLE {name} LOGIN REPLICATION IN ROLE portal")
    owner, anna = (run("openssl", "passwd", "-6", f"{name}'s password") for name in ("owner", "anna"))
    a.psql(run(*LOGIN_DB, "first-account", input=owner))
    a.psql("UPDATE account SET name = 'owner' WHERE uid = 1000;"
           f"INSERT INTO account (name, uid, password_hash, meta) VALUES ('anna', 2001, '{anna}', '{{\"services\": [\"portal\", \"ai\"]}}')")
    for copy in (b, c):
        copy.copy_of(a)
    if confirmed:
        confirm(a, b)
    return a, b, c


cables = {}


def one_login(a, on_a, on_b):
    token = on_a.login()
    check("a login on one machine works there", on_a.who(token) == 200, on_a.who(token))
    check("it continues on another machine", on_b.who(token) == 200, on_b.who(token))
    client = on_a.register()
    code = on_b.allow(token, client)
    with concurrent.futures.ThreadPoolExecutor() as pool:
        tokens = [t for t in pool.map(lambda p: p.exchange(client, code), [on_a, on_b] * 5) if t]
    check("ten tries at once on both machines change a sign-in code for one token", len(tokens) == 1, len(tokens))
    program = (tokens + [""])[0]
    got = [p.who(program, AI) for p in (on_a, on_b)]
    check("a program registered on one machine gets its token on another, and it works on both", got == [200, 200], got)

    got = [on_b.who(program), on_b.who(program, "forge.tail0000.ts.net"), on_b.who(token, AI)]
    check("a token works for its own service only", got == [401, 401, 401], got)

    anna = on_b.login("anna", "anna's password")
    check("another person signs in with their own password", on_a.who(anna) == 200, anna)
    check("and not with somebody else's", on_a.login("anna") == 401)
    a.psql("UPDATE account SET enabled = false WHERE name = 'anna'")
    got = [p.who(anna) for p in (on_a, on_b)]
    check("a person who is switched off is refused on both machines at once", got == [401, 401], got)
    check("and cannot sign in again", on_a.login("anna", "anna's password") == on_b.login("anna", "anna's password") == 401)

    with concurrent.futures.ThreadPoolExecutor() as pool:
        left = 0
        for turn in range(10):      # one machine ends the login at the moment the other changes its code for a token
            login, ends, trades = on_a.login(), *((on_a, on_b) if turn % 2 else (on_b, on_a))
            code = on_a.allow(login, client)
            traded = pool.submit(trades.exchange, client, code)
            pool.submit(ends.ask, "/portal/logout", Cookie=f"mios_portal={login}").result()
            left += any(p.who(traded.result(), AI) == 200 for p in (on_a, on_b)) if traded.result() else 0
    check("a login that ends while another machine makes a token under it leaves no working token", left == 0, left)

    on_b.ask("/portal/logout", Cookie=f"mios_portal={token}")
    check("logging out on one machine ends the login on both", [p.who(token) for p in (on_a, on_b)] == [401, 401])
    check("and every program's token made under it", [p.who(program, AI) for p in (on_a, on_b)] == [401, 401])


def questions(a, c, without=""):
    """A SELECT may run twice, so PostgreSQL must refuse one that changes data."""
    print("-- a question cannot change anything")
    a.psql("CREATE FUNCTION sneaky() RETURNS text LANGUAGE sql AS $$INSERT INTO portal_client VALUES ('sneaky', '[]', 0, 0) RETURNING client_id$$")
    check("an ordinary question is answered", ask(c.link(a), "SELECT 1 AS one", without) == [{"one": 1}])
    got = ask(c.link(a), "SELECT sneaky()", without), a.psql("SELECT count(*) FROM portal_client WHERE client_id = 'sneaky'")
    check("a SELECT that changes data is refused", got == (None, "0"), got)
    got = ask(c.link(a), "SELECT client_id FROM portal_client FOR UPDATE", without)
    check("so is a SELECT that locks rows", got is None, got)


def lost_answers(a, b, on_a, on_b):
    """The connection breaks while a change is being saved, so the server saves it and nobody hears."""
    a.psql("CREATE FUNCTION slow() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM pg_sleep(0.6); RETURN coalesce(NEW, OLD); END'")
    for what in ("INSERT OR DELETE ON portal_session", "DELETE ON portal_code"):        # time to catch the change itself
        a.psql(f"CREATE TRIGGER slow BEFORE {what} FOR EACH ROW EXECUTE FUNCTION slow()")

    def lose(request):
        receiver = int(b.psql("SELECT pid FROM pg_stat_wal_receiver"))
        try:
            with concurrent.futures.ThreadPoolExecutor() as pool:
                answer = pool.submit(request)
                wait("the change runs", lambda: a.psql("SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'PgSleep'") != "0", 5)
                os.kill(receiver, signal.SIGSTOP)               # its save now waits for b
                wait("the save waits", lambda: a.psql("SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'SyncRep'") != "0", 5)
                cables["b", "a"].drop()
                os.kill(receiver, signal.SIGCONT)
                return answer.result()
        finally:
            with suppress(ProcessLookupError):      # it starts again after a broken connection
                os.kill(receiver, signal.SIGCONT)

    def settled(sql):
        wait("the save is finished", lambda: a.psql("SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'SyncRep'") == "0")
        return int(a.psql(sql))
    print("-- the answer of a save gets lost")
    logins = "SELECT count(*) FROM portal_session WHERE host = ''"
    before = settled(logins)
    got = lose(on_b.login), settled(logins) - before
    check("creating a login: the person is told that it failed, and it was saved once, not twice", got == (503, 1), got)
    token, client = on_b.login(), on_b.register()
    code = on_b.allow(token, client)
    tokens = "SELECT count(*) FROM portal_session WHERE host <> ''"
    before = settled(tokens)
    got = lose(lambda: on_b.exchange(client, code)), on_a.exchange(client, code), settled(tokens) - before
    check("using a code: it gives no token, and cannot be used again", got == ("", "", 0), got)
    got = lose(lambda: on_b.ask("/portal/logout", Cookie=f"mios_portal={token}")[0]), settled(f"{logins} AND id = '{hashlib.sha256(token.encode()).hexdigest()}'")
    check("logging out: the person is told that it may have failed, and the login is gone", got == (503, 0), got)
    a.psql("DROP FUNCTION slow() CASCADE")


def rules(a):
    """What the login database refuses, whoever asks."""
    print("-- the tables")
    for what, change in (("an empty password", "INSERT INTO account (name, password_hash) VALUES ('x', '')"),
                         ("a password that is not a hash", "INSERT INTO account (name, password_hash) VALUES ('x', 'secret')"),
                         ("two people with one user number", "INSERT INTO account (name, uid) VALUES ('x', 2001)"),
                         ("switching the owner off", "UPDATE account SET enabled = false WHERE uid = 1000"),
                         ("taking the owner's administrator rights away", "UPDATE account SET is_admin = false WHERE uid = 1000")):
        done = subprocess.run(["psql", "-h", str(a.dir), "-p", str(a.port), "-U", "postgres", "-d", "login", "-XAtqc", change], capture_output=True, text=True)
        check(f"{what} is refused", done.returncode == 1 and "constraint" in done.stderr, done.stderr)
    a.psql("INSERT INTO account (name) VALUES ('nopass')")
    check("a person without a password has a locked login", a.psql("SELECT password_hash IS NULL FROM account WHERE name = 'nopass'") == "t")
    check("nothing in this database sends a notification", a.psql("SELECT count(*) FROM pg_trigger WHERE NOT tgisinternal") == "0")
    for change in ("UPDATE account SET is_admin = true", "DELETE FROM account"):
        done = subprocess.run(["psql", "-XAtqc", change, Server.all["c"].link(a)], capture_output=True, text=True)
        check(f"a machine cannot change the people ({change.split()[0]})", "permission denied" in done.stderr, done.stderr)

    def table(file, name):
        return re.search(rf"CREATE TABLE (?:IF NOT EXISTS )?{name} \((.*?)\n\);", file.read_text(), re.S)[1].split()
    for name in ("portal_client", "portal_code", "portal_session"):
        check(f"{name} is the same as in schema-init.sql", table(TMP / "tables.sql", name) == table(ROOT / "usr/share/mios/postgres/schema-init.sql", name))


def cut_off(a, b, c, on_a, on_b, without=""):
    token = on_a.login()
    check("before: the login works on both machines", [p.who(token) for p in (on_a, on_b)] == [200, 200])
    print("-- machine a is cut off; b and c go on")
    split("a")
    began = time.time()
    got = on_a.who(token)
    check("the cut-off machine refuses a login that is still fine", got == 503, got)
    check("it answers within 3 seconds", time.time() - began < 3, time.time() - began)
    got = on_a.login()
    check("nobody can sign in there", got == 503, got)
    opened = on_a.ask("/portal/login", "POST", urlencode({"password": "planted login"}), local=True)
    check("its owner still gets in at the machine itself", "mios_portal=" in opened[1].get("set-cookie", ""), opened)
    interrupt = "SELECT count(pg_cancel_backend(pid)) FROM pg_stat_activity WHERE wait_event = 'SyncRep'"
    wait("earlier saves have ended", lambda: a.psql(interrupt) == "0")
    with concurrent.futures.ThreadPoolExecutor() as pool:
        answer = pool.submit(ask, a.link(a), "SELECT 1 AS one", without)
        while not answer.done() and a.psql(interrupt) == "0":
            time.sleep(0.05)
        got = answer.result()
    check("an answer whose save was interrupted is refused", got is None, got)
    take_over(b, c)
    got = on_b.who_then(token)
    check("the other machines know the login from before, at the latest at the second question", got == 200, got)
    on_b.ask("/portal/logout", Cookie=f"mios_portal={token}")
    later = on_b.login()
    check("a login that ends there", on_b.who(token) == 401)
    got = on_a.who(token)
    check("is refused on the cut-off machine as well", got == 503, got)
    ended = f"SELECT username FROM portal_session WHERE id = '{hashlib.sha256(token.encode()).hexdigest()}'"
    got = a.psql(ended), ask(a.link(a), ended, without)
    check("its server still has that login, and the answer does not count", got == ("owner", None), got)

    print("-- machine a comes back and still believes that it is in charge")
    split("a", cut=False)
    check("its server still says it is", a.psql("SELECT pg_is_in_recovery()") == "f")
    got = [p.who_then(later) for p in (on_a, on_b)], [p.who_then(token) for p in (on_a, on_b)]
    check("its Portal refuses the login that ended and knows the new one", got == ([200, 200], [401, 401]), got)
    run("pg_ctl", "-D", a.data, "-m", "immediate", "stop")      # it joins again as a copy; its old data is kept
    shutil.move(a.data, a.dir / "before")
    a.copy_of(b)
    confirm(b, a)


def crash(a, b, c, on_a, on_b):
    """b is in charge, and a confirms its saves."""
    print("-- the server in charge dies in the middle of work")
    answered = []

    def work():
        while isinstance(one := on_b.login(), str):
            answered.append(one)
    thread = threading.Thread(target=work)
    thread.start()
    time.sleep(3)
    os.kill(b.pid(), signal.SIGKILL)
    thread.join()
    take_over(a, c)
    got = [on_a.who_then(t) for t in answered]
    check("every login that was answered still works after another machine took over", answered and set(got) == {200},
          f"{len(got)} answered, {len(got) - got.count(200)} lost")
    print(f"   {len(answered)} logins")

    print("-- who may connect")
    link = c.link(a)
    for what, *change in (("another machine's certificate", "user=c", "user=b"), ("no encryption", "sslmode=verify-full", "sslmode=disable"),
                          ("no certificate", f"sslcert={TMP}/c/crt sslkey={TMP}/c/key", "sslcert=/none sslkey=/none")):
        done = subprocess.run(["psql", "-XAtc", "SELECT 1", link.replace(*change)], capture_output=True, text=True)
        check(f"a connection with {what} is refused", done.returncode == 2 and "FATAL" in done.stderr, done.stdout + done.stderr)
    check("the machine's own certificate is not", subprocess.run(["psql", "-XAtc", "SELECT 1", link], capture_output=True).returncode == 0)


# A protection that is taken away, the part of the test that needs it, and the check that must fail then.
WITHOUT = {
    "shared-database": ("login", "it continues on another machine"),
    "random-tokens": ("login", "it continues on another machine"),
    "single-step-code": ("login", "ten tries at once on both machines change a sign-in code for one token"),
    "changes-sent-once": ("answers", "logging out: the person is told that it may have failed, and the login is gone"),
    "read-only-questions": ("questions", "a SELECT that changes data is refused"),
    "save-after-reading": ("outage", "its server still has that login, and the answer does not count"),
    "interrupted-saves-refused": ("outage", "an answer whose save was interrupted is refused"),
    "confirmed-saves": ("outage", "nobody can sign in there"),
}


def test(without=""):
    a, b, c = start_machines(confirmed=without != "confirmed-saves")
    on_a, on_b = [p.ready() for p in [Portal("a", without), Portal("b", without)]]
    part = WITHOUT[without][0] if without else "all"
    if part in ("all", "login"):
        one_login(a, on_a, on_b)
    if part == "all":
        rules(a)
    if part in ("all", "questions"):
        questions(a, c, without)
    if part in ("all", "answers"):
        lost_answers(a, b, on_a, on_b)
    if part in ("all", "outage"):
        cut_off(a, b, c, on_a, on_b, without)
    if part == "all":
        crash(a, b, c, on_a, on_b)


def main():
    if sys.argv[1:2] == ["--portal"]:
        return portal_process(*sys.argv[2:])
    if not shutil.which("initdb"):
        print("NOT RUN: there is no PostgreSQL server here. Use tests/fixtures/with-postgres.sh")
        return 77
    built = subprocess.run([*LOGIN_DB, "first-account"], input="", capture_output=True, text=True)
    if built.returncode == 127:
        print(f"NOT RUN: {built.stderr.strip()}")
        return 77
    if sys.argv[1:2] == ["without"]:
        for protection in sys.argv[2:] or WITHOUT:
            expected = WITHOUT[protection][1]
            out = subprocess.run([sys.executable, __file__, protection], capture_output=True, text=True)
            lost = [line[7:] for line in out.stdout.splitlines() if line.startswith("[FAIL]")]
            check(f"without {protection}: \"{expected}\" fails", any(line.startswith(expected) for line in lost), out.stdout[-1500:] + out.stderr[-1500:])
        return bool(failed)
    try:
        test(*sys.argv[1:])
    finally:
        for server in Server.all.values():
            subprocess.run(["pg_ctl", "-D", str(server.data), "-m", "immediate", "stop"], capture_output=True)
        shutil.rmtree(TMP, ignore_errors=True)
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
