#!/usr/bin/env python3
# AI-hint: Tests that the people of MiOS come from mios.toml (SSOT ADDS USERS): [users.<name>] is checked against [accounts.people], the login database follows it (added, updated, switched off, never deleted, no number given twice, never the owner, a service or a program's row, never a password), Linux logins, Open WebUI and the MiOS AI rules follow the login database, and a person's own tier cannot add anyone.
# AI-related: /usr/lib/mios/mios_people.py, /usr/libexec/mios/mios-people, /usr/libexec/mios/mios-account-sync, /usr/libexec/mios/mios-first-password, /usr/lib/mios/mios_access.py, /usr/share/mios/mios.toml, tests/fixtures/miosd_root.py
# AI-functions: Machine, with_people, applied, TestDeclared, TestPlan, TestStatements, TestSharedLoginDatabase, TestPass, TestInstallStep, TestLogins, TestFirstPassword, TestTiers
"""WHEN mios.toml declares a person THE SYSTEM SHALL render them into every account of MiOS, and nothing else.

Nothing live is read or changed: the tools run in a temporary root where the login database, Tailscale and the Linux
logins are stand-ins, and no password, hash or secret appears anywhere. Run it unprivileged:
python3 usr/lib/mios/test_mios_people.py"""
import copy
import fcntl
import json
import os
import re
import stat
import subprocess
import sys
import termios
import tomllib
import types
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "usr/lib/mios"), str(ROOT / "tests/fixtures")]
import miosd_root  # noqa: E402
import mios_access  # noqa: E402
import mios_people  # noqa: E402
import mios_toml  # noqa: E402

VENDOR_TEXT = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
VENDOR = tomllib.loads(VENDOR_TEXT)
# What mios-first-password asks and changes. tests/test-people-db.py runs both in a real PostgreSQL.
FIRST_PASSWORD_STATE = (
    "SELECT coalesce(jsonb_agg(jsonb_build_object('enabled', enabled, 'first', password_hash IS NULL)), '[]')"
    " FROM account WHERE name = $1::text AND kind = 'user' AND coalesce(uid, 0) <> 1000")
FIRST_PASSWORD_SAVE = (
    "UPDATE account SET password_hash = $1::text WHERE name = $2::text AND kind = 'user' AND enabled"
    " AND password_hash IS NULL AND coalesce(uid, 0) <> 1000 RETURNING name")

# The login database: it answers with the rows it was given and keeps what it is sent. Without /rows it does not answer.
QUERY = r"""printf '%s|%s|%s|%s|%s\n' "$MIOS_PGVECTOR_HOST" "$MIOS_PG_PORT" "$MIOS_PGVECTOR_USER" "$MIOS_PGVECTOR_DB" "$1" >> /calls
case "$*" in
--exec-json) cat >> /sent; echo >> /sent; cat /answer 2>/dev/null; exit 0 ;;
*pg_is_in_recovery*) exec cat /recovery ;;
esac
exec cat /rows"""


class Machine(miosd_root.Root):
    """One machine for all tests here: its mios.toml, its login database, its tailnet name."""

    def __init__(self):
        super().__init__("mios-people")
        self.program("/usr/libexec/mios/mios-pg-query", QUERY)
        self.program("/usr/bin/tailscale", "exec cat /tailscale")

    def clear(self):
        self.remove("/rows", "/sent", "/answer", "/calls", "/commands", "/recovery", "/var", "/etc/mios")
        self.write("/usr/share/mios/mios.toml", VENDOR_TEXT)

    def sent(self):
        return [json.loads(line) for line in self.lines("/sent")]

    def people(self, *mode, users=(), host="", rows=None, machine="mios-x570"):
        """(lines, exit status, statements sent to the database) of one mios-people."""
        self.remove("/rows", "/sent")
        if rows is not None:
            self.write("/rows", json.dumps(rows))
        self.write("/tailscale", json.dumps({"Self": {"DNSName": f"{machine}.example.ts.net.", "HostName": "other"}}))
        self.write("/etc/mios/mios.toml", host + miosd_root.toml({f"users.{name}": entry for name, entry in dict(users).items()}))
        done = self.run("mios-people", *mode)
        if done.stderr:
            raise AssertionError(done.stderr)
        return done.stdout.splitlines(), done.returncode, [s for sent in self.sent() for s in sent["statements"]]


def setUpModule():
    global MACHINE
    MACHINE = Machine()
    unittest.addModuleCleanup(MACHINE.close)


