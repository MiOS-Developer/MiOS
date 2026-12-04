#!/usr/bin/env python3
# AI-hint: One login on several machines, against real PostgreSQL servers: it continues on another machine, ends everywhere at once, and a machine that is cut off refuses.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, usr/lib/mios/agent-pipe/mios_pipe/auth.py, tests/with-postgres.sh
"""Three machines, each with its own PostgreSQL server and certificate; a and b also run the Portal.

    tests/with-postgres.sh '$PY tests/test-shared-login.py'             every check must pass
    tests/with-postgres.sh '$PY tests/test-shared-login.py without'     each protection taken away: its check must fail
"""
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
from urllib.parse import parse_qs, urlencode, urlsplit

ROOT = pathlib.Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
TMP = pathlib.Path(tempfile.mkdtemp(prefix="shared-login-"))
NAMES = ("a", "b", "c")
AI = "ai.tail0000.ts.net"
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok and detail != "" else ""), flush=True)
    if not ok:
        failed.append(name)


def run(*cmd, **kw):
    done = subprocess.run([str(c) for c in cmd], capture_output=True, text=True, **kw)
    if done.returncode:
        sys.exit(f"{' '.join(map(str, cmd))[:200]}\n{done.stdout[-1500:]}{done.stderr[-1500:]}")
    return done.stdout.strip()


def wait(what, until, seconds=20):
    end = time.time() + seconds
    while not until():
        if time.time() > end:
            sys.exit(f"gave up waiting: {what}")
        time.sleep(0.1)


class Cable:
    """The way from machine `at` to the server of machine `to`. Cut, it swallows everything, as a lost network does."""

    def __init__(self, port):
        self.to, self.cut = port, False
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


class Server:
    """One machine's PostgreSQL. The machines know each other by certificate and confirm each other's saves."""
    all = {}

    def __init__(self, name):
        self.name, self.dir = name, TMP / name
        self.data, self.up = self.dir / "data", False
        self.dir.mkdir()
        with socket.create_server(("127.0.0.1", 0)) as s:
            self.port = s.getsockname()[1]
        run("openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "30",
            "-subj", f"/CN={name}", "-addext", f"subjectAltName=DNS:{name}", "-addext", "basicConstraints=critical,CA:FALSE",
            "-keyout", self.dir / "key", "-out", self.dir / "crt")
        os.chmod(self.dir / "key", 0o600)
        Server.all[name] = self

    def link(self, other):
        """How this machine reaches the login database on another one: encrypted, with both certificates checked."""
        port = cables[self.name, other.name].port if self is not other else other.port
        return (f"host={other.name} hostaddr=127.0.0.1 port={port} dbname=mios user={self.name} sslmode=verify-full"
                f" sslcert={self.dir}/crt sslkey={self.dir}/key sslrootcert={TMP}/machines")

    def configure(self, **more):
        options = {"listen_addresses": "127.0.0.1", "port": self.port, "unix_socket_directories": self.dir, "ssl": "on",
                   "ssl_cert_file": self.dir / "crt", "ssl_key_file": self.dir / "key", "ssl_ca_file": TMP / "machines",
                   "shared_buffers": "16MB", "max_connections": 60, "wal_sender_timeout": "5s", "wal_receiver_timeout": "5s",
                   "wal_retrieve_retry_interval": "1s", "wal_log_hints": "on", "cluster_name": self.name,
                   "synchronous_standby_names": f"ANY 1 ({', '.join(n for n in NAMES if n != self.name)})", **more}
        (self.data / "postgresql.conf").write_text("".join(f"{k} = '{v}'\n" for k, v in options.items()))
        (self.data / "pg_hba.conf").write_text(
            "local all postgres trust\nhostssl mios all all cert\nhostssl replication all all cert\n")

    def start(self):
        run("pg_ctl", "-D", self.data, "-l", self.dir / "log", "-w", "start")

    def psql(self, sql, db="mios"):
        return run("psql", "-h", self.dir, "-p", self.port, "-U", "postgres", "-d", db, "-XAtqv", "ON_ERROR_STOP=1", "-c", sql)

    def copy_of(self, other):
        """Becomes a copy of other, which from then on confirms its saves."""
        run("pg_basebackup", "-D", self.data, "-c", "fast", "-X", "stream", "-d", self.link(other).replace("dbname=mios", "dbname=replication"))
        (self.data / "standby.signal").touch()
        (self.data / "postgresql.auto.conf").write_text("")
        self.configure(primary_conninfo=self.follow(other))
        self.start()

    def follow(self, other):
        return f"{self.link(other)} application_name={self.name}".replace("dbname=mios ", "")

    def pid(self):
        return int((self.data / "postmaster.pid").read_text().split()[0])


