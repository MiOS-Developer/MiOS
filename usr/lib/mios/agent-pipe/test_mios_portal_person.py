# AI-hint: Tests of the per-person MiOS Portal (mios_pipe/routing/portal_person.py, [desktop.portal.person]): which signed-in person gets a Portal of their own, that it runs as their own account and admits only them and the owner's Portal process (SO_PEERCRED), that the owner's Portal forwards HTTP and websockets to it without the login token, that the person's Portal shows only their apps and their own terminal, that mios-account-sync starts and stops each person's socket, and that the units match mios.toml. The live cases start a real person's Portal (server.py, MIOS_PORTAL_PERSON=1) as the throwaway account nobody, so they need root; without it they say so and do not count as passed.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_person.py, /usr/lib/mios/agent-pipe/mios_pipe/auth.py, /usr/lib/mios/agent-pipe/server.py, /usr/libexec/mios/mios-account-sync, /usr/libexec/mios/mios-ttyd-launch, /usr/lib/systemd/system/mios-portal-person@.socket, /usr/lib/systemd/system/mios-portal-person@.service, /usr/lib/systemd/system/mios-ttyd-person@.service, /usr/share/mios/mios.toml [desktop.portal.person], /usr/lib/mios/agent-pipe/test_mios_portal.py
# AI-functions: check, test_who_gets_a_portal_of_their_own, test_terminal_is_the_persons_own, test_person_portal_shows_only_their_apps, test_person_portal_menu_is_theirs, test_the_login_token_never_reaches_it, test_account_sync_starts_and_stops_portals, test_units_match_ssot, PersonPortal, test_live_person_portal_runs_as_the_person, test_live_owner_portal_forwards_to_it, main
"""python3 test_mios_portal_person.py"""

import importlib.machinery
import importlib.util
import json
import os
import pwd
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from test_server_import import _resolve_toml  # noqa: E402

_resolve_toml()
_ROOT = Path(__file__).resolve().parents[4]
_VENDOR = tomllib.loads((_ROOT / "usr/share/mios/mios.toml").read_text())
_CFG = _VENDOR["desktop"]["portal"]["person"]
_fails = 0
_unrun = []


def check(name, cond, detail=""):
    global _fails
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail and not cond else ""))
    _fails += 0 if cond else 1


def _person(name, uid, services=("portal",), admin=False):
    return {"username": name, "uid": uid, "is_admin": admin, "meta": {"services": list(services)}, "id": "x"}


def test_who_gets_a_portal_of_their_own():
    from mios_pipe.routing import portal_person as pp
    me = pwd.getpwuid(os.getuid())
    with tempfile.TemporaryDirectory() as tmp:
        cfg = {**_CFG, "socket": tmp + "/{user}.sock"}
        Path(tmp, f"{me.pw_name}.sock").touch()
        want = f"{tmp}/{me.pw_name}.sock"
        check("a person with portal, a login of that number here and a running socket gets their own Portal",
              pp.socket_for(_person(me.pw_name, me.pw_uid), cfg) == want)
        check("(negative) an administrator keeps the owner's Portal", pp.socket_for(_person(me.pw_name, me.pw_uid, admin=True), cfg) == "")
        check("(negative) without portal in the login database: none", pp.socket_for(_person(me.pw_name, me.pw_uid, ("forge",)), cfg) == "")
        check("(negative) a login here with another number: none", pp.socket_for(_person(me.pw_name, me.pw_uid + 7), cfg) == "")
        check("(negative) no Linux login of that name here: none", pp.socket_for(_person("nobody-here-x", 2000), cfg) == "")
        check("(negative) a name that is no login name: none", pp.socket_for(_person("../etc", me.pw_uid), cfg) == "")
        check("(negative) switched off: none", pp.socket_for(_person(me.pw_name, me.pw_uid), {}) == "")
        os.unlink(want)
        check("(negative) the socket is not running: none (the list page)", pp.socket_for(_person(me.pw_name, me.pw_uid), cfg) == "")
    check("vendor default: the per-person Portal is on", _CFG.get("enable") is True)


def test_terminal_is_the_persons_own():
    from mios_pipe.routing import portal_person as pp
    name = pwd.getpwuid(os.getuid()).pw_name
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: "1"}), mock.patch.object(pp, "settings", lambda: _CFG):
        got = pp.terminal_socket("bash")
    check("a person's Portal opens the person's own terminal socket",
          got == _CFG["terminal_socket"].replace("{user}", name).replace("{variant}", "bash"), got)
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: "1"}), mock.patch.object(pp, "settings", lambda: {}):
        got = pp.terminal_socket("bash")
    check("(negative) without its setting a person's Portal opens no terminal, never the owner's",
          got == "/nonexistent" and got != _VENDOR["ttyd"]["socket"].replace("{variant}", "bash"), got)
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: ""}):
        check("the owner's Portal keeps [ttyd].socket", pp.terminal_socket("bash") == "")


