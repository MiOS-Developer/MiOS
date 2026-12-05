#!/usr/bin/env python3
# AI-hint: The login database on three machines with Patroni and the etcd vote, against real servers: what mios-login-db.py writes at two and at three voters, the switch from script mode to Patroni on the same data, confirmed saves, the takeover by command and an old server that comes back.
# AI-related: usr/share/mios/postgres/login-db.sh, usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml [shared_login], [ports.categories.login], usr/share/mios/login-db/Containerfile, tests/fixtures/with-postgres.sh
"""Needs Patroni and etcd, so it runs in the login database's own image:

    MIOS_TEST_PG_IMAGE=localhost/mios-login-db MIOS_TEST_PY_IMAGE=localhost/mios-login-db \\
    MIOS_TEST_ETCD_IMAGE=<[image.sidecars].etcd> MIOS_TEST_HOSTS="a=127.0.0.2 b=127.0.0.3 c=127.0.0.4" \\
        tests/fixtures/with-postgres.sh '$PY tests/test-login-db-patroni.py'

Without them only the files are checked, and the servers are reported NOT RUN.
"""
import atexit
import importlib.util
import json
import os
import pathlib
import shutil
import signal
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
TMP = pathlib.Path(tempfile.mkdtemp(prefix="login-db-patroni-"))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)
PROGRAM, SERVER = ROOT / "usr/libexec/mios/db/mios-login-db.py", ROOT / "usr/share/mios/postgres/login-db.sh"
ADDRESS = {"a": "127.0.0.2", "b": "127.0.0.3", "c": "127.0.0.4"}
# `ip -j -4 addr show` of a test machine: its tailnet address on tailscale0
TAILNET_LINKS = json.dumps([{"ifname": "tailscale0", "addr_info": [{"local": a} for a in ADDRESS.values()]}])


def vendor_interface():
    import tomllib
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["shared_login"]["interface"]
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
failed = []
spec = importlib.util.spec_from_file_location("login_db", PROGRAM)
login_db = importlib.util.module_from_spec(spec)
spec.loader.exec_module(login_db)
import mios_toml  # noqa: E402


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {str(detail)[-3000:]}" if not ok else ""), flush=True)
    failed.extend([] if ok else [name])


def wait(until, seconds=150):
    end = time.time() + seconds
    while time.time() < end:
        if until():
            return True
        time.sleep(0.5)
    return False


def toml_list(names):
    return "[" + ", ".join(f'"{n}"' for n in names) + "]"


def host_toml(me, cluster, machines=ADDRESS, takeover="command", extra=""):
    pairs = ", ".join(f'{n} = "{a}"' for n, a in machines.items())
    address = machines.get(me, "127.0.0.9")
    return (f'[network]\nloopback = "{address}"\n'          # each test machine has its own address for "loopback"
            f'[k3s]\nmachines = {toml_list(cluster)}\n'
            f'[shared_login]\nmachine = "{me}"\nmachines = {{ {pairs} }}\ntakeover = "{takeover}"\n'
            f'[shared_login.settings]\nlisten_addresses = "{address}"\nshared_buffers = "16MB"\nmax_connections = "30"\n'
            # Slower than on real machines: the test shares two cores with everything else on its machine.
            f'[shared_login.vote]\nheartbeat_ms = 1000\nelection_ms = 10000\n'
            f'[shared_login.patroni]\nttl = 30\nloop_wait = 3\nretry_timeout = 10\n{extra}')


def view_of(text):
    path = TMP / f"view-{abs(hash(text))}.toml"
    path.write_text(text)
    old = os.environ.get("MIOS_HOST_TOML")
    os.environ["MIOS_HOST_TOML"] = str(path)
    try:
        return mios_toml.derive_ports(mios_toml.base_view())
    finally:
        os.environ.pop("MIOS_HOST_TOML") if old is None else os.environ.update(MIOS_HOST_TOML=old)


