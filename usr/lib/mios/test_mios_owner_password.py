#!/usr/bin/env python3
# AI-hint: Tests for mios-owner-password: a locked owner login takes the login database's hash, a set password is never changed, a missing or wrong owner row waits, the hash only travels on stdin; and the build no longer bakes a password.
# AI-related: usr/libexec/mios/mios-owner-password, automation/11-user.sh, Containerfile, Justfile, usr/libexec/mios/mios-build-driver
# AI-functions: OwnerPasswordTest, BuildBakesNoPasswordTest
import importlib.machinery
import importlib.util
import os
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
sys.path.insert(0, HERE)
_path = os.path.join(ROOT, "usr", "libexec", "mios", "mios-owner-password")
_loader = importlib.machinery.SourceFileLoader("mios_owner_password", _path)
_spec = importlib.util.spec_from_loader("mios_owner_password", _loader)
mop = importlib.util.module_from_spec(_spec)
_loader.exec_module(mop)

HASH = "$6$saltsalt$" + "a" * 86
OWNER = {"name": "kabu", "uid": 1000, "password_hash": HASH}


class OwnerPasswordTest(unittest.TestCase):
    def test_locked_owner_takes_the_database_hash(self):
        for field in ("!*", "!", "", "*", "!!"):
            self.assertEqual(
                mop.plan(field, "kabu", [OWNER]),
                ("take", HASH, mop.plan(field, "kabu", [OWNER])[2]),
            )

    def test_a_set_password_is_never_changed(self):
        self.assertEqual(mop.plan("$6$other$x", "kabu", [OWNER])[0], "keep")
        self.assertEqual(
            mop.plan("!$6$locked$x", "kabu", [OWNER])[0], "keep"
        )  # locked on purpose, has a hash

    def test_waits_without_a_usable_owner_row(self):
        self.assertEqual(mop.plan("!*", "kabu", None)[0], "wait")  # no database
        self.assertEqual(
            mop.plan("!*", "kabu", [dict(OWNER, name="other")])[0], "wait"
        )  # another owner
        self.assertEqual(mop.plan("!*", "kabu", [dict(OWNER, uid=1001)])[0], "wait")  # not UID 1000
        self.assertEqual(mop.plan("!*", "kabu", [dict(OWNER, password_hash=None)])[0], "wait")
        self.assertEqual(
            mop.plan("!*", "kabu", [dict(OWNER, password_hash="x\nroot::0")])[0], "wait"
        )
        self.assertEqual(mop.plan("!*", "kabu", [OWNER], from_database=False)[0], "wait")
        self.assertEqual(mop.plan(None, "kabu", [OWNER])[0], "wait")  # no such login

    def test_shadow_field(self):
        with tempfile.NamedTemporaryFile("w", delete=False) as f:
            f.write("root:!:1::::::\nkabu:!*:20000:0:99999:7:::\n")
        try:
            self.assertEqual(mop.shadow_field("kabu", f.name), "!*")
            self.assertIsNone(mop.shadow_field("anna", f.name))
        finally:
            os.unlink(f.name)

    def _run(self, field, rows, argv=()):
        calls = []

        def fake_run(cmd, **kw):
            calls.append((cmd, kw.get("input")))
            return mock.Mock(returncode=0)

        pw = mock.Mock(pw_name="kabu")
        lock = os.path.join(tempfile.mkdtemp(), "owner.lock")
        with (
            mock.patch.object(mop, "LOCK", lock),
            mock.patch.object(mop.pwd, "getpwuid", return_value=pw),
            mock.patch.object(mop, "shadow_field", return_value=field),
            mock.patch.object(mop.mios_access, "from_database", return_value=rows),
            mock.patch.object(mop.mios_toml, "load_merged", return_value={}),
            mock.patch.object(mop.subprocess, "run", side_effect=fake_run),
            mock.patch("builtins.print"),
        ):
            return mop.main(list(argv)), calls

    def test_main_gives_the_hash_on_stdin_only(self):
        rc, calls = self._run("!*", [OWNER])
        self.assertEqual(rc, 0)
        self.assertEqual(calls, [(["chpasswd", "-e"], f"kabu:{HASH}\n")])
        self.assertNotIn(HASH, " ".join(calls[0][0]))

    def test_main_check_and_keep_change_nothing(self):
        self.assertEqual(self._run("!*", [OWNER], ["--check"]), (0, []))
        self.assertEqual(self._run("$6$set$x", [OWNER]), (0, []))

    def test_main_waits_without_database(self):
        self.assertEqual(self._run("!*", None), (mop.EXIT_WAIT, []))


