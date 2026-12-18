# AI-hint: The people of MiOS as mios.toml declares them ([users.<name>], checked against [accounts.people]) and the plan that makes the login database (the account table) follow them on this machine. No password is ever part of it.
# AI-related: usr/libexec/mios/mios-people, usr/share/mios/mios.toml [accounts.people] [users], usr/lib/mios/mios_access.py, usr/libexec/mios/mios-account-sync, usr/lib/mios/mios_owui_accounts.py, usr/lib/mios/test_mios_people.py
# AI-functions: settings, this_machine, declared, for_machine, row_for, plan, made, others, describe, statements
"""The people of MiOS come from mios.toml (the owner, 5 December 13:05: "SSOT ADDS USERS").

A person is a [users.<name>] entry in the vendor or host tier ([accounts.people] says what it may hold). The owner is
[identity], never such an entry. mios-people makes the account table of this machine's login database follow them:
a declared person gets a row, a change updates it, a person who is removed, switched off or not meant for this machine
is switched off. Only rows it made (meta.source "mios.toml") are ever switched off: a row mios.toml never declared is
reported, never changed, and an administrator it did not make is never taken down by a declaration. A row is never
deleted, a user number never changes once given, and the owner's row (UID 1000), the rows of services and the rows of programs ([accounts.people].reserved_prefixes) are never touched. Nothing here reads
or writes a password: a person sets their own (mios-first-password).

Everything else follows the account table: Linux logins (mios-account-sync), Open WebUI (mios-owui-accounts), the
Portal's sign-in, and the MiOS AI rules ([users.<name>], else [accounts.new_person])."""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_db_login  # noqa: E402
import mios_toml  # noqa: E402

OWNER_UID = 1000
SOURCE = "mios.toml"          # meta.source of a row that mios-people made
NAME = re.compile(r"[a-z_][a-z0-9_-]{0,30}")
WINDOWS_NAME = re.compile(r"[a-z_][a-z0-9_-]{0,19}")     # a local Windows account name has at most 20 characters
# The keys a [users.<name>] entry may have: who the person is, and their MiOS AI rules (mios_pipe/access/policy.py).
PERSON_KEYS = {"display", "uid", "admin", "machines", "os", "groups", "services", "enabled", "tailscale"}
RULE_KEYS = {"allowed_verbs", "denied_verbs", "max_permission", "catalog_only", "email", "rpm_limit", "daily_budget"}
_TAILSCALE = re.compile(r"[^\s@\"]+@[A-Za-z0-9.-]+")
_DISPLAY = re.compile(r"[^\w .'-]")
PG_QUERY = os.environ.get("MIOS_PG_QUERY_BIN", "/usr/libexec/mios/mios-pg-query")
COLUMNS = ("name", "kind", "uid", "display", "groups", "is_admin", "os_targets", "enabled", "meta")
SQL_ROWS = ("SELECT coalesce(jsonb_agg(jsonb_build_object(" + ", ".join(f"'{c}', {c}" for c in COLUMNS)
            + ") ORDER BY name), '[]') FROM account")       # never password_hash


class Refused(Exception):
    """mios.toml cannot say who the people are: nothing changes."""