class MachineCase(unittest.TestCase):
    def setUp(self):
        MACHINE.clear()


GABOO = {"display": "Gaboo", "uid": 2000, "machines": ["*"], "os": ["linux", "windows"]}


def with_people(**users):
    """The vendor file with a host tier that declares these people."""
    data = copy.deepcopy(VENDOR)
    mios_toml.deep_merge(data, {"users": users})
    return data


def owner_row():
    return {"name": "user", "kind": "user", "uid": 1000, "display": "MiOS Operator", "is_admin": True,
            "os_targets": "both", "enabled": True, "meta": None}


def rows():
    """What the login databases of the B550 and X570 hold: the owner, service agents and the memory of chats."""
    return [owner_row(),
            {"name": "mios-ai", "kind": "service", "uid": None, "enabled": True, "meta": None},
            {"name": "hermes", "kind": "service", "uid": None, "enabled": True, "meta": None},
            {"name": "mios-cli-1a2b3c", "kind": "user", "uid": None, "enabled": True, "meta": None}]


def applied(rows_before, statements):
    """The rows after the statements, as PostgreSQL would have them."""
    out = {r["name"]: dict(r) for r in copy.deepcopy(rows_before)}
    for statement in statements:
        sql, params = statement["sql"], statement["params"]

        def value(text):
            bound = re.fullmatch(r"\$(\d+)::(\w+)", text)
            if not bound:
                return {"true": True, "false": False, "'user'": "user"}[text]
            given = params[int(bound[1]) - 1]
            return given if given is None else {"int": int, "boolean": "true".__eq__, "jsonb": json.loads, "text": str}[bound[2]](given)
        if insert := re.match(r"INSERT INTO account \((.*?)\) SELECT (.*?) WHERE ", sql):
            columns, values = insert[1].split(", "), insert[2].split(", ")
            out[params[0]] = dict(zip(columns, map(value, values), strict=True))
        else:
            sets = re.match(r"UPDATE account SET (.*?) WHERE name = \$1::text AND ", sql)[1]
            out[params[0]].update((column, value(text)) for column, _, text in (part.partition(" = ") for part in sets.split(", ")))
    return list(out.values())


def declared(**users):
    """What mios-dotfiles-render's mios_people.py says about these people, once mios-people has said the same."""
    people, refused = mios_people.declared(with_people(**users))
    lines, status, _ = MACHINE.people("--validate", users=users)
    told = {line for line in lines if line.startswith("refused ")}
    assert told == {f"refused [users.{name}]: {why}" for name, why in refused.items()}, (lines, refused)
    assert [line.partition(": uid ")[0] for line in lines if ": uid " in line and line not in told] == [p["name"] for p in people], lines
    assert status == (5 if refused else 0), status
    return people, refused