def split(name, cut=True):
    """Takes one machine off the network, or puts it back."""
    for ends, cable in cables.items():
        if name in ends:
            cable.cut = cut


def take_over(new, rest):
    """Two of the three machines first stop confirming the old server's saves. Only then the one with the newest data goes on."""
    for server in (new, rest):
        server.configure(primary_conninfo="")
        server.psql("SELECT pg_reload_conf()")
        wait("the old server is let go", lambda s=server: s.psql("SELECT count(*) FROM pg_stat_wal_receiver") == "0")
    ahead = max((new, rest), key=lambda s: [int(n) for n in s.psql(      # a newer takeover counts more than more data
        "SELECT timeline_id, greatest(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()) - '0/0' FROM pg_control_checkpoint()").split("|")])
    new, rest = ahead, rest if ahead is new else new
    new.psql("SELECT pg_promote()")
    rest.configure(primary_conninfo=rest.follow(new))
    rest.psql("SELECT pg_reload_conf()")
    wait("the copy confirms again", lambda: new.psql("SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'quorum'") == "1")
    return new, rest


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
        conn = http.client.HTTPConnection("127.0.0.1", self.local if local else self.tailnet, timeout=60)
        try:
            conn.request(method, path, body=body, headers={k.replace("_", "-"): v for k, v in headers.items()})
            answer = conn.getresponse()
            return answer.status, dict(answer.getheaders()), answer.read().decode()
        finally:
            conn.close()

    def login(self, user="owner"):
        status, _, body = self.ask("/portal/login", "POST", urlencode({"username": user, "password": "planted login"}), Accept="application/json")
        return json.loads(body)["token"] if status == 200 else status

    def who(self, token, host=""):
        """The status a service on this machine gets when it asks about a token."""
        return self.ask("/portal/session" + (f"?host={host}" if host else ""), local=True, Authorization=f"Bearer {token}")[0]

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
PROGRAM = {"redirect_uri": "http://127.0.0.1/cb", "resource": f"https://{AI}/mcp"}


def portal_process(servers, without):
    sys.path[:0] = [str(PIPE), str(ROOT / "usr/lib/mios")]
    import importlib.util
    from unittest import mock
    if not importlib.util.find_spec("smolagents"):      # the login does not use it, and the container has none
        sys.modules["smolagents"] = mock.MagicMock()
    import test_mios_portal
    from mios_pipe import auth, shared_login
    from mios_pipe.routing import portal
    shared_login.SERVERS[:] = json.loads(servers)
    ask = shared_login.ask
    if without == "save-after-reading":     # any server counts, also one that cannot save
        shared_login._SAVE = "SELECT 1"
    if without == "interrupted-saves-refused":
        connect = shared_login._connect

        async def deaf(server):
            conn = await connect(server)
            conn.warnings = type("Deaf", (list,), {"append": lambda *_: None})()
            return conn
        shared_login._connect = deaf
    if without == "shared-database":        # as today: every machine has its own
        shared_login.SERVERS[1:] = []
    if without == "single-step-code":       # a code is looked up first and deleted later
        async def ask(sql, params=None):
            if sql.startswith("DELETE FROM portal_code WHERE code_hash"):
                import asyncio
                found = await shared_login.ask(sql.replace("DELETE", "SELECT client_id, redirect_uri, resource, challenge, login, expires").split(" RETURNING")[0], params)
                await asyncio.sleep(1)
                await shared_login.ask(sql.split(" RETURNING")[0], params)
                return found
            return await shared_login.ask(sql, params)
    with test_mios_portal._LiveAgentPipe() as pipe:
        auth._db = ask
        if without != "random-tokens":      # the Portal drops the signature once the database is shared
            portal._PORTAL_SECRET = b""
        print("READY", json.dumps([pipe.local, pipe.tailnet]), flush=True)
        sys.stdin.read()