def settings(data: dict) -> dict:
    """[accounts.people] with what it needs from the rest of mios.toml: the owner, the names that belong to services,
    the groups and services a person may have. data is the vendor and host tiers (mios_toml.base_view): only root
    decides who is a person."""
    cfg = dict(mios_toml.section(data, "accounts.people"))
    want = ("uids", "targets", "admin_groups", "admin_services", "reserved_prefixes")
    missing = [k for k in want if k not in cfg]
    if missing:
        raise Refused("[accounts.people] has no " + ", ".join(missing) + ": mios.toml cannot say who the people are")
    first, last = (cfg["uids"] + [None, None])[:2] if isinstance(cfg["uids"], list) else (None, None)
    if not (isinstance(first, int) and isinstance(last, int) and OWNER_UID < first <= last):
        raise Refused("[accounts.people].uids must be [first, last], both above the owner's 1000")
    ident = mios_toml.section(data, "identity")
    accounts = mios_toml.section(data, "accounts")
    services = {str(k) for k, v in mios_toml.section(data, "tailscale.services").items() if isinstance(v, dict)}
    reserved = {str(ident.get("name") or ""), str(ident.get("admin_username") or "")}
    reserved |= {str(a) for a in accounts.get("keep") or ()}
    reserved |= {str(a) for a in mios_toml.section(data, "security.local_callers").get("accounts") or ()}
    reserved |= {str(r.get("account")) for r in mios_toml.section(data, "pgvector.signin.roles").values()
                 if isinstance(r, dict) and r.get("account")}
    new_person = mios_toml.section(data, "accounts.new_person")
    return {
        "uids": (first, last),
        "targets": [str(t) for t in cfg["targets"]],
        "admin_groups": {str(g) for g in cfg["admin_groups"]},
        "admin_services": {str(s) for s in cfg["admin_services"]},
        "reserved_prefixes": tuple(str(p) for p in cfg["reserved_prefixes"] if p),
        "groups": {str(g) for g in accounts.get("groups") or ()},
        "services": services,
        "default_services": [str(s) for s in new_person.get("services") or ()],
        "owner": str(ident.get("username") or "").strip().lower(),
        "reserved": {n for n in reserved if n},
    }


def _strings(value, key: str) -> list[str]:
    if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
        raise ValueError(f"{key} must be a list of names")
    return list(dict.fromkeys(value))


def _person(name: str, entry: dict, cfg: dict) -> dict:
    """One entry, checked; ValueError says why it is refused."""
    if not NAME.fullmatch(name):
        raise ValueError("the name is no login name (a-z, 0-9, _ and -, at most 31 characters)")
    if any(name.startswith(p) for p in cfg["reserved_prefixes"]):
        raise ValueError("the name belongs to a program's rows ([accounts.people].reserved_prefixes)")
    if name in cfg["reserved"]:
        raise ValueError("the name belongs to a service account")
    unknown = sorted(set(entry) - PERSON_KEYS - RULE_KEYS)
    if unknown:
        raise ValueError("unknown keys " + ", ".join(unknown))
    admin = entry.get("admin", False)
    if not isinstance(admin, bool):
        raise ValueError("admin must be true or false")
    uid = entry.get("uid")
    if not isinstance(uid, int) or isinstance(uid, bool):
        raise ValueError(f"no uid: give one from [accounts.people].uids {cfg['uids'][0]}..{cfg['uids'][1]}")
    if uid == OWNER_UID:
        raise ValueError("uid 1000 is the owner's")
    if not cfg["uids"][0] <= uid <= cfg["uids"][1]:
        raise ValueError(f"uid {uid} is outside [accounts.people].uids {cfg['uids'][0]}..{cfg['uids'][1]}")
    machines = _strings(entry.get("machines", ["*"]), "machines")
    targets = _strings(entry.get("os", []), "os")
    wrong = [t for t in targets if t not in cfg["targets"]]
    if wrong:
        raise ValueError("os names " + ", ".join(wrong) + ", not in [accounts.people].targets")
    groups = _strings(entry.get("groups", []), "groups")
    services = _strings(entry["services"], "services") if "services" in entry else list(cfg["default_services"])
    if not admin:
        for kind, names, admins in (("groups", groups, cfg["admin_groups"]), ("services", services, cfg["admin_services"])):
            made = [n for n in names if n in admins]
            if made:
                raise ValueError(f"{kind} {', '.join(made)} make an administrator: that needs admin = true")
    wrong = [g for g in groups if g not in cfg["groups"] and g not in cfg["admin_groups"]]
    if wrong:
        raise ValueError("groups " + ", ".join(wrong) + " are not in [accounts].groups")
    wrong = [s for s in services if s not in cfg["services"]]
    if wrong:
        raise ValueError("services " + ", ".join(wrong) + " are not in [tailscale.services]")
    if "windows" in targets and not WINDOWS_NAME.fullmatch(name):
        raise ValueError("a local Windows account name has at most 20 characters")
    enabled = entry.get("enabled", True)
    if not isinstance(enabled, bool):
        raise ValueError("enabled must be true or false")
    tailscale = entry.get("tailscale", "")
    if tailscale and not _TAILSCALE.fullmatch(str(tailscale)):
        raise ValueError("tailscale must be the person's login on the tailnet (name@domain)")
    display = _DISPLAY.sub("", str(entry.get("display") or name))[:64] or name
    return {"name": name, "display": display, "uid": uid, "admin": admin, "machines": machines, "os": targets,
            "groups": groups, "services": services, "enabled": enabled, "tailscale": str(tailscale or "")}


