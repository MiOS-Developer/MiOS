#!/usr/bin/env python3
# AI-hint: Every kind of installation must make the same files for who may use PostgreSQL, every program must find its own login, and its rights must cover the tables it uses. Needs no database.
# AI-related: usr/libexec/mios/db/mios-db-signin.py, usr/lib/mios/mios_db_login.py, usr/share/mios/mios.toml [pgvector.signin], tests/fixtures/miosd_root.py, tests/fixtures/database-signin.sh
import http.server
import io
import json
import os
import pathlib
import pwd
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parent.parent
NEEDS = ["usr/share/mios/mios.toml", "usr/lib/mios/mios_toml.py", "usr/lib/mios/mios_db_login.py", "usr/libexec/mios/db/mios-db-signin.py"]
sys.path[:0] = [str(ROOT / "usr/lib/mios"), str(ROOT / "tests/fixtures")]
import mios_db_login  # noqa: E402
from miosd_root import Root, miosd, toml  # noqa: E402

failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""))
    failed.extend([] if ok else [name])


def made(root, host="", **env):
    """The files this installation makes, without the random password."""
    out = pathlib.Path(tempfile.mkdtemp())
    (out / "socket").mkdir()
    (out / "host.toml").write_text(host)
    # This machine need not have the server's account; getent is how the tool asks for one.
    (out / "bin").mkdir()
    (out / "bin/getent").write_text(f"#!/bin/sh\necho mios-pgvector:x:{os.getuid()}:{os.getgid()}::/:/bin/sh\n")
    (out / "bin/getent").chmod(0o755)
    env = {"PATH": f"{out / 'bin'}:{os.environ['PATH']}", "HOME": str(out), "MIOS_TOML": str(root / NEEDS[0]), "MIOS_HOST_TOML": str(out / "host.toml"),
           "MIOS_MIOSD_BIN": miosd("mios-db-signin.py"), **env}
    done = subprocess.run([ROOT / "tools/lib/miosd.sh", "mios-db-signin.py", out], capture_output=True, text=True, env=env)
    found = {f.name: f.read_text() for f in sorted(out.iterdir()) if f.is_file() and f.name != "host.toml"}
    secret = found.pop("first.env", "") and (out / "first.env").stat().st_mode & 0o777
    shutil.rmtree(out)
    return found if found and done.returncode == 0 and secret == 0o600 else f"{done.stderr} first.env mode: {secret!r}"


