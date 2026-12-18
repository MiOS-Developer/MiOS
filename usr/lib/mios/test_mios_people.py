#!/usr/bin/env python3
# AI-hint: Tests that the people of MiOS come from mios.toml (SSOT ADDS USERS): [users.<name>] is checked against [accounts.people], the login database follows it (added, updated, switched off, never deleted, no number given twice, never the owner, a service or a program's row, never a password), Linux logins, Open WebUI and the MiOS AI rules follow the login database, and a person's own tier cannot add anyone.
# AI-related: /usr/lib/mios/mios_people.py, /usr/libexec/mios/mios-people, /usr/libexec/mios/mios-account-sync, /usr/lib/mios/mios_access.py, /usr/lib/mios/mios_owui_accounts.py, /usr/share/mios/mios.toml
# AI-functions: vendor, with_people, TestDeclared, TestPlan, TestStatements, TestPass, TestLogins, TestOpenWebUI, TestTiers
"""WHEN mios.toml declares a person THE SYSTEM SHALL render them into every account of MiOS, and nothing else.

Nothing live is read or changed: the login database, Tailscale and the Linux logins are stand-ins, and no password,
hash or secret appears anywhere. Run it unprivileged: python3 usr/lib/mios/test_mios_people.py"""
import copy
import importlib.machinery
import importlib.util
import json
import os
import sys
import tomllib
import types
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_access  # noqa: E402
import mios_owui_accounts  # noqa: E402
import mios_people  # noqa: E402
import mios_toml  # noqa: E402

with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
    VENDOR = tomllib.load(f)


def _load(name, path):
    spec = importlib.util.spec_from_loader(name, importlib.machinery.SourceFileLoader(name, str(path)))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


people_cli = _load("mios_people_cli", ROOT / "usr/libexec/mios/mios-people")
account_sync = _load("mios_account_sync", ROOT / "usr/libexec/mios/mios-account-sync")
first_password = _load("mios_first_password", ROOT / "usr/libexec/mios/mios-first-password")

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


def applied(rows_before, steps):
    """The rows after the steps, as PostgreSQL would have them."""
    out = {r["name"]: dict(r) for r in copy.deepcopy(rows_before)}
    for step in steps:
        if step[0] == "insert":
            out[step[1]] = {"name": step[1], "kind": "user", **copy.deepcopy(step[2])}
        elif step[0] == "update":
            out[step[1]].update(copy.deepcopy(step[2]))
        else:
            out[step[1]]["enabled"] = False
    return list(out.values())


