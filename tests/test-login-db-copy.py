#!/usr/bin/env python3
# AI-hint: mios-pgvector-copy against a real login database: a machine's nightly dumps go in and come back byte for byte, only the last [pgvector].copies stay, a machine can change only its own copies but read every one, and nothing happens without shared machines.
# AI-related: usr/libexec/mios/db/mios-pgvector-copy.py, usr/share/mios/mios.toml [pgvector], [shared_login], usr/share/mios/postgres/login-db.sh, tests/fixtures/with-postgres.sh
"""Needs psycopg2, so it runs in the login database's own image:

    MIOS_TEST_PG_IMAGE=localhost/mios-login-db MIOS_TEST_PY_IMAGE=localhost/mios-login-db \\
        tests/fixtures/with-postgres.sh '$PY tests/test-login-db-copy.py'
"""
import atexit
import concurrent.futures
import hashlib
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time

if os.geteuid() == 0:       # as in CI; PostgreSQL refuses to run as root
    os.setgroups([])
    os.setgid(65534)
    os.setuid(65534)
ROOT = pathlib.Path(__file__).resolve().parent.parent
TMP = pathlib.Path(tempfile.mkdtemp(prefix="login-db-copy-"))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)
LOGIN_DB, SERVER = ROOT / "usr/libexec/mios/db/mios-login-db.py", ROOT / "usr/share/mios/postgres/login-db.sh"
COPY = ROOT / "usr/libexec/mios/db/mios-pgvector-copy.py"
ADDRESS = {"a": "127.0.0.2", "b": "127.0.0.3"}
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {str(detail)[-2000:]}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


def wait(until, seconds=120):
    end = time.time() + seconds
    while time.time() < end:
        if until():
            return True
        time.sleep(0.5)
    return False


class Machine:
    def __init__(self, name):
        self.name, self.dir = name, TMP / name
        self.backups = self.dir / "backups"
        self.backups.mkdir(parents=True)
        pairs = ", ".join(f'{n} = "{a}"' for n, a in ADDRESS.items())
        (self.dir / "host.toml").write_text(
            f'[shared_login]\nmachine = "{name}"\nmachines = {{ {pairs} }}\n'
            # The machine reaches its own server at 127.0.0.1 (mios_db_login.shared), the others at its address.
            f'[shared_login.settings]\nlisten_addresses = "127.0.0.1,{ADDRESS[name]}"\nshared_buffers = "16MB"\nmax_connections = "30"\n'
            f'[pgvector]\nbackup_dir = "{self.backups}"\ncopies = 2\n')
        self.env = {**os.environ, "MIOS_HOST_TOML": str(self.dir / "host.toml"), "LOGIN_DIR": str(self.dir), "LOGIN_CHECK_S": "1",
                    "MIOS_LOGIN_FOLDER": str(self.dir)}
        subprocess.run([sys.executable, LOGIN_DB, "certificate", self.dir, name], env=self.env, check=True)
        (self.dir / "known").mkdir()

    def prepare(self):
        subprocess.run([sys.executable, LOGIN_DB, "server", self.dir, self.dir], env=self.env, check=True, capture_output=True)

    def copy(self, *args, env=None):
        done = subprocess.run([sys.executable, COPY, *args], env=env or self.env, capture_output=True, text=True, cwd=self.dir)
        return done.returncode, (done.stdout + done.stderr).strip()

    def night(self, stamp):
        """What mios-pgvector-backup.service leaves behind: one gzip'd dump with its time in the name."""
        data = os.urandom(200_000)
        (self.backups / f"mios-pgvector-{stamp}.sql.gz").write_bytes(data)
        return data

    def sql(self, sql):
        done = subprocess.run(["psql", "-h", self.dir / "server", "-p", "8610", "-U", "postgres", "-d", "login", "-XAtqc", sql],
                              capture_output=True, text=True)
        return done.stdout.strip() if done.returncode == 0 else f"error: {done.stderr.strip()}"

    def as_machine(self, sql):
        """The same SQL as this machine, signed in with its certificate, at the server of a."""
        import psycopg2
        link = f"host=a hostaddr={ADDRESS['a']} port=8610 dbname=login user={self.name} sslmode=verify-full " \
               f"sslcert={self.dir}/crt sslrootcert={self.dir}/machines sslkey={self.dir}/key"
        conn = psycopg2.connect(link)
        try:
            with conn, conn.cursor() as cur:
                cur.execute(sql)
                return cur.rowcount
        except psycopg2.Error as e:
            return f"error: {e.pgerror or e}"
        finally:
            conn.close()


