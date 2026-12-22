#!/usr/bin/env python3
# AI-hint: PAM conversation tests of ADR-0033 D2/D3, unprivileged: the stacks `mios-credential sign-in render` builds are loaded from a throwaway PAM folder (pam_start_confdir) with a fake user database, the real pam_google_authenticator/pam_u2f when their files are given, pam_mios_approve.so built from source and a fake Portal on a unix socket. Every method and mode, wrong and empty codes, timeouts, a database that does not answer, a forged socket. Never a live /etc/pam.d, never root.
# AI-related: usr/lib/mios/mios_sign_in.py, usr/lib/mios/pam/pam_mios_approve.c, tests/fixtures/pam/pam-converse.c, tests/fixtures/pam/pam_mios_test_unix.c, tests/fixtures/pam/pam_mios_test_key.c, usr/lib/pam.d/mios-second-factor
"""usage: tests/test-sign-in-pam.py [--modules DIR]
DIR holds pam_google_authenticator.so and pam_u2f.so (default /usr/lib64/security); without them those cases are SKIPPED,
the rest still runs. Fedora ships both (google-authenticator, pam-u2f); `dnf download` + rpm2cpio into a scratch folder
gives them without installing anything."""

import base64
import copy
import hashlib
import hmac
import http.server
import os
import pathlib
import shutil
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_sign_in as m  # noqa: E402

if os.geteuid() == 0:
    # Never as root: these tests use fakes of PAM modules and must never reach the machine's own sign-in. A root runner
    # (a CI container) runs them as nobody instead, which needs only the tree readable and a writable /tmp.
    if shutil.which("setpriv") and not os.environ.get("MIOS_SIGN_IN_PAM_DROPPED"):
        os.execvp("setpriv", ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups", "env", "USER=nobody",
                              "HOME=/tmp", "TMPDIR=/tmp", "MIOS_SIGN_IN_PAM_DROPPED=1", sys.executable, *sys.argv])
    sys.exit("refusing to run as root: these tests use fakes of PAM modules and must never reach the machine's own sign-in")

failed = 0
ME = os.environ.get("USER") or __import__("pwd").getpwuid(os.getuid()).pw_name
VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def check(name, ok, detail=""):
    global failed
    failed += not ok
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + ("" if ok else f" -- {detail}"))