class TestDeclared(unittest.TestCase):
    def test_vendor_file_ships_the_schema_and_no_person(self):
        cfg = mios_people.settings(VENDOR)
        self.assertEqual(mios_people.declared(VENDOR, cfg), ([], {}))
        self.assertGreater(cfg["uids"][0], mios_people.OWNER_UID)
        self.assertEqual(VENDOR["accounts"]["apply"], [], "a vendor default must not start changing logins")

    def test_gaboo_is_a_person_who_is_no_administrator(self):
        people, refused = mios_people.declared(with_people(gaboo=GABOO))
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
                people, refused = mios_people.declared(with_people(gaboo=entry))
                self.assertEqual(people, [])
                self.assertIn(says, refused["gaboo"])

    def test_the_same_entries_are_refused_on_windows(self):
        """tests/powershell/WindowsPeople.Tests.ps1 refuses these same entries: a refused entry changes nothing anywhere."""
        w = {"os": ["windows"]}
        data = with_people(anna={**w, "uid": 2001, "dispaly": "Anna"}, **{"mios-editor": {**w, "uid": 2002}},
                           operator={**w, "uid": 2003}, carl={**w, "uid": 2004}, dora={**w, "uid": 2004},
                           emil={**w, "uid": 2005, "services": ["code-server"]}, fritz={"uid": 2006, "os": ["windows", "macos"]},
                           greta={**w, "uid": 2007, "enabled": "yes"}, hans={**w, "uid": 2008, "services": ["nowhere"]})
        people, refused = mios_people.declared(data)
        self.assertEqual((people, sorted(refused)),
                         ([], ["anna", "carl", "dora", "emil", "fritz", "greta", "hans", "mios-editor", "operator"]))
        people, refused = mios_people.declared(with_people(gaboo={**GABOO, "admin": True, "services": ["portal", "code-server"]}))
        self.assertEqual((len(people), refused), (1, {}))

    def test_service_and_program_names_are_no_people(self):
        names = ["mios", "mios-ai", "root", "mios-editor", "mios-open-webui", "mios-cli-1a2b3c"]
        people, refused = mios_people.declared(with_people(**{n: {**GABOO, "uid": 2001 + i} for i, n in enumerate(names)}))
        self.assertEqual(people, [])
        self.assertEqual(sorted(refused), sorted(names))

    def test_an_administrator_needs_admin_true(self):
        people, refused = mios_people.declared(with_people(anna={**GABOO, "uid": 2001, "admin": True, "groups": ["wheel"]}))
        self.assertEqual(refused, {})
        self.assertTrue(people[0]["admin"])

    def test_one_number_for_two_people_refuses_both(self):
        people, refused = mios_people.declared(with_people(gaboo=GABOO, anna=GABOO))
        self.assertEqual((people, sorted(refused)), ([], ["anna", "gaboo"]))

    def test_the_owner_stays_identity(self):
        _people, refused = mios_people.declared(with_people(user={"denied_verbs": ["create_file"]}))
        self.assertEqual(refused, {}, "the owner's AI rules entry is no person and no refusal")
        people, refused = mios_people.declared(with_people(user={**GABOO, "admin": True}))
        self.assertEqual(people, [])
        self.assertIn("[identity]", refused["user"])

    def test_a_long_name_cannot_be_a_windows_account(self):
        _people, refused = mios_people.declared(with_people(abcdefghijklmnopqrstu=GABOO))
        self.assertIn("20 characters", refused["abcdefghijklmnopqrstu"])

    def test_without_the_schema_nobody_is_known(self):
        data = copy.deepcopy(VENDOR)
        del data["accounts"]["people"]
        with self.assertRaises(mios_people.Refused):
            mios_people.settings(data)


