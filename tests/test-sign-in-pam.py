#!/usr/bin/env python3
# AI-hint: PAM conversation tests of ADR-0033 D2/D3, unprivileged: the stacks `mios-credential sign-in render` builds are loaded from a throwaway PAM folder (pam_start_confdir) with a fake user database, the real pam_google_authenticator/pam_u2f when their files are given, pam_mios_approve.so built from source and a fake Portal on a unix socket. Every method and mode, wrong and empty codes, timeouts, a database that does not answer, a forged socket. Never a live /etc/pam.d, never root.
# AI-related: src/mios-rs/mios-runtime/src/shared/mios_sign_in.rs, tools/lib/miosd.sh, usr/lib/mios/pam/pam_mios_approve.c, tests/fixtures/pam/pam-converse.c, tests/fixtures/pam/pam_mios_test_unix.c, tests/fixtures/pam/pam_mios_test_key.c, usr/lib/pam.d/mios-second-factor
"""usage: tests/test-sign-in-pam.py [--modules DIR]
DIR holds pam_google_authenticator.so and pam_u2f.so (default /usr/lib64/security); without them those cases are SKIPPED,
the rest still runs. Fedora ships both (google-authenticator, pam-u2f); `dnf download` + rpm2cpio into a scratch folder
gives them without installing anything."""

import base64
import hashlib
import hmac
import http.server
import json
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
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[1]
# The names the rendered stacks use on a machine; the lab puts its own files in their place.
SUBSTACK, MODULE = "mios-second-factor", "pam_mios_approve.so"
AUTHFILE, TOTP_DIR = "/etc/mios/sign-in/u2f_keys", "/etc/mios/sign-in/totp"
SOCKET, HELPER_SOCKET = "/run/mios-sign-in/sign-in.sock", "/run/mios-sign-in-person/helper.sock"
# Each service's file. login, cockpit and hyprlock as Fedora ships them (their auth lines).
SERVICES = {
    "greetd": ("etc/pam.d/greetd", None),
    "mios-rdp": ("usr/lib/pam.d/mios-rdp", None),
    "mios-remote-login": ("usr/lib/pam.d/mios-remote-login", None),
    "wayvnc": ("usr/lib/pam.d/wayvnc", None),
    "login": ("etc/pam.d/login", "#%PAM-1.0\nauth       substack     system-auth\nauth       include      postlogin\n"),
    "cockpit": ("etc/pam.d/cockpit", "#%PAM-1.0\nauth       required     pam_sepermit.so\n"
                "auth       substack     password-auth\nauth       include      postlogin\n"),
    "hyprlock": ("etc/pam.d/hyprlock", "auth        include     login\n"),
}

if os.geteuid() == 0:
    # Never as root: these tests use fakes of PAM modules and must never reach the machine's own sign-in. A root runner
    # (a CI container) runs them as nobody instead, which needs only the tree readable and a writable /tmp.
    if shutil.which("setpriv") and not os.environ.get("MIOS_SIGN_IN_PAM_DROPPED"):
        os.execvp("setpriv", ["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups", "env", "USER=nobody",
                              "HOME=/tmp", "TMPDIR=/tmp", "MIOS_SIGN_IN_PAM_DROPPED=1", sys.executable, *sys.argv])
    sys.exit("refusing to run as root: these tests use fakes of PAM modules and must never reach the machine's own sign-in")

