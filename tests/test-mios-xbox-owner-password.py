#!/usr/bin/env python3
# AI-hint: Tests for the MiOS-Xbox no-bake join step (owner_password.py): the owner's password goes to the admin only and only over stdin (never in script text, argv or output); the non-admin desktop account that AutoLogon signs in gets a guest-made password kept as the LSA secret with no DefaultPassword registry value; success needs the admin sign-in AND the guest's proof that AutoLogon's secret signs the desktop in; a run that stopped halfway is repaired by running again. The probe ignores a one-off password replaced on join.
# AI-related: usr/libexec/mios/win/xbox/owner_password.py, usr/libexec/mios/win/xbox/owner_password_canary.py, usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/probe.py
from __future__ import annotations

import base64
import contextlib
import copy
import io
import json
import os
import secrets
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import _mios_xbox_fixtures as FX  # noqa: E402

O = FX.load_module("mios_xbox_owner_password", os.path.join(FX.XBOX_DIR, "owner_password.py"))
C = FX.load_module("mios_xbox_owner_password_canary", os.path.join(FX.XBOX_DIR, "owner_password_canary.py"))
P = FX.load_module("mios_xbox_probe_for_owner", os.path.join(FX.XBOX_DIR, "probe.py"))
S = FX.S

NEW = "Owner-typed-Passw0rd"
ONE_OFF = "Build-0ne-off-Xy:7"


class Result:
    def __init__(self, status=0, out=b""):
        self.status_code, self.std_out, self.std_err = status, out, b""


class Stop(Exception):
    """The connection drops in the middle of the guest script."""


class FakeGuest:
    """One guest: accounts, the Administrators group, Winlogon, its LSA secret, and WinRM sessions that sign in.
    It runs the marked steps of owner_password's scripts the way the PowerShell does."""

    def __init__(self, autologon_user="kabu", auto="1", desktop_admin=False):
        self.passwords = {"kabu": ONE_OFF, "kabu-admin": ONE_OFF}
        self.admins = {"kabu-admin"} | ({"kabu"} if desktop_admin else set())
        self.winlogon = {"AutoAdminLogon": auto, "DefaultUserName": autologon_user, "DefaultPassword": ONE_OFF}
        self.lsa = {}
        self.scripts, self.stdin, self.order = [], [], []
        self.drop_after = None  # "desktop" | "admin": the connection drops right after that step
        self.reboots = 0
        self.lsa_works = True   # False: the LSA store silently keeps nothing (what only the guest proof can catch)

    def session(self, user, password):
        guest = self

        class Sess:
            def _check(self):
                if guest.passwords.get(user) != password:
                    raise PermissionError("InvalidCredentialsError")

            def run_ps(self, script):
                self._check()
                guest.scripts.append(script)
                if script == "whoami":
                    return Result(0, user.encode())
                if "Read('DefaultPassword')" in script:
                    return guest.verify()
                if script == "$env:COMPUTERNAME":
                    return Result(0, b"XBOX-CANARY")
                if script.startswith("Restart-Computer"):
                    guest.reboots += 1
                    return Result(0, b"")
                if "explorer.exe" in script:   # after a reboot Winlogon signs in with the LSA secret, or nobody
                    ok = guest.reboots and guest.lsa.get("DefaultPassword") == guest.passwords["kabu"]
                    return Result(0, b"kabu" if ok else b"")
                raise AssertionError("a script with steps must go through run_ps_input")

            def run_ps_input(self, script, data):
                self._check()
                guest.scripts.append(script)
                guest.stdin.append(data)
                return guest.execute(script, data)

        return Sess()

    def autologon_desktop(self):
        return self.winlogon["AutoAdminLogon"] == "1" and self.winlogon["DefaultUserName"].split("\\")[-1].lower() == "kabu"

    def execute(self, script, data):
        if not self.autologon_desktop() or "kabu" in self.admins:
            return Result(1, b"")
        out = []
        if "# mios-step desktop" in script:
            made = secrets.token_urlsafe(24) + "-Aa1"
            self.passwords["kabu"] = made
            self.order.append("kabu")
            out.append("desktop:set")
            if self.lsa_works:
                self.lsa["DefaultPassword"] = made
            self.winlogon.pop("DefaultPassword", None)
            out += ["autologon:lsa", "desktop:valid"]
            if self.drop_after == "desktop":
                raise Stop()
        if "# mios-step admin" in script:
            line = data.splitlines()[0] if data else ""
            if not line:
                return Result(1, "\n".join(out).encode())
            self.passwords["kabu-admin"] = line
            self.order.append("kabu-admin")
            out.append("admin:set")
            if self.drop_after == "admin":
                raise Stop()
        out.append("done")
        return Result(0, "\n".join(out).encode())

    def verify(self):
        if not self.autologon_desktop():
            return Result(0, b"autologon:off")
        if "DefaultPassword" in self.winlogon:
            return Result(0, b"autologon:registry-password")
        ok = self.lsa.get("DefaultPassword") == self.passwords["kabu"]
        return Result(0, b"autologon:ok" if ok else b"autologon:secret-does-not-sign-in")