class TestDeclared(MachineCase):
    def test_vendor_file_ships_the_schema_and_no_person(self):
        cfg = mios_people.settings(VENDOR)
        self.assertEqual(mios_people.declared(VENDOR, cfg), ([], {}))
        self.assertGreater(cfg["uids"][0], mios_people.OWNER_UID)
        self.assertEqual(VENDOR["accounts"]["apply"], [], "a vendor default must not start changing logins")

    def test_gaboo_is_a_person_who_is_no_administrator(self):
        people, refused = declared(gaboo=GABOO)
        self.assertEqual(refused, {})
        (p,) = people
        self.assertEqual((p["name"], p["uid"], p["admin"], p["os"], p["machines"]),
                         ("gaboo", 2000, False, ["linux", "windows"], ["*"]))
        self.assertEqual(p["services"], VENDOR["accounts"]["new_person"]["services"])

    def test_refused_entries(self):
        cases = {
            "admin group without admin = true": ({**GABOO, "groups": ["wheel"]}, "administrator"),
            "admin service without admin = true": ({**GABOO, "services": ["portal", "code-server"]}, "administrator"),
            "the owner's number": ({**GABOO, "uid": 1000}, "owner"),
            "outside the range": ({**GABOO, "uid": 1001}, "outside"),
            "no number": ({k: v for k, v in GABOO.items() if k != "uid"}, "no uid"),
            "a group outside [accounts].groups": ({**GABOO, "groups": ["video"]}, "[accounts].groups"),
            "an unknown service": ({**GABOO, "services": ["nothing"]}, "[tailscale.services]"),
            "an unknown target": ({**GABOO, "os": ["macos"]}, "targets"),
            "an unknown key": ({**GABOO, "password": "x"}, "unknown keys"),
            "admin that is no boolean": ({**GABOO, "admin": "no"}, "true or false"),
        }
        for why, (entry, says) in cases.items():
            with self.subTest(why):
                people, refused = declared(gaboo=entry)
                self.assertEqual(people, [])
                self.assertIn(says, refused["gaboo"])

    def test_the_same_entries_are_refused_on_windows(self):
        """tests/powershell/WindowsPeople.Tests.ps1 refuses these same entries: a refused entry changes nothing anywhere."""
        w = {"os": ["windows"]}
        people, refused = declared(anna={**w, "uid": 2001, "dispaly": "Anna"}, **{"mios-editor": {**w, "uid": 2002}},
                           operator={**w, "uid": 2003}, carl={**w, "uid": 2004}, dora={**w, "uid": 2004},
                           emil={**w, "uid": 2005, "services": ["code-server"]}, fritz={"uid": 2006, "os": ["windows", "macos"]},
                           greta={**w, "uid": 2007, "enabled": "yes"}, hans={**w, "uid": 2008, "services": ["nowhere"]})
        self.assertEqual((people, sorted(refused)),
                         ([], ["anna", "carl", "dora", "emil", "fritz", "greta", "hans", "mios-editor", "operator"]))
        people, refused = declared(gaboo={**GABOO, "admin": True, "services": ["portal", "code-server"]})
        self.assertEqual((len(people), refused), (1, {}))

    def test_service_and_program_names_are_no_people(self):
        names = ["mios", "mios-ai", "root", "mios-editor", "mios-open-webui", "mios-cli-1a2b3c"]
        people, refused = declared(**{n: {**GABOO, "uid": 2001 + i} for i, n in enumerate(names)})
        self.assertEqual(people, [])
        self.assertEqual(sorted(refused), sorted(names))

    def test_an_administrator_needs_admin_true(self):
        people, refused = declared(anna={**GABOO, "uid": 2001, "admin": True, "groups": ["wheel"]})
        self.assertEqual(refused, {})
        self.assertTrue(people[0]["admin"])

    def test_one_number_for_two_people_refuses_both(self):
        people, refused = declared(gaboo=GABOO, anna=GABOO)
        self.assertEqual((people, sorted(refused)), ([], ["anna", "gaboo"]))

    def test_the_owner_stays_identity(self):
        _people, refused = declared(user={"denied_verbs": ["create_file"]})
        self.assertEqual(refused, {}, "the owner's AI rules entry is no person and no refusal")
        people, refused = declared(user={**GABOO, "admin": True})
        self.assertEqual(people, [])
        self.assertIn("[identity]", refused["user"])

    def test_a_long_name_cannot_be_a_windows_account(self):
        _people, refused = declared(abcdefghijklmnopqrstu=GABOO)
        self.assertIn("20 characters", refused["abcdefghijklmnopqrstu"])

    def test_without_the_schema_nobody_is_known(self):
        data = copy.deepcopy(VENDOR)
        del data["accounts"]["people"]
        with self.assertRaises(mios_people.Refused):
            mios_people.settings(data)