def declared(data: dict, cfg: dict | None = None) -> tuple[list[dict], dict]:
    """(people, {name: why refused}) of [users]. An entry that only holds MiOS AI rules is still a person and needs
    the rest; a refused entry changes nothing anywhere until it is fixed."""
    cfg = settings(data) if cfg is None else cfg
    users = mios_toml.section(data, "users")
    people, refused, uids = [], {}, {}
    for key in sorted(users):
        entry, name = users[key], str(key)
        if not isinstance(entry, dict):
            refused[name] = "not a table"
            continue
        if name.strip().lower() == cfg["owner"]:
            extra = sorted(set(entry) & PERSON_KEYS)
            if extra:
                refused[name] = "the owner is [identity], not a person of [users]: remove " + ", ".join(extra)
            continue
        try:
            person = _person(name, entry, cfg)
        except ValueError as why:
            refused[name] = str(why)
            continue
        if person["uid"] in uids:
            refused[name] = f"uid {person['uid']} is also {uids[person['uid']]}'s"
            refused.setdefault(uids[person["uid"]], f"uid {person['uid']} is also {name}'s")
            continue
        uids[person["uid"]] = name
        people.append(person)
    return [p for p in people if p["name"] not in refused], refused


def this_machine(status_json: str | None = None) -> str:
    """This machine's name on the tailnet (the first label of its DNSName), "" when Tailscale does not say. Never the
    kernel's hostname: the tailnet's own name is the machine's name in MiOS."""
    if status_json is None:
        try:
            done = subprocess.run(["tailscale", "status", "--json", "--self=true", "--peers=false"],
                                  capture_output=True, text=True, timeout=10)
            status_json = done.stdout if done.returncode == 0 else ""
        except (OSError, subprocess.TimeoutExpired):
            status_json = ""
    try:
        name = str(json.loads(status_json)["Self"]["DNSName"]).partition(".")[0].lower()
    except (ValueError, KeyError, TypeError):
        return ""
    return name if NAME.fullmatch(name) else ""


def for_machine(people: list[dict], machine: str) -> tuple[list[dict], dict, set]:
    """(here, {name: why}, elsewhere): the people with an account on this machine, the ones that cannot be placed
    because this machine's name is unknown (their rows stay as they are), and those meant for other machines only."""
    here, unknown, elsewhere = [], {}, set()
    for p in people:
        if "*" in p["machines"] or (machine and machine in p["machines"]):
            here.append(p)
        elif not machine:
            unknown[p["name"]] = "this machine's name on the tailnet is not known now; " + ", ".join(p["machines"])
        else:
            elsewhere.add(p["name"])
    return here, unknown, elsewhere


def os_targets(targets: list[str]) -> str:
    """The account table's os_targets for [users.<name>].os."""
    linux, windows = "linux" in targets, "windows" in targets
    return "both" if linux and windows else "linux" if linux else "windows" if windows else "none"


def row_for(person: dict, meta=None) -> dict:
    """The columns mios-people decides for a person. meta keeps what others put there."""
    meta = dict(meta) if isinstance(meta, dict) else {}
    if person["tailscale"]:
        meta["tailscale"] = person["tailscale"]
    elif meta.get("source") == SOURCE:      # mios.toml gave it before: gone from there, gone here
        meta.pop("tailscale", None)
    meta.update(services=list(person["services"]), source=SOURCE)
    return {"display": person["display"], "uid": person["uid"], "groups": ",".join(person["groups"]) or None,
            "is_admin": person["admin"], "os_targets": os_targets(person["os"]), "enabled": True, "meta": meta}


def _untouchable(row: dict, cfg: dict) -> str:
    """Why mios-people never changes this row, "" when it may."""
    name = str(row.get("name") or "")
    if (row.get("kind") or "user") != "user":
        return "a service"
    if row.get("uid") == OWNER_UID or name == cfg["owner"]:
        return "the owner"
    if any(name.startswith(p) for p in cfg["reserved_prefixes"]):
        return "a program's"
    return ""