class TestPlan(unittest.TestCase):
    def setUp(self):
        self.cfg = mios_people.settings(VENDOR)
        self.people, _ = mios_people.declared(with_people(gaboo=GABOO), self.cfg)

    def test_gaboo_is_added_and_nobody_else_is_touched(self):
        steps, refused = mios_people.plan(self.people, rows(), self.cfg)
        self.assertEqual(refused, {})
        self.assertEqual([s[:2] for s in steps], [("insert", "gaboo")])
        c = steps[0][2]
        self.assertEqual((c["uid"], c["is_admin"], c["os_targets"], c["enabled"], c["meta"]["source"]),
                         (2000, False, "both", True, "mios.toml"))
        self.assertNotIn("password_hash", c)

    def test_a_second_pass_changes_nothing(self):
        steps, _ = mios_people.plan(self.people, rows(), self.cfg)
        again, _ = mios_people.plan(self.people, applied(rows(), steps), self.cfg)
        self.assertEqual(again, [])

    def test_a_change_updates_only_what_differs(self):
        steps, _ = mios_people.plan(self.people, rows(), self.cfg)
        now = applied(rows(), steps)
        people, _ = mios_people.declared(with_people(gaboo={**GABOO, "display": "Gaboo B", "os": ["linux"]}), self.cfg)
        steps, _ = mios_people.plan(people, now, self.cfg)
        self.assertEqual([(s[0], s[1], sorted(s[2]), s[3]) for s in steps], [("update", "gaboo", ["display", "os_targets"], 2000)])

    def test_a_number_is_kept(self):
        steps, _ = mios_people.plan(self.people, rows(), self.cfg)
        now = applied(rows(), steps)
        people, _ = mios_people.declared(with_people(gaboo={**GABOO, "uid": 2005}), self.cfg)
        steps, refused = mios_people.plan(people, now, self.cfg)
        self.assertEqual(steps, [])
        self.assertIn("keeps it", refused["gaboo"])

    def test_a_number_is_never_given_twice(self):
        old = rows() + [{"name": "anna", "kind": "user", "uid": 2000, "enabled": False, "meta": None}]
        steps, refused = mios_people.plan(self.people, old, self.cfg)
        self.assertEqual(steps, [])
        self.assertIn("anna's", refused["gaboo"])

    def test_removed_is_switched_off_never_deleted(self):
        steps, _ = mios_people.plan(self.people, rows(), self.cfg)
        now = applied(rows(), steps)
        steps, _ = mios_people.plan([], now, self.cfg)
        self.assertEqual(steps, [("disable", "gaboo")])
        steps, _ = mios_people.plan([], applied(now, steps), self.cfg)
        self.assertEqual(steps, [], "switched off once; the row stays")

    def test_switched_off_comes_back_with_its_number(self):
        off = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": False, "meta": {"source": "mios.toml"}}]
        steps, _ = mios_people.plan(self.people, off, self.cfg)
        self.assertEqual(steps[0][:2], ("update", "gaboo"))
        self.assertTrue(steps[0][2]["enabled"])

    def test_the_owner_services_and_programs_are_never_in_a_step(self):
        steps, _ = mios_people.plan([], rows(), self.cfg)
        self.assertEqual(steps, [])
        people, _ = mios_people.declared(with_people(hermes={**GABOO, "uid": 2002}), self.cfg)
        steps, refused = mios_people.plan(people, rows(), self.cfg)
        self.assertEqual(steps, [])
        self.assertIn("service", refused["hermes"])

    def test_a_row_mios_toml_never_made_is_never_switched_off(self):
        """Removing or mistyping an entry can only switch off what mios.toml made: an older person's row, the owner's
        other account or a program's data stay as they are, and --check names them."""
        legacy = rows() + [{"name": "kabu", "kind": "user", "uid": None, "is_admin": True, "enabled": True, "meta": None},
                           {"name": "anna", "kind": "user", "uid": 2001, "enabled": True, "meta": {"services": ["portal"]}}]
        steps, refused = mios_people.plan([], legacy, self.cfg)
        self.assertEqual((steps, refused), ([], {}))
        self.assertEqual(mios_people.others(legacy, self.cfg), ["anna", "kabu"])
        self.assertEqual(mios_people.others(legacy, self.cfg, self.people), ["anna", "kabu"])
        lines, _status = people_cli.run(with_people(), True, read=lambda: legacy, machine="m", write=None)
        self.assertEqual([l for l in lines if l.startswith("left as it is")],
                         ["left as it is: anna (in the login database, not declared in mios.toml and not made from it)",
                          "left as it is: kabu (in the login database, not declared in mios.toml and not made from it)"])
        self.assertFalse([l for l in lines if "switch" in l], lines)

    def test_a_declaration_never_takes_down_an_administrator_it_did_not_make(self):
        legacy = rows() + [{"name": "gaboo", "kind": "user", "uid": None, "is_admin": True, "enabled": True, "meta": None}]
        steps, refused = mios_people.plan(self.people, legacy, self.cfg)
        self.assertEqual(steps, [])
        self.assertIn("administrator that mios.toml did not make", refused["gaboo"])
        people, _ = mios_people.declared(with_people(gaboo={**GABOO, "admin": True}), self.cfg)
        steps, refused = mios_people.plan(people, legacy, self.cfg)
        self.assertEqual((refused, [s[:2] for s in steps]), ({}, [("update", "gaboo")]))
        self.assertEqual(steps[0][2]["meta"]["source"], "mios.toml", "declared: from now on mios.toml's")
        made_by_toml = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "is_admin": True, "enabled": True,
                                  "meta": {"source": "mios.toml"}}]
        steps, refused = mios_people.plan(self.people, made_by_toml, self.cfg)
        self.assertEqual((refused, steps[0][2]["is_admin"]), ({}, False), "what mios.toml made, it may change")

    def test_a_refused_entry_keeps_its_row(self):
        on = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": True, "meta": {"source": "mios.toml"}}]
        steps, _ = mios_people.plan([], on, self.cfg, keep={"gaboo"})
        self.assertEqual(steps, [])

    def test_machines(self):
        people, _ = mios_people.declared(with_people(gaboo={**GABOO, "machines": ["mios-b550"]}), self.cfg)
        here, unknown, elsewhere = mios_people.for_machine(people, "mios-x570")
        self.assertEqual((here, unknown, elsewhere), ([], {}, {"gaboo"}))
        here, unknown, elsewhere = mios_people.for_machine(people, "")
        self.assertEqual((here, sorted(unknown), elsewhere), ([], ["gaboo"], set()),
                         "an unknown machine name must not switch anyone off")
        self.assertEqual(len(mios_people.for_machine(self.people, "")[0]), 1, '"*" needs no name')

    def test_this_machine_is_its_tailnet_name(self):
        status = json.dumps({"Self": {"DNSName": "mios-b550.example.ts.net.", "HostName": "mios-4ae60"}})
        self.assertEqual(mios_people.this_machine(status), "mios-b550")
        self.assertEqual(mios_people.this_machine("not json"), "")