class TestPlan(MachineCase):
    """What a pass sends to the login database, for the rows it finds there."""

    def test_gaboo_is_added_and_nobody_else_is_touched(self):
        lines, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=rows())
        self.assertEqual((lines, status), (["add gaboo (uid 2000, not an administrator, os both, services portal, open-webui)"], 0))
        self.assertEqual(len(sent), 1)
        (c,) = [r for r in applied(rows(), sent) if r not in rows()]
        self.assertEqual((c["name"], c["kind"], c["uid"], c["is_admin"], c["os_targets"], c["enabled"], c["meta"]["source"]),
                         ("gaboo", "user", 2000, False, "both", True, "mios.toml"))
        self.assertNotIn("password_hash", c)

    def pass_over(self, before, users, **more):
        """(lines, status, the rows afterwards) of a pass."""
        lines, status, sent = MACHINE.people(users=users, rows=before, **more)
        return lines, status, applied(before, sent)

    def with_gaboo(self):
        return self.pass_over(rows(), {"gaboo": GABOO})[2]

    def test_a_second_pass_changes_nothing(self):
        now = self.with_gaboo()
        self.assertEqual(self.pass_over(now, {"gaboo": GABOO}), (["Nothing to change"], 0, now))

    def test_a_change_updates_only_what_differs(self):
        changed = {**GABOO, "display": "Gaboo B", "os": ["linux"]}
        lines, _, sent = MACHINE.people(users={"gaboo": changed}, rows=self.with_gaboo())
        self.assertEqual(lines, ["update gaboo: display, os_targets"])
        self.assertEqual(sent[0]["params"][3:], ["2000", "Gaboo B", "linux"])

    def test_a_number_is_kept(self):
        now = self.with_gaboo()
        lines, status, after = self.pass_over(now, {"gaboo": {**GABOO, "uid": 2005}})
        self.assertEqual((status, after), (5, now))
        self.assertIn("keeps it", lines[0])

    def test_a_number_is_never_given_twice(self):
        old = rows() + [{"name": "anna", "kind": "user", "uid": 2000, "enabled": False, "meta": None}]
        lines, status, after = self.pass_over(old, {"gaboo": GABOO})
        self.assertEqual((status, after), (5, old))
        self.assertIn("anna's", lines[0])

    def test_removed_is_switched_off_never_deleted(self):
        now = self.with_gaboo()
        lines, _, off = self.pass_over(now, {})
        self.assertEqual(lines, ["switch gaboo off (not a person of this machine in mios.toml; the row stays)"])
        self.assertEqual(off, [{**r, "enabled": False} if r["name"] == "gaboo" else r for r in now])
        self.assertEqual(self.pass_over(off, {}), (["Nothing to change"], 0, off), "switched off once; the row stays")

    def test_switched_off_comes_back_with_its_number(self):
        off = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": False, "meta": {"source": "mios.toml"}}]
        lines, _, after = self.pass_over(off, {"gaboo": GABOO})
        self.assertTrue(lines[0].startswith("update gaboo: "), lines)
        self.assertEqual([(r["uid"], r["enabled"]) for r in after if r["name"] == "gaboo"], [(2000, True)])

    def test_the_owner_services_and_programs_are_never_in_a_step(self):
        self.assertEqual(self.pass_over(rows(), {}), (["Nothing to change"], 0, rows()))
        lines, status, after = self.pass_over(rows(), {"hermes": {**GABOO, "uid": 2002}})
        self.assertEqual((status, after), (5, rows()))
        self.assertIn("service", lines[0])

    def test_a_row_mios_toml_never_made_is_never_switched_off(self):
        """Removing or mistyping an entry can only switch off what mios.toml made: an older person's row, the owner's
        other account or a program's data stay as they are, and --check names them."""
        legacy = rows() + [{"name": "kabu", "kind": "user", "uid": None, "is_admin": True, "enabled": True, "meta": None},
                           {"name": "anna", "kind": "user", "uid": 2001, "enabled": True, "meta": {"services": ["portal"]}}]
        self.assertEqual(self.pass_over(legacy, {}), (["Nothing to change"], 0, legacy))
        left = ["left as it is: anna (in the login database, not declared in mios.toml and not made from it)",
                "left as it is: kabu (in the login database, not declared in mios.toml and not made from it)"]
        self.assertEqual(MACHINE.people("--check", rows=legacy), (left, 0, []))
        lines, _, sent = MACHINE.people("--check", users={"gaboo": GABOO}, rows=legacy)
        self.assertEqual((lines[:2], len(lines), sent), (left, 3, []))

    def test_a_declaration_never_takes_down_an_administrator_it_did_not_make(self):
        legacy = rows() + [{"name": "gaboo", "kind": "user", "uid": None, "is_admin": True, "enabled": True, "meta": None}]
        lines, status, after = self.pass_over(legacy, {"gaboo": GABOO})
        self.assertEqual((status, after), (5, legacy))
        self.assertIn("administrator that mios.toml did not make", lines[0])
        lines, status, after = self.pass_over(legacy, {"gaboo": {**GABOO, "admin": True}})
        self.assertEqual((status, len(lines)), (0, 1))
        self.assertTrue(lines[0].startswith("update gaboo: "), lines)
        self.assertEqual(after[-1]["meta"]["source"], "mios.toml", "declared: from now on mios.toml's")
        made_by_toml = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "is_admin": True, "enabled": True,
                                  "meta": {"source": "mios.toml"}}]
        _, status, after = self.pass_over(made_by_toml, {"gaboo": GABOO})
        self.assertEqual((status, after[-1]["is_admin"]), (0, False), "what mios.toml made, it may change")

    def test_a_refused_entry_keeps_its_row(self):
        on = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": True, "meta": {"source": "mios.toml"}}]
        lines, status, after = self.pass_over(on, {"gaboo": {**GABOO, "dispaly": "Gaboo"}})
        self.assertEqual((len(lines), status, after), (1, 5, on))

    def test_machines(self):
        now = self.with_gaboo()
        there = {"gaboo": {**GABOO, "machines": ["mios-b550"]}}
        self.assertEqual(self.pass_over(now, there, machine="mios-b550"), (["Nothing to change"], 0, now))
        self.assertFalse(self.pass_over(now, there, machine="mios-x570")[2][-1]["enabled"])
        lines, status, after = self.pass_over(now, there, machine="")
        self.assertEqual((status, after), (5, now), "an unknown machine name must not switch anyone off")
        self.assertIn("not known now", lines[0])
        self.assertEqual(self.pass_over(now, {"gaboo": GABOO}, machine=""), (["Nothing to change"], 0, now), '"*" needs no name')