class FirstJoinTest(unittest.TestCase):
    """A disposable first join: a real (temporary) shadow file, a chpasswd stand-in that writes it, a login database
    that answers late. Whatever password the login has when the write happens is the one that stays."""

    ESTABLISHED = "$6$typedsal$" + "b" * 86

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.shadow = os.path.join(self.dir, "shadow")
        self.write("!*")
        self.chpasswd = []
        self.clock = [0.0]

    def write(self, field):
        with open(self.shadow, "w", encoding="utf-8") as f:
            f.write(f"root:!:1::::::\nkabu:{field}:20000:0:99999:7:::\n")

    def field(self):
        return mop.shadow_field("kabu", self.shadow)

    def fake_run(self, cmd, **kw):  # chpasswd -e: "name:hash" on stdin
        self.chpasswd.append(cmd)
        name, pw_hash = kw["input"].strip().split(":", 1)
        self.assertEqual(name, "kabu")
        self.write(pw_hash)
        return mock.Mock(returncode=0)

    def tick(self):
        self.clock[0] += 5.0
        return self.clock[0]

    def run_main(self, database, argv=("--console",), ask=None):
        data = {"accounts": {"owner_database_wait_s": 60}}
        patches = [
            mock.patch.object(mop, "SHADOW", self.shadow),
            mock.patch.object(mop, "LOCK", os.path.join(self.dir, "lock")),
            mock.patch.object(mop.pwd, "getpwuid", return_value=mock.Mock(pw_name="kabu")),
            mock.patch.object(mop.mios_access, "from_database", side_effect=database),
            mock.patch.object(mop.mios_toml, "load_merged", return_value=data),
            mock.patch.object(mop.subprocess, "run", side_effect=self.fake_run),
            mock.patch.object(mop.time, "sleep", lambda _s: None),
            mock.patch.object(mop.time, "monotonic", self.tick),
            mock.patch.object(mop, "ask", ask or (lambda name, n: "")),
            mock.patch("builtins.print"),
        ]
        for p in patches:
            p.start()
        try:
            return mop.main(list(argv))
        finally:
            for p in reversed(patches):
                p.stop()

    def test_locked_login_takes_the_database_password_when_the_network_arrives(self):
        answers = iter([None, None, [OWNER]])
        self.assertEqual(self.run_main(lambda: next(answers)), 0)
        self.assertEqual(self.field(), HASH)
        self.assertEqual(len(self.chpasswd), 1)

    def test_password_established_during_the_wait_is_kept(self):
        calls = []

        def database():  # offline twice; the owner sets a password; then the network arrives
            n = len(calls)
            calls.append(n)
            if n == 2:
                self.write(self.ESTABLISHED)
            return None if n < 3 else [OWNER]

        self.assertEqual(self.run_main(database), 0)
        self.assertEqual(self.field(), self.ESTABLISHED)
        self.assertEqual(self.chpasswd, [])

    def test_password_established_between_the_plan_and_the_write_is_kept(self):
        def database():  # the network arrives, and in the same moment another pass gives the password
            self.write(self.ESTABLISHED)
            return [OWNER]

        self.assertEqual(self.run_main(database, argv=()), 0)
        self.assertEqual(self.field(), self.ESTABLISHED)
        self.assertEqual(self.chpasswd, [])

    def test_a_second_pass_waits_for_the_lock_and_then_keeps_what_the_first_wrote(self):
        import fcntl
        import threading
        import time as real_time

        lock = os.path.join(self.dir, "lock")
        with (
            mock.patch.object(mop, "SHADOW", self.shadow),
            mock.patch.object(mop, "LOCK", lock),
            mock.patch.object(mop.subprocess, "run", side_effect=self.fake_run),
            mock.patch("builtins.print"),
            open(lock, "a", encoding="utf-8") as held,
        ):
            fcntl.flock(held, fcntl.LOCK_EX)  # the first pass is writing
            second = threading.Thread(target=mop.give, args=("kabu", HASH))
            second.start()
            real_time.sleep(0.3)
            self.assertEqual(self.chpasswd, [])  # the second pass did not write past the lock
            self.write(self.ESTABLISHED)  # what the first pass wrote
            fcntl.flock(held, fcntl.LOCK_UN)
            second.join(5)
        self.assertFalse(second.is_alive())
        self.assertEqual(self.field(), self.ESTABLISHED)
        self.assertEqual(self.chpasswd, [])

    def test_password_established_while_typing_at_the_console_is_kept(self):
        def ask(name, n):  # the timer's pass gives the database's password while the owner types
            self.write(HASH)
            return self.ESTABLISHED

        self.assertEqual(self.run_main(lambda: None, ask=ask), 0)
        self.assertEqual(self.field(), HASH)
        self.assertEqual(self.chpasswd, [])


class BuildBakesNoPasswordTest(unittest.TestCase):
    def _read(self, rel):
        with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
            return f.read()

    def test_no_build_path_passes_or_bakes_a_password(self):
        for rel in ("Containerfile", "Justfile", "usr/libexec/mios/mios-build-driver"):
            text = self._read(rel)
            self.assertNotIn("id=mios_user_password_hash", text, rel)
            self.assertNotIn("bake-hash", text, rel)
        user = self._read("automation/11-user.sh")
        self.assertNotIn("chpasswd", user)
        self.assertIn("usermod -p '!*'", user)


if __name__ == "__main__":
    unittest.main()
