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
        with (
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