class TestStatements(MachineCase):
    def test_values_are_bound_and_the_guards_are_in_the_sql(self):
        _, _, stmts = MACHINE.people(users={"gaboo": GABOO}, rows=rows())
        now = applied(rows(), stmts)
        stmts += MACHINE.people(users={"gaboo": {**GABOO, "display": "G"}}, rows=now)[2]
        stmts += MACHINE.people(rows=now)[2]
        self.assertEqual(len(stmts), 3)
        for s in stmts:
            self.assertNotIn("password", s["sql"])
            self.assertNotIn("gaboo", s["sql"], "names travel as parameters")
            self.assertIn("NOT", s["sql"])
            self.assertEqual(s["params"][:3], ["gaboo", "user", '{"mios-cli-%"}'])
        self.assertIn("coalesce(uid, 0) <> 1000", stmts[1]["sql"])
        self.assertIn("uid IS NULL OR uid = $4::int", stmts[1]["sql"])
        self.assertIn("kind = 'user'", stmts[2]["sql"])

    def test_the_database_role_cannot_write_a_password(self):
        role = VENDOR["pgvector"]["signin"]["roles"]["mios_people"]
        self.assertEqual(role["services"], ["mios-people.service"])
        for right in role["may"]:
            self.assertNotIn("password", right)
            self.assertIn("(", right, "column rights only: " + right)


class TestSharedLoginDatabase(MachineCase):
    """With [shared_login], the Portal reads account from the shared login database, so mios-people writes there (through
    this machine's server, as its superuser), and leaves it to the machine in charge when this one holds a copy."""
    SHARED = '[shared_login]\nmachine = "m1"\nmachines = { m1 = "127.0.0.1" }\n'

    def calls(self):
        return [line.split("|") for line in MACHINE.lines("/calls")]

    def test_no_shared_database_keeps_the_own_one(self):
        MACHINE.write("/recovery", "t\n")
        _, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=rows())
        self.assertEqual((status, len(sent)), (0, 1), "nobody asks whether the own one is a copy")
        self.assertEqual(self.calls(), [["", "", "", "", "-At"], ["", "", "", "", "--exec-json"]])

    def test_reads_and_writes_go_to_the_shared_database(self):
        MACHINE.write("/recovery", "f\n")
        _, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=rows(), host=self.SHARED)
        self.assertEqual((status, len(sent)), (0, 1))
        port = str(mios_toml.derive_ports(copy.deepcopy(VENDOR))["ports"]["login_db"])
        want = ["/var/lib/mios/login/server", port, "postgres", "login"]
        self.assertEqual(self.calls(), [[*want, "-At"], [*want, "-At"], [*want, "--exec-json"]])

    def test_a_copy_leaves_the_people_to_the_machine_in_charge(self):
        MACHINE.write("/recovery", "t\n")
        lines, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=rows(), host=self.SHARED)
        self.assertEqual((status, sent), (0, []))
        self.assertIn("holds a copy", lines[0])