def spec(one_off=True, admin=True, autologon=True):
    users = {
        "desktop": {"name": "kabu", "password": ONE_OFF, "one_off": one_off, "autologon": autologon},
        "builtin_administrator": {"password": "x"},
    }
    if admin:
        users["admin"] = {"name": "kabu-admin", "password": ONE_OFF, "one_off": one_off}
    return {
        "users": users,
        "spec": {"probe": {"winrm_port": 5985, "transport": "ntlm", "operation_timeout_s": 120,
                           "read_timeout_s": 180, "connect_timeout_s": 5}},
    }


ACC = {"desktop": "kabu", "admin": "kabu-admin"}


class OwnerPasswordTest(unittest.TestCase):
    def run_main(self, doc, guest, typed=(NEW, NEW)):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "xbox-spec.json")
            with open(path, "w", encoding="utf-8") as fh:
                json.dump(doc, fh)
            answers = iter(typed)
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = O.main(["--spec", path, "--address", "192.0.2.10"],
                            prompt=lambda _p: next(answers), session_factory=guest.session)
        return rc, out.getvalue() + err.getvalue()

    def assert_no_secret(self, guest, text):
        b64 = base64.b64encode(NEW.encode()).decode()
        for script in guest.scripts:
            self.assertNotIn(NEW, script, "the owner's password is never script text")
            self.assertNotIn(b64, script, "nor a reversible form of it")
            self.assertNotIn(guest.passwords["kabu"], script, "the desktop password never leaves the guest")
        for s in (NEW, ONE_OFF, guest.passwords["kabu"]):
            self.assertNotIn(s, text)

    def test_owner_password_goes_to_the_admin_only_and_autologon_gets_its_own(self):
        guest = FakeGuest()
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0, text)
        self.assertEqual(guest.passwords["kabu-admin"], NEW)
        self.assertNotIn(guest.passwords["kabu"], (NEW, ONE_OFF), "the desktop account gets a device-local password")
        self.assertNotIn("DefaultPassword", guest.winlogon, "no AutoLogon password in the registry")
        self.assertEqual(guest.lsa["DefaultPassword"], guest.passwords["kabu"], "AutoLogon's LSA secret signs it in")
        self.assertEqual(guest.order, ["kabu", "kabu-admin"], "the signed-in admin is changed last")
        self.assertEqual(guest.stdin, [NEW], "the owner's password travels on stdin only")
        self.assertIn("Read('DefaultPassword')", guest.scripts[-1], "success needs the guest's AutoLogon proof")
        self.assert_no_secret(guest, text)

    def test_a_run_that_dropped_after_the_desktop_step_is_repaired_by_running_again(self):
        guest = FakeGuest()
        guest.drop_after = "desktop"
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 1, text)
        self.assertIn("run it again", text)
        self.assertEqual(guest.passwords["kabu-admin"], ONE_OFF)
        guest.drop_after = None
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0, text)
        self.assertEqual(guest.passwords["kabu-admin"], NEW)
        self.assertEqual(guest.lsa["DefaultPassword"], guest.passwords["kabu"])

    def test_a_run_that_dropped_after_the_admin_changed_still_verifies_and_reruns(self):
        guest = FakeGuest()
        guest.drop_after = "admin"
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0, text)       # the change happened; verify proves it with the new password
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 0, text)
        self.assertIn("an earlier run stopped", text, "a re-run signs in with the owner's password")
        self.assertEqual(guest.lsa["DefaultPassword"], guest.passwords["kabu"])

    def test_autologon_that_would_not_sign_in_is_a_failure_even_when_the_admin_works(self):
        guest = FakeGuest()
        guest.lsa_works = False
        rc, text = self.run_main(spec(), guest)
        self.assertEqual(rc, 1, text)
        self.assertIn("AutoLogon is not ready", text)

    def test_a_guest_whose_autologon_does_not_match_is_left_unchanged(self):
        for guest in (FakeGuest(autologon_user="someone-else"), FakeGuest(auto="0"), FakeGuest(desktop_admin=True)):
            rc, _text = self.run_main(spec(), guest)
            self.assertEqual(rc, 1)
            self.assertEqual(guest.passwords, {"kabu": ONE_OFF, "kabu-admin": ONE_OFF})
            self.assertEqual(guest.lsa, {})

    def test_mismatched_or_short_typing_changes_nothing(self):
        for typed in ((NEW, NEW + "x") * 3, ("short", "short") * 3):
            guest = FakeGuest()
            rc, _text = self.run_main(spec(), guest, typed)
            self.assertEqual(rc, 3)
            self.assertEqual(guest.passwords, {"kabu": ONE_OFF, "kabu-admin": ONE_OFF})
            self.assertEqual(guest.scripts, [])

    def test_specs_this_step_must_not_touch_are_refused(self):
        cases = [(spec(one_off=False), "not a one-off"), (spec(admin=False), "no separate admin"),
                 (spec(autologon=False), "AutoLogon is off")]
        rendered = spec()
        rendered["in_memory"] = True
        cases.append((rendered, "build's xbox-spec.json"))
        for doc, why in cases:
            guest = FakeGuest()
            rc, text = self.run_main(doc, guest)
            self.assertEqual(rc, 2, why)
            self.assertIn(why, text)
            self.assertEqual(guest.scripts, [])

    def test_scripts_hold_no_secret_and_read_the_password_from_stdin(self):
        script = O.guest_script(ACC)
        self.assertIn("[Console]::In.ReadLine()", script)
        self.assertIn("[MiosLsa]::Store('DefaultPassword', $dpw)", script)
        self.assertIn("Remove-ItemProperty -LiteralPath $wl -Name DefaultPassword", script)
        self.assertNotIn("Set-ItemProperty -LiteralPath $wl -Name DefaultPassword", script)
        self.assertLess(script.index("# mios-step desktop"), script.index("# mios-step admin"))
        self.assertNotIn("ReadLine", O.guest_script(ACC, ("desktop",)))

    def test_real_winrm_sessions_send_the_password_as_stdin_not_as_the_command(self):
        sent = {}

        class Proto:
            def open_shell(self): return "sh"
            def run_command(self, shell, cmd, args): sent["args"] = [cmd, *args]; return "c"
            def send_command_input(self, shell, cmd, data, end=False): sent["stdin"] = (data, end)
            def get_command_output(self, shell, cmd): return b"done", b"", 0
            def cleanup_command(self, shell, cmd): sent["cleaned"] = True
            def close_shell(self, shell): sent["closed"] = True

        class Sess:
            protocol = Proto()

        r = O.run_ps_input(Sess(), O.guest_script(ACC), NEW)
        self.assertEqual(r.status_code, 0)
        self.assertEqual(sent["stdin"], ((NEW + "\r\n").encode(), True))
        joined = " ".join(sent["args"])
        self.assertNotIn(NEW, joined)
        self.assertNotIn(base64.b64encode(NEW.encode()).decode(), joined)
        self.assertNotIn(base64.b64encode(NEW.encode("utf_16_le")).decode(), joined)
        self.assertTrue(sent["cleaned"] and sent["closed"])


