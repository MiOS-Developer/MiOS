#!/usr/bin/env python3
# AI-hint: Tests that Open WebUI's accounts follow the MiOS accounts: the owner's account from before becomes user@localhost with all its chats, every person gets an account, admin only when MiOS says so, others are made pending and lose nothing, a copy of webui.db comes first, and nothing changes while MiOS does not know its people.
# AI-related: /usr/lib/mios/mios_owui_accounts.py, /usr/libexec/mios/mios-owui-accounts, /usr/libexec/mios/mios-owui-bootstrap-admin, /usr/libexec/mios/sec/rotate-quadlet-secrets.py, /usr/share/mios/mios.toml, tests/fixtures/miosd_root.py
# AI-functions: FakeOpenWebUI, Machine, TestPlan, TestPass, TestAdminSession, TestSettings
"""WHEN MiOS has its accounts THE SYSTEM SHALL make them Open WebUI's accounts, and keep every chat.

The Open WebUI here is a stand-in on loopback that keeps its rules as Open WebUI 0.6 does: the trusted header signs in
only an account it has (sign-up off), only an administrator may list, add and change accounts, and only the first
administrator may change that one. Its chats belong to an account's id. mios-owui-accounts runs in a temporary root.
Nothing live is reached; run it unprivileged."""
import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sqlite3
import subprocess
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
sys.path[:0] = [str(ROOT / "usr/lib/mios"), str(ROOT / "tests/fixtures")]
import miosd_root  # noqa: E402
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

    def __init__(self, users, chats=None, signup=False, database=None):
        self.users = {u["id"]: dict(u) for u in users}
        self.first = users[0]["id"] if users else None
        self.chats = dict(chats or {})          # chat id -> user id
        self.config = {"ENABLE_SIGNUP": signup, "DEFAULT_USER_ROLE": "admin", "SHOW_ADMIN_DETAILS": True}
        self.tokens, self.log, fake = {}, [], self
        # Its database, as far as MiOS reads it (admins_in): kept in step with every change, like Open WebUI's own.
        self.folder = tempfile.mkdtemp(prefix="owui-fake-", dir=os.environ.get("TMPDIR"))
        self.database = str(database or os.path.join(self.folder, "webui.db"))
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
STRANGER = {"id": "u-x", "email": "x@example.test", "name": "x", "role": "admin", "profile_image_url": "/x.png"}
SIGNIN, MAP = "/etc/mios/secrets/open-webui-signin.env", "/run/mios-owui-accounts/people.json"
DATABASE, COPIES = "/var/lib/mios/open-webui/webui.db", "/var/lib/mios/owui-accounts"


