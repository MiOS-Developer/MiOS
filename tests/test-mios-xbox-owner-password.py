#!/usr/bin/env python3
# AI-hint: Tests for the MiOS-Xbox no-bake join step (owner_password.py) and the probe's handling of one-off build passwords: only the build's own spec signs in, the desktop account is changed before the admin that is signed in, AutoLogon's password follows only when Winlogon signs the desktop account in, the password never appears in argv or output, and success needs a sign-in with the NEW password.
# AI-related: usr/libexec/mios/win/xbox/owner_password.py, usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/probe.py
from __future__ import annotations

import base64
import contextlib
import copy
import io
import json
import os
import re
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _mios_xbox_fixtures as FX  # noqa: E402

O = FX.load_module("mios_xbox_owner_password", os.path.join(FX.XBOX_DIR, "owner_password.py"))
P = FX.load_module("mios_xbox_probe_for_owner", os.path.join(FX.XBOX_DIR, "probe.py"))
S = FX.S

NEW = "Owner-typed-Passw0rd"
ONE_OFF = "Build-0ne-off-Xy:7"


class Result:
    def __init__(self, status=0, out=b""):
        self.status_code, self.std_out, self.std_err = status, out, b""


class FakeGuest:
    """One guest: accounts with passwords, a Winlogon, and WinRM sessions that sign in against them."""

    def __init__(self, autologon_user="kabu", auto="1"):
        self.passwords = {"kabu": ONE_OFF, "kabu-admin": ONE_OFF}
        self.winlogon = {
            "AutoAdminLogon": auto,
            "DefaultUserName": autologon_user,
            "DefaultPassword": ONE_OFF,
        }
        self.scripts, self.order = [], []

    def session(self, user, password):
        guest = self

        class Sess:
            def run_ps(self, script):
                if guest.passwords.get(user) != password:
                    raise PermissionError("InvalidCredentialsError")
                guest.scripts.append(script)
                if script == "whoami":
                    return Result(0, user.encode())
                return guest.execute(script)

        return Sess()

    def execute(self, script):
        m = re.search(r"FromBase64String\('([^']+)'\)", script)
        pw = base64.b64decode(m.group(1)).decode()
        out = []
        cond = re.search(r"-ieq '([^']+)'\)", script).group(1)
        if (
            self.winlogon["AutoAdminLogon"] == "1"
            and self.winlogon["DefaultUserName"].split("\\")[-1].lower() == cond.lower()
        ):
            self.winlogon["DefaultPassword"] = pw
            out.append("autologon")
        for name in re.findall(r"Set-LocalUser -Name '([^']+)'", script):
            self.passwords[name] = pw
            self.order.append(name)
            out.append("set:" + name)
        out.append("done")
        return Result(0, "\n".join(out).encode())


def spec(one_off=True, admin=True):
    users = {
        "desktop": {"name": "kabu", "password": ONE_OFF, "one_off": one_off, "autologon": True},
        "builtin_administrator": {"password": "x"},
    }
    if admin:
        users["admin"] = {"name": "kabu-admin", "password": ONE_OFF, "one_off": one_off}
    return {
        "users": users,
        "spec": {
            "probe": {
                "winrm_port": 5985,
                "transport": "ntlm",
                "operation_timeout_s": 120,
                "read_timeout_s": 180,
                "connect_timeout_s": 5,
            }
        },
    }