def test_person_portal_shows_only_their_apps():
    from mios_pipe.routing import portal_person as pp
    ports = _VENDOR["ports"]
    services = [{"name": "Terminal · Bash", "port": ports["ttyd_bash"], "kind": "terminal", "container_name": ""},
                {"name": "Terminal · PowerShell", "port": ports["ttyd_powershell"], "kind": "terminal", "container_name": ""},
                {"name": "Code Server", "port": ports["code_server"], "kind": "", "container_name": ""},
                {"name": "Cockpit", "port": ports["cockpit"], "kind": "", "container_name": ""},
                {"name": "Open Webui", "port": ports["open_webui"], "kind": "", "container_name": "mios-open-webui"},
                {"name": "Guacamole", "port": 8220, "kind": "", "container_name": "mios-guacamole"}]
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: "1"}), mock.patch.object(pp, "settings", lambda: _CFG):
        names = [s["name"] for s in pp.visible(services)]
    check("a person's Portal shows their terminal and the apps [desktop.portal.person].apps names",
          names == ["Terminal · Bash", "Open Webui"], names)
    admin = set(_VENDOR["accounts"]["people"]["admin_services"])
    check("(negative) no app of [accounts.people].admin_services is in [desktop.portal.person].apps",
          not any(a.removeprefix("mios-").replace("_", "-") in admin for a in _CFG["apps"]), _CFG["apps"])
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: ""}):
        check("the owner's Portal shows everything", pp.visible(services) == services)


def test_person_portal_menu_is_theirs():
    from mios_pipe.routing import portal_person as pp
    pages = [dict(n) for n in _VENDOR["portal"]["home"]["nav"]]
    ids = {n["id"] for n in pages}
    check("[desktop.portal.person].nav names pages the Portal has", set(_CFG["nav"]) <= ids, set(_CFG["nav"]) - ids)
    check("[desktop.portal.person].services are [ports] keys", set(_CFG["services"]) <= set(_VENDOR["ports"]),
          set(_CFG["services"]) - set(_VENDOR["ports"]))
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: "1"}), mock.patch.object(pp, "settings", lambda: _CFG):
        got = pp.nav(pages)
        pinned = pp.pins(_VENDOR["portal"]["home"]["pins"])
    check("a person's sidebar has only their pages", [n["id"] for n in got] == [n["id"] for n in pages if n["id"] in _CFG["nav"]], got)
    listed = {s for n in got for s in n["services"]}
    check("(negative) no owner page, Cockpit link or owner tool on it",
          not {"overview", "services", "storage", "accounts", "updates"} & {n["id"] for n in got}
          and not any(n["cockpit"] for n in got) and not {"code_server", "cockpit", "guacamole_web", "hermes_dashboard"} & listed, got)
    check("(negative) a default pin they may not open is dropped", "code_server" not in pinned and "forge_http" in pinned, pinned)
    with mock.patch.dict(os.environ, {pp.PERSON_ENV: ""}):
        check("the owner's sidebar and pins stay whole", pp.nav(pages) == pages and pp.pins(["code_server"]) == ["code_server"])


def test_the_login_token_never_reaches_it():
    from mios_pipe.routing import portal, portal_person as pp
    scope = {"scheme": "https", "headers": [
        (b"host", b"portal.t.ts.net"), (b"cookie", f"theme=dark; __Host-{portal.PORTAL_COOKIE}=SECRET; {portal.PORTAL_COOKIE}=SECRET2".encode()),
        (b"authorization", b"Bearer SECRET3"), (b"x-forwarded-for", b"6.6.6.6"), (b"connection", b"keep-alive"),
        (b"accept", b"text/html")]}
    got = pp._forward_headers(scope)
    text = repr(got)
    check("the Portal's cookie and bearer never reach the person's Portal", "SECRET" not in text, text)
    check("other cookies, headers and the browser's host and scheme do", (b"cookie", b"theme=dark") in got
          and (b"accept", b"text/html") in got and (b"x-forwarded-host", b"portal.t.ts.net") in got
          and (b"x-forwarded-proto", b"https") in got, text)
    check("(negative) a forwarded address the browser made up is dropped", "6.6.6.6" not in text and "keep-alive" not in text, text)


