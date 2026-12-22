#!/usr/bin/env python3
# AI-hint: Every kind of installation must make the same files for who may use PostgreSQL, every program must find its own login, and its rights must cover the tables its source uses. Needs no database.
# AI-related: usr/libexec/mios/db/mios-db-signin.py, usr/lib/mios/mios_db_login.py, usr/share/mios/mios.toml [pgvector.signin], tests/fixtures/database-signin.sh
import io
import os
import pathlib
import pwd
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parent.parent
NEEDS = ["usr/share/mios/mios.toml", "usr/lib/mios/mios_toml.py", "usr/lib/mios/mios_db_login.py", "usr/libexec/mios/db/mios-db-signin.py"]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_db_login  # noqa: E402

MIOSD = ROOT / "tools/lib/miosd.sh"
# The accounts of a machine with MiOS, which the machine that runs this test need not have.
PASSWD = "root:x:0:0:root:/root:/bin/bash\nmios-pgvector:x:826:826::/:/sbin/nologin\nmios-ai:x:850:850::/:/sbin/nologin\n{operator}:x:1000:1000::/home:/bin/bash\n"
GETENT = '#!/bin/sh\nshift 2\nfor name; do grep "^$name:" "$(dirname "$0")/passwd"; done\n'
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""))
    failed.extend([] if ok else [name])


def stub(path, text):
    path.write_text(text)
    path.chmod(0o755)
    return str(path)