def main():
    if not shutil.which("initdb"):
        print("NOT RUN: there is no PostgreSQL server here. Use tests/fixtures/with-postgres.sh")
        return 77
    try:
        import psycopg2  # noqa: F401
    except ImportError:
        print("NOT RUN: psycopg2 is missing. Use the login database's image, see the top of this file.")
        return 77
    a, b = Machine("a"), Machine("b")
    for one, other in ((a, b), (b, a)):
        shutil.copy(one.dir / "crt", other.dir / "known" / f"{one.name}.crt")
    a.prepare()
    b.prepare()
    (a.dir / "server/first.sql").write_text(subprocess.run([sys.executable, LOGIN_DB, "first-account"], env=a.env, input="$6$salt$hash",
                                                           capture_output=True, text=True).stdout)
    on = [True]

    def service():
        while on[0]:
            a.proc = subprocess.Popen(["bash", SERVER], env=a.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            a.proc.wait()
            time.sleep(1)
    threading.Thread(target=service, daemon=True).start()
    check("the login database runs, with a role for each machine",
          wait(lambda: a.sql("SELECT count(*) FROM pg_roles WHERE rolname IN ('a', 'b')") == "2"), a.sql("SELECT 1"))

    print("-- a machine's dumps")
    code, out = a.copy("store")
    check("without a dump it says so and stores nothing", code == 0 and "no dump" in out and a.sql("SELECT count(*) FROM machine_copy") == "0", out)
    nights = {stamp: a.night(stamp) for stamp in ("20261201T003000Z", "20261202T003000Z")}
    code, out = a.copy("store")
    check("the newest dump is stored", code == 0 and a.sql("SELECT machine, taken FROM machine_copy") == "a|2026-12-02 00:30:00+00", (out, a.sql("SELECT machine, taken FROM machine_copy")))
    (a.backups / ".mios-pgvector-20261203T003000Z.sql.partial").write_bytes(b"half")
    code, out = a.copy("store")
    check("a dump that is not finished is not taken, and none twice", code == 0 and "was stored before" in out
          and a.sql("SELECT count(*) FROM machine_copy") == "1", out)
    for stamp in ("20261203T003000Z", "20261204T003000Z"):
        nights[stamp] = a.night(stamp)
        code, out = a.copy("store")
    check("only the last [pgvector].copies stay", a.sql("SELECT string_agg(to_char(taken AT TIME ZONE 'UTC', 'DD'), ' ' ORDER BY taken) FROM machine_copy") == "03 04",
          (out, a.sql("SELECT taken FROM machine_copy")))

    print("-- back to a file")
    code, out = a.copy("restore", "a")
    newest = a.dir / "a-mios-pgvector-20261204T003000Z.sql.gz"
    check("the newest copy comes back byte for byte", code == 0 and newest.read_bytes() == nights["20261204T003000Z"], out)
    check("only the owner reads the file", newest.stat().st_mode & 0o077 == 0)
    code, out = a.copy("restore", "a", "20261203T003000Z", str(TMP / "older"))
    check("and an older one by its time", code == 0 and (TMP / "older").read_bytes() == nights["20261203T003000Z"], out)
    code, out = a.copy("restore", "a", "20261201T003000Z", str(TMP / "gone"))
    check("one that was removed is not there", code != 0 and not (TMP / "gone").exists(), out)
    code, out = a.copy("restore", "a")
    check("an existing file is never overwritten", code != 0 and newest.read_bytes() == nights["20261204T003000Z"], out)

    print("-- another machine")
    mine = b.night("20261204T010000Z")
    code, out = b.copy("store")
    check("b stores its own copy through the server of a", code == 0 and a.sql("SELECT count(*) FROM machine_copy WHERE machine = 'b'") == "1", out)
    code, out = b.copy("restore", "a", "20261204T003000Z", str(TMP / "from-b"))
    check("and can read a's to restore it", code == 0 and (TMP / "from-b").read_bytes() == nights["20261204T003000Z"], out)
    check("but cannot remove a's copies", b.as_machine("DELETE FROM machine_copy WHERE machine = 'a'") == 0
          and a.sql("SELECT count(*) FROM machine_copy WHERE machine = 'a'") == "2")
    check("nor add one in a's name", str(b.as_machine("INSERT INTO machine_copy VALUES ('a', now(), '\\x00')")).startswith("error")
          and a.sql("SELECT count(*) FROM machine_copy WHERE machine = 'a'") == "2")
    check("nor change one", str(b.as_machine("UPDATE machine_copy SET dump = '\\x00' WHERE machine = 'b'")).startswith("error"))
    code, out = b.copy("list")
    check("list shows every machine's copies", code == 0 and out.count("\n") == 2 and f"{len(mine)} bytes" in out, out)

    print("-- no shared machines")
    alone = TMP / "alone.toml"
    alone.write_text(f'[pgvector]\nbackup_dir = "{a.backups}"\n')
    a.night("20261205T003000Z")
    code, out = a.copy("store", env={**a.env, "MIOS_HOST_TOML": str(alone)})
    check("without [shared_login].machines nothing happens", code == 0 and "is empty" in out
          and a.sql("SELECT count(*) FROM machine_copy WHERE machine = 'a'") == "2", out)

    print("-- legacy bytea and transactional chunk storage")
    again = subprocess.run(["psql", "-h", a.dir / "server", "-p", "8610", "-U", "postgres", "-d", "login",
                            "-Xqv", "ON_ERROR_STOP=1", "-f", a.dir / "machines.sql"], capture_output=True)
    check("reapplying the shared login migration preserves the existing copies",
          again.returncode == 0 and a.sql("SELECT count(*) FROM machine_copy") == "3")
    old = os.urandom(2 * 1024 * 1024 + 31)
    with psycopg2.connect(host=str(a.dir / "server"), port=8610, dbname="login", user="postgres") as db, db.cursor() as c:
        c.execute("INSERT INTO machine_copy(machine,taken,dump) VALUES ('a','2026-11-01 UTC',%s)", (old,))
    db.close()
    code, out = b.copy("restore", "a", "20261101T000000Z", str(TMP / "legacy"))
    check("old bytea is streamed by its exact UTC identity", code == 0 and (TMP / "legacy").read_bytes() == old, out)
    a.sql("DELETE FROM machine_copy WHERE taken='2026-11-01 UTC'")
    stamp = "20261206T003000Z"
    source = a.backups / f"mios-pgvector-{stamp}.sql.gz"
    with source.open("xb") as f:
        for _ in range(160):
            f.write(os.urandom(1024 * 1024))
        f.write(b"last piece")
    def limited(machine, *args):
        return subprocess.run(["prlimit", "--as=150994944", "--", sys.executable, COPY, *args], env=machine.env,
                              cwd=machine.dir, capture_output=True, text=True, timeout=150)
    where = "machine='a' AND taken='2026-12-06 00:30 UTC'"
    check("interrupt trigger installed", a.sql("""
        CREATE FUNCTION interrupt_copy() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'interrupted'; END $$;
        CREATE TRIGGER interrupt_copy BEFORE INSERT ON machine_copy_chunk FOR EACH ROW
        WHEN (NEW.ordinal=2) EXECUTE FUNCTION interrupt_copy()""") == "")
    broken = limited(a, "store")
    check("interruption rolls back manifest and chunks and preserves both prior copies",
          broken.returncode != 0 and "interrupted" in broken.stderr
          and a.sql("SELECT count(*) FROM machine_copy WHERE machine='a'") == "2"
          and a.sql("SELECT count(*) FROM machine_copy_chunk WHERE " + where) == "0", broken.stderr[-300:])
    a.sql("DROP TRIGGER interrupt_copy ON machine_copy_chunk; DROP FUNCTION interrupt_copy()")
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        jobs = [pool.submit(limited, a, "store") for _ in range(2)]
        runs = [job.result() for job in jobs]
    check("concurrent 160 MiB writers under 144 MiB each publish once",
          all(r.returncode == 0 for r in runs) and sum("was stored before" in r.stdout for r in runs) == 1
          and a.sql("SELECT count(*) FROM machine_copy_chunk WHERE " + where) == "161",
          [r.stderr[-300:] for r in runs])
    check("retention cascades only for this machine", a.sql("SELECT count(*) FROM machine_copy WHERE machine='a'") == "2"
          and a.sql("SELECT count(*) FROM machine_copy_chunk WHERE machine='a' AND taken='2026-12-03 00:30 UTC'") == "0"
          and a.sql("SELECT count(*) FROM machine_copy_chunk WHERE machine='b'") == "1")
    check("a peer cannot append chunks to another machine", str(b.as_machine(
        "INSERT INTO machine_copy_chunk VALUES ('a','2026-12-06 00:30 UTC',161,'bad')")).startswith("error"))
    target = TMP / "large"
    restored = limited(b, "restore", "a", stamp, str(target))
    def digest(f):
        with f.open("rb") as data:
            return hashlib.file_digest(data, "sha256").hexdigest()
    check("bounded cross-machine restore, exact total and SHA, private result",
          restored.returncode == 0 and digest(source) == digest(target) and target.stat().st_mode & 0o777 == 0o600,
          restored.stderr[-300:])
    with source.open("r+b") as f:
        first = f.read(1)
        f.seek(0)
        f.write(bytes([first[0] ^ 1]))
    check("same identity with different content is refused", limited(a, "store").returncode != 0)
    a.sql("UPDATE machine_copy_chunk SET payload=set_byte(payload,0,get_byte(payload,0)#1) WHERE ordinal=0 AND " + where)
    hidden = TMP / "corrupt"
    check("a changed chunk never publishes a restore", limited(b, "restore", "a", stamp, str(hidden)).returncode != 0
          and not hidden.exists())

    on[0] = False
    a.proc.terminate()
    a.proc.wait()
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