def start_machines(**more):
    """a is in charge; b and c hold copies and confirm its saves."""
    a, b, c = (Server(name) for name in NAMES)
    (TMP / "machines").write_text("".join((s.dir / "crt").read_text() for s in (a, b, c)))
    cables.update({(x.name, y.name): Cable(y.port) for x in (a, b, c) for y in (a, b, c) if x is not y})
    run("initdb", "-D", a.data, "-U", "postgres", "-A", "trust", "-E", "UTF8", "--locale", "C", "--wal-segsize", "4")
    a.configure(synchronous_standby_names="")
    a.start()
    a.psql("CREATE DATABASE mios", "postgres")
    subprocess.run(["psql", "-h", str(a.dir), "-p", str(a.port), "-U", "postgres", "-d", "mios", "-Xqf",
                    str(ROOT / "usr/share/mios/postgres/schema-init.sql")], capture_output=True)
    for name in NAMES:
        a.psql(f"CREATE ROLE {name} LOGIN REPLICATION; GRANT SELECT ON account TO {name};"
               f" GRANT SELECT, INSERT, UPDATE, DELETE ON portal_session, portal_client, portal_code TO {name}")
    a.psql("INSERT INTO account (name, kind, uid, is_admin, password_hash, meta) VALUES ('owner', 'user', 1000, true, 'x', NULL),"
           " ('anna', 'user', 2001, false, 'x', '{\"services\": [\"portal\", \"ai\"]}')")
    for copy in (b, c):
        copy.copy_of(a)
    a.configure(**more)
    a.psql("SELECT pg_reload_conf()")
    if more.get("synchronous_standby_names") != "":
        wait("the copies confirm saves", lambda: a.psql("SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'quorum'") == "2")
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

    anna = on_b.login("anna")
    check("a person PostgreSQL gives the Portal signs in", on_a.who(anna) == 200, anna)
    a.psql("UPDATE account SET enabled = false WHERE name = 'anna'")
    got = [p.who(anna) for p in (on_a, on_b)]
    check("a person who is switched off is refused on both machines at once", got == [401, 401], got)
    check("and cannot sign in again", on_a.login("anna") == on_b.login("anna") == 401)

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


def cut_off(a, b, c, on_a, on_b):
    token = on_a.login()
    check("before: the login works on both machines", [p.who(token) for p in (on_a, on_b)] == [200, 200])
    print("-- machine a is cut off; b and c go on")
    split("a")
    began = time.time()
    got = on_a.who(token)
    check("the cut-off machine refuses a login that is still fine", got == 503, got)
    print(f"   its answer took {time.time() - began:.0f} s")
    got = on_a.login()
    check("nobody can sign in there", got == 503, got)
    with concurrent.futures.ThreadPoolExecutor() as pool:
        answer = pool.submit(on_a.who, token)
        wait("the answer waits for a second machine", lambda: a.psql(
            "SELECT count(pg_cancel_backend(pid)) FROM pg_stat_activity WHERE wait_event = 'SyncRep'") != "0", 5)
        got = answer.result()
    check("an answer whose save was interrupted is refused", got == 503, got)
    b, c = take_over(b, c)
    check("the other machines know the login from before", on_b.who(token) == 200, on_b.who(token))
    on_b.ask("/portal/logout", Cookie=f"mios_portal={token}")
    later = on_b.login()
    check("a login that ends there", on_b.who(token) == 401)
    got = on_a.who(token)
    check("is refused on the cut-off machine as well", got == 503, got)

    print("-- machine a comes back and still believes that it is in charge")
    split("a", cut=False)
    check("its server still says it is", a.psql("SELECT pg_is_in_recovery()") == "f")
    got = [p.who(later) for p in (on_a, on_b)], [p.who(token) for p in (on_a, on_b)]
    check("its Portal uses the server that is", got == ([200, 200], [401, 401]), got)
    run("pg_ctl", "-D", a.data, "-m", "immediate", "stop")      # it joins again as a copy; its old data is kept
    shutil.move(a.data, a.dir / "before")
    a.copy_of(b)
    wait("both copies confirm saves", lambda: b.psql("SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'quorum'") == "2")
    return b, c