def ported(*command, **env):
    """Runs a tool that is compiled into miosd, with only this environment."""
    env = {k: os.environ[k] for k in ("PATH", "MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if k in os.environ} | env
    return subprocess.run(["bash", MIOSD, *command], capture_output=True, text=True, env=env, stdin=subprocess.DEVNULL, timeout=60)


def made(root, host="", **env):
    """The files this installation makes, without the random password."""
    out = pathlib.Path(tempfile.mkdtemp())
    (out / "socket").mkdir()
    (out / "host.toml").write_text(host)
    (out / "bin").mkdir()
    (out / "bin/passwd").write_text(PASSWD.format(operator=tomllib.loads((ROOT / NEEDS[0]).read_text())["identity"]["username"]))
    stub(out / "bin/getent", GETENT)
    done = ported("mios-db-signin.py", str(out), **{"PATH": f"{out / 'bin'}:{os.environ['PATH']}", "HOME": str(out),
                  "MIOS_TOML": str(root / NEEDS[0]), "MIOS_HOST_TOML": str(out / "host.toml"), **env})
    found = {f.name: f.read_text() for f in sorted(out.iterdir()) if f.is_file() and f.name != "host.toml"}
    secret = found.pop("first.env", "") and (out / "first.env").stat().st_mode & 0o777
    shutil.rmtree(out)
    return found if found and done.returncode == 0 and secret == 0o600 else f"{done.stderr} {secret}"


def installations(tmp):
    tracked = subprocess.run(["git", "-C", ROOT, "ls-files", *NEEDS], capture_output=True, text=True).stdout.split()
    check("every file it needs is in the repository, which is all an overlay gets", set(tracked) == set(NEEDS), tracked)

    def copy(kind, change=lambda data: data):
        to = tmp / kind / NEEDS[0]      # the program itself is the same binary everywhere
        to.parent.mkdir(parents=True)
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
    unit = (ROOT / "usr/share/containers/systemd/mios-pgvector.container").read_text()
    check("the server's unit makes and uses them", "ExecStartPre=/usr/libexec/mios/db/mios-db-signin.py /run/mios-pgvector" in unit and
          "hba_file=/run/mios-pgvector/pg_hba.conf" in unit and "ident_file=/run/mios-pgvector/pg_ident.conf" in unit)
    check("no unit has a database password", not re.search(r"POSTGRES\w*_PASSWORD=", "".join(f.read_text() for f in (ROOT / "usr/share/containers/systemd").glob("*.container"))))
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


def statements(tmp):
    """What the tools in miosd send to the database, by role, and the tables they are known to use. mios-kg, mios-remember,
    mios-daemon and mios-suggestion-refresh have no setting for the program they send it with; their module tests check them."""
    log, note = tmp / "log", tmp / "note.txt"
    note.write_text("a note")
    query = stub(tmp / "query", f"#!/bin/sh\n{{ echo \"$@\"; cat; }} >> '{log}'\n")
    (tmp / "bin").mkdir()
    stub(tmp / "bin/mios-env-probe", "#!/bin/sh\necho '{}'\n")
    env = {"PATH": f"{tmp / 'bin'}:{os.environ['PATH']}", "HOME": str(tmp), "MIOS_PG_QUERY_BIN": query, "MIOS_DIRECTORY_LOOKUP_DB": query,
           "MIOS_SUMMARIZE_BIN": "/bin/true", "MIOS_VERB_EMBED_URL": "http://127.0.0.1:9/", "MIOS_PASSPORT_KEY_DIR": str(tmp / "keys")}
    for role, known, commands in (
        ("mios_agents", {("SELECT", "directory_entry"), ("DELETE", "knowledge"), ("INSERT", "knowledge")},
         [["mios-directory-lookup", "note"], ["mios-ingest", "--file", str(note)]]),
        ("mios_passport", {("SELECT", "agent_keypair"), ("INSERT", "agent_keypair"), ("UPDATE", "agent_keypair")},
         [["mios-passport", "provision", "--agent", "hermes"], ["mios-passport", "list"]]),
        ("mios_sys_env", {("SELECT", "sys_env"), ("INSERT", "sys_env")}, [["mios-sys-env", "refresh"], ["mios-sys-env", "get"]]),
    ):
        log.write_text("")
        errors = "".join(ported(*command, **env).stderr for command in commands)
        yield role, log.read_text(), known, errors


def rights(sent):
    """The tables in each program's own source, or in what it sends, must be in its rights."""
    roles = tomllib.loads((ROOT / NEEDS[0]).read_text())["pgvector"]["signin"]["roles"]
    schema = (ROOT / "usr/share/mios/postgres/schema-init.sql").read_text()
    tables = set(re.findall(r"CREATE TABLE IF NOT EXISTS (\w+) ", schema))
    tool = "usr/libexec/mios/mios-"
    source = {
        "mios_agent_pipe": [str(p.relative_to(ROOT)) for p in sorted((ROOT / "usr/lib/mios/agent-pipe").rglob("*.py")) if "test_" not in p.name],
        "mios_agents": [tool + n for n in ("knowledge-search", "viking", "skills")],
        "mios_skills": [tool + "skills"], "mios_operator": [tool + "login-account"], "mios_people": ["usr/lib/mios/mios_people.py"],
    }

    def has(role):
        found = {(verb.strip().split(" ")[0], table) for text in roles.get(role, {}).get("may", []) for verbs, _, names in [text.partition(" ON ")]
                 for verb in re.sub(r"\([^)]*\)", "", verbs).split(",") for table in names.split(", ")}
        return found.union(*(has(group) for group in roles.get(role, {}).get("in", [])))

    def uses(text):
        found = {("SELECT", t) for t in re.findall(r"\b(?:FROM|JOIN)\s+(\w+)", text)}
        found |= {(verb.split()[0], t) for verb, t in re.findall(r"\b(INSERT\s+INTO|UPDATE|DELETE\s+FROM)\s+(\w+)", text)}
        return {u for u in found if u[1] in tables}
    for role, files in source.items():
        missing = sorted(uses("\n".join((ROOT / f).read_text() for f in files)) - has(role))
        check(f"{role} may do what its program does", not missing, missing)
    for role, text, known, errors in sent:
        check(f"{role}: the program sends its statements", known <= uses(text), f"{text} {errors}")
        missing = sorted(uses(text) - has(role))
        check(f"{role} may do what its program sends", not missing, missing)
    units = {service: ROOT / "usr/lib/systemd/system" / service for role in roles.values() for service in role.get("services", [])}
    hidden = [service for service, unit in units.items() if unit.exists() and re.search(
        r"^(PrivateUsers=(yes|true)|DynamicUser=(yes|true)|RestrictAddressFamilies=(?!.*AF_UNIX).+)$", unit.read_text(), re.M)]
    check("no service hides its account or cannot use the socket", not hidden, hidden)
    protected = {"account", "config_kv", "system_config", "agent_keypair"}
    writers = {role for role in roles for verb, table in has(role) if verb != "SELECT" and table in protected}
    check("only the program that makes the agents' keys, and mios-people the people, can change the protected tables",
          writers == {"mios_passport", "mios_people"}, writers)
    people = [text for text in roles.get("mios_people", {}).get("may", []) if not text.startswith("SELECT")]
    check("mios-people changes named columns of the account table, never a password",
          people and all(re.fullmatch(r"(INSERT|UPDATE) \([a-z_, ]+\) ON account", t) and "password" not in t for t in people), people)


def main():
    tmp = pathlib.Path(tempfile.mkdtemp())
    built = ported("mios-db-signin.py")
    if built.returncode == 127:
        print(f"[SKIP] the files and what the tools in miosd send -- {built.stderr.strip()}")
    else:
        steps(tmp, installations(tmp))
    logins()
    rights([] if built.returncode == 127 else statements(tmp))
    shutil.rmtree(tmp)
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