class TestStatements(unittest.TestCase):
    def test_values_are_bound_and_the_guards_are_in_the_sql(self):
        cfg = mios_people.settings(VENDOR)
        people, _ = mios_people.declared(with_people(gaboo=GABOO), cfg)
        steps, _ = mios_people.plan(people, rows(), cfg)
        now = applied(rows(), steps)
        people2, _ = mios_people.declared(with_people(gaboo={**GABOO, "display": "G"}), cfg)
        steps += mios_people.plan(people2, now, cfg)[0] + [("disable", "gaboo")]
        stmts = mios_people.statements(steps, cfg)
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


class TestSharedLoginDatabase(unittest.TestCase):
    """With [shared_login], the Portal reads account from the shared login database, so mios-people writes there (through
    this machine's server, as its superuser), and leaves it to the machine in charge when this one holds a copy."""

    def setUp(self):
        import tempfile
        import uuid
        self.d = tempfile.mkdtemp(prefix="mios-people-shared-")
        self.log = os.path.join(self.d, "calls")
        self.bin = os.path.join(self.d, "query")
        self.answer = os.path.join(self.d, "answer")
        with open(self.bin, "w") as f:
            f.write("#!/bin/sh\nprintf '%s|%s|%s|%s|%s\\n' \"$MIOS_PGVECTOR_HOST\" \"$MIOS_PG_PORT\" \"$MIOS_PGVECTOR_USER\""
                    " \"$MIOS_PGVECTOR_DB\" \"$1\" >> \"$CALLS\"\ncat \"$ANSWER\"\n")
        os.chmod(self.bin, 0o755)
        os.environ["CALLS"], os.environ["ANSWER"] = self.log, self.answer
        self.machine = f"m{uuid.uuid4().hex[:6]}"
        self.data = {**VENDOR, "shared_login": {**VENDOR["shared_login"], "machine": self.machine,
                                                "machines": {self.machine: "127.0.0.1"}}}

    def tearDown(self):
        import shutil
        shutil.rmtree(self.d, ignore_errors=True)

    def answer_with(self, text):
        with open(self.answer, "w") as f:
            f.write(text)

    def calls(self):
        with open(self.log) as f:
            return [line.rstrip("\n").split("|") for line in f]

    def test_no_shared_database_keeps_the_own_one(self):
        self.assertEqual(mios_people.login_env(VENDOR), {})
        self.assertFalse(mios_people.holds_a_copy({}, self.bin))

    def test_reads_and_writes_go_to_the_shared_database(self):
        env = mios_people.login_env(self.data, self.d)
        port = str(mios_toml.derive_ports(self.data)["ports"]["login_db"])
        want = [f"{self.d}/server", port, "postgres", "login"]
        self.answer_with(json.dumps(rows()))
        self.assertEqual(mios_people.read_rows(self.bin, env), rows())
        self.assertEqual(mios_people.write([{"sql": "SELECT 1", "params": []}], self.bin, env), (True, ""))
        self.assertEqual([c[:4] for c in self.calls()], [want, want])

    def test_a_copy_leaves_the_people_to_the_machine_in_charge(self):
        env = mios_people.login_env(self.data, self.d)
        self.answer_with("t\n")
        self.assertTrue(mios_people.holds_a_copy(env, self.bin))
        self.answer_with("f\n")
        self.assertFalse(mios_people.holds_a_copy(env, self.bin))