def files():
    """What mios-login-db.py writes, without any server."""
    print("-- the files at two and at three voters")
    ports = view_of(host_toml("a", []))["ports"]
    check("the new ports have their own band, outside the retired numbers",
          [ports[k] for k in ("login_db_api", "login_db_vote", "login_db_vote_peer")] == [8660, 8670, 8680]
          and not {8660, 8670, 8680} & set(view_of(host_toml("a", []))["docs"]["retired_ports"]))
    two = view_of(host_toml("a", ["a", "b"]))
    three = view_of(host_toml("a", ["a", "b", "c", "d"]))
    check("two machines in [k3s] have no vote", login_db.voters(two) == [] and login_db.vote_settings(two) is None)
    check("with three, the first three vote", login_db.voters(three) == ["a", "b", "c"])
    check("a machine of [k3s] that does not hold the login database means no vote",
          login_db.voters(view_of(host_toml("a", ["a", "b", "x"]))) == [])
    check("the fourth machine does not vote", login_db.vote_settings(view_of(host_toml("d", ["a", "b", "c", "d"]))) is None)

    config = json.loads(login_db.patroni(three, "/login", watchdog="/nonexistent"))
    dcs = config["bootstrap"]["dcs"]
    check("Patroni keeps every confirmed save", (dcs["synchronous_mode"], dcs["synchronous_mode_strict"],
          dcs["synchronous_node_count"], dcs["failsafe_mode"]) == (True, True, 1, False), dcs)
    check("Patroni asks the three voters, with the machines' certificates",
          config["etcd3"]["hosts"] == ["a:8670", "b:8670", "c:8670"] and config["etcd3"]["protocol"] == "https"
          and config["etcd3"]["cert"] == "/login/crt" and config["etcd3"]["cacert"] == "/login/machines", config["etcd3"])
    check("its API listens on the tailnet address and asks for a machine's certificate",
          config["restapi"]["listen"] == "127.0.0.2:8660" and config["restapi"]["verify_client"] == "required"
          and config["restapi"]["connect_address"] == "a:8660", config["restapi"])
    check("it runs on the same data folder and settings as script mode",
          config["postgresql"]["data_dir"] == "/login/server/data" and config["postgresql"]["custom_conf"] == "/login/postgresql.conf"
          and config["postgresql"]["listen"] == "127.0.0.2:8610", config["postgresql"])
    check("it never makes a new database", config["bootstrap"]["method"] == "mios_never"
          and config["bootstrap"]["mios_never"]["command"] == "false")
    check("copies take over only by command", config["tags"] == {"nofailover": True})
    automatic = json.loads(login_db.patroni(view_of(host_toml("a", ["a", "b", "c"], takeover="automatic")), "/login", "/nonexistent"))
    check("and by themselves with takeover = automatic", automatic["tags"] == {"nofailover": False})
    check("no watchdog where the machine has none", config["watchdog"]["mode"] == "off")
    (TMP / "watchdog").touch()
    check("Patroni uses the watchdog where there is one",
          json.loads(login_db.patroni(three, "/login", str(TMP / "watchdog")))["watchdog"]["mode"] == "automatic")
    for rule, value in (("synchronous_mode_strict", "false"), ("synchronous_node_count", "2"), ("failsafe_mode", "true")):
        loose = view_of(host_toml("a", ["a", "b", "c"], extra=f"{rule} = {value}\n"))
        try:
            login_db.patroni(loose, "/login")
            refused = False
        except SystemExit as e:
            refused = rule in str(e)
        check(f"a patroni.yml with {rule} = {value} is refused", refused)

    vote = json.loads(login_db.vote_settings(three, "/login"))
    check("the vote is a static cluster of the three, with TLS for clients and peers",
          vote["initial-cluster"] == "a=https://a:8680,b=https://b:8680,c=https://c:8680" and vote["data-dir"] == "/login/vote"
          and vote["client-transport-security"]["client-cert-auth"] and vote["peer-transport-security"]["trusted-ca-file"] == "/login/machines",
          vote)
    real = view_of(host_toml("a", ["a", "b", "c"]).replace('loopback = "127.0.0.2"', 'loopback = "127.0.0.1"'))
    check("it listens on the tailnet address and loopback",
          json.loads(login_db.vote_settings(real))["listen-client-urls"] == "https://127.0.0.2:8670,https://127.0.0.1:8670")
    check("the names of the machines are their tailnet addresses",
          "127.0.0.3 b\n" in login_db.hosts(three) and login_db.hosts(three).startswith("127.0.0.2 localhost\n"))

    print("-- the containers")
    quadlets = ROOT / "usr/share/containers/systemd"
    vote_unit = (quadlets / "mios-login-vote.container").read_text() if (quadlets / "mios-login-vote.container").exists() else ""
    db_unit = (quadlets / "mios-login-db.container").read_text()
    sidecars = mios_toml.base_view()["image"]["sidecars"]
    level = next((l for l in db_unit.splitlines() if l.startswith("PodmanArgs=--security-opt=label=level:")), "missing")
    check("the vote runs etcd from [image.sidecars] on the host network, only where `vote` says so",
          f"Image={sidecars['etcd']}\n" in vote_unit and "Network=host\n" in vote_unit
          and "ExecCondition=/usr/bin/python3 /usr/libexec/mios/db/mios-login-db.py vote\n" in vote_unit
          and "Exec=/usr/local/bin/etcd --config-file /login/vote.yml\n" in vote_unit and "User=826\n" in vote_unit, vote_unit)
    check("both containers know the machines' names and share the folder's SELinux level",
          all("Volume=/var/lib/mios/login/hosts:/etc/hosts:ro\n" in u and level + "\n" in u for u in (vote_unit, db_unit)), level)
    check("the login database runs its own image", f"Image={sidecars['login_db']}\n" in db_unit
          and sidecars["login_db"].startswith("localhost/mios-login-db"), db_unit)

    print("-- the firewall")
    check("the login database finds its tailnet interface by itself", vendor_interface() == "")
    for ipset in (True, False):
        calls, rules = [], {"": ['rule family="ipv4" source address="100.64.0.9" port port="8610" protocol="tcp" accept',
                                 'rule family="ipv4" source address="10.0.0.1" port port="22" protocol="tcp" accept']}

        def run(cmd, **_kw):
            if cmd[0] == "ip":      # [shared_login].interface "": the interface that holds the machine's tailnet address
                return subprocess.CompletedProcess(cmd, 0, TAILNET_LINKS, "")
            calls.append(cmd[1:])
            out = ""
            if cmd[1:] == ["--get-zone-of-interface=tailscale0"]:
                out = "tailnet\n"
            elif cmd[-1] == "--list-rich-rules":
                out = "\n".join(rules[""])
            fails = cmd[1].startswith("--info-ipset") and not ipset
            return subprocess.CompletedProcess(cmd, 1 if fails else 0, out, "")
        old = login_db.shutil.which
        login_db.shutil.which = lambda name: "/fake/" + name
        try:
            login_db.firewall(three, run)
        finally:
            login_db.shutil.which = old
        added = sorted(c[-1].split("=", 1)[1] for c in calls if c[-1].startswith("--add-rich-rule") and "--permanent" not in c)
        removed = [c[-1] for c in calls if c[-1].startswith("--remove-rich-rule") and "--permanent" not in c]
        source = 'ipset="mios-cluster"' if ipset else 'address="127.0.0.2"'
        check(f"a voter opens the database, its API and the vote only to {'the ipset' if ipset else 'the machines without the ipset'}",
              len(added) == (4 if ipset else 12) and all(source in r or not ipset for r in added)
              and {r.split('port="')[1].split('"')[0] for r in added} == {"8610", "8660", "8670", "8680"}, added)
        check("an old rule of these ports goes, others stay", len(removed) == 1 and "100.64.0.9" in removed[0]
              and not any('port="22"' in r for r in removed), removed)
    calls.clear()
    login_db.shutil.which, old = (lambda name: "/fake/" + name), login_db.shutil.which
    try:
        login_db.firewall(two, run)
    finally:
        login_db.shutil.which = old
    check("below three voters only the database's own port opens",
          {c[-1].split('port port="')[1][:4] for c in calls if c[-1].startswith("--add")} == {"8610"})

    # mios-k3s ships the ipset on every machine and fills it from [k3s].machines alone. A login machine that is
    # not in that list (here c, and both machines while [k3s].machines is empty) is let in by its own address.
    for cluster in (["a", "b"], []):
        calls.clear()

        def with_ipset(cmd, **_kw):
            if cmd[0] == "ip":
                return subprocess.CompletedProcess(cmd, 0, TAILNET_LINKS, "")
            calls.append(cmd[1:])
            out = "tailnet\n" if cmd[1:] == ["--get-zone-of-interface=tailscale0"] else ""
            return subprocess.CompletedProcess(cmd, 0, out, "")
        login_db.shutil.which, old = (lambda name: "/fake/" + name), login_db.shutil.which
        try:
            login_db.firewall(view_of(host_toml("a", cluster)), with_ipset)
        finally:
            login_db.shutil.which = old
        added = [c[-1] for c in calls if c[-1].startswith("--add-rich-rule") and "--permanent" not in c]
        check(f"with [k3s].machines = {cluster} the login machines are let in by address, not by the ipset",
              added and not any("ipset=" in r for r in added)
              and {r.split('address="')[1].split('"')[0] for r in added} == set(ADDRESS.values()), added)