class Machine(miosd_root.Root):
    """The files of mios-owui-accounts at the places the vendor file names. Without /rows PostgreSQL does not answer."""

    def __init__(self):
        super().__init__("mios-owui-accounts")
        self.write("/usr/share/mios/mios.toml", (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.program("/usr/libexec/mios/mios-pg-query", "printf '%s\\n' \"$*\" > /asked\nexec cat /rows")
        self.install(shutil.which("ssh-keygen"), "/usr/bin/ssh-keygen")

    def sign(self, people):
        """The signed copy of the people that mios-account-sync keeps."""
        folder = self.at("/var/lib/mios/access")
        self.write("/var/lib/mios/access/people.json", json.dumps(people))
        for args in (["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", "key"], ["-q", "-Y", "sign", "-f", "key", "-n", "mios-access", "people.json"]):
            subprocess.run(["ssh-keygen", *args], cwd=folder, check=True, stdin=subprocess.DEVNULL)
        self.write("/var/lib/mios/access/signers", "mios " + (folder / "key.pub").read_text())


def setUpModule():
    global MACHINE
    MACHINE = Machine()
    unittest.addModuleCleanup(MACHINE.close)


class MachineCase(unittest.TestCase):
    def setUp(self):
        MACHINE.remove("/rows", "/asked", "/run", "/var", "/etc/mios")
        MACHINE.write(SIGNIN, f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        MACHINE.at(DATABASE).parent.mkdir(parents=True)

    def open_webui(self, *users, **more):
        fake = FakeOpenWebUI(list(users), database=MACHINE.at(DATABASE), **more)
        self.addCleanup(fake.close)
        return fake

    def run_pass(self, fake, *mode, people=PEOPLE, **accounts):
        """(lines, exit status) of one pass; people None: PostgreSQL does not answer."""
        MACHINE.remove("/rows")
        if people is not None:
            MACHINE.write("/rows", json.dumps(people))
        # In a category of its own the port is the number this stand-in got.
        port = int(fake.url.rsplit(":", 1)[1])
        MACHINE.write("/etc/mios/mios.toml", miosd_root.toml({
            "ports.categories.webui": {"base": port, "members": ["open_webui_app"]}, "owui.accounts": accounts}))
        done = MACHINE.run("mios-owui-accounts", *mode)
        return (done.stdout or done.stderr).splitlines(), done.returncode

    def copies(self):
        return sorted(MACHINE.at(COPIES).glob("*")) if MACHINE.at(COPIES).exists() else []


class TestPlan(MachineCase):
    RENAME = "would make mios@localhost the owner's account user@localhost (its chats stay with it)"

    def plan(self, *users, people=PEOPLE):
        lines, status = self.run_pass(self.open_webui(*users), "--check", people=people)
        self.assertEqual(status, 0, lines)
        return lines

    def test_the_owners_account_from_before_becomes_the_owners(self):
        lines = self.plan(OWNER_BEFORE)
        self.assertEqual(lines[0], self.RENAME)
        self.assertEqual(lines[1:], ["would create ana@localhost (user)", "would create bo@localhost (admin)"],
                         "user@localhost is not made, and only MiOS makes an administrator")

    def test_an_account_that_is_no_mios_account_keeps_its_chats_but_is_pending(self):
        lines = self.plan(OWNER_BEFORE, STRANGER)
        self.assertEqual(lines[3:], ["would give x@example.test the role pending"], "nothing is ever deleted")

    def test_without_its_people_mios_takes_nothing_from_anybody(self):
        lines = self.plan(OWNER_BEFORE, {**STRANGER, "role": "user"}, people=None)
        self.assertEqual(len(lines), 2, lines)
        self.assertIn("only the owner is known", lines[0])
        self.assertEqual(lines[1], self.RENAME)

    def test_the_memory_of_a_chat_is_nobody(self):
        """usr/bin/mios keeps a chat as an account row named mios-cli-<id>: it gets no Open WebUI account."""
        chat = {"name": "mios-cli-2acba6a637c94274", "uid": 1003, "enabled": True}
        self.assertEqual(self.plan(OWNER_BEFORE, people=[PEOPLE[0], chat]), [self.RENAME])
        self.assertIn("NOT LIKE 'mios-cli-%'", MACHINE.lines("/asked")[0])

    def test_two_owner_accounts_are_left_as_they_are(self):
        new = {"id": "u-new", "email": "user@localhost", "name": "user", "role": "admin", "profile_image_url": "/u.png"}
        lines = self.plan(OWNER_BEFORE, new, people=PEOPLE[:1])
        self.assertEqual(len(lines), 1, lines)
        self.assertIn("two accounts", lines[0])

    def test_people_without_postgresql_come_from_the_signed_copy_and_the_owner_always(self):
        MACHINE.sign([{"name": "ana", "uid": 1001}])
        self.assertEqual(self.plan(OWNER_BEFORE, STRANGER, people=None),
                         [self.RENAME, "would create ana@localhost (user)", "would give x@example.test the role pending"])
        self.assertEqual(self.plan(OWNER_BEFORE, people=[PEOPLE[0], {"name": "Robert'); DROP", "uid": 1003},
                                                         {"name": "ana", "uid": 1001, "enabled": False}]),
                         [self.RENAME], "a name MiOS would not give, or a disabled person")

    def test_a_person_mios_toml_declares_keeps_their_account_and_is_no_longer_pending(self):
        owner = {**OWNER_BEFORE, "email": "user@localhost", "name": "user"}
        gaboo = {"id": "gaboo-id-22-nov", "email": "gaboo@localhost", "role": "user", "name": "gaboo", "profile_image_url": "/g.png"}
        people = [PEOPLE[0], {"name": "gaboo", "uid": 2000, "is_admin": False}]
        self.assertEqual(self.plan(owner, gaboo, people=people), ["Nothing to change"])
        fake = self.open_webui(owner, {**gaboo, "role": "pending"})
        self.assertEqual(self.run_pass(fake, people=people)[1], 0)
        self.assertEqual(fake.by_email("gaboo@localhost"), gaboo)


class TestPass(MachineCase):
    def test_the_owners_chats_stay_with_the_owner_at_user_at_localhost(self):
        fake = self.open_webui(OWNER_BEFORE, chats={"c1": "u-kabu", "c2": "u-kabu"})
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
        (copy,) = self.copies()
        self.assertEqual(accounts.admins_in(str(copy)), {"mios@localhost"}, "a copy of webui.db before the first change")
        self.assertEqual((copy.stat().st_mode & 0o777, copy.parent.stat().st_mode & 0o777), (0o600, 0o700))
        self.assertEqual(json.loads("\n".join(MACHINE.lines(MAP))),
                         {"1000": "user@localhost", "1001": "ana@localhost", "1002": "bo@localhost"})
        signins = [h for p, h, _b in fake.log if p == "/api/v1/auths/signin"]
        self.assertTrue(all(h.get(HEADER.lower()) for h in signins), "signed in through the trusted header")
        self.assertEqual(self.run_pass(fake), (["Nothing to change"], 0))
        self.assertEqual(self.copies(), [copy], "no copy when nothing changes")

    def test_open_webui_not_up_yet_waits_instead_of_failing(self):
        fake = FakeOpenWebUI([OWNER_BEFORE], database=MACHINE.at(DATABASE))
        fake.close()  # at boot the timer can run before Open WebUI listens
        lines, status = self.run_pass(fake)
        self.assertEqual(status, 3, lines)  # SuccessExitStatus=3: the unit does not fail
        self.assertIn("does not answer", lines[0])
        self.assertEqual(self.copies(), [])

    def test_without_its_database_nobody_is_signed_in(self):
        fake = self.open_webui(OWNER_BEFORE)
        os.unlink(fake.database)
        os.mkdir(fake.database)
        lines, status = self.run_pass(fake)
        self.assertEqual(status, 4, lines)
        self.assertIn("cannot be read", lines[0])
        self.assertFalse([p for p, _h, _b in fake.log if p == "/api/v1/auths/signin"])
        self.assertEqual(len(fake.users), 1)

    def test_check_changes_nothing(self):
        fake = self.open_webui(OWNER_BEFORE)
        lines, status = self.run_pass(fake, "--check")
        self.assertEqual(status, 0)
        self.assertTrue(any("user@localhost" in line for line in lines), lines)
        self.assertEqual(fake.by_email("mios@localhost")["id"], "u-kabu")
        self.assertEqual(len(fake.users), 1)
        self.assertEqual(self.copies(), [])

    def test_while_open_webui_lets_anyone_sign_up_nothing_signs_in(self):
        fake = self.open_webui(OWNER_BEFORE, signup=True)
        lines, status = self.run_pass(fake)
        self.assertEqual(status, 4)
        self.assertIn("sign up", lines[0])
        self.assertFalse([p for p, _h, _b in fake.log if p == "/api/v1/auths/signin"])

    def test_a_disabled_person_is_nobody_to_the_sign_in_even_while_open_webui_is_down(self):
        MACHINE.write(MAP, json.dumps({"1000": "user@localhost", "1001": "ana@localhost"}))
        down = FakeOpenWebUI([OWNER_BEFORE], database=MACHINE.at(DATABASE))
        down.close()
        _lines, status = self.run_pass(down, people=PEOPLE[:1] + PEOPLE[2:])
        self.assertEqual(status, 3)  # waits (not a failure) while Open WebUI is down
        self.assertNotIn("1001", json.loads("\n".join(MACHINE.lines(MAP))))

    def test_without_the_secret_header_nothing_changes(self):
        MACHINE.write(SIGNIN, "")
        fake = self.open_webui(OWNER_BEFORE)
        _lines, status = self.run_pass(fake)
        self.assertEqual(status, 3)
        self.assertEqual(fake.log, [])

    def test_the_newest_copies_stay(self):
        for n in range(3):
            fake = self.open_webui({**OWNER_BEFORE, "id": f"u-{n}"})
            self.assertEqual(self.run_pass(fake, backups=2)[1], 0)
        self.assertEqual([[row[0] for row in self.rows(copy)] for copy in self.copies()], [["u-1"], ["u-2"]])

    @staticmethod
    def rows(database):
        with closing(sqlite3.connect(database)) as db:
            return db.execute("SELECT id FROM user").fetchall()


class TestBackup(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="owui-accounts-", dir=os.environ.get("TMPDIR")))
        self.addCleanup(shutil.rmtree, self.dir, True)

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

    def test_the_program_takes_only_mios_word_for_an_administrator(self):
        MACHINE.write(SIGNIN, f"WEBUI_AUTH_TRUSTED_EMAIL_HEADER={HEADER}\n")
        for wrong in ({"role": "admin"}, {"default_role": "admin"}, {"others_role": "owner"}):
            with self.subTest(wrong):
                MACHINE.write("/etc/mios/mios.toml", miosd_root.toml({"owui.accounts": wrong}))
                done = MACHINE.run("mios-owui-accounts", "--check")
                self.assertEqual((done.returncode, done.stdout), (1, ""))
                self.assertIn("[owui.accounts]", done.stderr)

    def test_the_admin_bootstrap_knows_the_owners_mios_address(self):
        """It takes the owner's account at their MiOS address first, then at the one from before, and makes no third."""
        for there, taken in ((["mios@localhost", "user@localhost"], "user@localhost"), (["mios@localhost"], "mios@localhost"),
                             ([], "user@localhost")):
            with self.subTest(there), tempfile.TemporaryDirectory(prefix="owui-admin-", dir=os.environ.get("TMPDIR")) as folder:
                database, host = os.path.join(folder, "webui.db"), os.path.join(folder, "host.toml")
                Path(host).write_text(miosd_root.toml({"identity": {"username": "user", "email": "mios@localhost"},
                                                       "owui.accounts": {"enabled": True, "email_domain": "localhost"}}))
                with closing(sqlite3.connect(database)) as db, db:
                    db.execute("CREATE TABLE user (id TEXT, name TEXT, email TEXT, role TEXT, updated_at INTEGER)")
                    db.execute("CREATE TABLE auth (id TEXT, email TEXT, password TEXT, active INTEGER)")
                    db.executemany("INSERT INTO user VALUES (?, 'x', ?, 'user', 0)", [(email, email) for email in there])
                env = {"PATH": os.environ["PATH"], "HOME": folder, "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
                       "MIOS_HOST_TOML": host, "MIOS_USER_TOML": os.path.join(folder, "none"), "MIOS_OWUI_DB": database,
                       "MIOS_OWUI_PASSWORD_FILE": os.path.join(folder, "receipt"), "MIOS_OPERATOR_PASSWORD": "fake-owner-password",
                       "MIOS_OWUI_API_KEY_FILE": os.path.join(folder, "key")}
                done = subprocess.run([ROOT / "tools/lib/miosd.sh", "mios-owui-bootstrap-admin"], env=env, capture_output=True, text=True)
                self.assertEqual(done.returncode, 0, done.stderr)
                with closing(sqlite3.connect(database)) as db:
                    self.assertEqual(db.execute("SELECT email FROM auth").fetchall(), [(taken,)])
                    self.assertEqual(db.execute("SELECT name, email FROM user WHERE role = 'admin'").fetchall(),
                                     [("x" if there else "user", taken)])
                    self.assertEqual(db.execute("SELECT count(*) FROM user").fetchone(), (max(len(there), 1),))


if __name__ == "__main__":
    unittest.main()