class TestPass(MachineCase):
    def test_check_changes_nothing(self):
        lines, status, sent = MACHINE.people("--check", users={"gaboo": GABOO}, rows=rows())
        self.assertEqual((status, sent), (0, []))
        self.assertTrue(lines[0].startswith("would add gaboo (uid 2000, not an administrator"), lines)

    def test_no_database_changes_nothing(self):
        _lines, status, sent = MACHINE.people(users={"gaboo": GABOO})
        self.assertEqual((status, sent), (4, []))
        # A database that does not know the owner yet counts as no answer.
        _lines, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=rows()[1:])
        self.assertEqual((status, sent), (4, []))
        MACHINE.remove("/usr/libexec/mios/mios-pg-query")
        self.addCleanup(MACHINE.program, "/usr/libexec/mios/mios-pg-query", QUERY)
        self.assertEqual(MACHINE.people(users={"gaboo": GABOO}, rows=rows())[1], 4)

    def test_an_older_vendor_file_changes_nothing(self):
        """After an older update puts back a vendor file without [accounts.people], nobody is switched off."""
        older, dropped = re.subn(r"(?ms)^\[accounts\.people\]\n.*?(?=^\[)", "", VENDOR_TEXT)
        self.assertEqual(dropped, 1)
        MACHINE.write("/usr/share/mios/mios.toml", older)
        on = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": True, "meta": {"source": "mios.toml"}}]
        _lines, status, sent = MACHINE.people(users={"gaboo": GABOO}, rows=on)
        self.assertEqual((status, sent), (6, []))
        self.assertEqual(MACHINE.people("--validate", users={"gaboo": GABOO})[1], 6)

    def test_refused_is_reported_and_the_rest_done(self):
        lines, status, sent = MACHINE.people(users={"gaboo": GABOO, "anna": {**GABOO, "uid": 1000}}, rows=rows())
        self.assertEqual(status, 5)
        self.assertIn("refused [users.anna]", lines[0])
        self.assertEqual([s["params"][0] for s in sent], ["gaboo"])

    def test_validate(self):
        self.assertEqual(MACHINE.people("--validate"), (["mios.toml declares no person besides the owner"], 0, []))
        lines, status, _ = MACHINE.people("--validate", users={"gaboo": GABOO})
        self.assertEqual(status, 0)
        self.assertIn("gaboo: uid 2000, not an administrator", lines[0])


class TestInstallStep(unittest.TestCase):
    def test_a_refused_entry_does_not_stop_an_overlay_half_way(self):
        """automation/13-accounts-db.sh: status 5 (an entry refused) is reported and the step goes on; 6 stops it."""
        text = (ROOT / "automation/13-accounts-db.sh").read_text(encoding="utf-8")
        snippet = text[text.index("_people_status=0"):text.index("esac", text.index("_people_status=0")) + 4]
        tool = "/usr/libexec/mios/mios-people --validate"
        self.assertIn(tool, snippet)
        for status, want_rc, want_warned in ((0, 0, False), (5, 0, True), (6, 6, False)):
            with self.subTest(status=status):
                # mios-people stands in as a shell function: nothing is installed or run from a temporary folder.
                script = (f"set -euo pipefail\nmios_people() {{ return {status}; }}\nmios_warn() {{ echo WARNED; }}\n"
                          + snippet.replace(tool, "mios_people") + "\necho AFTER\n")
                done = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30)
                self.assertEqual(done.returncode, want_rc, done.stderr)
                self.assertEqual("WARNED" in done.stdout, want_warned)
                self.assertEqual("AFTER" in done.stdout, want_rc == 0)


