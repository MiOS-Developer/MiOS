#!/usr/bin/env python3
# AI-hint: The root helper of ADR-0033 for sign-ins that run as the person (hyprlock, wayvnc), unprivileged and on throwaway files: it answers only for the account the kernel names, only for the person's own listed services, only with the right password; a code opens once and attempts are limited as the code file says; approvals reach the Portal for the caller's own account; its units keep it small. Never root, never a real shadow or code file.
# AI-related: usr/libexec/mios/mios-sign-in-helper, usr/lib/systemd/system/mios-sign-in-helper.socket, usr/lib/systemd/system/mios-sign-in-helper@.service, usr/lib/mios/mios_sign_in.py, usr/lib/mios/pam/pam_mios_approve.c
import base64
import copy
import hashlib
import hmac
import http.server
import importlib.machinery
import importlib.util
import io
import os
import pathlib
import pwd
import socket
import socketserver
import struct
import sys
import tempfile
import threading
import time
import tomllib
import unittest
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_credentials as mc  # noqa: E402
import mios_sign_in as m  # noqa: E402

if os.geteuid() == 0:
    sys.exit("refusing to run as root")
_loader = importlib.machinery.SourceFileLoader("mios_sign_in_helper", str(ROOT / "usr/libexec/mios/mios-sign-in-helper"))
_spec = importlib.util.spec_from_loader(_loader.name, _loader)
helper = importlib.util.module_from_spec(_spec)
_loader.exec_module(helper)
ME = pwd.getpwuid(os.getuid()).pw_name
VENDOR = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
PW = "right horse"


