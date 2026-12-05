#!/usr/bin/env python3
# AI-hint: `mios-credential apply guacamole login_db second_factor` (ADR-0033 D1/D2), unprivileged and on throwaway files: Guacamole's file login takes the operator credential through its secrets.env key; the owner's hash goes to the login database through a fake of the Portal's root-only socket, another machine's hash is taken for shadow (with a fake chpasswd), a first run never overwrites a newer password, and a database that does not answer keeps the old one. No password, hash or secret is printed.
# AI-related: usr/lib/mios/mios_credentials.py, usr/libexec/mios/mios-credential, usr/lib/mios/agent-pipe/mios_pipe/approvals.py, usr/share/mios/mios.toml [security.credential_apply]
import http.server
import io
import os
import pathlib
import socketserver
import sys
import tempfile
import threading
import unittest
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_credentials as mc  # noqa: E402
import mios_sign_in  # noqa: E402

if os.geteuid() == 0:
    sys.exit("refusing to run as root")
ME = __import__("pwd").getpwuid(os.getuid()).pw_name


class FakePortal:
    """The Portal's /portal/sign-in/password: it keeps the owner's hash as the database would, or does not answer."""

    def __init__(self, folder):
        self.path = os.path.join(folder, "sign-in.sock")
        self.hash, self.up, self.calls, self.codes = "", True, [], {}
        portal = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                form = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
                portal.calls.append(sorted(form))
                if not portal.up:
                    text = "unavailable"
                elif form.get("sync") == "1":       # second_factor: the database's one secret comes into the store
                    for name, secret in portal.codes.items():
                        os.makedirs(mios_sign_in.STORE_DIR, mode=0o700, exist_ok=True)
                        path = os.path.join(mios_sign_in.STORE_DIR, f"{name}.json")
                        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                        with os.fdopen(fd, "w") as fh:
                            fh.write('{"secret": "%s", "since": 1, "last": -1}' % secret)
                    text = f"synced {len(portal.codes)}"
                elif "set" in form:
                    portal.hash, text = form["set"], "saved"
                elif "get" in form:
                    text = f"hash {portal.hash}"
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
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        d = self.dir = self.tmp.name
        os.makedirs(f"{d}/etc", mode=0o700)
        self.portal = FakePortal(d)
        self.saved = (mios_sign_in.SOCKET, mc.SHADOW_FILE, mc._run)
        mios_sign_in.SOCKET = self.portal.path
        mc.SHADOW_FILE = f"{d}/shadow"
        self.ran = []

        def run(cmd, *, stdin=None, timeout=60):
            self.ran.append((cmd, stdin))
            if cmd[:2] == ["chpasswd", "-e"]:
                user, _, h = stdin.strip().partition(":")
                pathlib.Path(mc.SHADOW_FILE).write_text(f"{user}:{h}:20000:0:99999:7:::\n")
            return mc.subprocess.CompletedProcess(cmd, 0, "", "")
        mc._run = run

    def tearDown(self):
        mios_sign_in.SOCKET, mc.SHADOW_FILE, mc._run = self.saved
        self.portal.server.shutdown()
        self.portal.server.server_close()
        self.tmp.cleanup()

    def data(self, password, ledger="ledger"):
        return {"identity": {"username": ME, "default_password": password},
                "paths": {"var_credential_apply_dir": f"{self.dir}/{ledger}", "etc_dir": f"{self.dir}/etc"},
                "security": {"credential_apply": {"surfaces": ["guacamole", "login_db", "shadow"],
                                                  "retry_backoff_s": 0, "retry_backoff_max_s": 0}},
                "guacamole": {"login_password_keys": ["MIOS_GUACAMOLE_PASSWORD", "MIOS_OPERATOR_PASSWORD"]},
                "containers": {"mios-guacamole": {}}, "units": {}}

    def apply(self, surfaces, data, operator=True, **kw):
        out = io.StringIO()
        lines = []
        with redirect_stderr(out), redirect_stdout(out):
            rc = mc.apply(surfaces, data, log=lines.append, env={},
                          taken=frozenset({"identity.default_password"} if operator else ()), **kw)
        return rc, lines


