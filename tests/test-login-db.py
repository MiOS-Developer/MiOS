#!/usr/bin/env python3
# AI-hint: The login database on two machines, with real PostgreSQL servers and the programs a real machine runs: who is in charge, the copy, the takeover by command and the way back.
# AI-related: usr/share/mios/postgres/login-db.sh, usr/libexec/mios/db/mios-login-db.py, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, tests/fixtures/with-postgres.sh
"""usage: tests/fixtures/with-postgres.sh '$PY tests/test-login-db.py'"""

import atexit
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

if os.geteuid() == 0:  # as in CI; PostgreSQL refuses to run as root
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
ROOT = pathlib.Path(__file__).resolve().parent.parent
TMP = pathlib.Path(tempfile.mkdtemp(prefix="login-db-"))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)
LOGIN_DB, SERVER = (
    [str(ROOT / "tools/lib/miosd.sh"), "mios-login-db.py"],
    ROOT / "usr/share/mios/postgres/login-db.sh",
)
ADDRESS = {"a": "127.0.0.2", "b": "127.0.0.3"}
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


class Machine:
    def __init__(self, name):
        self.name, self.dir, self.on, self.proc = name, TMP / name, False, None
        self.dir.mkdir()
        (self.dir / "host.toml").write_text(
            f'[shared_login]\nmachine = "{name}"\nmachines = {{ {", ".join(f'{n} = "{a}"' for n, a in ADDRESS.items())} }}\n'
            f'[shared_login.settings]\nlisten_addresses = "{ADDRESS[name]}"\nshared_buffers = "16MB"\nmax_connections = "30"\n'
        )
        self.env = {
            **os.environ,
            "MIOS_HOST_TOML": str(self.dir / "host.toml"),
            "LOGIN_DIR": str(self.dir),
            "LOGIN_CHECK_S": "1",
        }
        self.log = open(self.dir / "log", "a")
        self.prepare()

    def prepare(self):
        subprocess.run([*LOGIN_DB, "server", self.dir, self.dir], env=self.env, check=True)

    def start(self):
        """As its service does: prepare, run, and again 1 second after it ended."""

        def service():
            while self.on:
                self.prepare()
                self.proc = subprocess.Popen(
                    ["bash", SERVER], env=self.env, stdout=self.log, stderr=self.log
                )
                self.proc.wait()
                time.sleep(1)

        self.on, self.thread = True, threading.Thread(target=service, daemon=True)
        self.thread.start()

    def stop(self, how=signal.SIGINT):
        self.on = False
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(how)
        self.thread.join()

    def run(self, *command, text=None):
        done = subprocess.run(
            ["bash", SERVER, *command], env=self.env, input=text, capture_output=True, text=True
        )
        return done.returncode, (done.stdout + done.stderr).strip()

    def sql(self, sql):
        done = subprocess.run(
            [
                "psql",
                "-h",
                self.dir / "server",
                "-p",
                port,
                "-U",
                "postgres",
                "-d",
                "login",
                "-XAtqc",
                sql,
            ],
            capture_output=True,
            text=True,
        )
        return done.stdout.strip() if done.returncode == 0 else f"error: {done.stderr.strip()}"

    def wait(self, sql, want):
        return wait(lambda: self.sql(sql) == want)

    def add(self, login):
        return self.sql(
            f"INSERT INTO portal_session VALUES ('{login}', '{login}', '', 'user', 'x', 1)"
        )


def processes(machine):
    """The PostgreSQL server of a machine and everything it started."""
    top = int((machine.dir / "server/data/postmaster.pid").read_text().split()[0])
    children = subprocess.run(
        ["pgrep", "-P", str(top)], capture_output=True, text=True
    ).stdout.split()
    return [top, *map(int, children)]