def installations(tmp):
    tracked = subprocess.run(["git", "-C", ROOT, "ls-files", *NEEDS], capture_output=True, text=True).stdout.split()
    check("every file it needs is in the repository, which is all an overlay gets", set(tracked) == set(NEEDS), tracked)

    def copy(kind, change=lambda data: data):
        to = tmp / kind / NEEDS[0]
        to.parent.mkdir(parents=True, exist_ok=True)
        to.write_bytes(change((ROOT / NEEDS[0]).read_bytes()))
        return tmp / kind
    kinds = {
        "image": made(copy("image"), container="oci"),
        "overlay": made(copy("overlay")),
        "package": made(copy("package"), MIOS_LIVE_APPLY="1"),
        "Windows": made(copy("windows", lambda data: data.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")), WSL_DISTRO_NAME="MiOS"),
    }
    check("the files are made", isinstance(kinds["image"], dict) and
          set(kinds["image"]) == {"pg_hba.conf", "pg_ident.conf", "passwd", "roles.sql", "logins"}, kinds["image"])
    for kind, result in kinds.items():
        check(f"{kind}: the same files", result == kinds["image"], result)
    for script, text in (("automation/install-fhs.sh", "for d in usr etc var srv; do"), ("installation/mios-install.sh", "mios_root_merge / "),
                         ("Containerfile", "automation/01-system-files-overlay.sh")):
        check(f"{script} still brings all of usr/", text in (ROOT / script).read_text(), text)
    # The .container files are made from these tables.
    containers = tomllib.loads((ROOT / NEEDS[0]).read_text())["containers"]
    unit = json.dumps(containers["mios-pgvector"])
    check("the server's unit makes and uses them", "/usr/libexec/mios/db/mios-db-signin.py /run/mios-pgvector" in str(containers["mios-pgvector"]["Service"]["ExecStartPre"]) and
          "hba_file=/run/mios-pgvector/pg_hba.conf" in unit and "ident_file=/run/mios-pgvector/pg_ident.conf" in unit)
    check("no unit has a database password", not re.search(r"POSTGRES\w*_PASSWORD=", json.dumps(containers)))
    return kinds["image"]


def steps(tmp, shipped):
    signin = tomllib.loads((ROOT / NEEDS[0]).read_text())["pgvector"]["signin"]
    check("as shipped, nothing changes for any program", shipped["logins"].strip() == "" and "trust" in shipped["pg_hba.conf"], shipped["logins"])
    moved = made(tmp / "image", '[pgvector.signin]\nmoved = ["mios_daemon"]\n')
    check("one program moves, with one setting", moved["logins"].strip() == "mios-ai mios-daemon.service mios_daemon", moved["logins"])
    check("its rights and the server's rules stay the same", {k: v for k, v in moved.items() if k != "logins"} == {k: v for k, v in shipped.items() if k != "logins"})
    closed = made(tmp / "image", "[pgvector.signin]\nclosed = true\n")
    check("closed: no way in without proof", closed["pg_hba.conf"].split() == "local all all peer map=mios".split(), closed["pg_hba.conf"])
    everyone = {name for name, role in signin["roles"].items() if "account" in role}
    check("closed: every program uses its own login", {line.split()[2] for line in closed["logins"].split("\n") if line} == everyone)
    check("closed: the published password ends", 'ALTER ROLE "mios" PASSWORD NULL' in closed["roles.sql"] and "PASSWORD NULL" not in shipped["roles.sql"])
    check("only root and the server itself can be the administrator", sorted(line.split()[1] for line in closed["pg_ident.conf"].split("\n")
          if line.endswith(" all") or line.endswith(" mios")) == ["mios-pgvector", "root", "root"], closed["pg_ident.conf"])
    check("mios-editor is in no list", "mios-editor" not in "".join(closed.values()))


def logins():
    """Which login a program takes, from the list, its Linux account and its service."""
    listed = "mios-ai mios-daemon.service mios_daemon\nmios-ai * mios_agents\nroot * mios\n"

    def takes(account, group, env=None, text=listed):
        def fake(path, **_):
            if path.endswith("logins") and text is None:
                raise FileNotFoundError
            return io.StringIO(text if path.endswith("logins") else group)
        with mock.patch.object(mios_db_login, "open", fake, create=True), mock.patch.object(pwd, "getpwuid", lambda _: mock.Mock(pw_name=account)):
            found = mios_db_login.login(env or {})
        return found["user"], found["host"]
    socket = "/run/mios-pgvector/socket"
    check("a service takes its own login", takes("mios-ai", "0::/system.slice/mios-daemon.service\n") == ("mios_daemon", socket))
    check("another program of that account takes the account's", takes("mios-ai", "0::/system.slice/mios-mcp.service\n") == ("mios_agents", socket))
    check("a program that is not listed connects as before", takes("mios-editor", "0::/\n") == ("mios", "localhost"))
    check("with an empty list too, as shipped", takes("mios-ai", "0::/\n", text="\n") == ("mios", "localhost"))
    check("without the list too", takes("mios-ai", "0::/\n", text=None) == ("mios", "localhost"))
    check("a database on another machine is not replaced", takes("mios-ai", "0::/\n", {"MIOS_PGVECTOR_HOST": "db.example"}) == ("mios", "db.example"))
    check("the address works for a socket", mios_db_login.url({"user": "a", "password": "", "host": socket, "port": 8600, "dbname": "mios"}) ==
          "postgresql://a:@%2Frun%2Fmios-pgvector%2Fsocket:8600/mios")


class Model(http.server.BaseHTTPRequestHandler):
    """The local model lane: one vector, and one answer that makes the daemon keep what it read."""
    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        found = json.dumps({"summary": "disk full", "tags": ["disk"], "severity": "high"})
        body = json.dumps({"data": [{"embedding": [0.5] * 768}], "choices": [{"message": {"content": found}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


ROWS = json.dumps([{"id": n, "name": "a", "short_name": "a", "app_id": "a", "session": "s", "tool": "t", "args": {}, "success": False} for n in range(3)])
OWNER = {"name": "user", "kind": "user", "uid": 1000, "display": "Owner", "is_admin": True, "os_targets": "both", "enabled": True, "meta": None}
# Every command of every program that asks PostgreSQL something, and what the database answers.
COMMANDS = {
    "mios_agents": [
        *((ROWS, "mios-kg", *args) for args in (["bootstrap", "--source", "/apps"], ["who"], ["apps", "--filter", "a"], ["lookup", "browser"],
          ["alias", "add", "browser", "app:a"], ["alias", "rm", "browser"], ["alias", "list"])),
        *((ROWS, "mios-remember", *args) for args in (["add", "fact", "--key", "k"], ["list"], ["update", "--key", "k", "fact"], ["forget", "--key", "k"])),
        *((ROWS, "mios-viking", *args) for args in (["ls", "knowledge"], ["cat", "knowledge/1"], ["find", "a"])),
        (ROWS, "mios-directory-lookup", "a"), ("", "mios-ingest", "--file", "/note.md"), ("q\tanswer\t0.9", "mios-knowledge-search", "a")],
    "mios_skills": [
        *((ROWS, "mios-skills", *args) for args in (["mine"], ["list"], ["show", "a"], ["promote", "a"], ["retire", "a"], ["reap", "--apply"],
          ["delete", "a"], ["export"], ["openai-tools"], ["export-catalog", "--path", "/catalog.json"])),
        ("[]", "mios-skills", "import", "--source", "/skills")],
    "mios_passport": [("", "mios-passport", "provision", "--agent", "a"), ("", "mios-passport", "list"), ("", "mios-passport", "show", "b")],
    "mios_suggestions": [("", "mios-suggestion-refresh", "--dry-run")],
    "mios_sys_env": [("", "mios-sys-env", "refresh"), ("", "mios-sys-env", "get")],
    "mios_people": [(json.dumps([OWNER]), "mios-people"), (json.dumps([OWNER, {**OWNER, "name": "gaboo", "uid": 2000, "is_admin": False,
                                                                              "meta": {"source": "mios.toml"}}]), "mios-people")],
}


def recorder():
    """A machine whose two ways to PostgreSQL only write down what they are given, and answer with /answer."""
    root = Root("mios-daemon")
    for name in ("mios-db", "mios-pg-query"):        # --owui is Open WebUI's own database, not PostgreSQL
        root.program(f"/usr/libexec/mios/{name}", '[ "$1" = --owui ] || { echo "$*"; cat; echo; } >> /sent\ncat /answer')
    root.write("/answer", "")
    root.write("/sent", "")
    return root


def sent_by_commands(role, port):
    """The SQL that the role's programs send."""
    root = recorder()
    try:
        root.write("/apps", json.dumps({"name": "a", "source": "flatpak"}) + "\n")
        root.write("/note.md", "# A note\n\nIts text.\n")
        root.write("/skills/a.json", json.dumps({"name": "a", "body": {"steps": []}}))
        root.program("/usr/bin/mios-summarize", """echo '{"l0": "a note", "l1": "its text"}'""")
        root.program("/usr/bin/mios-env-probe", """echo '{"identity": {"hostname_live": "h"}}'""")
        root.program("/usr/bin/mios-apps", "echo a")
        root.program("/usr/bin/openssl", "echo '-----BEGIN PUBLIC KEY-----'\necho 'MCowBQYDK2VwAyEAyHzvocVU1JlIixZ/0i/7eg+c0av1wGRpaeWqgBSZm7E='\necho '-----END PUBLIC KEY-----'")
        lane = f"http://127.0.0.1:{port}"
        env = {"MIOS_RAG_EMBED_ENDPOINT": lane, "MIOS_VERB_EMBED_URL": lane + "/v1/embeddings", "MIOS_SUGGESTION_ENDPOINT": lane,
               "MIOS_OWUI_URL": lane, "MIOS_PORTS_OPEN_WEBUI": str(port), "MIOS_AGENT_PIPE_ENDPOINT": lane}
        if role == "mios_people":
            root.write("/usr/share/mios/mios.toml", (ROOT / NEEDS[0]).read_text())
            root.write("/etc/mios/mios.toml", toml({"users.gaboo": {"display": "Gaboo", "uid": 2000, "machines": ["*"], "os": ["linux"]}}))
            root.program("/usr/bin/tailscale", """echo '{"Self": {"DNSName": "a.example.ts.net."}}'""")
        for answer, tool, *args in COMMANDS[role]:
            root.write("/answer", answer)
            before = len(root.at("/sent").read_text())
            done = root.run(tool, *args, env=env)
            check(f"{' '.join([tool, *args])} asks the database", len(root.at("/sent").read_text()) > before, done.stderr)
        return root.at("/sent").read_text()
    finally:
        root.close()


def sent_by_daemon(port):
    """The SQL the daemon sends for the journal and for a change in a watched folder; the latter it starts to watch after 15 seconds."""
    root = recorder()
    root.program("/usr/bin/journalctl", """echo '{"_SYSTEMD_UNIT": "a.service", "MESSAGE": "disk full"}'\ncat /answer""")
    root.at("/watched").mkdir()
    lane = f"http://127.0.0.1:{port}"
    env = {"PATH": "/usr/bin:/bin", "MIOS_DAEMON_ENDPOINT": lane, "MIOS_DAEMON_CLASSIFY_S": "1", "MIOS_FS_WATCHER_WATCH_DIRS": "/watched",
           "MIOS_PORTS_DAEMON_AGENT": "0"}
    daemon = subprocess.Popen(root.command("mios-daemon"), env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        end = time.monotonic() + 40
        while time.monotonic() < end and daemon.poll() is None and not all(
                f"INSERT INTO {table}" in root.at("/sent").read_text() for table in ("event", "log_digest")):
            root.write("/watched/file", "changed")
            time.sleep(0.5)
        return root.at("/sent").read_text()
    finally:
        daemon.terminate()
        daemon.wait(20)
        root.close()


def used(text):
    """(right, table) for all SQL in the text."""
    uses = {("SELECT", t) for t in re.findall(r"\b(?:FROM|JOIN)\s+(\w+)", text)}
    uses |= {(verb.split()[0], t) for verb, t in re.findall(r"\b(INSERT\s+INTO|UPDATE|DELETE\s+FROM)\s+(\w+)", text)}
    return uses | {("UPDATE", t) for t in re.findall(r"\bINSERT\s+INTO\s+(\w+)[^;]*?\bDO\s+UPDATE\b", text)}


# What the daemon does only after a minute (the index) and later (the nudges); the statements are in the Rust tests
# the_index_lists_a_tree_as_before and statements_bind_every_value.
LATER = {("DELETE", "directory_entry"), ("INSERT", "directory_entry"), ("UPDATE", "directory_entry"), ("INSERT", "kanban"), ("UPDATE", "kanban"),
         ("INSERT", "scratch")}
# So that a program that stops asking, or a stand-in that no longer sees it, is noticed.
LEAST = {
    "mios_agents": "agent_memory:DELETE,INSERT,SELECT,UPDATE alias:DELETE,INSERT,SELECT app_install:DELETE,INSERT,SELECT directory_entry:SELECT "
                   "knowledge:DELETE,INSERT,SELECT person:DELETE,INSERT,SELECT resolves_to:DELETE,INSERT,SELECT",
    "mios_daemon": "event:INSERT log_digest:INSERT", "mios_skills": "skill:DELETE,INSERT,SELECT,UPDATE skill_invocation:SELECT tool_call:SELECT",
    "mios_passport": "agent_keypair:INSERT,SELECT,UPDATE", "mios_suggestions": "event:SELECT kanban:SELECT", "mios_sys_env": "sys_env:INSERT,SELECT,UPDATE",
    "mios_people": "account:INSERT,SELECT,UPDATE",
}


def programs():
    """{role: the (right, table)s its compiled programs use}"""
    model = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    sent = {}
    daemon = threading.Thread(target=lambda: sent.update(mios_daemon=sent_by_daemon(model.server_port)))
    daemon.start()
    for role in COMMANDS:
        sent[role] = sent_by_commands(role, model.server_port)
    daemon.join()
    model.shutdown()
    model.server_close()
    uses = {role: used(text) for role, text in sent.items()}
    for role, least in LEAST.items():
        least = {(verb, table) for table, verbs in (entry.split(":") for entry in least.split()) for verb in verbs.split(",")}
        check(f"{role}: its programs ask what they should", least <= uses[role], sorted(least - uses[role]))
    uses["mios_daemon"] |= LATER
    uses["mios_agents"] |= uses["mios_skills"]       # agents run mios-skills too
    return uses


def rights():
    """The tables each program uses must be in its rights."""
    roles = tomllib.loads((ROOT / NEEDS[0]).read_text())["pgvector"]["signin"]["roles"]
    schema = (ROOT / "usr/share/mios/postgres/schema-init.sql").read_text()
    tables = set(re.findall(r"CREATE TABLE IF NOT EXISTS (\w+) ", schema))
    source = {
        "mios_agent_pipe": [str(p.relative_to(ROOT)) for p in sorted((ROOT / "usr/lib/mios/agent-pipe").rglob("*.py")) if "test_" not in p.name],
        "mios_operator": ["usr/libexec/mios/mios-login-account"],
    }

    def has(role):
        found = {(verb.strip().split(" ")[0], table) for text in roles.get(role, {}).get("may", []) for verbs, _, names in [text.partition(" ON ")]
                 for verb in re.sub(r"\([^)]*\)", "", verbs).split(",") for table in names.split(", ")}
        return found.union(*(has(group) for group in roles.get(role, {}).get("in", [])))
    uses_of = programs()
    uses_of.update({role: used("\n".join((ROOT / f).read_text() for f in files)) for role, files in source.items()})
    for role, uses in uses_of.items():
        missing = sorted(u for u in uses if u[1] in tables and u not in has(role))
        check(f"{role} may do what its program does", not missing, missing)
    units = {service: ROOT / "usr/lib/systemd/system" / service for role in roles.values() for service in role.get("services", [])}
    hidden = [service for service, unit in units.items() if unit.exists() and re.search(
        r"^(PrivateUsers=(yes|true)|DynamicUser=(yes|true)|RestrictAddressFamilies=(?!.*AF_UNIX).+)$", unit.read_text(), re.M)]
    check("no service hides its account or cannot use the socket", not hidden, hidden)
    protected = {"account", "config_kv", "system_config", "agent_keypair"}
    writers = {role for role in roles for verb, table in has(role) if verb != "SELECT" and table in protected}
    check("only the program that makes the agents' keys, and mios-people the people, can change the protected tables",
          writers == {"mios_passport", "mios_people"}, writers)
    people = roles.get("mios_people", {}).get("may", [])
    check("mios-people reads and changes named columns of the account table, never a password",
          people and all(re.fullmatch(r"(SELECT|INSERT|UPDATE) \([a-z_, ]+\) ON account", t) and "password" not in t for t in people), people)


def main():
    try:
        miosd("mios-db-signin.py")
    except unittest.SkipTest as why:
        print(why)
        return 77
    tmp = pathlib.Path(tempfile.mkdtemp())
    steps(tmp, installations(tmp))
    logins()
    rights()
    shutil.rmtree(tmp)
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