class LoginDb(Base):
    def test_a_change_here_goes_to_the_database_as_a_hash(self):
        self.portal.hash = mc._sha512_crypt("old password")
        rc, log = self.apply(["login_db"], self.data("old password"))
        self.assertEqual((rc, log), (0, ["login_db: unchanged"]))
        rc, log = self.apply(["login_db"], self.data("new password"))
        self.assertEqual(rc, 0, log)
        self.assertEqual(log[0], "login_db: changed")
        self.assertTrue(self.portal.hash.startswith("$6$") and mc.crypt_accepts("new password", self.portal.hash))
        self.assertNotIn("new password", "".join(log))

    def test_the_text_never_travels(self):
        self.portal.hash = mc._sha512_crypt("old password")
        self.apply(["login_db"], self.data("old password"))
        self.apply(["login_db"], self.data("new password"))
        sent = repr(self.portal.calls)
        self.assertNotIn("new password", sent)

    def test_another_machines_hash_is_taken_for_shadow(self):
        self.portal.hash = mc._sha512_crypt("old password")
        self.apply(["login_db"], self.data("old password"))
        newer = mc._sha512_crypt("set elsewhere")
        self.portal.hash = newer
        rc, log = self.apply(["login_db"], self.data("old password"))
        self.assertEqual(rc, 0, log)
        self.assertEqual(log[0], "login_db: changed")
        self.assertIn("changed on another machine", log[1])
        self.assertEqual([c[0] for c in self.ran], [["chpasswd", "-e"]])
        self.assertIn(newer, pathlib.Path(mc.SHADOW_FILE).read_text())
        self.assertNotIn("set elsewhere", repr(self.ran))
        # the next run does not change it again, and does not push the old password back
        rc, log = self.apply(["login_db"], self.data("old password"))
        self.assertEqual(log[0], "login_db: unchanged")
        self.assertEqual(self.portal.hash, newer)

    def test_a_published_password_in_the_database_is_never_taken(self):
        self.portal.hash = mc._sha512_crypt("old password")
        self.apply(["login_db"], self.data("old password"))
        for published in sorted(mc.published_defaults("login_db") | set(mc._RETIRED_PASSWORDS)):
            self.portal.hash = mc._sha512_crypt(published)
            rc, log = self.apply(["login_db"], self.data("old password"))
            self.assertNotEqual(rc, 0, log)
            self.assertIn("published password", log[0])
            self.assertEqual(self.ran, [])

    def test_a_first_run_never_overwrites_a_newer_password(self):
        newer = mc._sha512_crypt("the newest")
        self.portal.hash = newer
        rc, log = self.apply(["login_db"], self.data("an old one", ledger="fresh"))
        self.assertEqual(self.portal.hash, newer)
        self.assertIn(newer, pathlib.Path(mc.SHADOW_FILE).read_text())

    def test_no_database_keeps_the_last_password_and_says_so(self):
        self.portal.hash = mc._sha512_crypt("old password")
        self.apply(["login_db"], self.data("old password"))
        self.portal.up = False
        rc, log = self.apply(["login_db"], self.data("new password"))
        self.assertEqual(rc, 1)
        self.assertIn("does not answer", log[0])
        self.assertTrue(mc.crypt_accepts("old password", self.portal.hash))
        self.portal.up = True       # it answers again: the change goes through on the next run
        rc, log = self.apply(["login_db"], self.data("new password"))
        self.assertEqual(log[0], "login_db: changed")
        self.assertTrue(mc.crypt_accepts("new password", self.portal.hash))

    def test_no_portal_at_all(self):
        self.portal.server.shutdown()
        self.portal.server.server_close()
        os.unlink(self.portal.path)
        rc, log = self.apply(["login_db"], self.data("x y z", ledger="fresh"))
        self.assertIn("does not answer", log[0])
        self.assertEqual(self.ran, [])

    def test_a_vendor_default_is_never_sent(self):
        rc, log = self.apply(["login_db"], self.data("vendor"), operator=False)
        self.assertIn("skipped", log[0])
        self.assertEqual(self.portal.calls, [])

    def test_check_writes_nothing(self):
        self.portal.hash = mc._sha512_crypt("old password")
        self.apply(["login_db"], self.data("old password"))
        rc, log = self.apply(["login_db"], self.data("new password"), check=True)
        self.assertEqual((rc, log[0]), (1, "login_db: drift"))
        self.assertTrue(mc.crypt_accepts("old password", self.portal.hash))