def wait(until, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        if until():
            return True
        time.sleep(0.2)
    return False


COPY, LOGINS = (
    "SELECT pg_is_in_recovery()",
    "SELECT string_agg(id, ' ' ORDER BY id) FROM portal_session",
)


def portal(machine, other):
    """The Portal's own code, with the key as systemd hands it over. Nobody else of the same account may get it from there."""
    code = f"""
import asyncio, os, subprocess, sys
sys.path[:0] = [{str(ROOT / "usr/lib/mios/agent-pipe")!r}, {str(ROOT / "usr/lib/mios")!r}]
from mios_pipe import shared_login
import mios_toml
links = shared_login.pg.mios_db_login.shared(mios_toml.derive_ports(mios_toml.base_view()), {str(machine.dir)!r})
shared_login.SERVERS[:] = [links[{other.name!r}]]
before = asyncio.run(shared_login.ask("SELECT 1 AS one"))
shared_login.take_key(os.open({str(machine.dir / "key")!r}, os.O_RDONLY))
print(before, asyncio.run(shared_login.ask("SELECT name FROM account")))
key = shared_login._key["sslkey"].replace("self", str(os.getpid()))
print(subprocess.run(["cat", key], capture_output=True, text=True).stderr)
"""
    return subprocess.run(
        [sys.executable, "-c", code], env=machine.env, capture_output=True, text=True
    )


def main():
    global port
    if not shutil.which("initdb"):
        print("NOT RUN: there is no PostgreSQL server here. Use tests/fixtures/with-postgres.sh")
        return 77
    built = subprocess.run([*LOGIN_DB, "first-account"], input="", capture_output=True, text=True)
    if built.returncode == 127:
        print(f"NOT RUN: {built.stderr.strip()}")
        return 77
    import mios_toml

    port = str(mios_toml.derive_ports(mios_toml.base_view())["ports"]["login_db"])
    a, b = Machine("a"), Machine("b")
    for one, other in ((a, b), (b, a)):
        shutil.copy(one.dir / "crt", other.dir / "known" / f"{one.name}.crt")
    check("nobody else reads the key", (a.dir / "key").stat().st_mode & 0o777 == 0o600)
    vote = subprocess.run(
        [*LOGIN_DB, "vote", a.dir, a.dir], env=a.env, capture_output=True, text=True
    )
    check(
        "two machines stay in script mode: no Patroni, no vote",
        not (a.dir / "patroni.yml").exists()
        and vote.returncode == 1
        and not (a.dir / "vote.yml").exists(),
        vote.stderr,
    )

    print("-- the first start")
    b.start()
    check(
        "a machine alone makes no database of its own",
        wait(lambda: "No machine is in charge" in (b.dir / "log").read_text())
        and not (b.dir / "server/data").exists(),
    )
    first = subprocess.run(
        [*LOGIN_DB, "first-account"],
        env=a.env,
        input="$6$salt$hash",
        capture_output=True,
        text=True,
    ).stdout
    (a.dir / "server/first.sql").write_text(first)
    a.start()
    check(
        "the machine with the first people makes it",
        a.wait("SELECT count(*) FROM account WHERE uid = 1000", "1"),
        (a.dir / "log").read_text()[-2000:],
    )
    check("their password hashes do not stay in a file", not (a.dir / "server/first.sql").exists())
    check(
        "the other one copies it by itself", b.wait(COPY, "t"), (b.dir / "log").read_text()[-2000:]
    )
    a.add("one")
    check("what is saved there arrives here", b.wait(LOGINS, "one"), b.sql(LOGINS))
    check(
        "the copy says so",
        wait(lambda: "up to date" in b.run("status")[1]) and "In charge" in a.run("status")[1],
        (a.run("status"), b.run("status")),
    )
    check("a copy cannot change anything", "read-only" in b.add("x"))
    got = a.run("password", "user", text="$6$new$hash\n"), a.run("password", "user", text="plain")
    check(
        "the owner sets a password, and only a hash is one",
        got[0][0] == 0
        and got[1][0] != 0
        and a.sql("SELECT password_hash FROM account") == "$6$new$hash",
        got,
    )

    print("-- the Portal's key")
    got = portal(b, a)
    check(
        "the Portal signs in with the key that systemd hands over, and not without",
        "None [{'name': " in got.stdout,
        got.stdout + got.stderr,
    )
    check(
        "another program of its account cannot take the key from it",
        "Permission denied" in got.stdout,
        got.stdout,
    )

    print("-- the takeover")
    got = b.run("takeover")
    check(
        "it is refused while the other machine is in charge",
        got[0] == 1 and "still in charge" in got[1] and b.sql(COPY) == "t",
        got,
    )
    a.stop()
    got = b.run("takeover")
    check("it works when the other machine is off", got[0] == 0 and b.sql(COPY) == "f", got)
    b.add("two")
    a.start()
    check(
        "the old server comes back as a copy",
        a.wait(COPY, "t") and a.wait(LOGINS, "one two"),
        (a.sql(LOGINS), (a.dir / "log").read_text()[-2000:]),
    )
    check("what it had is kept", (a.dir / "server/before").exists())
    b.stop(signal.SIGQUIT)
    got = a.run("takeover")
    b.start()
    check(
        "and back again, after a crash",
        got[0] == 0 and b.wait(COPY, "t") and a.sql(COPY) == "f",
        got,
    )

    print("-- a machine that only lost its network")
    others = (b.dir / "others").read_text()
    (b.dir / "others").write_text("")  # b cannot see that a still works
    got = b.run("takeover")
    (b.dir / "others").write_text(others)
    check(
        "the old server steps back when it sees the new one",
        got[0] == 0 and a.wait(COPY, "t") and b.sql(COPY) == "f",
        (got, a.sql(COPY)),
    )
    b.add("three")
    check("and follows it", a.wait(LOGINS, "one three two"), a.sql(LOGINS))

    print("-- a copy left behind while the server restarts")
    # b is in charge and a is its copy. The copy stands still while b moves on, throws its old WAL away and restarts:
    # when the copy goes on, the piece it asks for is gone (as on b550 on Dec 12), and it must make itself anew.
    frozen = processes(a)
    for pid in frozen:
        os.kill(pid, signal.SIGSTOP)
    b.add("four")
    for _ in range(3):
        b.sql("SELECT pg_switch_wal()")
        b.add(f"pad{_}")
        b.sql("CHECKPOINT")
    b.stop()
    b.start()
    check("the server in charge is back", b.wait(COPY, "f"), (b.dir / "log").read_text()[-2000:])
    for pid in frozen:
        os.kill(pid, signal.SIGCONT)
    check(
        "the piece the copy needs is gone from the server",
        wait(lambda: "has already been removed" in (b.dir / "log").read_text()),
        (b.dir / "log").read_text()[-2000:],
    )
    check(
        "the copy makes itself anew and catches up",
        a.wait(LOGINS, "four one pad0 pad1 pad2 three two") and a.sql(COPY) == "t",
        (a.sql(LOGINS), (a.dir / "log").read_text()[-2000:]),
    )

    print("-- a lost disk")
    a.stop()
    b.stop()
    shutil.rmtree(a.dir / "server/data")
    a.start()
    time.sleep(4)
    check("the machine does not start an empty database", not (a.dir / "server/data").exists())
    b.start()
    check(
        "it copies the other one's when that is back",
        a.wait(LOGINS, "four one pad0 pad1 pad2 three two"),
        a.sql(LOGINS),
    )
    for machine in (a, b):
        machine.stop()
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