def code_at(secret, at):
    h = hmac.new(base64.b32decode(secret), struct.pack(">Q", int(at) // 30), hashlib.sha1).digest()
    o = h[-1] & 15
    return "%06d" % ((struct.unpack(">I", h[o:o + 4])[0] & 0x7FFFFFFF) % 1000000)


class FakePortal:
    """The Portal's root-only socket: records what it was asked."""

    def __init__(self, folder):
        self.path, self.calls = os.path.join(folder, "sign-in.sock"), []
        portal = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                form = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
                portal.calls.append((self.path, form))
                raw = (("ok abcdefghijklmnopqrstuvwx 42" if self.path.endswith("/open") else "allow") + "\n").encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

        class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
            daemon_threads = True
        self.server = Server(self.path, Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


class Helper(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        d = self.dir = self.tmp.name
        data = copy.deepcopy(VENDOR)
        data["security"]["sign_in"].update(mode="on", services=["login", "hyprlock", "wayvnc"])
        self.s = m.settings(data)
        self.secret = m.new_secret()
        os.makedirs(f"{d}/totp", mode=0o700)
        pathlib.Path(f"{d}/totp/{ME}").write_text(m.totp_file(self.secret, self.s))
        pathlib.Path(f"{d}/shadow").write_text(f"root:!:20000::::::\n{ME}:{mc._sha512_crypt(PW)}:20000:0:99999:7:::\n")
        self.portal = FakePortal(d)

    def tearDown(self):
        self.portal.server.shutdown()
        self.portal.server.server_close()
        self.tmp.cleanup()

    def ask(self, path, uid=None, settings="default", **form):
        return helper.answer(os.getuid() if uid is None else uid, path, form,
                             settings=self.s if settings == "default" else settings, totp_dir=f"{self.dir}/totp",
                             state_dir=f"{self.dir}/state", shadow=f"{self.dir}/shadow", root_socket=self.portal.path,
                             delay=0)

    def code(self, offset=0):
        return code_at(self.secret, time.time() + offset)

    def test_only_a_persons_own_account(self):
        self.assertEqual(self.ask("/code", uid=0, service="hyprlock", password=PW, code=self.code()),
                         "refused not a person's account")

    def test_only_the_persons_own_listed_services(self):
        for service in ("login", "greetd", "sudo", ""):
            self.assertTrue(self.ask("/code", service=service, password=PW, code=self.code()).startswith("refused"), service)
        data = copy.deepcopy(VENDOR)
        data["security"]["sign_in"].update(mode="on", services=["login"])
        self.assertTrue(self.ask("/code", settings=m.settings(data), service="hyprlock", password=PW,
                                 code=self.code()).startswith("refused"))

    def test_nothing_when_the_settings_do_not_load_or_are_off(self):
        self.assertTrue(self.ask("/code", settings=None, service="hyprlock", password=PW, code=self.code()).startswith("refused"))
        self.assertTrue(self.ask("/code", settings={**self.s, "mode": "off"}, service="hyprlock", password=PW,
                                 code=self.code()).startswith("refused"))

    def test_a_code_needs_the_password_first(self):
        self.assertEqual(self.ask("/code", service="hyprlock", password="wrong", code=self.code()), "no wrong password")

    def test_a_right_code_opens_once(self):
        c = self.code()
        self.assertEqual(self.ask("/code", service="hyprlock", password=PW, code=c), "ok")
        self.assertEqual(self.ask("/code", service="wayvnc", password=PW, code=c), "no that code was used already")
        self.assertEqual(self.ask("/code", service="hyprlock", password=PW, code=self.code(-30)),
                         "no that code was used already", "an older code after a newer one")

    def test_a_wrong_code(self):
        wrong = "000000" if self.code() != "000000" else "111111"
        self.assertEqual(self.ask("/code", service="hyprlock", password=PW, code=wrong), "no wrong code")

    def test_attempts_are_limited_as_the_code_file_says(self):
        wrong = "000000" if self.code() != "000000" else "111111"
        said = [self.ask("/code", service="hyprlock", password=PW, code=wrong) for _ in range(4)]
        self.assertEqual(said[-1], "no too many attempts; wait a little", said)
        self.assertEqual(self.ask("/code", service="hyprlock", password=PW, code=self.code()),
                         "no too many attempts; wait a little", "even a right code waits")

    def test_no_code_file_no_code(self):
        os.unlink(f"{self.dir}/totp/{ME}")
        self.assertEqual(self.ask("/code", service="hyprlock", password=PW, code=self.code()),
                         "no code app set up for this account here")

    def test_an_approval_is_the_callers_own_and_needs_the_password(self):
        self.assertEqual(self.ask("/portal/approvals/open", service="hyprlock", password="wrong"), "refused wrong password")
        self.assertEqual(self.portal.calls, [])
        said = self.ask("/portal/approvals/open", service="wayvnc", password=PW, user="someone-else", numbers="0",
                        rhost="100.64.0.9")
        self.assertEqual(said, "ok abcdefghijklmnopqrstuvwx 42")
        path, form = self.portal.calls[0]
        self.assertEqual((path, form), ("/portal/approvals/open", {"user": ME, "service": "wayvnc", "rhost": "100.64.0.9",
                                                                   "numbers": "0"}))
        self.assertEqual(self.ask("/portal/approvals/wait", id="abcdefghijklmnopqrstuvwx"), "allow")
        self.assertEqual(self.portal.calls[-1], ("/portal/approvals/wait", {"id": "abcdefghijklmnopqrstuvwx"}))
        self.assertTrue(self.ask("/portal/approvals/wait", id="../x").startswith("refused"))

    def test_the_portal_away_is_a_no(self):
        said = helper.answer(os.getuid(), "/portal/approvals/open", {"service": "hyprlock", "password": PW},
                             settings=self.s, totp_dir=f"{self.dir}/totp", state_dir=f"{self.dir}/state",
                             shadow=f"{self.dir}/shadow", root_socket=f"{self.dir}/gone.sock", delay=0)
        self.assertEqual(said, "refused the Portal does not answer")

    def test_the_kernel_says_who_asks_and_nothing_is_printed(self):
        a, b = socket.socketpair()
        body = urllib.parse.urlencode({"user": "root", "service": "hyprlock", "password": PW, "code": self.code()})
        a.sendall(f"POST /code HTTP/1.1\r\nHost: localhost\r\nContent-Length: {len(body)}\r\n\r\n{body}".encode())
        out = io.StringIO()
        with redirect_stdout(out), redirect_stderr(out):
            helper.serve(b, self.s, totp_dir=f"{self.dir}/totp", state_dir=f"{self.dir}/state", shadow=f"{self.dir}/shadow",
                         root_socket=self.portal.path, delay=0)
        b.close()
        got = a.recv(4096).decode()
        a.close()
        self.assertTrue(got.startswith("HTTP/1.1 200") and got.endswith("\r\n\r\nok\n"), got)
        self.assertEqual(out.getvalue(), "")
        self.assertEqual(os.stat(f"{self.dir}/state").st_mode & 0o777, 0o700)

    def test_a_caller_that_trickles_is_cut_off(self):
        a, b = socket.socketpair()
        stop = threading.Event()

        def trickle():
            a.sendall(b"POST /code HTTP/1.1\r\n")
            while not stop.wait(0.1):
                try:
                    a.sendall(b"X")
                except OSError:
                    return
        threading.Thread(target=trickle, daemon=True).start()
        started = time.monotonic()
        got = helper._read_request(b, wait_s=0.6)
        took = time.monotonic() - started
        stop.set()
        a.close()
        b.close()
        self.assertIsNone(got)
        self.assertLess(took, 2.0, "the whole question within its time, not each piece of it")


class Units(unittest.TestCase):
    def test_the_socket_is_open_but_its_folder_is_roots(self):
        text = (ROOT / "usr/lib/systemd/system/mios-sign-in-helper.socket").read_text()
        for line in (f"ListenStream={m.HELPER_SOCKET}", "SocketUser=root", "SocketMode=0666", "DirectoryMode=0755", "Accept=yes"):
            self.assertIn(line + "\n", text)
        self.assertNotEqual(os.path.dirname(m.HELPER_SOCKET), os.path.dirname(m.SOCKET), "never the Portal's root-only folder")

    def test_the_lock_screen_shows_what_pam_asks(self):
        # hyprlock shows a second question (the code) only through $PAMPROMPT; with $USER the field just empties.
        for path in ("etc/xdg/hypr/hyprlock.conf", "usr/share/mios/theme/templates/hyprlock.conf.tmpl"):
            self.assertIn("placeholder_text = $PAMPROMPT\n", (ROOT / path).read_text(), path)

    def test_the_service_is_root_with_little(self):
        text = (ROOT / "usr/lib/systemd/system/mios-sign-in-helper@.service").read_text()
        for line in ("User=root", "StandardInput=socket", "CapabilityBoundingSet=CAP_DAC_READ_SEARCH", "NoNewPrivileges=yes",
                     "ProtectSystem=strict", f"StateDirectory={helper.STATE_DIR.removeprefix('/var/lib/')}",
                     "PrivateNetwork=yes", "RestrictAddressFamilies=AF_UNIX"):
            self.assertIn(line + "\n", text)
        self.assertIn("enable mios-sign-in-helper.socket\n",
                      (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