class Guacamole(Base):
    def env(self):
        return pathlib.Path(self.dir, "etc/secrets.env")

    def test_the_operator_credential_becomes_the_file_login(self):
        self.env().write_text("OTHER=1\nMIOS_GUACAMOLE_PASSWORD=old\n")
        self.env().chmod(0o600)
        rc, log = self.apply(["guacamole"], self.data("the owner's"))
        self.assertEqual(rc, 0, log)
        self.assertTrue(log[0].startswith("guacamole: changed"), log)
        self.assertEqual(self.env().read_text(), "OTHER=1\nMIOS_GUACAMOLE_PASSWORD=the owner's\n")
        self.assertEqual(self.env().stat().st_mode & 0o777, 0o600)
        self.assertIn(["systemctl", "--no-block", "try-restart", "mios-guacamole.service"], [c[0] for c in self.ran])
        rc, log = self.apply(["guacamole"], self.data("the owner's"))
        self.assertEqual(log[0], "guacamole: unchanged")

    def test_a_vendor_default_is_never_written(self):
        rc, log = self.apply(["guacamole"], self.data("vendor"), operator=False)
        self.assertIn("skipped", log[0])
        self.assertFalse(self.env().exists())

    def test_a_secrets_file_others_can_read_is_refused(self):
        self.env().write_text("X=1\n")
        self.env().chmod(0o644)
        rc, log = self.apply(["guacamole"], self.data("the owner's"))
        self.assertEqual(rc, 1)
        self.assertIn("failed", log[0])
        self.assertEqual(self.env().read_text(), "X=1\n")

    def test_the_renderer_must_read_the_key_first(self):
        data = self.data("the owner's")
        data["guacamole"]["login_password_keys"] = ["MIOS_OPERATOR_PASSWORD"]
        rc, log = self.apply(["guacamole"], data)
        self.assertIn("must name MIOS_GUACAMOLE_PASSWORD first", log[0])


class SecondFactor(Base):
    """One code app for all machines (owner, 5 December 04:50): the Portal copies the database's secret into its store,
    and PAM's root-only code file follows, without touching a PAM stack."""

    def setUp(self):
        super().setUp()
        import tomllib
        self.vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.kept = (mios_sign_in.STORE_DIR, mios_sign_in.TOTP_DIR)
        mios_sign_in.STORE_DIR, mios_sign_in.TOTP_DIR = f"{self.dir}/store", f"{self.dir}/totp"

    def tearDown(self):
        mios_sign_in.STORE_DIR, mios_sign_in.TOTP_DIR = self.kept
        super().tearDown()

    def codes_data(self, mode="dry-run"):
        data = self.data("a password")
        data["security"]["credential_apply"]["surfaces"].append("second_factor")
        data["security"]["sign_in"] = {**self.vendor["security"]["sign_in"], "mode": mode}
        return data

    def test_the_secret_set_up_on_another_machine_reaches_this_one(self):
        secret = mios_sign_in.new_secret()
        self.portal.codes = {ME: secret}
        rc, log = self.apply(["second_factor"], self.codes_data())
        self.assertEqual((rc, log[0]), (0, "second_factor: changed"), log)
        path = f"{self.dir}/totp/{ME}"
        self.assertEqual(os.stat(path).st_mode & 0o777, 0o400)
        self.assertEqual(pathlib.Path(path).read_text().splitlines()[0], secret)
        self.assertIn(["sync"], self.portal.calls)
        self.assertNotIn(secret, "".join(log))
        rc, log = self.apply(["second_factor"], self.codes_data())
        self.assertEqual((rc, log[0]), (0, "second_factor: unchanged"), log)

    def test_check_writes_nothing_and_asks_nobody(self):
        self.portal.codes = {ME: mios_sign_in.new_secret()}
        self.apply(["second_factor"], self.codes_data())
        os.chmod(f"{self.dir}/totp/{ME}", 0o600)
        os.unlink(f"{self.dir}/totp/{ME}")
        calls = len(self.portal.calls)
        rc, log = self.apply(["second_factor"], self.codes_data(), check=True)
        self.assertEqual((rc, log[0]), (1, "second_factor: drift"), log)
        self.assertFalse(os.path.exists(f"{self.dir}/totp/{ME}"))
        self.assertEqual(len(self.portal.calls), calls)

    def test_no_database_keeps_the_codes_this_machine_has(self):
        self.portal.codes = {ME: mios_sign_in.new_secret()}
        self.apply(["second_factor"], self.codes_data())
        before = pathlib.Path(f"{self.dir}/totp/{ME}").read_text()
        self.portal.up = False
        rc, log = self.apply(["second_factor"], self.codes_data())
        self.assertEqual(rc, 0, log)
        self.assertIn("keeps the code apps it has", log[0])
        self.assertEqual(pathlib.Path(f"{self.dir}/totp/{ME}").read_text(), before)

    def test_off_renders_no_code_file(self):
        self.portal.codes = {ME: mios_sign_in.new_secret()}
        rc, log = self.apply(["second_factor"], self.codes_data("off"))
        self.assertEqual((rc, log[0]), (0, "second_factor: unchanged"), log)
        self.assertFalse(os.path.exists(f"{self.dir}/totp/{ME}"))


