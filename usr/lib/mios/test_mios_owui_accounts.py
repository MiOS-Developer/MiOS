#!/usr/bin/env python3
# AI-hint: Tests that Open WebUI's accounts follow the MiOS accounts: the owner's account from before becomes user@localhost with all its chats, every person gets an account, admin only when MiOS says so, others are made pending and lose nothing, a copy of webui.db comes first, and nothing changes while MiOS does not know its people.
# AI-related: /usr/lib/mios/mios_owui_accounts.py, /usr/libexec/mios/mios-owui-accounts, /usr/libexec/mios/mios-owui-bootstrap-admin, /usr/libexec/mios/sec/rotate-quadlet-secrets.py, /usr/share/mios/mios.toml
# AI-functions: FakeOpenWebUI, TestPlan, TestPass, TestSettings
"""WHEN MiOS has its accounts THE SYSTEM SHALL make them Open WebUI's accounts, and keep every chat.

The Open WebUI here is a stand-in on loopback that keeps its rules as Open WebUI 0.6 does: the trusted header signs in
only an account it has (sign-up off), only an administrator may list, add and change accounts, and only the first
administrator may change that one. Its chats belong to an account's id. Nothing live is reached; run it unprivileged."""
import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sqlite3
import sys
import tempfile
import threading
import tomllib
import unittest
import uuid
import unittest.mock
from contextlib import closing
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_owui_accounts as accounts  # noqa: E402

HEADER = "X-MiOS-Signin-" + "ab" * 16


def tool(rel, name):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / rel))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def cfg(**more):
    return {"enabled": True, "email_domain": "localhost", "role": "user", "others_role": "pending",
            "default_role": "pending", "signin_paths": ["/api/v1/auths/signin"], "owner": "user",
            "legacy_owner_email": "mios@localhost", "backups": 3, **more}


class FakeOpenWebUI:
    """Open WebUI's accounts API, as far as MiOS uses it."""

    def __init__(self, users, chats=None, signup=False):
        self.users = {u["id"]: dict(u) for u in users}
        self.first = users[0]["id"] if users else None
        self.chats = dict(chats or {})          # chat id -> user id
        self.config = {"ENABLE_SIGNUP": signup, "DEFAULT_USER_ROLE": "admin", "SHOW_ADMIN_DETAILS": True}
        self.tokens, self.log, fake = {}, [], self
        # Its database, as far as MiOS reads it (admins_in): kept in step with every change, like Open WebUI's own.
        self.folder = tempfile.mkdtemp(prefix="owui-fake-", dir=os.environ.get("TMPDIR"))
        self.database = os.path.join(self.folder, "webui.db")
        self.save()

        class Handler(http.server.BaseHTTPRequestHandler):
            def send(self, status, body):
                raw = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def body(self):
                return json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")

            def session(self):
                return fake.users.get(fake.tokens.get(self.headers.get("Authorization", "")[7:]))

            def do_GET(self):
                if self.path == "/api/config":
                    return self.send(200, {"features": {"auth": True, "auth_trusted_header": True,
                                                        "enable_signup": fake.config["ENABLE_SIGNUP"]}})
                me = self.session()
                if not me or me["role"] != "admin":
                    return self.send(401, {"detail": "Not authenticated"})
                if self.path == "/api/v1/users/all":
                    return self.send(200, {"users": list(fake.users.values()), "total": len(fake.users)})
                if self.path == "/api/v1/auths/admin/config":
                    return self.send(200, dict(fake.config))
                self.send(404, {"detail": "Not Found"})

            def do_POST(self):
                body = self.body()
                fake.log.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
                if self.path == "/api/v1/auths/signin":
                    email = (self.headers.get(HEADER) or "").lower()
                    if not email:
                        return self.send(400, {"detail": "invalid trusted header"})
                    user = next((u for u in fake.users.values() if u["email"] == email), None)
                    if user is None:
                        # Like Open WebUI 0.6: a name it does not have that comes through the trusted header becomes a
                        # new account with its default role (admin when it has none yet), whatever ENABLE_SIGNUP says.
                        user = {"id": uuid.uuid4().hex, "email": email, "name": email, "profile_image_url": "/user.png",
                                "role": fake.config["DEFAULT_USER_ROLE"] if fake.users else "admin"}
                        fake.users[user["id"]] = user
                        fake.save()
                    token = uuid.uuid4().hex
                    fake.tokens[token] = user["id"]
                    return self.send(200, {"token": token, **user})
                me = self.session()
                if not me or me["role"] != "admin":
                    return self.send(401, {"detail": "Not authenticated"})
                if self.path == "/api/v1/auths/add":
                    if any(u["email"] == body["email"] for u in fake.users.values()):
                        return self.send(400, {"detail": "email taken"})
                    new = {"id": uuid.uuid4().hex, "email": body["email"], "name": body["name"], "role": body["role"],
                           "profile_image_url": body["profile_image_url"]}
                    fake.users[new["id"]] = new
                    fake.save()
                    return self.send(200, new)
                if self.path.startswith("/api/v1/users/") and self.path.endswith("/update"):
                    uid = self.path.split("/")[4]
                    if uid == fake.first and (me["id"] != uid or body["role"] != "admin"):
                        return self.send(403, {"detail": "only the primary admin may change it"})
                    fake.users[uid].update({k: body[k] for k in ("role", "name", "email", "profile_image_url")})
                    fake.save()
                    return self.send(200, fake.users[uid])
                if self.path == "/api/v1/auths/admin/config":
                    fake.config = body
                    return self.send(200, body)
                self.send(404, {"detail": "Not Found"})

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def save(self):
        with closing(sqlite3.connect(self.database)) as db, db:
            db.execute("CREATE TABLE IF NOT EXISTS user (id TEXT PRIMARY KEY, email TEXT, role TEXT)")
            db.execute("DELETE FROM user")
            db.executemany("INSERT INTO user VALUES (?, ?, ?)",
                           [(u["id"], u["email"], u["role"]) for u in self.users.values()])

    def by_email(self, email):
        return next((u for u in self.users.values() if u["email"] == email), None)

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        shutil.rmtree(self.folder, True)