def plan(people: list[dict], rows: list[dict], cfg: dict, keep: set = frozenset()) -> tuple[list[tuple], dict]:
    """(steps, {name: why refused}) that make the account table follow the people of this machine.

    A step is ("insert", name, columns), ("update", name, {column: new value}, uid) or ("disable", name). `keep` are names
    whose rows stay as they are (refused or not placeable now). Nothing is deleted, no user number changes, and the
    owner's row, the rows of services and those of programs are never in a step."""
    steps, refused = [], {}
    by_name = {str(r.get("name")): r for r in rows if isinstance(r, dict) and r.get("name")}
    uid_of = {r.get("uid"): str(r.get("name")) for r in by_name.values() if isinstance(r.get("uid"), int)}
    wanted = set()
    for p in people:
        name, row = p["name"], by_name.get(p["name"])
        if row is not None and _untouchable(row, cfg):
            refused[name] = f"the login database has {name} as {_untouchable(row, cfg)} account"
            continue
        other = uid_of.get(p["uid"])
        if other is not None and other != name:
            refused[name] = f"uid {p['uid']} is {other}'s in the login database, and a number is never given twice"
            continue
        if row is not None and isinstance(row.get("uid"), int) and row["uid"] != p["uid"]:
            refused[name] = f"{name} has uid {row['uid']} in the login database and keeps it: write uid = {row['uid']}"
            continue
        if row is not None and not made(row) and row.get("is_admin") is True and not p["admin"]:
            # An administrator mios.toml did not make (perhaps the owner's own other account) is never taken down by
            # a declaration: that needs admin = true, or another name.
            refused[name] = (f"the login database has {name} as an administrator that mios.toml did not make: "
                             "write admin = true, or choose another name")
            continue
        wanted.add(name)
        want = row_for(p, (row or {}).get("meta"))
        if row is None:
            steps.append(("insert", name, want))
            continue
        changes = {k: v for k, v in want.items() if row.get(k) != v}
        if changes:
            steps.append(("update", name, changes, p["uid"]))
    for name, row in sorted(by_name.items()):
        if name in wanted or name in keep or name in refused or _untouchable(row, cfg) or row.get("enabled") is False:
            continue
        if not made(row):
            continue        # a row mios.toml never declared is not mios-people's to switch off (others(): reported)
        steps.append(("disable", name))
    return steps, refused


def made(row: dict) -> bool:
    """True when mios-people made this row, or took it over for a [users.<name>] entry (meta.source)."""
    return isinstance(row.get("meta"), dict) and row["meta"].get("source") == SOURCE


def others(rows: list[dict], cfg: dict, people: list[dict] | None = None) -> list[str]:
    """The switched-on rows of the kind "user" that mios.toml does not declare and mios-people did not make (the owner,
    services and programs aside). mios-people never switches them off: they may be the owner's other account or hold a
    program's data. It reports them, so the owner declares each in [users.<name>] or switches it off."""
    declared_names = {p["name"] for p in people or ()}
    out = []
    for row in rows:
        if not isinstance(row, dict) or _untouchable(row, cfg) or made(row) or row.get("enabled") is False:
            continue
        name = str(row.get("name") or "")
        if name and name not in declared_names:
            out.append(name)
    return sorted(out)


def describe(step: tuple) -> str:
    kind, name = step[0], step[1]
    if kind == "insert":
        c = step[2]
        return (f"add {name} (uid {c['uid']}, {'administrator' if c['is_admin'] else 'not an administrator'}, "
                f"os {c['os_targets']}, services {', '.join(c['meta']['services']) or 'none'})")
    if kind == "update":
        return f"update {name}: " + ", ".join(sorted(step[2]))
    return f"switch {name} off (not a person of this machine in mios.toml; the row stays)"


# The guards are in the SQL too: no statement can reach the owner, a service, a program's row or a password.
_GUARD = ("kind = 'user' AND coalesce(uid, 0) <> 1000 AND name <> $2::text"
          " AND NOT name LIKE ANY ($3::text[])")
_CASTS = {"uid": "int", "is_admin": "boolean", "enabled": "boolean", "meta": "jsonb"}


def _value(column: str, value):
    if value is None:
        return None
    if column == "meta":
        return json.dumps(value, sort_keys=True)
    return str(value).lower() if isinstance(value, bool) else str(value)