def code(secret_file, at=None):
    key = base64.b32decode(pathlib.Path(secret_file).read_text().splitlines()[0])
    h = hmac.new(key, struct.pack(">Q", int(at or time.time()) // 30), hashlib.sha1).digest()
    o = h[-1] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1000000)


class Portal:
    """A fake of the Portal's root-only socket: answers open/wait/connected as told and records what it was asked."""

    def __init__(self, folder):
        self.dir = pathlib.Path(folder, "run")
        self.dir.mkdir(mode=0o700)
        self.path = str(self.dir / "sign-in.sock")
        self.calls, self.answer, self.open_answer = [], "allow", None
        portal = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
                form = dict(urllib.parse.parse_qsl(body, keep_blank_values=True))
                portal.calls.append((self.path, form))
                if self.path == "/portal/approvals/open":
                    text = portal.open_answer or "ok abc123 42"
                elif self.path == "/portal/approvals/wait":
                    if portal.answer == "hang":
                        time.sleep(8)
                    text = portal.answer
                else:
                    text = "ok"
                raw = (text + "\n").encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
            daemon_threads = True
        self.server = Server(self.path, Handler)
        os.chmod(self.path, 0o600)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def reset(self, answer="allow", open_answer=None):
        self.calls, self.answer, self.open_answer = [], answer, open_answer

    def asked(self):
        return [c[0].rsplit("/", 1)[-1] for c in self.calls]


class Helper(Portal):
    """A fake of the root helper (mios-sign-in-helper) on its open socket: a code is right when it is `good` and comes
    with the right password; approvals are answered as told."""

    def __init__(self, folder):
        self.good, self.password = "", ""
        helper = self
        base = pathlib.Path(folder, "person")
        base.mkdir(mode=0o755)
        super().__init__(str(base))
        os.chmod(self.dir, 0o755)
        os.chmod(self.path, 0o666)
        handler = self.server.RequestHandlerClass
        old = handler.do_POST

        def do_POST(h):
            if h.path != "/code":
                return old(h)
            form = dict(urllib.parse.parse_qsl(h.rfile.read(int(h.headers.get("Content-Length") or 0)).decode(),
                                               keep_blank_values=True))
            helper.calls.append((h.path, form))
            ok = form.get("code") == helper.good and form.get("password") == helper.password
            raw = ("ok\n" if ok else "no wrong code\n").encode()
            h.send_response(200)
            h.send_header("Content-Length", str(len(raw)))
            h.end_headers()
            h.wfile.write(raw)
        handler.do_POST = do_POST


class Lab:
    def __init__(self, folder, modules):
        self.dir = pathlib.Path(folder)
        self.build = self.dir / "build"
        self.build.mkdir()
        cc = shutil.which("cc") or shutil.which("gcc")
        for src, out, shared in (("tests/fixtures/pam/pam-converse.c", "pam-converse", False),
                                 ("tests/fixtures/pam/pam_mios_test_unix.c", "pam_mios_test_unix.so", True),
                                 ("tests/fixtures/pam/pam_mios_test_key.c", "pam_mios_test_key.so", True),
                                 ("usr/lib/mios/pam/pam_mios_approve.c", "pam_mios_approve.so", True)):
            subprocess.run([cc, "-O2", "-Wall", "-Wextra", "-Werror", *(["-fPIC", "-shared"] if shared else []),
                            "-o", str(self.build / out), str(ROOT / src), "-lpam"], check=True)
        self.ga = os.path.join(modules, "pam_google_authenticator.so")
        self.u2f = os.path.join(modules, "pam_u2f.so")
        self.real = os.path.exists(self.ga) and os.path.exists(self.u2f)
        (self.dir / "users").write_text(f"{ME}:right horse\n")
        self.totp = self.dir / "totp"
        self.totp.mkdir(mode=0o700)
        self.touched = self.dir / "touched"
        (self.dir / "u2f_keys").write_text(f"{ME}:AAAA,BBBB,es256,+presence\n")
        self.portal = Portal(folder)
        self.helper = Helper(folder)
        self.pamd = self.dir / "pam.d"

    def fresh_secret(self, s):
        path = self.totp / ME
        if path.exists():
            path.chmod(0o600)
            path.unlink()
        path.write_text(m.totp_file(m.new_secret(), s))
        path.chmod(0o400)
        return path

    def local(self, text, key="fake"):
        """The rendered text with this lab's files in place of the machine's."""
        text = text.replace("pam_unix.so", f"{self.build}/pam_mios_test_unix.so db={self.dir}/users")
        text = text.replace(f"person_socket={m.HELPER_SOCKET}", f"person_socket={self.helper.path}")
        text = text.replace(f" socket={m.SOCKET}", f" socket={self.portal.path}")
        text = text.replace(m.MODULE, str(self.build / m.MODULE))
        text = text.replace(f"secret={m.TOTP_DIR}/", f"secret={self.totp}/").replace("user=root", f"user={ME}")
        text = text.replace("pam_google_authenticator.so", self.ga)
        if key == "fake":
            text = text.replace("pam_u2f.so", f"{self.build}/pam_mios_test_key.so touched={self.touched}")
        else:
            text = text.replace("pam_u2f.so", self.u2f).replace(f"authfile={m.AUTHFILE}", f"authfile={self.dir}/u2f_keys")
        return text

    def install(self, s, key="fake"):
        if self.pamd.exists():
            shutil.rmtree(self.pamd)
        self.pamd.mkdir()
        (self.pamd / m.SUBSTACK).write_text(self.local(m.substack(s), key))
        for name in ("system-auth", "password-auth"):
            (self.pamd / name).write_text(self.local((ROOT / "usr/lib/pam.d" / name).read_text()))
        (self.pamd / "postlogin").write_text("session optional pam_permit.so\n")
        for name in ("greetd", "mios-rdp", "mios-remote-login", "wayvnc"):
            svc = m.PAM_SERVICES[name]
            (self.pamd / name).write_text(self.local(m.switch_service(name, (ROOT / svc["file"]).read_text(), s), key))
        # login and cockpit as Fedora ships them (their auth lines), switched the same way
        (self.pamd / "login").write_text(self.local(m.switch_service(
            "login", "#%PAM-1.0\nauth       substack     system-auth\nauth       include      postlogin\n", s), key))
        (self.pamd / "cockpit").write_text(self.local(m.switch_service(
            "cockpit", "#%PAM-1.0\nauth       required     pam_sepermit.so\nauth       substack     password-auth\n"
            "auth       include      postlogin\n", s), key))
        (self.pamd / "hyprlock").write_text(self.local(m.switch_service("hyprlock", "auth        include     login\n", s), key))

    def sign_in(self, service, *answers, rhost=""):
        out = subprocess.run([str(self.build / "pam-converse"), str(self.pamd), service, ME,
                              *(["--rhost", rhost] if rhost else []), "--", *answers],
                             capture_output=True, text=True, timeout=60)
        lines = out.stdout.splitlines()
        return {"ok": out.returncode == 0, "prompts": [x[8:] for x in lines if x.startswith("PROMPT: ")],
                "info": [x[6:] for x in lines if x.startswith("INFO: ")], "out": out.stdout + out.stderr}


def settings(**changes):
    data = copy.deepcopy(VENDOR)
    data["security"]["sign_in"].update(changes)
    return m.settings(data)


def run(lab):
    P = lab.portal
    on = settings(mode="on", services=["login", "greetd", "cockpit", "mios-rdp", "mios-remote-login", "portal"])
    lab.install(on)
    pw = "right horse"

    # ── several prompts (greetd, login, cockpit, mios-remote-login) ──
    P.reset()
    r = lab.sign_in("greetd", "wrong", "", "")
    check("on: a wrong password is refused before any second factor", not r["ok"] and r["prompts"] == ["Password: "] and not P.calls, r)
    lab.touched.touch()
    P.reset()
    r = lab.sign_in("greetd", pw)
    check("on: the key touched here lets in, no code, no approval", r["ok"] and len(r["prompts"]) == 1 and not P.calls, r)
    lab.touched.unlink()
    if lab.real:
        secret = lab.fresh_secret(on)
        P.reset()
        r = lab.sign_in("login", pw, code(secret))
        check("on: password and the right code let in, no approval", r["ok"] and r["prompts"][1].startswith("Verification code") and not P.calls, r)
        lab.fresh_secret(on)
        P.reset(answer="deny")
        r = lab.sign_in("login", pw, "000000")
        check("on: a wrong code goes on to the approval, and a no refuses", not r["ok"] and P.asked() == ["open", "wait"], r)
        P.reset(answer="allow")
        r = lab.sign_in("cockpit", pw, "")
        check("on: an empty code asks the other screens, and their yes lets in", r["ok"] and P.asked() == ["open", "wait"], r)
        check("on: the sign-in shows the number to choose", any("choose 42" in x for x in r["info"]), r["info"])
        check("on: the request names the service and asks with a number",
              P.calls[0][1].get("service") == "cockpit" and P.calls[0][1].get("numbers") == "1" and P.calls[0][1].get("user") == ME, P.calls)
        P.reset(answer="timeout")
        r = lab.sign_in("greetd", pw, "")
        check("on: nobody answers in time: refused", not r["ok"], r)
        P.reset(answer="unavailable")
        r = lab.sign_in("mios-remote-login", pw, "")
        check("on: the database does not answer: refused", not r["ok"], r)
        P.reset(open_answer="refused too many sign-ins are waiting from this source")
        r = lab.sign_in("greetd", pw, "")
        check("on: too many waiting from one source: refused without a wait", not r["ok"] and P.asked() == ["open"], r)
        # a code is used once (DISALLOW_REUSE): the same code a second time does not open
        secret = lab.fresh_secret(on)
        c = code(secret)
        P.reset(answer="deny")
        first, second = lab.sign_in("login", pw, c), lab.sign_in("login", pw, c)
        check("on: the same code works once", first["ok"] and not second["ok"], (first, second))
        # the real key module with no key plugged in fails without a prompt and the code is asked next
        lab.install(on, key="real")
        secret = lab.fresh_secret(on)
        P.reset()
        r = lab.sign_in("greetd", pw, code(secret))
        check("on: no key plugged in (real pam_u2f): no touch prompt, the code is asked", r["ok"] and len(r["prompts"]) == 2
              and not any("touch" in x.lower() for x in r["info"]), r)
        lab.install(on)
    else:
        print("SKIPPED: code and real-key cases (no pam_google_authenticator.so / pam_u2f.so in --modules)")
    # the module never trusts a socket others could have made
    (lab.totp / ME).exists() and (lab.totp / ME).chmod(0o600)
    (lab.totp / ME).exists() and (lab.totp / ME).unlink()
    os.chmod(P.path, 0o666)
    P.reset(answer="allow")
    r = lab.sign_in("greetd", pw, "")
    check("on: a socket others can open is not the Portal: refused, nothing asked", not r["ok"] and not P.calls, r)
    os.chmod(P.path, 0o600)
    os.chmod(P.dir, 0o777)
    r = lab.sign_in("greetd", pw, "")
    check("on: a socket in a folder others can write is not the Portal either", not r["ok"] and not P.calls, r)
    os.chmod(P.dir, 0o700)
    os.rename(P.path, P.path + ".gone")
    r = lab.sign_in("greetd", pw, "")
    check("on: no Portal at all: refused", not r["ok"], r)
    os.rename(P.path + ".gone", P.path)
    P.reset()
    r = lab.sign_in("hyprlock", pw)
    check("on: a service that is not listed (hyprlock through login) keeps the password alone", r["ok"] and not P.calls
          and r["prompts"] == ["Password: "], r)

    # ── one field (mios-rdp): the password followed by the code, or the password alone and the approval ──
    if lab.real:
        secret = lab.fresh_secret(on)
        P.reset()
        r = lab.sign_in("mios-rdp", pw + code(secret), rhost="100.64.0.9")
        check("on, one field: password and code in one field let in, no approval", r["ok"] and not P.calls, r)
        secret = lab.fresh_secret(on)
        P.reset()
        r = lab.sign_in("mios-rdp", "wrong" + code(secret), "wrong" + code(secret), rhost="100.64.0.9")
        check("on, one field: a right code with a wrong password is refused", not r["ok"] and not P.calls, r)
    P.reset(answer="allow")
    r = lab.sign_in("mios-rdp", pw, pw, rhost="100.64.0.9")
    check("on, one field: the password alone asks the other screens without a number, and a yes lets in",
          r["ok"] and P.asked() == ["open", "wait"] and P.calls[0][1].get("numbers") == "0"
          and P.calls[0][1].get("rhost") == "100.64.0.9", (r, P.calls))
    P.reset(answer="allow")
    r = lab.sign_in("mios-rdp", pw + "123456", pw + "123456", rhost="100.64.0.9")
    check("on, one field: a wrong code makes the whole field the password, which is wrong: refused, nothing asked",
          not r["ok"] and not P.calls, r)
    strict = settings(mode="on", services=["mios-rdp"], approval_without_number=False)
    lab.install(strict)
    P.reset(answer="allow")
    r = lab.sign_in("mios-rdp", pw, pw)
    check("on, approval_without_number = false: the password alone over RDP is refused, nobody is asked", not r["ok"] and not P.calls, r)

    # ── dry run: asked the same, let in, said so ──
    dry = settings(mode="dry-run", services=["login", "greetd", "mios-rdp"])
    lab.install(dry)
    P.reset(answer="deny")
    r = lab.sign_in("greetd", pw, "")
    check("dry-run: a no still lets in and says it would have been refused",
          r["ok"] and P.asked() == ["open", "wait"] and any("would have been refused" in x for x in r["info"]), r)
    P.reset(answer="unavailable")
    r = lab.sign_in("mios-rdp", pw, pw)
    check("dry-run: the database does not answer: in, and said", r["ok"] and any("would have been refused" in x for x in r["info"]), r)
    r = lab.sign_in("greetd", "wrong", "")
    check("dry-run: a wrong password is still refused", not r["ok"], r)
    os.rename(P.path, P.path + ".gone")
    r = lab.sign_in("greetd", pw, "")
    check("dry-run: without the Portal: in", r["ok"], r)
    os.rename(P.path + ".gone", P.path)
    (lab.build / m.MODULE).rename(lab.build / "moved.so")
    r = lab.sign_in("greetd", pw, "")
    check("dry-run: without pam_mios_approve.so installed: in", r["ok"], r)
    (lab.build / "moved.so").rename(lab.build / m.MODULE)

    # ── off: as today ──
    off = settings(mode="off")
    lab.install(off)
    P.reset()
    for svc in ("greetd", "mios-rdp", "login", "cockpit"):
        r = lab.sign_in(svc, pw)
        check(f"off: {svc} asks the password alone", r["ok"] and r["prompts"] == ["Password: "] and not P.calls, r)
    person(lab, pw)
    on_without_approval = settings(mode="on", services=["login"], methods=["totp"])
    lab.install(on_without_approval)
    P.reset()
    r = lab.sign_in("login", pw, "")
    check("on, methods = [\"totp\"]: an empty code is refused and nobody is asked", not r["ok"] and not P.calls, r)


def person(lab, pw):
    """hyprlock and wayvnc run as the person: PAM's code file and the Portal's socket are root's, so the root helper
    answers there (owner, 5 December 04:50). Here the code file is unreadable, as it is for the person."""
    P, H = lab.portal, lab.helper
    on = settings(mode="on", services=["login", "greetd", "hyprlock", "wayvnc", "mios-rdp"])
    lab.install(on)
    secret = lab.fresh_secret(on)
    os.chmod(secret, 0o000)         # what the person sees of root's 0400 file
    H.password, H.good = pw, "246810"
    P.reset()
    H.reset()
    r = lab.sign_in("hyprlock", pw, "246810")
    check("person, on: the lock screen takes the code of the app through the helper", r["ok"] and H.asked() == ["code"]
          and not P.calls and any("Code of your app" in x for x in r["prompts"]), (r, H.calls))
    check("person: the helper gets the service and the password the sign-in checked, never another account",
          H.calls[0][1].get("service") == "hyprlock" and H.calls[0][1].get("password") == pw and H.calls[0][1].get("user") == ME,
          H.calls)
    H.reset(answer="allow")
    r = lab.sign_in("hyprlock", pw, "")
    check("person, on: an empty code asks the other screens through the helper, with the password",
          r["ok"] and H.asked() == ["open", "wait"] and not P.calls and H.calls[0][1].get("password") == pw
          and H.calls[0][1].get("numbers") == "1", (r, H.calls))
    H.reset(answer="allow")
    r = lab.sign_in("hyprlock", pw, "x")
    check("person, on: hyprlock sends no empty answer, so any letter asks the other screens and spends no code attempt",
          r["ok"] and H.asked() == ["open", "wait"] and not P.calls, (r, H.calls))
    H.reset(answer="deny")
    r = lab.sign_in("hyprlock", pw, "135791")
    check("person, on: a wrong code goes on to the approval, and a no refuses", not r["ok"]
          and H.asked() == ["code", "open", "wait"], (r, H.calls))
    H.reset(answer="allow")
    r = lab.sign_in("hyprlock", "wrong", "246810")
    check("person, on: a wrong password asks nothing at all", not r["ok"] and not H.calls and not P.calls, r)
    # one field (wayvnc)
    H.reset()
    r = lab.sign_in("wayvnc", pw + "246810")
    check("person, one field: password and code in one field let in through the helper",
          r["ok"] and H.asked() == ["code"] and H.calls[0][1].get("password") == pw and H.calls[0][1].get("code") == "246810",
          (r, H.calls))
    H.reset(answer="allow")
    r = lab.sign_in("wayvnc", pw, pw)
    check("person, one field: the password alone asks the other screens without a number",
          r["ok"] and H.asked() == ["open", "wait"] and H.calls[0][1].get("numbers") == "0", (r, H.calls))
    H.reset(answer="allow")
    r = lab.sign_in("wayvnc", pw + "123456", pw + "123456")
    check("person, one field: a wrong code makes the whole field the password, which is wrong: refused",
          not r["ok"] and H.asked() == ["code"], (r, H.calls))
    # the root services never use the helper
    H.reset(answer="allow")
    P.reset(answer="allow")
    r = lab.sign_in("greetd", pw, "")
    check("person: a root service never asks the helper and has no extra prompt", not H.calls and P.asked() == ["open", "wait"]
          and len(r["prompts"]) == (2 if lab.real else 1), (r, H.calls))
    # a helper socket in a folder others could write is nobody's
    os.chmod(H.dir, 0o777)
    H.reset(answer="allow")
    r = lab.sign_in("hyprlock", pw, "246810")
    check("person: a helper socket in a folder others can write is refused, nothing asked", not r["ok"] and not H.calls, r)
    os.chmod(H.dir, 0o755)
    os.chmod(secret, 0o400)


def static():
    def refused(**changes):
        try:
            settings(**changes)
        except m.SignInError:
            return True
        return False
    check("vendor default is off: every stack stays as the image has it", VENDOR["security"]["sign_in"]["mode"] == "off")
    check("mode on with hyprlock and wayvnc listed is built: the root helper answers there", not refused(mode="on"))
    check("mode on without totp is refused", refused(mode="on", services=["login"], methods=["fido2", "approval"]))
    check("ssh_password = true is refused: sshd never changes", refused(ssh_password=True))
    check("sudo, sshd, system-auth can never be listed", all(refused(services=[x]) for x in ("sudo", "sshd", "system-auth")))
    check("an unknown mode is refused", refused(mode="maybe"))
    for mode in ("on", "dry-run", "off"):
        s = settings(mode=mode, services=["login", "mios-rdp"])
        text = m.substack(s)
        rows = [x for x in text.splitlines() if x and not x.startswith("#")]
        check(f"{mode}: never nouserok, never alwaysok", "nouserok" not in text and "alwaysok" not in text)
        check(f"{mode}: pam_u2f with one origin, absolute authfile, presence, no PIN, cue", mode == "off" or all(
            f in text for f in ("origin=pam://mios", "appid=pam://mios", f"authfile={m.AUTHFILE}", "userpresence=1",
                                "pinverification=0", " cue")))
        check(f"{mode}: the TOTP secret is root's file", mode == "off" or "secret=/etc/mios/sign-in/totp/${USER} user=root" in text)
        first_factor = next((i for i, x in enumerate(rows) if any(k in x for k in ("pam_u2f", "pam_google", "pam_mios_approve"))), len(rows))
        before = [x for x in rows[:first_factor] if "pam_unix" in x]
        check(f"{mode}: pam_unix comes before every second factor", mode == "off" or len(before) == 2 and "requisite" in rows[3], rows)
        dry_ok = ("dry_run" in text) == (mode == "dry-run")
        check(f"{mode}: dry_run only in dry-run", dry_ok)
    # the repo's files are what the vendor settings render
    s = m.settings(VENDOR)
    check("usr/lib/pam.d/mios-second-factor is the vendor render", (ROOT / "usr/lib/pam.d" / m.SUBSTACK).read_text() == m.substack(s))
    for name in ("greetd", "mios-rdp", "wayvnc", "mios-remote-login"):
        path = ROOT / m.PAM_SERVICES[name]["file"]
        check(f"{path.relative_to(ROOT)} is the vendor render", path.read_text() == m.switch_service(name, path.read_text(), s))
        check(f"{path.relative_to(ROOT)}: the image's file does not include the substack (vendor mode off)",
              m.SUBSTACK not in path.read_text() and m.MODULE not in path.read_text())
        switched = m.switch_service(name, path.read_text(), settings(mode="on", services=[name]))
        back = m.switch_service(name, switched, settings(mode="off"))
        check(f"{path.relative_to(ROOT)}: on, then off gives back exactly the file of before",
              m.SUBSTACK in switched and back == path.read_text(), back)
    for name in ("usr/lib/pam.d/system-auth", "usr/lib/pam.d/password-auth"):
        text = (ROOT / name).read_text()
        check(f"{name} never asks the second factor", m.SUBSTACK not in text and m.MODULE not in text)
    ssh = [f for d in ("usr/lib/ssh", "etc/ssh") if (ROOT / d).is_dir() for f in (ROOT / d).rglob("*") if f.is_file()]
    check("sshd settings never name the second factor",
          not any(m.SUBSTACK in f.read_text(errors="replace") or m.MODULE in f.read_text(errors="replace") for f in ssh))


def renders():
    """`mios-credential sign-in render` into throwaway roots: where it writes on a machine, what "on" needs first, and the
    state PAM's code module keeps in its file."""
    def data(**changes):
        d = copy.deepcopy(VENDOR)
        d["security"]["sign_in"].update(changes)
        return d

    def machine(folder, modules=("pam_u2f.so", "pam_google_authenticator.so", m.MODULE), owner="anna", code=True):
        root, store = pathlib.Path(folder, "root"), pathlib.Path(folder, "store")
        (root / "etc/pam.d").mkdir(parents=True)
        (root / "usr/lib/pam.d").mkdir(parents=True)
        (root / "usr/lib64/security").mkdir(parents=True)
        for each in modules:
            (root / "usr/lib64/security" / each).write_text("")
        (root / "etc/passwd").write_text(f"root:x:0:0::/root:/bin/bash\n{owner}:x:1000:1000::/home/{owner}:/bin/bash\n")
        for name in ("login", "greetd"):
            (root / "etc/pam.d" / name).write_text((ROOT / "etc/pam.d/greetd").read_text() if name == "greetd" else
                                                   "#%PAM-1.0\nauth       substack     system-auth\nauth       include      postlogin\n")
        for name in ("mios-rdp", "wayvnc", "mios-remote-login"):
            (root / "usr/lib/pam.d" / name).write_text((ROOT / "usr/lib/pam.d" / name).read_text())
        store.mkdir(mode=0o700)
        if code:
            fd = os.open(store / f"{owner}.json", os.O_WRONLY | os.O_CREAT, 0o600)
            os.write(fd, ('{"secret": "%s"}' % m.new_secret()).encode())
            os.close(fd)
        return root, store

    def refused(root, store, d):
        try:
            m.render(d, str(root), store_dir=str(store), host=True, log=lambda _m: None)
        except m.SignInError:
            return True
        return False
    on = data(mode="on", services=["login", "greetd", "mios-rdp"])
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder)
        before = {p: p.read_text() for p in (root / "usr").rglob("*") if p.is_file()}
        m.render(data(mode="dry-run"), str(root), store_dir=str(store), host=True, log=lambda _m: None)
        check("on a machine the substack goes to /etc/pam.d, where an image update cannot undo the owner's mode",
              (root / "etc/pam.d" / m.SUBSTACK).exists() and not (root / "usr/lib/pam.d" / m.SUBSTACK).exists())
        check("on a machine nothing under /usr is written", {p: p.read_text() for p in (root / "usr").rglob("*") if p.is_file()} == before)
        check("on a machine the package files of /etc/pam.d are switched", m.SUBSTACK in (root / "etc/pam.d/login").read_text())
        m.render(data(mode="off"), str(root), store_dir=str(store), host=True, log=lambda _m: None)
        check("off on a machine: the substack in /etc/pam.d asks the password alone for every service",
              "pam_succeed_if" not in (root / "etc/pam.d" / m.SUBSTACK).read_text()
              and (root / "etc/pam.d/login").read_text().count(m.SUBSTACK) == 0)
        (root / "etc/pam.d/mios-rdp").write_text((ROOT / "usr/lib/pam.d/mios-rdp").read_text())
        m.render(data(mode="off"), str(root), store_dir=str(store), host=True, log=lambda _m: None)
        check("a machine's own copy of an image stack in /etc/pam.d is switched there",
              m.SUBSTACK not in (root / "etc/pam.d/mios-rdp").read_text())
    vendor_own = m.own_logins(VENDOR)
    check("the services the tailnet reaches with a login of their own are named (they take the password alone)",
          "portal" not in vendor_own and all(VENDOR["tailscale"]["serve"]["routes"][x]["require_auth"] for x in vendor_own))
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder)
        said = []
        d = data(mode="dry-run")
        d["tailscale"]["serve"]["routes"]["code_server"].update(enabled=True, require_auth=True, through_portal=False)
        m.render(d, str(root), store_dir=str(store), host=True, log=said.append)
        check("render says which tailnet services skip the second factor", any("code_server" in x and "password alone" in x
                                                                              for x in said), said)
    # The Portal's gate (through_portal, ADR-0033 D1.4) is not on main: a route with its own login is named, never hidden.
    check("a route marked through_portal is no longer named", "code_server" not in m.own_logins(
        {"tailscale": {"serve": {"routes": {"code_server": {"enabled": True, "require_auth": True, "through_portal": True}}}}}))
    person_on = data(mode="on", services=["login", "hyprlock", "wayvnc"])
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder)
        check("on with hyprlock and wayvnc is refused while the root helper is missing", refused(root, store, person_on))
        (root / m.HELPER).parent.mkdir(parents=True)
        (root / m.HELPER).write_text("")
        check("on with hyprlock and wayvnc is rendered with the root helper", not refused(root, store, person_on)
              and f"person=hyprlock:wayvnc person_socket={m.HELPER_SOCKET}" in (root / "etc/pam.d" / m.SUBSTACK).read_text())
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder, modules=("pam_u2f.so", m.MODULE))
        check("on is refused while the code module is not installed (the console would have no code)",
              refused(root, store, on) and not (root / "etc/pam.d" / m.SUBSTACK).exists())
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder, code=False)
        check("on is refused while the owner has no code app here", refused(root, store, on)
              and not (root / "etc/pam.d" / m.SUBSTACK).exists())
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder, owner="anna")
        os.rename(store / "anna.json", store / "user.json")
        check("on is refused when the code app belongs to another name than the owner's account here",
              refused(root, store, on))
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder)
        check("on is rendered when the modules and the owner's code are there", not refused(root, store, on)
              and "pam_deny" in (root / "etc/pam.d" / m.SUBSTACK).read_text())
        totp = root / m.TOTP_DIR.lstrip("/") / "anna"
        check("the owner's code file is root's 0400", totp.stat().st_mode & 0o777 == 0o400)
        # what pam_google_authenticator writes back after a sign-in
        used = totp.read_text().replace('" DISALLOW_REUSE\n', '" DISALLOW_REUSE 59000001 59000002\n').replace(
            '" RATE_LIMIT 3 30\n', '" RATE_LIMIT 3 30 1770000000 1770000010\n')
        os.chmod(totp, 0o600)
        totp.write_text(used)
        os.chmod(totp, 0o400)
        said = []
        rc = m.render(on, str(root), store_dir=str(store), host=True, check=True, log=said.append)
        check("the module's own state in the code file is not drift", rc == 0 and not [x for x in said if "would change" in x], said)
        m.render(on, str(root), store_dir=str(store), host=True, log=lambda _m: None)
        check("rendering again keeps the used codes (no code opens twice)", totp.read_text() == used)
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-render-") as folder:
        root, store = machine(folder)
        (root / m.TOTP_DIR.lstrip("/")).parent.mkdir(parents=True)
        (root / m.TOTP_DIR.lstrip("/")).write_text("not a folder")
        try:
            m.render(on, str(root), store_dir=str(store), host=True, log=lambda _m: None)
        except OSError:
            pass
        check("a code file that cannot be written stops the render before any stack asks for it",
              not (root / "etc/pam.d" / m.SUBSTACK).exists() and m.SUBSTACK not in (root / "etc/pam.d/login").read_text())


def can_build():
    """Whether a C compiler and libpam's headers are here: the conversation cases build their modules from source."""
    cc = shutil.which("cc") or shutil.which("gcc")
    if not cc:
        return False
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-cc-") as folder:
        src = pathlib.Path(folder, "probe.c")
        src.write_text("#include <security/pam_appl.h>\nint main(void){return pam_start_confdir == 0;}\n")
        return subprocess.run([cc, "-o", str(pathlib.Path(folder, "probe")), str(src), "-lpam"],
                              capture_output=True).returncode == 0


def main():
    modules = sys.argv[sys.argv.index("--modules") + 1] if "--modules" in sys.argv else "/usr/lib64/security"
    static()
    renders()
    if not can_build():
        print("SKIPPED: PAM conversation cases (no C compiler or libpam headers with pam_start_confdir)")
        print("FAILED" if failed else "OK")
        return 1 if failed else 0
    with tempfile.TemporaryDirectory(prefix="mios-sign-in-pam-") as folder:
        lab = Lab(folder, modules)
        try:
            run(lab)
        finally:
            lab.portal.server.shutdown()
            lab.helper.server.shutdown()
    print("FAILED" if failed else "OK")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