OWNER_BEFORE = {"id": "u-kabu", "email": "mios@localhost", "name": "kabu", "role": "admin", "profile_image_url": "/k.png"}
PEOPLE = [{"name": "user", "uid": 1000, "is_admin": True}, {"name": "ana", "uid": 1001, "is_admin": False},
          {"name": "bo", "uid": 1002, "is_admin": True}]


class TestPlan(unittest.TestCase):
    def test_the_owners_account_from_before_becomes_the_owners(self):
        steps, notes = accounts.plan(PEOPLE, [OWNER_BEFORE], cfg())
        self.assertEqual(steps[0], ("rename", OWNER_BEFORE, "user@localhost", "user"))
        self.assertNotIn("user@localhost", [s[1] for s in steps if s[0] == "create"])
        self.assertEqual(notes, [])

    def test_admin_only_when_mios_says_so(self):
        steps, _ = accounts.plan(PEOPLE, [OWNER_BEFORE], cfg())
        self.assertIn(("create", "ana@localhost", "ana", "user"), steps)
        self.assertIn(("create", "bo@localhost", "bo", "admin"), steps)

    def test_an_account_that_is_no_mios_account_keeps_its_chats_but_is_pending(self):
        stranger = {"id": "u-x", "email": "x@example.test", "name": "x", "role": "admin"}
        steps, _ = accounts.plan(PEOPLE, [OWNER_BEFORE, stranger], cfg())
        self.assertIn(("role", stranger, "pending"), steps)
        self.assertFalse([s for s in steps if s[0] not in ("rename", "create", "role")], "nothing is ever deleted")

    def test_without_its_people_mios_takes_nothing_from_anybody(self):
        stranger = {"id": "u-x", "email": "x@example.test", "name": "x", "role": "user"}
        owner_only = [{"name": "user", "uid": 1000, "is_admin": True}]
        steps, notes = accounts.plan(owner_only, [OWNER_BEFORE, stranger], cfg(), complete=False)
        self.assertEqual([s[0] for s in steps], ["rename"])
        self.assertTrue(notes)

    def test_the_memory_of_a_chat_is_nobody(self):
        """usr/bin/mios keeps a chat as an account row named mios-cli-<id>: it gets no Open WebUI account."""
        self.assertIn("NOT LIKE 'mios-cli-%'", accounts.SQL)
        chat = {"name": "mios-cli-2acba6a637c94274", "uid": 1003, "enabled": True}
        found, complete = accounts.people(cfg(), query=lambda: None,
                                          signed_copy=lambda: [{"name": "user", "uid": 1000, "enabled": True}, chat])
        self.assertNotIn(chat["name"], [p["name"] for p in found])

    def test_two_owner_accounts_are_left_as_they_are(self):
        new = {"id": "u-new", "email": "user@localhost", "name": "user", "role": "admin"}
        steps, notes = accounts.plan(PEOPLE[:1], [OWNER_BEFORE, new], cfg())
        self.assertEqual(steps, [])
        self.assertIn("two accounts", notes[0])

    def test_people_without_postgresql_come_from_the_signed_copy_and_the_owner_always(self):
        found, complete = accounts.people(cfg(), query=lambda: None, signed_copy=lambda: [{"name": "ana", "uid": 1001}])
        self.assertTrue(complete)
        self.assertEqual({p["name"] for p in found}, {"ana", "user"})
        found, complete = accounts.people(cfg(), query=lambda: None, signed_copy=lambda: None)
        self.assertFalse(complete)
        self.assertEqual(found, [{"name": "user", "uid": 1000, "is_admin": True}])
        found, _ = accounts.people(cfg(), query=lambda: [{"name": "Robert'); DROP", "uid": 1003}, {"name": "ana",
                                                         "uid": 1001, "enabled": False}], signed_copy=lambda: None)
        self.assertEqual([p["name"] for p in found], ["user"], "a name MiOS would not give, or a disabled person")