class OwnerPasswordTest(unittest.TestCase):
    def run_main(self, doc, guest, typed=(NEW, NEW)):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "xbox-spec.json")
            with open(path, "w", encoding="utf-8") as fh:
                json.dump(doc, fh)
            answers = iter(typed)
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = O.main(
                    ["--spec", path, "--address", "192.0.2.10"],
                    prompt=lambda _p: next(answers),
                    session_factory=guest.session,
                )
        return rc, out.getvalue() + err.getvalue()

    def test_the_owner_password_replaces_the_one_off_everywhere(self):
        guest = FakeGuest()
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0, text)
        self.assertEqual(guest.passwords, {"kabu": NEW, "kabu-admin": NEW})
        self.assertEqual(
            guest.winlogon["DefaultPassword"], NEW, "Xbox mode keeps signing in by itself"
        )
        self.assertEqual(guest.order, ["kabu", "kabu-admin"], "the signed-in admin is changed last")
        self.assertEqual(
            guest.scripts[-1], "whoami", "success is proven by a sign-in with the new password"
        )
        self.assertNotIn(NEW, text)
        self.assertNotIn(ONE_OFF, text)

    def test_autologon_of_another_account_is_left_alone(self):
        guest = FakeGuest(autologon_user="someone-else")
        rc, _text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0)
        self.assertEqual(guest.winlogon["DefaultPassword"], ONE_OFF)

    def test_mismatched_or_short_typing_changes_nothing(self):
        for typed in ((NEW, NEW + "x") * 3, ("short", "short") * 3):
            guest = FakeGuest()
            rc, _text = self.run_main(spec(), guest, typed)
            self.assertEqual(rc, 3)
            self.assertEqual(guest.passwords, {"kabu": ONE_OFF, "kabu-admin": ONE_OFF})
            self.assertEqual(guest.scripts, [])

    def test_a_spec_without_one_off_passwords_is_refused(self):
        guest = FakeGuest()
        rc, text = self.run_main(spec(one_off=False), guest)
        self.assertEqual(rc, 2)
        self.assertIn("not a one-off", text)
        self.assertEqual(guest.scripts, [])

    def test_a_spec_rendered_now_is_refused(self):
        doc = spec()
        doc["in_memory"] = True
        rc, text = self.run_main(doc, FakeGuest())
        self.assertEqual(rc, 2)
        self.assertIn("build's xbox-spec.json", text)

    def test_a_failed_change_is_reported_as_failure(self):
        guest = FakeGuest()
        guest.execute = lambda script: Result(1, b"")  # the guest refuses (e.g. a password policy)
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 1, text)
        self.assertEqual(guest.passwords["kabu-admin"], ONE_OFF)

    def test_the_password_rides_inside_the_script_only(self):
        script = O.guest_script(
            {"names": ["kabu", "kabu-admin"], "desktop": "kabu", "admin": "kabu-admin"}, NEW
        )
        self.assertNotIn(NEW, script)
        self.assertIn(base64.b64encode(NEW.encode()).decode(), script)


class ProbeOneOffTest(unittest.TestCase):
    def test_probe_refuses_one_off_credentials_from_a_spec_rendered_now(self):
        doc = spec()
        doc["in_memory"] = True
        with self.assertRaises(S.SpecError):
            P._credentials(doc)
        self.assertEqual(P._credentials(spec()), ("kabu-admin", ONE_OFF))

    def test_probe_does_not_flag_the_owner_password_that_replaced_a_one_off(self):
        item = {
            "id": "users.desktop",
            "kind": "user",
            "role": "desktop",
            "name": "kabu",
            "autologon": True,
            "persistent": False,
            "groups": [],
            "password_sha256": S.sha256_text(ONE_OFF),
            "one_off": True,
        }
        probe = {
            "schema": P.PROBE_SCHEMA,
            "observations": {"users.desktop": {"present": True, "enabled": True, "groups": []}},
            "autologon": {
                "auto_admin_logon": "1",
                "default_user": "kabu",
                "password_sha256": S.sha256_text(NEW),
            },
        }
        _results, findings = P.evaluate([item], probe, None)
        self.assertNotIn("users.password:users.desktop", {f.id for f in findings})
        fixed = copy.deepcopy(item)
        fixed["one_off"] = False
        _results, findings = P.evaluate([fixed], probe, None)
        self.assertIn("users.password:users.desktop", {f.id for f in findings})


if __name__ == "__main__":
    unittest.main()