class CanaryTest(unittest.TestCase):
    def run_canary(self, guest, disposable="xbox-canary"):
        lines = []
        ok = C.run(guest.session, ACC, ONE_OFF, disposable, reboot_wait_s=5, autologon_wait_s=1,
                   sleep=lambda _s: None, say=lines.append)
        return ok, lines

    def test_the_canary_passes_every_stage_on_a_working_guest_and_shows_no_secret(self):
        guest = FakeGuest()
        ok, lines = self.run_canary(guest)
        self.assertTrue(ok, lines)
        self.assertEqual(len([l for l in lines if l.startswith("[PASS]")]), 9, lines)
        self.assertEqual(guest.reboots, 1)
        for secret in (ONE_OFF, guest.passwords["kabu"], guest.passwords["kabu-admin"]):
            self.assertFalse(any(secret in l for l in lines))

    def test_the_canary_fails_when_autologon_would_not_sign_in_after_the_reboot(self):
        guest = FakeGuest()
        guest.lsa_works = False
        ok, lines = self.run_canary(guest)
        self.assertFalse(ok)
        self.assertTrue(any(l.startswith("[FAIL] after the reboot AutoLogon signed") for l in lines), lines)

    def test_the_canary_refuses_a_guest_that_is_not_the_named_disposable_one(self):
        guest = FakeGuest()
        ok, lines = self.run_canary(guest, disposable="real-xbox")
        self.assertFalse(ok)
        self.assertEqual(guest.passwords, {"kabu": ONE_OFF, "kabu-admin": ONE_OFF}, "nothing changed")


class ProbeOneOffTest(unittest.TestCase):
    def test_probe_refuses_one_off_credentials_from_a_spec_rendered_now(self):
        doc = spec()
        doc["in_memory"] = True
        with self.assertRaises(S.SpecError):
            P._credentials(doc)
        self.assertEqual(P._credentials(spec()), ("kabu-admin", ONE_OFF))

    def test_probe_does_not_flag_the_password_that_replaced_a_one_off(self):
        item = {"id": "users.desktop", "kind": "user", "role": "desktop", "name": "kabu", "autologon": True,
                "persistent": False, "groups": [], "password_sha256": S.sha256_text(ONE_OFF), "one_off": True}
        probe = {"schema": P.PROBE_SCHEMA,
                 "observations": {"users.desktop": {"present": True, "enabled": True, "groups": []}},
                 "autologon": {"auto_admin_logon": "1", "default_user": "kabu", "password_sha256": S.sha256_text(NEW)}}
        _results, findings = P.evaluate([item], probe, None)
        self.assertNotIn("users.password:users.desktop", {f.id for f in findings})
        fixed = copy.deepcopy(item)
        fixed["one_off"] = False
        _results, findings = P.evaluate([fixed], probe, None)
        self.assertIn("users.password:users.desktop", {f.id for f in findings})


if __name__ == "__main__":
    unittest.main()