class TestLogins(MachineCase):
    """mios-account-sync follows the rows mios-people made."""
    CLOSED = {"pgvector.signin": {"closed": True}}

    def setUp(self):
        super().setUp()
        MACHINE.write("/passwd", "root:x:0:0::/root:/bin/bash\nuser:x:1000:1000::/home/user:/bin/bash\n"
                      "core:x:1001:1001::/home/core:/bin/bash\n")
        MACHINE.write("/group", "wheel:x:10:user\nvideo:x:39:\n")
        MACHINE.write("/etc/shadow", "")
        # Asked for one login, it knows none: nobody here is changed twice.
        MACHINE.program("/usr/bin/getent", '[ $# -gt 1 ] && exit 2\nexec cat "/$1"')
        MACHINE.program("/usr/bin/systemctl", "")
        MACHINE.program("/usr/bin/podman", "exit 1")
        for name in ("useradd", "usermod", "chpasswd", "gpasswd", "loginctl"):
            MACHINE.program(f"/usr/bin/{name}", f"printf '%s ' {name} \"$@\" >> /commands\necho >> /commands")

    def rendered(self, entry=GABOO):
        return applied(rows(), MACHINE.people(users={"gaboo": entry}, rows=rows())[2])

    def follow(self, entry=GABOO, **tables):
        """(lines, commands) of a pass that may change logins."""
        people = [r for r in self.rendered(entry) if r["kind"] == "user" and r["enabled"] and "mios-cli-" not in r["name"]]
        MACHINE.remove("/commands")
        MACHINE.write("/rows", json.dumps(people))
        tables["accounts"] = {"apply": ["logins"], **tables.get("accounts", {})}
        MACHINE.write("/etc/mios/mios.toml", miosd_root.toml(tables))
        done = MACHINE.run("mios-account-sync")
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout, [line.split() for line in MACHINE.lines("/commands")]

    def test_a_declared_person_without_a_password_or_service_is_a_person(self):
        entry = {**GABOO, "services": []}
        lines, _ = self.follow(entry, **self.CLOSED)
        self.assertIn("create the login gaboo", lines)
        # mios_access.py reads the same rows for an image build.
        with unittest.mock.patch.object(mios_access.subprocess, "run",
                                        return_value=types.SimpleNamespace(returncode=0, stdout=json.dumps(
                                            [r for r in self.rendered(entry) if r.get("kind") == "user" and r.get("enabled")]))):
            found = mios_access.from_database()
        self.assertIn("gaboo", [r["name"] for r in found])

    def test_a_home_and_never_wheel(self):
        self.assertNotIn("wheel", VENDOR["accounts"]["groups"])
        # Never wheel, whatever [accounts].groups says; the other group there is followed.
        MACHINE.write("/group", "wheel:x:10:user\nvideo:x:39:gaboo\n")
        _, commands = self.follow({**GABOO, "admin": True, "groups": ["wheel"]},
                                  **self.CLOSED, accounts={"groups": ["wheel", "video"]})
        self.assertEqual(commands[0][:3], ["useradd", "-m", "-U"])
        self.assertIn("2000", commands[0])
        self.assertFalse(any("wheel" in c for c in commands), commands)
        self.assertIn(["gpasswd", "-d", "gaboo", "video"], commands)

    def test_no_login_while_the_database_lets_everyone_in(self):
        lines, commands = self.follow()  # the vendor database is not closed yet
        self.assertEqual(commands, [])
        self.assertIn("not create gaboo", lines)
        _, commands = self.follow(**self.CLOSED)
        self.assertEqual(commands[0][0], "useradd")
        _, commands = self.follow(**{"accounts.people": {"logins_before_database_closed": True}})
        self.assertEqual(commands[0][0], "useradd")

    def test_no_password_is_ever_given(self):
        _, commands = self.follow(**self.CLOSED)
        self.assertEqual([c[0] for c in commands], ["useradd"])


