# AI-hint: How a program on this machine signs in to PostgreSQL (mios-pgvector). Every MiOS program that connects takes its settings from here.
# AI-related: /usr/libexec/mios/db/mios-db-signin.py, /usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml, /usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py, /usr/libexec/mios/mios-pg-query, src/mios-rs/mios-tests/src/database_and_storage/login.rs
# AI-functions: login, url, shared
"""A program that has its own login connects through a socket, and the kernel tells PostgreSQL its Linux account. There is
no password. mios-db-signin.py writes the list of those programs; all others still connect as before [pgvector.signin]."""
import os
from urllib.parse import quote

FOLDER = "/run/mios-pgvector"
SHARED = "/var/lib/mios/login"      # what belongs to the login database that all machines share


def _role():
    """This program's own role: the one of the systemd service it runs in, else the one of its Linux account."""
    try:
        with open(f"{FOLDER}/logins", encoding="utf-8") as f:
            logins = [line.split() for line in f if line.strip()]
        with open("/proc/self/cgroup", encoding="utf-8") as f:
            services = f.read().replace("\n", "/").split("/")
    except OSError:
        return None
    import pwd
    try:
        account = pwd.getpwuid(os.geteuid()).pw_name
    except KeyError:
        return None
    mine = {service: role for who, service, role in logins if who == account}
    return next((mine[s] for s in services if s in mine), mine.get("*"))


def _ssot_port():
    """[ports].pgvector from the files alone: the fallback when the environment does not carry it. The full view may
    read the database, which would ask here for its port again without end."""
    import mios_toml
    data = mios_toml.load_merged(layers=mios_toml.layer_paths())
    mios_toml.overlay_inputs(data)
    return mios_toml.emit_exports(data)["MIOS_PORTS_PGVECTOR"]


def login(env=None):
    e = os.environ if env is None else env
    found = {
        "host": e.get("MIOS_PGVECTOR_HOST") or "localhost",
        "port": int(e.get("MIOS_PORTS_PGVECTOR") or _ssot_port()),
        "user": e.get("MIOS_PGVECTOR_USER") or "mios",
        "password": e.get("MIOS_PGVECTOR_PASS") or "",
        "dbname": e.get("MIOS_PGVECTOR_DB") or "mios",
    }
    role = _role() if found["host"] in ("localhost", "127.0.0.1", "::1") else None
    return found | {"host": f"{FOLDER}/socket", "user": role, "password": ""} if role else found


def url(c=None):
    c = c or login()
    user, password, host = (quote(str(c[k]), safe="") for k in ("user", "password", "host"))
    return f"postgresql://{user}:{password}@{host}:{c['port']}/{c['dbname']}"


def shared(view, folder=SHARED):
    """{machine: connection text} of the login database all machines share [shared_login], in their order. {} without one.
    The machine's own server is reached directly, and the others at their address on the tailnet. The key is not in it."""
    login = view.get("shared_login") or {}
    return {name: f"host={name} hostaddr={'127.0.0.1' if name == login.get('machine') else address} port={view['ports']['login_db']}"
                  f" dbname=login user={login.get('machine')} sslmode=verify-full sslcert={folder}/crt sslrootcert={folder}/machines"
            for name, address in (login.get("machines") or {}).items()}


if __name__ == "__main__":      # mios_db_login.py <command...>: runs a program of PostgreSQL with this login
    import sys
    names = {"host": "PGHOST", "port": "PGPORT", "user": "PGUSER", "password": "PGPASSWORD", "dbname": "PGDATABASE"}
    os.environ.update({names[key]: str(value) for key, value in login().items()})
    os.execvp(sys.argv[1], sys.argv[1:])