class LoginDatabase(unittest.TestCase):
    """What the shared login database needs for both (owner, 5 December 04:50), also when it was made before."""

    def test_the_machine_in_charge_grants_the_owner_hash_and_keeps_the_code_apps(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("login_db", ROOT / "usr/libexec/mios/db/mios-login-db.py")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        import tomllib
        login = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))["shared_login"]
        sql = mod.upgrade(login)
        self.assertIn("GRANT UPDATE (password_hash) ON account TO portal;", sql)
        self.assertIn("CREATE TABLE IF NOT EXISTS second_factor", sql)
        self.assertIn("GRANT SELECT, INSERT, UPDATE, DELETE ON second_factor TO portal;", sql)
        self.assertTrue(sql.startswith("SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\nBEGIN;"), sql)
        self.assertTrue(sql.endswith("COMMIT;\n\\endif\n"), sql)
        head = sql.split("BEGIN;\n", 1)[1].splitlines()[:3]
        self.assertEqual(head, ["SET LOCAL synchronous_commit = local;", "SET LOCAL lock_timeout = '5s';",
                                "SET LOCAL statement_timeout = '30s';"],
                         "the upgrade never waits for a copy or a lock: the watch for a takeover starts after it")
        self.assertNotIn("UPDATE ON account TO portal", sql, "only the password column, never the person's other rows")
        script = (ROOT / "usr/share/mios/postgres/login-db.sh").read_text()
        self.assertIn("here -f ../upgrade.sql", script, "a database made before gets the upgrade at every start")
        with tempfile.TemporaryDirectory() as folder:
            env = {"MIOS_HOST_TOML": os.path.join(folder, "host.toml"),
                   "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml")}
            saved = {k: os.environ.get(k) for k in env}
            os.environ.update(env)
            pathlib.Path(folder, "host.toml").write_text('[shared_login]\nmachine = "a"\nmachines = { a = "127.0.0.2" }\n')
            try:
                (pathlib.Path(folder) / "crt").write_text("x")      # no certificate is made here
                mod.server(folder)
            except SystemExit as exc:
                self.fail(exc)
            finally:
                for k, v in saved.items():
                    os.environ.pop(k) if v is None else os.environ.__setitem__(k, v)
            self.assertEqual((pathlib.Path(folder) / "upgrade.sql").read_text(), sql)


class Settings(unittest.TestCase):
    def test_the_vendor_list_has_every_surface(self):
        import tomllib
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        surfaces = mc.enabled_surfaces(data)
        self.assertIn("guacamole", surfaces)
        self.assertIn("login_db", surfaces)
        self.assertIn("second_factor", surfaces)


if __name__ == "__main__":
    unittest.main(verbosity=2)