class TestPass(unittest.TestCase):
    def setUp(self):
        self.written = []

    def write(self, stmts):
        self.written.append(stmts)
        return True, ""

    def test_check_changes_nothing(self):
        lines, status = people_cli.run(with_people(gaboo=GABOO), True, read=rows, machine="mios-x570", write=self.write)
        self.assertEqual((status, self.written), (0, []))
        self.assertTrue(lines[0].startswith("would add gaboo (uid 2000, not an administrator"), lines)

    def test_a_pass_writes_once_then_nothing(self):
        lines, status = people_cli.run(with_people(gaboo=GABOO), False, read=rows, machine="mios-b550", write=self.write)
        self.assertEqual((status, len(self.written[0])), (0, 1))

    def test_no_database_changes_nothing(self):
        _lines, status = people_cli.run(with_people(gaboo=GABOO), False, read=lambda: None, machine="m", write=self.write)
        self.assertEqual((status, self.written), (4, []))
        # read_rows: a database that does not know the owner yet counts as no answer
        fake = ROOT / "usr/lib/mios/test_mios_people.py"
        self.assertIsNone(mios_people.read_rows(str(fake) + ".missing"))

    def test_an_older_vendor_file_changes_nothing(self):
        """After an older update puts back a vendor file without [accounts.people], nobody is switched off."""
        data = with_people(gaboo=GABOO)
        del data["accounts"]["people"]
        on = rows() + [{"name": "gaboo", "kind": "user", "uid": 2000, "enabled": True, "meta": {"source": "mios.toml"}}]
        _lines, status = people_cli.run(data, False, read=lambda: on, machine="m", write=self.write)
        self.assertEqual((status, self.written), (6, []))

    def test_refused_is_reported_and_the_rest_done(self):
        lines, status = people_cli.run(with_people(gaboo=GABOO, anna={**GABOO, "uid": 1000}), False, read=rows,
                                       machine="m", write=self.write)
        self.assertEqual(status, 5)
        self.assertIn("refused [users.anna]", lines[0])
        self.assertEqual(len(self.written[0]), 1)

    def test_validate(self):
        self.assertEqual(people_cli.validate(VENDOR), (["mios.toml declares no person besides the owner"], 0))
        lines, status = people_cli.validate(with_people(gaboo=GABOO))
        self.assertEqual(status, 0)
        self.assertIn("gaboo: uid 2000, not an administrator", lines[0])


class TestInstallStep(unittest.TestCase):
    def test_a_refused_entry_does_not_stop_an_overlay_half_way(self):
        """automation/13-accounts-db.sh: status 5 (an entry refused) is reported and the step goes on; 6 stops it."""
        import subprocess
        text = (ROOT / "automation/13-accounts-db.sh").read_text(encoding="utf-8")
        snippet = text[text.index("_people_status=0"):text.index("esac", text.index("_people_status=0")) + 4]
        for status, want_rc, want_warned in ((0, 0, False), (5, 0, True), (6, 6, False)):
            with self.subTest(status=status):
                # mios-people stands in as a shell function: nothing is installed or run from a temporary folder.
                script = (f"set -euo pipefail\npython3() {{ return {status}; }}\nmios_warn() {{ echo WARNED; }}\n"
                          + snippet + "\necho AFTER\n")
                done = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30)
                self.assertEqual(done.returncode, want_rc, done.stderr)
                self.assertEqual("WARNED" in done.stdout, want_warned)
                self.assertEqual("AFTER" in done.stdout, want_rc == 0)