class TestPass(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="owui-accounts-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)
        (self.dir / "signin.env").write_text(f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        self.sync = tool("usr/libexec/mios/mios-owui-accounts", "mios_owui_accounts_cli")
        self.copies = []

    def run_pass(self, fake, check=False, people=PEOPLE, complete=True):
        settings = cfg(url=fake.url, signin_secret=str(self.dir / "signin.env"), people_map=str(self.dir / "run/people.json"),
                       database=getattr(fake, "database", str(self.dir / "webui.db")), backup_dir=str(self.dir / "copies"))
        return self.sync.run(settings, check, people=lambda c: (people, complete),
                             backup=lambda *a: self.copies.append(a) or "copy")

    def test_the_owners_chats_stay_with_the_owner_at_user_at_localhost(self):
        fake = FakeOpenWebUI([OWNER_BEFORE], chats={"c1": "u-kabu", "c2": "u-kabu"})
        try:
            lines, status = self.run_pass(fake)
            self.assertEqual(status, 0, lines)
            owner = fake.by_email("user@localhost")
            self.assertEqual(owner["id"], "u-kabu", "the same account, so the same chats")
            self.assertEqual((owner["role"], owner["name"]), ("admin", "user"))
            self.assertIsNone(fake.by_email("mios@localhost"))
            self.assertEqual(len(fake.users), 3, "no second account of the owner")
            first = next(h for p, h, _b in fake.log if p == "/api/v1/auths/signin")
            self.assertEqual(first[HEADER.lower()], "mios@localhost",
                             "signs in only as an administrator Open WebUI has: a new name would make an account")
            self.assertEqual([c for c, u in fake.chats.items() if u == owner["id"]], ["c1", "c2"])
            self.assertEqual(fake.by_email("ana@localhost")["role"], "user")
            self.assertEqual(fake.by_email("bo@localhost")["role"], "admin")
            self.assertEqual(fake.config["DEFAULT_USER_ROLE"], "pending", "Open WebUI's own new accounts: never admin")
            self.assertEqual(len(self.copies), 1, "a copy of webui.db before the first change")
            self.assertEqual(json.loads((self.dir / "run/people.json").read_text()),
                             {"1000": "user@localhost", "1001": "ana@localhost", "1002": "bo@localhost"})
            signins = [h for p, h, _b in fake.log if p == "/api/v1/auths/signin"]
            self.assertTrue(all(h.get(HEADER.lower()) for h in signins), "signed in through the trusted header")
            again, status = self.run_pass(fake)
            self.assertEqual((again, status), (["Nothing to change"], 0))
            self.assertEqual(len(self.copies), 1, "no copy when nothing changes")
        finally:
            fake.close()

    def test_open_webui_not_up_yet_waits_instead_of_failing(self):
        fake = FakeOpenWebUI([OWNER_BEFORE])
        fake.close()  # at boot the timer can run before Open WebUI listens
        lines, status = self.run_pass(fake)
        self.assertEqual(status, 3, lines)  # SuccessExitStatus=3: the unit does not fail
        self.assertIn("does not answer", lines[0])
        self.assertEqual(self.copies, [])

    def test_without_its_database_nobody_is_signed_in(self):
        fake = FakeOpenWebUI([OWNER_BEFORE])
        try:
            os.unlink(fake.database)
            os.mkdir(fake.database)
            lines, status = self.run_pass(fake)
            self.assertEqual(status, 4, lines)
            self.assertIn("cannot be read", lines[0])
            self.assertFalse([p for p, _h, _b in fake.log if p == "/api/v1/auths/signin"])
            self.assertEqual(len(fake.users), 1)
        finally:
            fake.close()

    def test_check_changes_nothing(self):
        fake = FakeOpenWebUI([OWNER_BEFORE])
        try:
            lines, status = self.run_pass(fake, check=True)
            self.assertEqual(status, 0)
            self.assertTrue(any("user@localhost" in line for line in lines), lines)
            self.assertEqual(fake.by_email("mios@localhost")["id"], "u-kabu")
            self.assertEqual(len(fake.users), 1)
            self.assertEqual(self.copies, [])
        finally:
            fake.close()

    def test_while_open_webui_lets_anyone_sign_up_nothing_signs_in(self):
        fake = FakeOpenWebUI([OWNER_BEFORE], signup=True)
        try:
            lines, status = self.run_pass(fake)
            self.assertEqual(status, 4)
            self.assertIn("sign up", lines[0])
            self.assertFalse([p for p, _h, _b in fake.log if p == "/api/v1/auths/signin"])
        finally:
            fake.close()

    def test_a_disabled_person_is_nobody_to_the_sign_in_even_while_open_webui_is_down(self):
        (self.dir / "run").mkdir()
        (self.dir / "run/people.json").write_text(json.dumps({"1000": "user@localhost", "1001": "ana@localhost"}))
        down = type("Down", (), {"url": "http://127.0.0.1:9"})()
        _lines, status = self.run_pass(down, people=PEOPLE[:1] + PEOPLE[2:])
        self.assertEqual(status, 3)  # waits (not a failure) while Open WebUI is down
        self.assertNotIn("1001", json.loads((self.dir / "run/people.json").read_text()))

    def test_without_the_secret_header_nothing_changes(self):
        (self.dir / "signin.env").write_text("")
        fake = FakeOpenWebUI([OWNER_BEFORE])
        try:
            _lines, status = self.run_pass(fake)
            self.assertEqual(status, 3)
            self.assertEqual(fake.log, [])
        finally:
            fake.close()

    def test_the_copy_of_webui_db_is_whole_and_private(self):
        database = self.dir / "webui.db"
        with closing(sqlite3.connect(database)) as db:
            db.executescript("CREATE TABLE chat(id TEXT, user_id TEXT); INSERT INTO chat VALUES ('c1', 'u-kabu');")
        copy = accounts.backup(str(database), str(self.dir / "copies"), 2)
        with closing(sqlite3.connect(copy)) as db:
            self.assertEqual(db.execute("SELECT * FROM chat").fetchall(), [("c1", "u-kabu")])
        self.assertEqual(os.stat(copy).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(self.dir / "copies").st_mode & 0o777, 0o700)
        for _ in range(3):
            accounts.backup(str(database), str(self.dir / "copies"), 2)
        self.assertEqual(len(os.listdir(self.dir / "copies")), 2)


class TestAdminSession(unittest.TestCase):
    """MiOS's own programs that configure Open WebUI (install-tools, apply-system-prompt, ...) sign in as its
    administrator: through the trusted header once Open WebUI takes it, with the password before."""

    def test_through_the_trusted_header_straight_at_open_webui(self):
        fake = FakeOpenWebUI([OWNER_BEFORE])
        folder = tempfile.mkdtemp(prefix="owui-admin-", dir=os.environ.get("TMPDIR"))
        self.addCleanup(shutil.rmtree, folder, True)
        Path(folder, "signin.env").write_text(f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        settings = cfg(url=fake.url, signin_secret=str(Path(folder, "signin.env")), database=fake.database)
        try:
            with unittest.mock.patch.object(accounts, "settings", return_value=settings):
                base, session = accounts.admin_session(lambda: self.fail("no password sign-in"))
            self.assertEqual(base, fake.url)
            self.assertEqual((session["id"], session["role"]), ("u-kabu", "admin"))
            self.assertEqual(len(fake.users), 1, "the configurators make no account of the owner's new address")
        finally:
            fake.close()

    def test_with_the_password_while_open_webui_does_not_take_it(self):
        settings = cfg(url="http://127.0.0.1:9", signin_secret="/nonexistent/signin.env")
        with unittest.mock.patch.object(accounts, "settings", return_value=settings):
            self.assertEqual(accounts.admin_session(lambda: ("base", {"token": "t"})), ("base", {"token": "t"}))

    def test_with_the_password_until_open_webui_runs_with_the_header(self):
        folder = tempfile.mkdtemp(prefix="owui-admin-", dir=os.environ.get("TMPDIR"))
        self.addCleanup(shutil.rmtree, folder, True)
        Path(folder, "signin.env").write_text(f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        settings = cfg(url="http://127.0.0.1:9", signin_secret=str(Path(folder, "signin.env")))
        with unittest.mock.patch.object(accounts, "settings", return_value=settings):
            self.assertEqual(accounts.admin_session(lambda: ("base", {"token": "t"})), ("base", {"token": "t"}),
                             "Open WebUI not yet on its new port: the password as before")

    def test_the_header_whether_or_not_mios_keeps_the_accounts(self):
        fake = FakeOpenWebUI([OWNER_BEFORE])
        folder = tempfile.mkdtemp(prefix="owui-admin-", dir=os.environ.get("TMPDIR"))
        self.addCleanup(shutil.rmtree, folder, True)
        Path(folder, "signin.env").write_text(f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        settings = {**cfg(url=fake.url, signin_secret=str(Path(folder, "signin.env")), database=fake.database),
                    "enabled": False}
        try:
            with unittest.mock.patch.object(accounts, "settings", return_value=settings):
                _base, session = accounts.admin_session(lambda: self.fail("a password signs nobody in here"))
            self.assertEqual(session["role"], "admin")
        finally:
            fake.close()


class TestSettings(unittest.TestCase):
    def test_mios_toml_says_who_is_an_administrator(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        data["ports"]["open_webui_app"] = data["ports"].get("open_webui_app", 0)
        found = accounts.settings({**data, "owui": {**data["owui"], "accounts": {**data["owui"]["accounts"],
                                                                                   "listen": "127.0.0.1"}}})
        self.assertEqual((found["owner"], found["email_domain"], found["role"]), ("user", "localhost", "user"))
        self.assertEqual(accounts.email_for(found["owner"], found), "user@localhost")
        for wrong in ({"role": "admin"}, {"default_role": "admin"}, {"others_role": "owner"}):
            with self.assertRaises(ValueError):
                accounts.settings({**data, "owui": {**data["owui"], "accounts": {**data["owui"]["accounts"],
                                                                                   "listen": "x", **wrong}}})

    def test_every_machine_makes_its_own_secret_header_name(self):
        secrets_tool = tool("usr/libexec/mios/sec/rotate-quadlet-secrets.py", "rotate_secrets_owui")
        with tempfile.TemporaryDirectory(prefix="owui-secret-", dir=os.environ.get("TMPDIR")) as folder:
            one = secrets_tool.init_secrets_env(os.path.join(folder, "a.env"))["WEBUI_AUTH_TRUSTED_EMAIL_HEADER"]
            two = secrets_tool.init_secrets_env(os.path.join(folder, "b.env"))["WEBUI_AUTH_TRUSTED_EMAIL_HEADER"]
            self.assertRegex(one, r"^X-MiOS-Signin-[0-9a-f]{32}$")
            self.assertNotEqual(one, two)
            secrets_tool.write_service_files({"K3S_TOKEN": "k", "WEBUI_SECRET_KEY": "w", "SEARXNG_SECRET": "s",
                                              "WEBUI_AUTH_TRUSTED_EMAIL_HEADER": one}, folder)
            self.assertEqual(accounts.read_header_name(os.path.join(folder, "open-webui-signin.env")), one)

    def test_the_admin_bootstrap_knows_the_owners_mios_address(self):
        admin = tool("usr/libexec/mios/mios-owui-bootstrap-admin", "owui_bootstrap_accounts")
        from unittest import mock
        data = {"identity": {"username": "user", "email": "mios@localhost"},
                "owui": {"accounts": {"enabled": True, "email_domain": "localhost"}}}
        with mock.patch.object(admin.mc, "operator_load", return_value=(data, None, None)):
            self.assertEqual(admin._read_mios_toml_identity(), ("user", "user@localhost", "mios@localhost"))


if __name__ == "__main__":
    unittest.main()
