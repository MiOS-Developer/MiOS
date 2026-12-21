#!/usr/bin/env python3
# AI-hint: Disposable positive and planted-negative containment tests for usr/libexec/mios/mios-account-sync and its systemd unit parity (task_3765).
# AI-related: usr/libexec/mios/mios-account-sync, usr/lib/systemd/system/mios-account-sync.service, usr/share/mios/mios.toml
"""Containment tests for mios-account-sync (task_3765): zero live OS, DB, or credential writes."""

import importlib.machinery
import importlib.util
import os
import pwd
import sys
import tomllib
import unittest
from unittest.mock import patch

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
SYNC_PATH = os.path.join(ROOT, "usr", "libexec", "mios", "mios-account-sync")
UNIT_PATH = os.path.join(ROOT, "usr", "lib", "systemd", "system", "mios-account-sync.service")
TOML_PATH = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def load_sync():
    libexec = os.path.join(ROOT, "usr", "libexec", "mios")
    if libexec not in sys.path:
        sys.path.insert(0, libexec)
    loader = importlib.machinery.SourceFileLoader("mios_account_sync_containment", SYNC_PATH)
    spec = importlib.util.spec_from_loader("mios_account_sync_containment", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def make_person(name="alice", uid=2001, **overrides):
    row = {
        "name": name,
        "uid": uid,
        "display": "Alice Example",
        "linux": True,
        "admin": False,
        "groups": set(),
        "services": set(),
        "tailscale": "",
        "password": "",
    }
    row.update(overrides)
    return row


def make_login(name, uid, shell="/bin/bash"):
    return pwd.struct_passwd((name, "x", uid, uid, "", f"/home/{name}", shell))


ROOT_LOGIN = make_login("root", 0)
OWNER_LOGIN = make_login("mios", 1000)
RECOVERY_LOGIN = make_login("mios-editor", 2099)
NOBODY_LOGIN = make_login("nobody", 65534, shell="/sbin/nologin")
VALID_HASH = "$6$rounds=5000$saltsalt$abcdefghijklmnop"


class AccountSyncContainmentTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sync = load_sync()
        with open(TOML_PATH, "rb") as fh:
            cls.ssot = tomllib.load(fh)

    def run_plan(self, people, logins=(ROOT_LOGIN, OWNER_LOGIN, RECOVERY_LOGIN, NOBODY_LOGIN),
                 passwords=None, members=None, packaged=None, allowed=None,
                 open_database=False):
        return self.sync.plan(
            people,
            list(logins),
            passwords or {},
            members or {"audio": [], "wheel": [], "docker": []},
            set(packaged if packaged is not None else {"mios-editor"}),
            list(allowed if allowed is not None else ["audio"]),
            open_database,
        )

    def commands(self, steps):
        return [cmd for _what, _name, cmd, _stdin in steps if cmd]

    # --- Positive controls ---

    def test_positive_valid_person_create_password_and_safe_group(self):
        p = make_person(
            "alice", 2001,
            display="Alice O'Connor",
            gid=2001,
            shell="/bin/bash",
            home="/home/alice",
            password=VALID_HASH,
            groups={"audio"},
        )
        steps = self.run_plan([p], allowed=["audio", "wheel", "docker"])
        cmds = self.commands(steps)
        self.assertIn(["useradd", "-m", "-U", "-u", "2001", "-c", "Alice O'Connor", "alice"], cmds)
        self.assertIn(["chpasswd", "-e"], cmds)
        self.assertIn(["gpasswd", "-a", "alice", "audio"], cmds)
        self.assertFalse(any(cmd[0] == "gpasswd" and cmd[3] in ("wheel", "docker") for cmd in cmds))

    def test_positive_accented_or_bracketed_name_keeps_its_login(self):
        """A refused person's existing login is closed, so an ordinary human name must never be refused."""
        for display in ("Zoë Nuñez", "Sam (work)", "李雷"):
            with self.subTest(display=display):
                self.assertIsNone(self.sync.validate_display(display))

    def test_positive_admin_gets_login_without_elevated_gpasswd(self):
        p = make_person("admin_u", 2002, admin=True, groups={"wheel", "audio"})
        steps = self.run_plan([p], allowed=["wheel", "docker", "audio"])
        cmds = self.commands(steps)
        self.assertIn(["useradd", "-m", "-U", "-u", "2002", "-c", "Alice Example", "admin_u"], cmds)
        self.assertIn(["gpasswd", "-a", "admin_u", "audio"], cmds)
        self.assertFalse(any(cmd[0] == "gpasswd" and cmd[3] == "wheel" for cmd in cmds))

    def test_positive_rules_strips_admin_groups_and_reads_ssot_uid_range(self):
        r = self.sync.rules(self.ssot)
        self.assertEqual(r["uids"], (2000, 29999))
        for grp in ("wheel", "sudo", "adm", "docker", "libvirt", "root", "shadow", "S-1-5-32-544"):
            self.assertNotIn(grp, r["groups"])
            self.assertIn(grp, r["admin_groups"])
        self.assertIn("mios-editor", r["keep"])

    # --- Planted negative controls: UID / GID containment ---

    def test_negative_untrusted_uid_rejected_before_mutation(self):
        bad_uids = [0, -1, 500, 1000, 1001, 1999, 30000, 65534, 4294967295, True, False, "2001", None]
        for uid in bad_uids:
            with self.subTest(uid=uid):
                steps = self.run_plan([make_person("alice", uid)])
                self.assertEqual(self.commands(steps), [], f"UID {uid!r} must emit zero OS commands")

    def test_negative_untrusted_gid_rejected_before_mutation(self):
        bad_gids = [0, 10, 1000, 1500, 2002, 30000, 65534, True, "2001"]
        for gid in bad_gids:
            with self.subTest(gid=gid):
                steps = self.run_plan([make_person("alice", 2001, gid=gid)])
                self.assertEqual(self.commands(steps), [], f"GID {gid!r} must emit zero OS commands")

    def test_negative_existing_login_uid_mismatch_rejected(self):
        existing = make_login("alice", 2001)
        steps = self.run_plan(
            [make_person("alice", 2009, password=VALID_HASH)],
            logins=(ROOT_LOGIN, OWNER_LOGIN, existing),
        )
        cmds = self.commands(steps)
        self.assertFalse(any(cmd[0] in ("useradd", "chpasswd", "gpasswd") for cmd in cmds))

    # --- Planted negative controls: elevated groups ---

    def test_negative_non_admin_elevated_groups_rejected_before_mutation(self):
        for group in ("wheel", "sudo", "adm", "docker", "libvirt", "root", "shadow", "S-1-5-32-544"):
            with self.subTest(group=group):
                steps = self.run_plan(
                    [make_person("mallory", 2005, admin=False, groups={group})],
                    allowed=[group, "audio"],
                )
                self.assertEqual(self.commands(steps), [], f"non-admin elevated group {group!r} must be refused")

    def test_negative_invalid_group_names_rejected(self):
        for group in ("-a", "--wheel", "audio:x:0", "a/b", "bad\nwheel", ""):
            with self.subTest(group=group):
                steps = self.run_plan([make_person("mallory", 2005, groups={group})], allowed=[group])
                self.assertEqual(self.commands(steps), [])

    # --- Planted negative controls: invalid POSIX names ---

    def test_negative_invalid_and_protected_account_names_rejected(self):
        bad_names = [
            "", None, 123, "-p", "--uid=0", "../root", "alice/bob", "alice\\bob",
            "alice:x:0", "alice\nroot", "Alice", "a" * 33, "root", "mios",
            "nobody", "nfsnobody", "mios-editor", "mios-cli-1234", "alice bob",
        ]
        for name in bad_names:
            with self.subTest(name=name):
                steps = self.run_plan([make_person(name, 2006)])
                self.assertEqual(self.commands(steps), [], f"account name {name!r} must emit zero OS commands")

    # --- Planted negative controls: GECOS / shell / home / password injection ---

    def test_negative_gecos_shell_home_and_password_injection_rejected(self):
        cases = [
            ("gecos_colon", {"display": "Alice:x:0:0"}),
            ("gecos_comma", {"display": "Alice,Room1"}),
            ("gecos_newline", {"display": "Alice\nroot:x:0:0"}),
            ("gecos_dash", {"display": "-o"}),
            ("gecos_shell_meta", {"display": "Alice;id"}),
            ("shell_args", {"shell": "/bin/sh -c id"}),
            ("shell_untrusted", {"shell": "/tmp/backdoor"}),
            ("shell_newline", {"shell": "/bin/bash\nroot"}),
            ("home_root", {"home": "/root"}),
            ("home_etc", {"home": "/etc"}),
            ("home_owner", {"home": "/home/mios"}),
            ("home_traversal", {"home": "/home/../root"}),
            ("home_other_user", {"home": "/home/bob"}),
            ("home_newline", {"home": "/home/alice\nroot"}),
            ("password_multiline", {"password": f"{VALID_HASH}\nroot:{VALID_HASH}"}),
            ("password_colon", {"password": f"{VALID_HASH}:extra"}),
            ("password_plaintext", {"password": "not-a-crypt-hash"}),
        ]
        for label, overrides in cases:
            with self.subTest(case=label):
                steps = self.run_plan([make_person("alice", 2007, **overrides)])
                self.assertEqual(self.commands(steps), [], f"injection {label} must emit zero OS commands")

    # --- Operator / recovery identity preservation ---

    def test_operator_recovery_and_nobody_identities_never_blocked_or_mutated(self):
        steps = self.run_plan([], logins=(ROOT_LOGIN, OWNER_LOGIN, RECOVERY_LOGIN, NOBODY_LOGIN))
        self.assertEqual(self.commands(steps), [])

    # --- change_login() defense-in-depth (never runs subprocess on bad inputs) ---

    def test_change_login_refuses_unsafe_commands_without_subprocess(self):
        bad_calls = [
            ("root", ["usermod", "-e", "1", "root"], None),
            ("mios", ["usermod", "-e", "1", "mios"], None),
            ("-p", ["useradd", "-m", "-U", "-u", "2001", "-c", "x", "-p"], None),
            ("../root", ["useradd", "-m", "-U", "-u", "2001", "-c", "x", "../root"], None),
            ("alice", ["useradd", "-m", "-U", "-u", "1000", "-c", "x", "alice"], None),
            ("alice", ["useradd", "-m", "-U", "-u", "2001", "-G", "wheel", "-c", "x", "alice"], None),
            ("alice", ["useradd", "-m", "-U", "-u", "2001", "-d", "/root", "-c", "x", "alice"], None),
            ("alice", ["useradd", "-m", "-U", "-u", "2001", "-s", "/tmp/sh", "-c", "x", "alice"], None),
            ("alice", ["gpasswd", "-a", "alice", "wheel"], None),
            ("alice", ["gpasswd", "-a", "alice", "docker"], None),
            ("alice", ["chpasswd", "-e"], f"alice:{VALID_HASH}\nroot:{VALID_HASH}\n"),
            ("alice", ["systemctl", "start", "sshd.service"], None),
            ("alice", ["sh", "-c", "id"], None),
        ]
        with patch.object(self.sync.subprocess, "run") as mock_run:
            for name, cmd, stdin in bad_calls:
                with self.subTest(name=name, cmd=cmd):
                    self.assertFalse(self.sync.change_login(name, cmd, stdin))
            mock_run.assert_not_called()

    # --- Portal containment ---

    def test_portal_plan_ignores_invalid_or_out_of_range_names(self):
        alice = make_login("alice", 2001)
        steps = self.sync.portal_plan(
            [
                make_person("alice", 2001, services={"portal"}),
                make_person("../root", 2002, services={"portal"}),
                make_person("lowuid", 1500, services={"portal"}),
                make_person("mios", 1000, services={"portal"}),
            ],
            [ROOT_LOGIN, OWNER_LOGIN, alice, make_login("lowuid", 1500)],
            enabled=True,
            active={"../evil", "root"},
        )
        self.assertEqual(
            self.commands(steps),
            [["systemctl", "start", "mios-portal-person@alice.socket"]],
        )

    # --- Tracked unit vs SSOT ProtectSystem=full & preset hold audit ---

    def test_unit_matches_ssot_protect_system_full_and_is_preset_held(self):
        with open(UNIT_PATH, encoding="utf-8") as fh:
            unit_text = fh.read()
        svc = self.ssot["units"]["mios-account-sync.service"]["Service"]
        self.assertEqual(svc.get("ProtectSystem"), "full")
        self.assertEqual(svc.get("ProtectHome"), "read-only")
        self.assertEqual(svc.get("NoNewPrivileges"), "yes")
        self.assertEqual(svc.get("PrivateTmp"), "yes")
        self.assertIn("ProtectSystem=full", unit_text)
        self.assertIn("ProtectHome=read-only", unit_text)
        self.assertIn("NoNewPrivileges=yes", unit_text)
        self.assertIn("PrivateTmp=yes", unit_text)
        self.assertIn("mios-account-sync.service", self.ssot["security"]["preset_hold"]["units"])
        self.assertNotIn("logins", self.ssot["accounts"]["apply"])


if __name__ == "__main__":
    unittest.main()