def crash(a, b, c, on_a, on_b):
    """a and c are copies; b is in charge."""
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
    new, _rest = take_over(a, c)
    got = [on_a.who(t) for t in answered]
    check("every login that was answered still works after another machine took over", answered and set(got) == {200},
          f"{len(got)} answered, {len(got) - got.count(200)} lost")
    print(f"   {len(answered)} logins")

    print("-- who may connect")
    link = Server.all["a"].link(new)
    for what, *change in (("another machine's certificate", "user=a", "user=c"), ("no encryption", "sslmode=verify-full", "sslmode=disable"),
                          ("no certificate", f"sslcert={TMP}/a/crt sslkey={TMP}/a/key", "sslcert=/none sslkey=/none")):
        done = subprocess.run(["psql", "-XAtc", "SELECT 1", link.replace(*change)], capture_output=True, text=True)
        check(f"a connection with {what} is refused", done.returncode == 2 and "FATAL" in done.stderr, done.stdout + done.stderr)
    check("the machine's own certificate is not", subprocess.run(["psql", "-XAtc", "SELECT 1", link], capture_output=True).returncode == 0)


# A protection that is taken away, and the check that must fail then.
WITHOUT = {
    "shared-database": "it continues on another machine",
    "random-tokens": "it continues on another machine",
    "single-step-code": "ten tries at once on both machines change a sign-in code for one token",
    "save-after-reading": "is refused on the cut-off machine as well",
    "interrupted-saves-refused": "an answer whose save was interrupted is refused",
    "confirmed-saves": "nobody can sign in there",
}


def test(without=""):
    a, b, c = start_machines(**({"synchronous_standby_names": ""} if without == "confirmed-saves" else {}))
    on_a, on_b = [p.ready() for p in [Portal("a", without), Portal("b", without)]]
    outage = without in ("save-after-reading", "interrupted-saves-refused", "confirmed-saves")
    if not outage:
        one_login(a, on_a, on_b)
    if outage or not without:
        b, c = cut_off(a, b, c, on_a, on_b)
    if not without:
        crash(a, b, c, on_a, on_b)


def main():
    if sys.argv[1:2] == ["--portal"]:
        return portal_process(*sys.argv[2:])
    if not shutil.which("initdb"):
        print("NOT RUN: there is no PostgreSQL server here. Use tests/with-postgres.sh")
        return 77
    if sys.argv[1:] == ["without"]:
        for protection, expected in WITHOUT.items():
            out = subprocess.run([sys.executable, __file__, protection], capture_output=True, text=True)
            lost = [line[7:] for line in out.stdout.splitlines() if line.startswith("[FAIL]")]
            check(f"without {protection}: \"{expected}\" fails", any(line.startswith(expected) for line in lost), out.stdout[-1500:] + out.stderr[-1500:])
        return bool(failed)
    try:
        test(*sys.argv[1:])
    finally:
        for server in Server.all.values():
            subprocess.run(["pg_ctl", "-D", str(server.data), "-m", "immediate", "stop"], capture_output=True)
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