def login(name, uid, shell="/bin/bash"):
    return types.SimpleNamespace(pw_name=name, pw_uid=uid, pw_shell=shell)


class TestLogins(unittest.TestCase):
    """mios-account-sync follows the rows mios-people made."""

    def rendered(self, entry=GABOO):
        cfg = mios_people.settings(VENDOR)
        people, _ = mios_people.declared(with_people(gaboo=entry), cfg)
        steps, _ = mios_people.plan(people, rows(), cfg)
        return applied(rows(), steps)

    def test_a_declared_person_without_a_password_or_service_is_a_person(self):
        out = [r for r in self.rendered({**GABOO, "services": []}) if r["name"] == "gaboo"]
        self.assertEqual(len(out), 1)
        with unittest.mock.patch.object(mios_access.subprocess, "run",
                                        return_value=types.SimpleNamespace(returncode=0, stdout=json.dumps(
                                            [r for r in self.rendered({**GABOO, "services": []})
                                             if r.get("kind") == "user" and r.get("enabled")]))):
            found = mios_access.from_database()
        self.assertIn("gaboo", [r["name"] for r in found])

    def plan_for(self, entry=GABOO, **kw):
        people = mios_access.people([r for r in self.rendered(entry) if r["name"] == "gaboo"])
        logins = [login("root", 0), login("user", 1000), login("core", 1001)]
        return account_sync.plan(people, logins, {}, {"wheel": ["user"], "video": []}, {"core"}, **kw)

    def test_a_home_and_never_wheel(self):
        rules = account_sync.rules(VENDOR)
        self.assertNotIn("wheel", rules["groups"])
        data = copy.deepcopy(VENDOR)
        data["accounts"]["groups"] = ["wheel", "video"]
        self.assertEqual(account_sync.rules(data)["groups"], ["video"], "never wheel, whatever [accounts].groups says")
        steps = self.plan_for({**GABOO, "admin": True, "groups": ["wheel"]}, allowed=account_sync.rules(data)["groups"],
                              open_database=False)
        commands = [s[2] for s in steps if s[2]]
        self.assertEqual(commands[0][:3], ["useradd", "-m", "-U"])
        self.assertIn("2000", commands[0])
        self.assertFalse(any("wheel" in c for c in commands), commands)

    def test_no_login_while_the_database_lets_everyone_in(self):
        self.assertTrue(account_sync.rules(VENDOR)["open_database"], "the vendor database is not closed yet")
        steps = self.plan_for(allowed=[], open_database=True)
        self.assertEqual([s[2] for s in steps], [[]])
        self.assertIn("not create gaboo", steps[0][0])
        steps = self.plan_for(allowed=[], open_database=False)
        self.assertEqual(steps[0][2][0], "useradd")
        data = copy.deepcopy(VENDOR)
        data["accounts"]["people"]["logins_before_database_closed"] = True
        self.assertFalse(account_sync.rules(data)["open_database"])

    def test_no_password_is_ever_given(self):
        steps = self.plan_for(allowed=[], open_database=False)
        self.assertFalse([s for s in steps if s[2] and s[2][0] == "chpasswd"])