class TestFirstPassword(MachineCase):
    """The person's own first password: only with the owner's own unlocked desktop, once, for a declared person."""
    DESK = {"Uid": "1000", "Remote": "no", "Active": "yes", "LockedHint": "no", "Type": "wayland", "Class": "user"}
    READY = [{"enabled": True, "first": True}]

    def setUp(self):
        super().setUp()
        MACHINE.program("/usr/bin/loginctl", "exec cat /session")
        MACHINE.write("/proc/self/sessionid", "7\n")

    def start(self, name="gaboo", loginuid="1000", session=(), state=READY, typed=None, **gaboo):
        """(exit status, what it said) at a terminal, where the person types these lines."""
        MACHINE.write("/proc/self/loginuid", loginuid)
        MACHINE.write("/session", "".join(f"{k}={v}\n" for k, v in {**self.DESK, **dict(session)}.items()))
        MACHINE.write("/etc/mios/mios.toml", miosd_root.toml({"users.gaboo": {**GABOO, **gaboo}}))
        MACHINE.write("/tailscale", "{}")
        MACHINE.write("/answer", json.dumps(state))
        person, tty = os.openpty()
        self.addCleanup(os.close, person)
        own = lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0)  # noqa: E731
        program = subprocess.Popen(MACHINE.command("mios-first-password", name), env={"PATH": "/usr/bin:/bin"}, stdin=tty,
                                   stdout=tty, stderr=tty, start_new_session=True, preexec_fn=own)
        self.addCleanup(program.kill)
        os.close(tty)
        said, waiting = b"", list(typed or ())
        while True:
            try:
                got = os.read(person, 4096)
            except OSError:  # the program has ended and closed its terminal
                break
            said += got
            if waiting and said.endswith((b"password: ", b"Once more: ")):
                if len(waiting) == 1:
                    MACHINE.write("/answer", f"{name}\n")
                os.write(person, waiting.pop(0).encode() + b"\n")
        return program.wait(30), said.decode()

    def refused(self, says, **how):
        status, said = self.start(**how)
        self.assertEqual(status, 1, said)
        self.assertIn(says, said)
        self.assertFalse([s for s in MACHINE.sent() if s["sql"] != FIRST_PASSWORD_STATE])

    def test_only_the_owners_own_unlocked_desktop(self):
        for why, says, how in (("over ssh", "own desktop", {"session": {"Remote": "yes", "Type": "tty"}}),
                               ("locked", "own desktop", {"session": {"LockedHint": "yes"}}),
                               ("in the background", "own desktop", {"session": {"Active": "no"}}),
                               ("someone else", "only the owner", {"loginuid": "2000", "session": {"Uid": "2000"}}),
                               ("no login at all (a service)", "only the owner", {"loginuid": "4294967295"})):
            with self.subTest(why):
                self.refused(says, **how)
        self.assertEqual(MACHINE.sent(), [], "nobody was asked about yet")

    def test_only_typed_at_a_terminal(self):
        done = MACHINE.run("mios-first-password", "gaboo", stdin=None, input="fake-a-long-one\nfake-a-long-one\n")
        self.assertEqual(done.returncode, 1)
        self.assertIn("terminal", done.stderr)

    def test_once_and_only_for_a_declared_person(self):
        self.refused("already", state=[{"enabled": True, "first": False}])
        self.assertEqual(MACHINE.sent(), [{"sql": FIRST_PASSWORD_STATE, "params": ["gaboo"]}])
        self.refused("no switched-on", state=[])
        self.refused("no person", name="anna")
        self.refused("no person", name="user")
        self.refused("no person", enabled=False)

    def make_devices(self):
        try:
            os.mknod(MACHINE.at("/dev/tty"), 0o600 | stat.S_IFCHR, os.makedev(5, 0))
        except PermissionError:
            self.skipTest("only root may make the terminal device that the program opens")
        self.addCleanup(MACHINE.remove, "/dev/tty")

    def test_the_hash_travels_on_stdin_once(self):
        self.make_devices()
        published = VENDOR["identity"]["default_password"]
        self.assertEqual(published, "", "an image ships no password")
        good = "fake-a-long-one"
        status, said = self.start(typed=[good, "fake-b-long-one", "fake", "fake", good, good])
        self.assertEqual(status, 0, said)
        self.assertIn("did not match", said)
        self.assertIn("at least 12 characters", said)
        self.assertNotIn("fake", said, "nothing typed is shown")
        self.assertEqual(MACHINE.sent()[0], {"sql": FIRST_PASSWORD_STATE, "params": ["gaboo"]})
        (saved,) = MACHINE.sent()[1:]
        self.assertEqual((saved["sql"], saved["params"][1:]), (FIRST_PASSWORD_SAVE, ["gaboo"]))
        self.assertRegex(saved["params"][0], r"^\$6\$[./0-9A-Za-z]{16}\$[./0-9A-Za-z]{86}$")
        self.assertEqual({line.split("|")[-1] for line in MACHINE.lines("/calls")}, {"--exec-json"}, "no value in an argument")

    def test_a_password_the_database_does_not_take_is_an_error(self):
        self.make_devices()
        # One line stays untyped, so the answer stays the state, which names no changed row.
        status, said = self.start(typed=["fake-a-long-one", "fake-a-long-one", "unused"])
        self.assertEqual(status, 1, said)
        self.assertIn("did not take it", said)


class TestTiers(unittest.TestCase):
    def test_no_other_path_makes_a_person(self):
        """The first start seeds the owner and the agents, never people of [[autounattend.accounts]]: that table is
        editable from a person's own tier and the database, and it gave administrators and the published password."""
        seed = (ROOT / "usr/libexec/mios/mios-ai-firstboot").read_text(encoding="utf-8")
        self.assertNotIn('merged.get("autounattend"', seed)
        self.assertNotIn('"role": "user"', seed, "no person row besides the owner's")

    def test_a_persons_own_tier_adds_nobody(self):
        """People and the account rules are decided by root: a person's own tier or the database cannot add one."""
        own = {"users": {"mallory": {**GABOO, "admin": True, "groups": ["wheel"]}},
               "accounts": {"apply": ["logins"], "new_person": {"allowed_verbs": ["powershell_run"]}}}
        merged = copy.deepcopy(VENDOR)
        mios_toml.deep_merge(merged, copy.deepcopy(own))
        mios_toml.keep_fixed(merged, [own], trusted=VENDOR)
        self.assertNotIn("mallory", merged.get("users", {}))
        self.assertEqual(merged["accounts"], VENDOR["accounts"])


if __name__ == "__main__":
    unittest.main()