def _account_sync():
    path = str(_ROOT / "usr/libexec/mios/mios-account-sync")
    loader = importlib.machinery.SourceFileLoader("mios_account_sync_t", path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


def test_account_sync_starts_and_stops_portals():
    sync = _account_sync()
    logins = [SimpleNamespace(pw_name="gaboo", pw_uid=2000), SimpleNamespace(pw_name="anna", pw_uid=2001),
              SimpleNamespace(pw_name="boss", pw_uid=2002), SimpleNamespace(pw_name="user", pw_uid=1000)]
    person = lambda n, u, **k: {"name": n, "uid": u, "linux": True, "admin": False, "services": {"portal"}, **k}  # noqa: E731
    people = [person("gaboo", 2000), person("anna", 2001, services={"forge"}), person("boss", 2002, admin=True),
              person("user", 1000), person("ghost", 2003), person("moved", 2004)]
    logins.append(SimpleNamespace(pw_name="moved", pw_uid=2999))
    steps = sync.portal_plan(people, logins, True, {"anna", "old"})
    got = [(what, cmd) for what, _n, cmd, _i in steps]
    check("account-sync starts the Portal of a person with portal and a login of that number",
          ("start the Portal of gaboo", ["systemctl", "start", "mios-portal-person@gaboo.socket"]) in got, got)
    check("it stops the Portal of whoever lost it, with its terminal",
          [w for w, _c in got if w.startswith("stop")] == ["stop the Portal of anna", "stop the Portal of old"]
          and "mios-ttyd-person@anna.service" in got[1][1], got)
    check("(negative) never for an administrator, the owner, a person without a login or with another number",
          not any(n in w for w, _c in got for n in ("boss", "user", "ghost", "moved")), got)
    off = sync.portal_plan(people, logins, False, {"gaboo"})
    check("switched off in mios.toml: every running Portal stops, none starts",
          [w for w, *_r in off] == ["stop the Portal of gaboo"], off)
    rules = sync.rules({"desktop": {"portal": {"person": {"enable": True}}}})
    check("the switch is [desktop.portal.person].enable", rules["portals"] is True and sync.rules({})["portals"] is False)


def _unit(name):
    out = {}
    for line in (_ROOT / "usr/lib/systemd/system" / name).read_text().splitlines():
        if "=" in line and not line.startswith("#"):
            key, _, value = line.partition("=")
            out.setdefault(key, []).append(value)
    return out


def test_units_match_ssot():
    sock, svc, tty = _unit("mios-portal-person@.socket"), _unit("mios-portal-person@.service"), _unit("mios-ttyd-person@.service")
    check("the socket unit listens at [desktop.portal.person].socket", sock["ListenStream"] == [_CFG["socket"].replace("{user}", "%i")])
    check("only the person and the owner's Portal process open it",
          sock["SocketUser"] == ["%i"] and sock["SocketGroup"] == [_CFG["front_user"]] and sock["SocketMode"] == ["0660"])
    owner_unit = _unit("mios-agent-pipe.service")
    check("[desktop.portal.person].front_user is the owner's Portal's account", owner_unit["User"] == [_CFG["front_user"]])
    check("the person's Portal runs as the person, in person mode, with no owner credential",
          svc["User"] == ["%i"] and "MIOS_PORTAL_PERSON=1" in svc["Environment"]
          and not any(k in svc for k in ("ImportCredential", "OpenFile", "SupplementaryGroups"))
          and not any("agent-pipe.env" in v for v in svc.get("EnvironmentFile", [])))
    check("its terminal runs as the person in [desktop.portal.person].terminal_socket's directory",
          tty["User"] == ["%i"] and "MIOS_TTYD_PERSON=1" in tty["Environment"]
          and "/run/" + tty["RuntimeDirectory"][0].replace("%i", "{user}") == os.path.dirname(_CFG["terminal_socket"]))
    launch = (_ROOT / "usr/libexec/mios/mios-ttyd-launch").read_text()
    check("the launcher reads the person's socket and shell from [desktop.portal.person]",
          "desktop.portal.person terminal_socket" in launch and "desktop.portal.person shell" in launch)


_SHIM = """import os, sys
fd, uid = int(os.environ.pop("PP_FD")), int(os.environ.pop("PP_UID"))
os.dup2(fd, 3); os.set_inheritable(3, True)
os.setgroups([]); os.setgid(uid); os.setuid(uid)
os.environ.update(LISTEN_FDS="1", LISTEN_PID=str(os.getpid()), MIOS_PORTAL_PERSON="1", HOME="/")
os.chdir(sys.argv[1])
os.execv(sys.executable, [sys.executable, "-u", "server.py"])
"""


class PersonPortal:
    """A real person's Portal (server.py, MIOS_PORTAL_PERSON=1) run as the account nobody on a socket systemd-style,
    from a world-readable copy of this tree. front_user: the account its socket admits besides nobody."""
    NAME = "nobody"

    def __init__(self, front_user="root"):
        self.front_user = front_user

    def __enter__(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-portal-person-", dir="/var/tmp")
        os.chmod(self.tmp, 0o755)
        nobody = pwd.getpwnam(self.NAME)
        readable = subprocess.run(["setpriv", f"--reuid={nobody.pw_uid}", f"--regid={nobody.pw_gid}", "--clear-groups",
                                   "test", "-r", str(_ROOT / "usr/lib/mios/agent-pipe/server.py")]).returncode == 0
        tree = _ROOT if readable else Path(self.tmp, "tree")     # an installed root ("/") is read as it is: no copy
        for part in () if readable else ("usr/lib/mios", "usr/share/mios/mios.toml", "usr/share/mios/portal", "usr/libexec/mios"):
            src, dst = _ROOT / part, tree / part
            dst.parent.mkdir(parents=True, exist_ok=True)
            # Only the sources: an installed tree holds the agent venvs and models (gigabytes).
            skip = shutil.ignore_patterns("__pycache__", ".venv", "venv", "node_modules", "target", "*.gguf", "*.safetensors")
            (shutil.copytree if src.is_dir() else shutil.copy)(src, dst, **({"ignore": skip} if src.is_dir() else {}))
        subprocess.run(["chmod", "-R", "a+rX", self.tmp], check=True)
        user = Path(self.tmp, "user.toml")
        user.write_text(f'[desktop.portal.person]\nfront_user = "{self.front_user}"\n')
        os.chmod(user, 0o644)
        self.path = os.path.join(self.tmp, "p.sock")
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(self.path)
        listener.listen(16)
        os.chmod(self.path, 0o666)       # here the kernel lets everyone in: only the Portal's own check decides
        env = dict(os.environ, PP_FD=str(listener.fileno()), PP_UID=str(pwd.getpwnam(self.NAME).pw_uid),
                   MIOS_VENDOR_TOML=str(tree / "usr/share/mios/mios.toml"), MIOS_TOML=str(tree / "usr/share/mios/mios.toml"),
                   MIOS_USER_TOML=str(user), MIOS_HOST_TOML="/nonexistent", MIOS_TOML_ROOT=str(tree))
        self.log = open(os.path.join(self.tmp, "log"), "w")
        self.proc = subprocess.Popen([sys.executable, "-c", _SHIM, str(tree / "usr/lib/mios/agent-pipe")], env=env,
                                     pass_fds=(listener.fileno(),), stdout=self.log, stderr=subprocess.STDOUT)
        listener.close()
        deadline = time.time() + 120
        while time.time() < deadline and self.proc.poll() is None:
            if os.getuid() == 0 and self.ask("/portal/session", None if self.front_user == "root" else self.front_user)[0]:
                break
            time.sleep(0.3)
        return self

    def ask(self, path, as_user=None):
        """(status, body) of a GET on the socket, by this process or as another account; (0, b"") without an answer."""
        code = ("import http.client, socket, sys\n"
                "class C(http.client.HTTPConnection):\n"
                "    def connect(self):\n"
                "        self.sock = socket.socket(socket.AF_UNIX); self.sock.settimeout(10); self.sock.connect(sys.argv[1])\n"
                "try:\n"
                "    c = C('x', timeout=10); c.request('GET', sys.argv[2]); r = c.getresponse()\n"
                "    sys.stdout.write(str(r.status) + '\\n'); sys.stdout.flush(); sys.stdout.buffer.write(r.read())\n"
                "except Exception:\n"
                "    sys.stdout.write('0\\n')\n")
        argv = [sys.executable, "-c", code, self.path, path]
        if as_user:
            who = pwd.getpwnam(as_user)
            argv = ["setpriv", f"--reuid={who.pw_uid}", f"--regid={who.pw_gid}", "--clear-groups", *argv]
        out = subprocess.run(argv, capture_output=True, timeout=30).stdout
        status, _, body = out.partition(b"\n")
        return int(status or 0), body

    def __exit__(self, *_exc):
        self.proc.terminate()
        try:
            self.proc.wait(30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log.close()
        shutil.rmtree(self.tmp, ignore_errors=True)


def test_live_person_portal_runs_as_the_person():
    if os.getuid() != 0:
        _unrun.append("live person Portal (needs root to run it as nobody)")
        return
    with PersonPortal() as portal:
        status, body = portal.ask("/portal/session")
        check("a person's Portal answers as its own account, never an administrator",
              status == 200 and json.loads(body) == {"signed_in": True, "user": "nobody", "admin": False}, (status, body[:300]))
        status, page = portal.ask("/")
        check("it serves the Portal itself", status == 200 and b"<html" in page.lower(), (status, page[:200]))
        uids = {u for line in open(f"/proc/{portal.proc.pid}/status") if line.startswith("Uid:") for u in line.split()[1:]}
        _ = {line.split()[1] for line in open(f"/proc/{portal.proc.pid}/status") if line.startswith(("Uid:",))}
        check("the process runs as the person (every uid nobody's)", uids == {str(pwd.getpwnam("nobody").pw_uid)}, uids)
        status, _ = portal.ask("/portal/session", as_user="daemon")
        check("(negative) any other account is cut off before it is answered", status == 0, status)
    with PersonPortal(front_user="daemon") as portal:
        status, _ = portal.ask("/portal/session")
        check("(negative) root, when it is not the owner's Portal account, is cut off too", status == 0, status)
        status, _ = portal.ask("/portal/session", as_user="daemon")
        check("the owner's Portal account ([desktop.portal.person].front_user) gets in", status == 200, status)
        status, body = portal.ask("/portal/session", as_user="nobody")
        check("the person themselves gets in", status == 200, (status, body[:200]))


def test_live_owner_portal_forwards_to_it():
    if os.getuid() != 0:
        _unrun.append("live forward (needs root)")
        return
    import test_mios_portal as tp
    from mios_pipe.routing import portal_person as pp
    nobody = pwd.getpwnam("nobody").pw_uid
    with PersonPortal() as person, tp._LiveAgentPipe(shared=True) as pipe:
        pipe.store.run("INSERT INTO account (name, kind, enabled, uid, meta, password_hash) VALUES "
                       "('nobody', 'user', 1, :u, '{\"services\": [\"portal\"]}', 'x')", {"u": nobody})
        cookie = tp.own_login(pipe, "nobody")
        with mock.patch.object(pp, "settings", lambda: {**_CFG, "socket": person.path}):
            status, _h, body = pipe.ask(pipe.tailnet, "/portal/session", Cookie=cookie, X_Forwarded_Proto="https")
            check("the owner's Portal hands a signed-in person to their own Portal (it answers as them)",
                  status == 200 and json.loads(body).get("user") == "nobody", (status, body[:200]))
            port = _VENDOR["ports"]["ttyd_bash"]
            status, _h, _b = pipe.ask(pipe.tailnet, f"ws:/portal/term/{port}", Cookie=cookie, X_Forwarded_Proto="https",
                                     Sec_WebSocket_Protocol="tty")        # as the terminal page asks
            check("websockets go through to it too (the terminal handshake)", status == 101, status)
            pipe.store.run("UPDATE account SET meta = '{\"services\": [\"forge\"]}' WHERE name = 'nobody'")
            status, _h, body = pipe.ask(pipe.tailnet, "/portal/session", Cookie=cookie, X_Forwarded_Proto="https")
            check("(negative) without portal in the login database: the list page, not their Portal",
                  status in (401, 403) and b"nobody" not in body[:100], (status, body[:200]))
        status, _h, body = pipe.ask(pipe.tailnet, "/portal/session", Cookie=tp.own_login(pipe), X_Forwarded_Proto="https")
        check("(negative) the owner is never forwarded to a person's Portal", b'"user": "nobody"' not in body and b'"user":"nobody"' not in body, body[:200])


def main():
    for test in (test_who_gets_a_portal_of_their_own, test_terminal_is_the_persons_own, test_person_portal_shows_only_their_apps,
                 test_person_portal_menu_is_theirs, test_the_login_token_never_reaches_it, test_account_sync_starts_and_stops_portals, test_units_match_ssot,
                 test_live_person_portal_runs_as_the_person, test_live_owner_portal_forwards_to_it):
        test()
    for name in _unrun:
        print(f"[UNRUN] {name}")
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}" + (f" ({len(_unrun)} unrun)" if _unrun else ""))
    return 1 if _fails else 0


if __name__ == "__main__":
    sys.exit(main())