class TestOpenWebUI(unittest.TestCase):
    def test_gaboo_keeps_their_account_and_is_a_user_not_pending(self):
        cfg = mios_people.settings(VENDOR)
        people, _ = mios_people.declared(with_people(gaboo=GABOO), cfg)
        now = applied(rows(), mios_people.plan(people, rows(), cfg)[0])
        owui_cfg = {"owner": "user", "legacy_owner_email": "mios@localhost", "email_domain": "localhost",
                    "role": "user", "others_role": "pending"}
        persons, complete = mios_owui_accounts.people(
            owui_cfg, query=lambda: [r for r in now if (r.get("kind") or "user") == "user" and r.get("enabled")])
        users = [{"id": "owner-id", "email": "user@localhost", "role": "admin", "name": "user"},
                 {"id": "gaboo-id-22-nov", "email": "gaboo@localhost", "role": "user", "name": "gaboo"}]
        steps, _notes = mios_owui_accounts.plan(persons, users, owui_cfg, complete)
        self.assertEqual(steps, [], "gaboo@localhost keeps its id and role user")
        steps, _notes = mios_owui_accounts.plan(persons, [users[0], {**users[1], "role": "pending"}], owui_cfg, complete)
        self.assertEqual([(s[0], s[1]["id"], s[2]) for s in steps], [("role", "gaboo-id-22-nov", "user")])


class TestFirstPassword(unittest.TestCase):
    """The person's own first password: only with the owner's own unlocked desktop, once, for a declared person."""
    DESK = {"Uid": "1000", "Remote": "no", "Active": "yes", "LockedHint": "no", "Type": "wayland", "Class": "user"}

    def test_only_the_owners_own_unlocked_desktop(self):
        self.assertEqual(first_password.owner_session("1000", self.DESK), "")
        for why, loginuid, change in (("over ssh", "1000", {"Remote": "yes", "Type": "tty"}),
                                      ("locked", "1000", {"LockedHint": "yes"}),
                                      ("in the background", "1000", {"Active": "no"}),
                                      ("someone else", "2000", {"Uid": "2000"}),
                                      ("no login at all (a service)", "4294967295", {})):
            with self.subTest(why):
                self.assertTrue(first_password.owner_session(loginuid, {**self.DESK, **change}))

    def test_only_typed_at_a_terminal(self):
        read, write = os.pipe()
        try:
            self.assertIn("terminal", first_password.at_a_terminal((read, write)))
        finally:
            os.close(read)
            os.close(write)
        self.assertEqual(first_password.at_a_terminal(()), "")

    def test_once_and_only_for_a_declared_person(self):
        data = with_people(gaboo=GABOO)
        self.assertEqual(first_password.may_set("gaboo", data, "", [{"enabled": True, "first": True}]), "")
        self.assertIn("already", first_password.may_set("gaboo", data, "", [{"enabled": True, "first": False}]))
        self.assertIn("no switched-on", first_password.may_set("gaboo", data, "", []))
        self.assertIn("no person", first_password.may_set("anna", data, "", [{"enabled": True, "first": True}]))
        self.assertIn("no person", first_password.may_set("user", data, "", [{"enabled": True, "first": True}]))
        off = with_people(gaboo={**GABOO, "enabled": False})
        self.assertIn("no person", first_password.may_set("gaboo", off, "", [{"enabled": True, "first": True}]))

    def test_what_the_person_types(self):
        published = {"published-default"}
        self.assertEqual(first_password.acceptable("gaboo", "fake-a-long-one", "fake-a-long-one", 12, published), "")
        self.assertIn("match", first_password.acceptable("gaboo", "fake-a-long-one", "fake-b-long-one", 12, published))
        self.assertIn("12", first_password.acceptable("gaboo", "fake", "fake", 12, published))
        self.assertIn("published", first_password.acceptable("gaboo", "published-default", "published-default", 1, published))

    def test_the_hash_travels_on_stdin_once(self):
        seen = []

        def query(sql, params):
            seen.append((sql, params))
            return types.SimpleNamespace(returncode=0, stdout="gaboo\n")
        self.assertTrue(first_password.save("gaboo", "$6$fake$fake", query=query))
        sql, params = seen[0]
        self.assertEqual(params, ["$6$fake$fake", "gaboo"])
        self.assertNotIn("$6$", sql)
        self.assertIn("password_hash IS NULL", sql, "only a first password")
        self.assertIn("coalesce(uid, 0) <> 1000", sql, "never the owner's")
        self.assertFalse(first_password.save("gaboo", "$6$fake$fake",
                                             query=lambda *_: types.SimpleNamespace(returncode=0, stdout="")))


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