def statements(steps: list[tuple], cfg: dict) -> list[dict]:
    """The statements of mios-pg-query --exec-json for the steps: one transaction, every value bound."""
    prefixes = [p.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_") + "%" for p in cfg["reserved_prefixes"]]
    pattern = "{" + ",".join(json.dumps(p) for p in prefixes) + "}"
    out = []
    for step in steps:
        kind, name = step[0], step[1]
        guard = [name, cfg["owner"], pattern]
        if kind == "insert":
            c = step[2]
            out.append({"sql": "INSERT INTO account (name, kind, display, uid, groups, is_admin, os_targets, enabled, meta)"
                               " SELECT $1::text, 'user', $4::text, $5::int, $6::text, $7::boolean, $8::text, true, $9::jsonb"
                               " WHERE $1::text <> $2::text AND NOT $1::text LIKE ANY ($3::text[])",
                        "params": guard + [_value(k, c[k]) for k in ("display", "uid", "groups", "is_admin", "os_targets", "meta")]})
        elif kind == "update":
            params, sets = guard + [str(step[3])], []
            for column, value in sorted(step[2].items()):
                params.append(_value(column, value))
                sets.append(f"{column} = ${len(params)}::{_CASTS.get(column, 'text')}")
            out.append({"sql": f"UPDATE account SET {', '.join(sets)} WHERE name = $1::text AND {_GUARD}"
                               " AND (uid IS NULL OR uid = $4::int)",       # a user number never changes
                        "params": params})
        else:
            out.append({"sql": f"UPDATE account SET enabled = false WHERE name = $1::text AND {_GUARD}", "params": guard})
    return out


def login_env(data: dict, folder: str = mios_db_login.SHARED) -> dict:
    """What PG_QUERY needs to reach the account table that the Portal reads. Without [shared_login] that is this
    machine's own database ({}: PG_QUERY's own login). With it, the shared login database (mios_pipe.shared_login), whose
    machine roles may not change account: so mios-people, which runs as root, asks this machine's server of it through
    its socket ([shared_login] server folder) as its superuser. Only the machine in charge can save; a copy says so."""
    login = mios_toml.section(data, "shared_login")
    if not login.get("machines"):
        return {}
    port = mios_toml.derive_ports(data)["ports"]["login_db"]
    return {"MIOS_PGVECTOR_HOST": f"{folder}/server", "MIOS_PG_PORT": str(port), "MIOS_PGVECTOR_USER": "postgres",
            "MIOS_PGVECTOR_DB": "login"}


def _query(args: list[str], env: dict | None, query_bin: str, **kw):
    return subprocess.run([query_bin, *args], capture_output=True, text=True, env={**os.environ, **(env or {})}, **kw)


def holds_a_copy(env: dict | None = None, query_bin: str = PG_QUERY) -> bool:
    """Whether this machine's server of the shared login database is a copy: only the machine in charge writes."""
    if not env:
        return False
    try:
        done = _query(["-At", "SELECT pg_is_in_recovery()"], env, query_bin, timeout=15)
    except (OSError, subprocess.TimeoutExpired):
        return False
    return done.returncode == 0 and done.stdout.strip() == "t"


def read_rows(query_bin: str = PG_QUERY, env: dict | None = None) -> list[dict] | None:
    """Every row of the account table (no password), or None while PostgreSQL does not answer or does not know the
    owner yet: a database that is being set up must not switch anyone off."""
    try:
        done = _query(["-At", SQL_ROWS], env, query_bin, timeout=15)
        rows = json.loads(done.stdout) if done.returncode == 0 else None
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None
    if not isinstance(rows, list) or not any(isinstance(r, dict) and r.get("uid") == OWNER_UID for r in rows):
        return None
    return rows


def write(stmts: list[dict], query_bin: str = PG_QUERY, env: dict | None = None) -> tuple[bool, str]:
    """Runs the statements in one transaction; the values travel on stdin, never in the process list."""
    if not stmts:
        return True, ""
    try:
        done = _query(["--exec-json"], env, query_bin, input=json.dumps({"statements": stmts}), timeout=30)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, type(exc).__name__
    return done.returncode == 0, (done.stderr or "").strip()[-300:]
