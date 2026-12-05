# AI-hint: How a program on this machine signs in to PostgreSQL (mios-pgvector). Every MiOS program that connects takes its settings from here.
# AI-related: /usr/libexec/mios/db/mios-db-signin.py, /usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml, /usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py, /usr/libexec/mios/mios-pg-query, tests/test-database-signin.py
# AI-functions: login, url, shared, machines, tailnet_addresses, tailnet_interface
"""A program that has its own login connects through a socket, and the kernel tells PostgreSQL its Linux account. There is
no password. mios-db-signin.py writes the list of those programs; all others still connect as before [pgvector.signin]."""
import json
import os
import subprocess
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


def login(env=None):
    e = os.environ if env is None else env
    found = {
        "host": e.get("MIOS_PGVECTOR_HOST") or "localhost",
        "port": int(e.get("MIOS_PORTS_PGVECTOR") or 8600),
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


OSRELEASE = "/proc/sys/kernel/osrelease"


def _tailscale(view):
    """The tailscale command of this machine's tailnet node: its own, or on a WSL guest whose node is its Windows host
    ([tailscale.status].wsl_source = "windows-host", mirrored networking) the host's tailscale.exe."""
    status = ((view.get("tailscale") or {}).get("status") or {})
    try:
        with open(OSRELEASE, encoding="ascii", errors="replace") as f:
            wsl = "microsoft" in f.read().lower()
    except OSError:
        wsl = False
    return str(status.get("windows_cli") or "") if wsl and status.get("wsl_source") == "windows-host" else "tailscale"


def tailnet_addresses(view, run=subprocess.run):
    """{tailnet name: IPv4} of this machine and the machines it sees on the tailnet; {} when Tailscale does not answer."""
    try:
        done = run([_tailscale(view), "status", "--json"], capture_output=True, text=True, timeout=15)
        status = json.loads(done.stdout) if done.returncode == 0 else {}
    except (OSError, ValueError, subprocess.SubprocessError):
        return {}
    out = {}
    for node in [status.get("Self") or {}, *(status.get("Peer") or {}).values()]:
        name = str(node.get("DNSName") or "").split(".")[0].lower()
        ipv4 = [a for a in node.get("TailscaleIPs") or [] if ":" not in a]
        if name and ipv4:
            out[name] = ipv4[0]
    return out


def machines(view, run=subprocess.run):
    """[shared_login].machines, each with its tailnet address. An empty address is taken from Tailscale at every start,
    so the settings hold no address (owner, 5 December: the mesh is Tailscale). A machine Tailscale does not know (any
    more) is left out, so nobody connects to an address that may belong to another device now."""
    listed = (view.get("shared_login") or {}).get("machines") or {}
    known = tailnet_addresses(view, run) if any(not str(a or "").strip() for a in listed.values()) else {}
    return {name: str(address).strip() or known[name] for name, address in listed.items() if str(address).strip() or name in known}


def tailnet_interface(address, run=subprocess.run):
    """The interface that holds this IPv4 (tailscale0, or on a WSL guest the mirrored adapter of the host's Tailscale)."""
    try:
        done = run(["ip", "-j", "-4", "addr", "show"], capture_output=True, text=True, timeout=10)
        for link in json.loads(done.stdout or "[]"):
            if any(info.get("local") == address for info in link.get("addr_info") or []):
                return str(link.get("ifname") or "")
    except (OSError, ValueError, TypeError, AttributeError, subprocess.SubprocessError):
        pass
    return ""


def shared(view, folder=SHARED, run=subprocess.run):
    """{machine: connection text} of the login database all machines share [shared_login], in their order. {} without one.
    The machine's own server is reached directly, and the others at their address on the tailnet. The key is not in it."""
    login = view.get("shared_login") or {}
    return {name: f"host={name} hostaddr={'127.0.0.1' if name == login.get('machine') else address} port={view['ports']['login_db']}"
                  f" dbname=login user={login.get('machine')} sslmode=verify-full sslcert={folder}/crt sslrootcert={folder}/machines"
            for name, address in machines(view, run).items()}


if __name__ == "__main__":      # mios_db_login.py <command...>: runs a program of PostgreSQL with this login
    import sys
    names = {"host": "PGHOST", "port": "PGPORT", "user": "PGUSER", "password": "PGPASSWORD", "dbname": "PGDATABASE"}
    os.environ.update({names[key]: str(value) for key, value in login().items()})
    os.execvp(sys.argv[1], sys.argv[1:])