failed = 0
ME = os.environ.get("USER") or __import__("pwd").getpwuid(os.getuid()).pw_name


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

    def render(self, changes):
        """The folder where `mios-credential sign-in render` built a machine's stacks and its owner's code file."""
        root, store = self.dir / "root", self.dir / "store"
        shutil.rmtree(root, ignore_errors=True)
        for name in ("etc/pam.d", "usr/lib/pam.d", "usr/lib64/security", "usr/libexec/mios"):
            (root / name).mkdir(parents=True)
        for name in ("usr/lib64/security/pam_u2f.so", "usr/lib64/security/pam_google_authenticator.so",
                     f"usr/lib64/security/{MODULE}", "usr/libexec/mios/mios-sign-in-helper"):
            (root / name).touch()       # mode "on" is refused without them
        (root / "etc/passwd").write_text(f"{ME}:x:1000:1000::/:/bin/sh\n")
        for path, text in SERVICES.values():
            (root / path).write_text(text or (ROOT / path).read_text())
        (self.dir / "host.toml").write_text("[security.sign_in]\n" + "".join(
            f"{key} = {json.dumps(value)}\n" for key, value in changes.items()))
        done = subprocess.run(["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-credential", "sign-in", "render",
                               "--root", str(root), "--store", str(store)], capture_output=True, text=True, timeout=60,
                              env={**os.environ, "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
                                   "MIOS_VENDOR_TOML_D": str(self.dir / "none.d"), "MIOS_HOST_TOML_D": str(self.dir / "none.d"),
                                   "MIOS_HOST_TOML": str(self.dir / "host.toml")})
        if done.returncode == 127:
            print("SKIP: " + done.stderr.strip())
            sys.exit(77)
        if done.returncode:
            raise RuntimeError(done.stderr)
        return root

    def new_secret(self):
        store = self.dir / "store"
        store.mkdir(mode=0o700, exist_ok=True)
        row = store / f"{ME}.json"
        row.write_text(json.dumps({"secret": base64.b32encode(os.urandom(20)).decode()}))
        row.chmod(0o600)

    def fresh_secret(self, changes):
        self.new_secret()
        path = self.totp / ME
        if path.exists():
            path.chmod(0o600)
            path.unlink()
        shutil.copy(self.render(changes) / TOTP_DIR.lstrip("/") / ME, path)
        path.chmod(0o400)
        return path

    def local(self, text, key="fake"):
        """The rendered text with this lab's files in place of the machine's."""
        text = text.replace("pam_unix.so", f"{self.build}/pam_mios_test_unix.so db={self.dir}/users")
        text = text.replace(f"person_socket={HELPER_SOCKET}", f"person_socket={self.helper.path}")
        text = text.replace(f" socket={SOCKET}", f" socket={self.portal.path}")
        text = text.replace(MODULE, str(self.build / MODULE))
        text = text.replace(f"secret={TOTP_DIR}/", f"secret={self.totp}/").replace("user=root", f"user={ME}")
        text = text.replace("pam_google_authenticator.so", self.ga)
        if key == "fake":
            text = text.replace("pam_u2f.so", f"{self.build}/pam_mios_test_key.so touched={self.touched}")
        else:
            text = text.replace("pam_u2f.so", self.u2f).replace(f"authfile={AUTHFILE}", f"authfile={self.dir}/u2f_keys")
        return text

    def install(self, s, key="fake"):
        if self.pamd.exists():
            shutil.rmtree(self.pamd)
        self.pamd.mkdir()
        self.new_secret()
        root = self.render(s)
        (self.pamd / SUBSTACK).write_text(self.local((root / "usr/lib/pam.d" / SUBSTACK).read_text(), key))
        for name in ("system-auth", "password-auth"):
            (self.pamd / name).write_text(self.local((ROOT / "usr/lib/pam.d" / name).read_text()))
        (self.pamd / "postlogin").write_text("session optional pam_permit.so\n")
        for name, (path, _) in SERVICES.items():
            (self.pamd / name).write_text(self.local((root / path).read_text(), key))

    def sign_in(self, service, *answers, rhost=""):
        out = subprocess.run([str(self.build / "pam-converse"), str(self.pamd), service, ME,
                              *(["--rhost", rhost] if rhost else []), "--", *answers],
                             capture_output=True, text=True, timeout=60)
        lines = out.stdout.splitlines()
        return {"ok": out.returncode == 0, "prompts": [x[8:] for x in lines if x.startswith("PROMPT: ")],
                "info": [x[6:] for x in lines if x.startswith("INFO: ")], "out": out.stdout + out.stderr}


def settings(**changes):
    """What the host tier sets over the vendor's [security.sign_in]."""
    return changes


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
    (lab.build / MODULE).rename(lab.build / "moved.so")
    r = lab.sign_in("greetd", pw, "")
    check("dry-run: without pam_mios_approve.so installed: in", r["ok"], r)
    (lab.build / "moved.so").rename(lab.build / MODULE)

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
    if not can_build():
        print("SKIP: no C compiler or libpam headers with pam_start_confdir")
        return 77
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