class Machine:
    def __init__(self, name, cluster):
        self.name, self.dir, self.on, self.proc, self.vote = name, TMP / name, False, None, None
        self.dir.mkdir()
        # etcd checks that a peer connects from an address of its name. On a tailnet that is its tailnet address; here
        # every connection between the test's machines comes from 127.0.0.1, so their certificates name that too.
        subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2",
                        "-subj", f"/CN={name}", "-addext", f"subjectAltName=DNS:{name},IP:127.0.0.1", "-addext",
                        "basicConstraints=critical,CA:FALSE", "-keyout", self.dir / "key", "-out", self.dir / "crt"],
                       check=True, capture_output=True)
        (self.dir / "key").chmod(0o600)
        self.settings(cluster)
        self.env = {**os.environ, "MIOS_HOST_TOML": str(self.dir / "host.toml"), "LOGIN_DIR": str(self.dir), "LOGIN_CHECK_S": "1"}
        self.log = open(self.dir / "log", "a")
        self.votelog = open(self.dir / "vote.log", "a")
        self.prepare()

    def settings(self, cluster, takeover="command"):
        (self.dir / "host.toml").write_text(host_toml(self.name, cluster, takeover=takeover))

    def prepare(self):
        subprocess.run([sys.executable, PROGRAM, "server", self.dir, self.dir], env=self.env, check=True, stdout=self.log)

    def start(self):
        """As its service does: prepare, run, and again some seconds after it ended."""
        def service():
            while self.on:
                self.prepare()
                self.proc = subprocess.Popen(["bash", SERVER], env=self.env, stdout=self.log, stderr=self.log)
                self.proc.wait()
                time.sleep(5)
        self.on, self.thread = True, threading.Thread(target=service, daemon=True)
        self.thread.start()

    def stop(self, how=signal.SIGTERM):
        self.on = False
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(how)
        self.thread.join()

    def start_vote(self):
        done = subprocess.run([sys.executable, PROGRAM, "vote", self.dir, self.dir], env=self.env, capture_output=True, text=True)
        if done.returncode == 0:
            self.vote = subprocess.Popen(["etcd", "--config-file", self.dir / "vote.yml"], stdout=self.votelog, stderr=self.votelog)
        return done

    def run(self, *command, text=None):
        done = subprocess.run(["bash", SERVER, *command], env=self.env, input=text, capture_output=True, text=True, timeout=180)
        return done.returncode, (done.stdout + done.stderr).strip()

    def sql(self, sql, timeout=20):
        try:
            done = subprocess.run(["psql", "-h", self.dir / "server", "-p", "8610", "-U", "postgres", "-d", "login", "-XAtqc", sql],
                                  capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            return "timeout"
        return done.stdout.strip() if done.returncode == 0 else f"error: {done.stderr.strip()}"

    def wait(self, sql, want, seconds=150):
        return wait(lambda: self.sql(sql) == want, seconds)

    def add(self, login, timeout=20):
        return self.sql(f"INSERT INTO portal_session VALUES ('{login}', '{login}', '', 'user', 'x', 1)", timeout)

    def sysid(self):
        out = subprocess.run(["pg_controldata", "-D", self.dir / "server/data"], capture_output=True, text=True).stdout
        return next((line.split(":")[1].strip() for line in out.splitlines() if line.startswith("Database system identifier")), "")

    def inode(self):
        return (self.dir / "server/data/PG_VERSION").stat().st_ino

    def tail(self):
        return (self.dir / "log").read_text()[-3000:]

    def members(self):
        done = subprocess.run(["patronictl", "-c", self.dir / "server/patroni.yml", "list", "-f", "json"], capture_output=True, text=True)
        try:
            return {m["Member"]: m["Role"] for m in json.loads(done.stdout)}
        except ValueError:
            return {}


COPY, LOGINS = "SELECT pg_is_in_recovery()", "SELECT string_agg(id, ' ' ORDER BY id) FROM portal_session"


def servers():
    port = mios_toml.derive_ports(mios_toml.base_view())["ports"]["login_db"]
    assert port == 8610, port
    machines = {n: Machine(n, ["a", "b"]) for n in ADDRESS}
    a, b, c = machines.values()
    for one in machines.values():
        for other in machines.values():
            if other is not one:
                shutil.copy(one.dir / "crt", other.dir / "known" / f"{one.name}.crt")
    for m in machines.values():
        m.prepare()
    check("with two machines in [k3s] there is no patroni.yml", not any((m.dir / "patroni.yml").exists() for m in machines.values()))
    check("and the vote does not start", all(m.start_vote().returncode == 1 and m.vote is None for m in machines.values()))

    print("-- script mode, as today")
    (a.dir / "server/first.sql").write_text(subprocess.run([sys.executable, PROGRAM, "first-account"], env=a.env, input="$6$salt$hash",
                                                           capture_output=True, text=True).stdout)
    a.start()
    check("the first machine makes the database", a.wait("SELECT count(*) FROM account", "1"), a.tail())
    b.start()
    c.start()
    check("the others copy it", b.wait(COPY, "t") and c.wait(COPY, "t"), b.tail() + c.tail())
    a.add("one")
    check("and follow it", b.wait(LOGINS, "one") and c.wait(LOGINS, "one"), c.sql(LOGINS))
    before = {m.name: (m.sysid(), m.inode()) for m in machines.values()}
    for m in machines.values():
        m.stop()

    print("-- the third voter: Patroni on the same data")
    for m in machines.values():
        m.settings(["a", "b", "c"])
        m.prepare()
    check("with three voters each machine has a patroni.yml", all((m.dir / "patroni.yml").exists() for m in machines.values()))
    votes = [m.start_vote() for m in machines.values()]
    check("the three start their vote", all(v.returncode == 0 for v in votes), votes)
    probe = subprocess.run(["patronictl", "-c", a.dir / "patroni.yml", "list"], capture_output=True, text=True)
    check("the vote answers, with the machines' certificates",
          wait(lambda: subprocess.run(["patronictl", "-c", a.dir / "patroni.yml", "list"], capture_output=True).returncode == 0, 60),
          probe.stdout + probe.stderr + a.tail())
    c.start()
    check("a copy does not start Patroni before the machine in charge", wait(lambda: "waits until the machine in charge" in c.tail(), 120)
          and c.sql("SELECT 1").startswith("error"), c.tail())
    a.start()
    check("the machine in charge is taken over as it is", wait(lambda: a.members().get("a") == "Leader")
          and a.wait(LOGINS, "one") and a.sysid() == before["a"][0], a.tail())
    b.start()
    check("the copies follow it under Patroni",
          wait(lambda: sorted(a.members().values()) == ["Leader", "Replica", "Sync Standby"], 120), (a.members(), b.tail(), c.tail()))
    check("nothing was copied or made anew", all((m.sysid(), m.inode()) == before[m.name] for m in machines.values())
          and not any((m.dir / "server/before").exists() for m in machines.values()),
          ({m.name: (m.sysid(), m.inode()) for m in machines.values()}, before))
    a.add("two")
    check("what is saved arrives everywhere", b.wait(LOGINS, "one two") and c.wait(LOGINS, "one two"), (b.sql(LOGINS), c.sql(LOGINS)))
    code, out = a.run("status")
    check("status says who decides, who is in charge and how many people", code == 0 and "Patroni decides" in out
          and "1 people" in out and "Leader" in out, out)
    a.add("x-roles")
    check("the machines' roles are there", a.sql("SELECT count(*) FROM pg_roles WHERE rolname IN ('a', 'b', 'c')") == "3")

    print("-- a save needs a copy")
    b.stop()
    c.stop()
    check("with no copy on, a save does not finish", a.add("three", timeout=8) == "timeout", a.sql(LOGINS))
    b.start()
    c.start()
    check("it finishes once a copy is back", a.wait(LOGINS, "one three two x-roles", 120) and
          wait(lambda: sorted(a.members().values()) == ["Leader", "Replica", "Sync Standby"], 120), (a.members(), a.sql(LOGINS)))

    print("-- the takeover by command")
    check("a copy carries the mark against taking over", wait(lambda: '"nofailover": true' in (b.dir / "server/patroni.yml").read_text()))
    sync = next(n for n, role in a.members().items() if role == "Sync Standby")
    other = ({"b", "c"} - {sync}).pop()
    code, out = machines[sync].run("takeover")
    check("the confirming copy takes over by command", code == 0 and "in charge now" in out and wait(lambda: a.members().get(sync) == "Leader")
          and machines[sync].sql(COPY) == "f", (out, machines[sync].tail()))
    new = machines[sync]
    check("the old server follows it, with all saves", a.wait(COPY, "t") and a.wait(LOGINS, "one three two x-roles"), a.tail())
    new.add("four")
    check("and gets what is saved now", a.wait(LOGINS, "four one three two x-roles") and machines[other].wait(LOGINS, "four one three two x-roles"))
    check("the old server carries the mark again", wait(lambda: '"nofailover": true' in (a.dir / "server/patroni.yml").read_text(), 30))

    print("-- the machine in charge goes away")
    new.stop()
    time.sleep(45)          # more than ttl: with takeover = "command" nobody takes over by itself
    check("nobody takes over by itself", a.sql(COPY) == "t" and machines[other].sql(COPY) == "t" and "Leader" not in a.members().values(),
          (a.members(), a.sql(COPY)))
    code, out = a.run("takeover")
    check("a takeover by command works then", code == 0 and wait(lambda: a.members().get("a") == "Leader") and a.sql(COPY) == "f",
          (out, a.tail()))
    a.add("five")
    new.start()
    check("the old one comes back as a copy, with its data kept once",
          new.wait(COPY, "t", 120) and new.wait(LOGINS, "five four one three two x-roles", 120) and (new.dir / "server/before").exists(),
          (new.sql(LOGINS), new.tail()))
    for m in machines.values():
        m.stop()
        if m.vote:
            m.vote.terminate()
            m.vote.wait()


def main():
    files()
    if not shutil.which("patroni") or not shutil.which("etcd") or not shutil.which("initdb"):
        print("NOT RUN: Patroni, etcd and PostgreSQL servers. See the usage at the top of this file.")
    else:
        try:
            servers()
        finally:
            if failed:
                for name in ADDRESS:
                    print(f"=== {name}\n" + (TMP / name / "log").read_text()[-6000:])
            for pid in os.listdir("/proc"):         # whatever of the test's machines still runs
                try:
                    if pid.isdigit() and str(TMP).encode() in pathlib.Path(f"/proc/{pid}/cmdline").read_bytes():
                        os.kill(int(pid), signal.SIGKILL)
                except OSError:
                    pass
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
