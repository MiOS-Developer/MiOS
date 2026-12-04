#!/usr/bin/env python3
# AI-hint: Compares the people of several machines and prints the SQL that puts them into one new, empty login database. Reads exported files only, so no live database can change.
# AI-related: tests/test-people-merge.py, usr/lib/mios/mios_access.py, usr/share/mios/postgres/schema-init.sql (account)
# AI-functions: people, compare, sql, main
"""Puts the people of several MiOS machines into one login database.

    mios-people-merge.py b550=people-b550.json x570=people-x570.json [--take anna=x570 ...] > people.sql

Each file is the answer of one machine to:  SELECT jsonb_agg(to_jsonb(a)) FROM account a
People with the same name are one person. Where the machines disagree about someone, nothing is printed until --take
says whose version counts, or --take anna=nobody leaves that person out. Nothing is printed either when the owner could
not sign in afterwards. The names a machine keeps for its own programs and data stay on that machine.
"""
import argparse
import json
import sys

# id and created_at differ on every machine and mean nothing.
OWNER_UID = 1000        # as in mios_access
FIELDS = ("kind", "display", "uid", "gid", "groups", "is_admin", "os_targets", "password_hash", "enabled", "home_dir", "shell", "meta")


def people(rows):
    """The rows that let someone in: with a password, a service or a tailnet login, also when switched off. An empty
    password is none, which is a locked login."""
    found = {}
    for row in rows or []:
        meta = row.get("meta") or {}
        if row.get("kind") == "user" and (row.get("password_hash") or meta.get("services") or meta.get("tailscale")):
            found[row["name"]] = {**{field: row.get(field) for field in FIELDS}, "os_targets": row.get("os_targets") or "none",
                                  "password_hash": row.get("password_hash") or None, "is_admin": row.get("is_admin") is True,
                                  "enabled": row.get("enabled") is True}
    return found


def compare(machines, take):
    """({name: person}, [question]): everyone the machines agree about or --take decides, and what is still open."""
    chosen, questions = {}, []
    for name in sorted(set().union(*machines.values())):
        versions = {machine: who[name] for machine, who in machines.items() if name in who}
        if take.get(name) == "nobody":
            continue
        if name in take:
            if take[name] not in versions:
                questions.append(f"{name}: not on {take[name]}, only on {', '.join(versions)}")
                continue
            chosen[name] = versions[take[name]]
            continue
        differ = [f for f in FIELDS if len({json.dumps(v[f], sort_keys=True) for v in versions.values()}) > 1]
        if differ:
            shown = (f"{f} ({', '.join(f'{m}: ' + ('set' if v[f] else 'none') if f == 'password_hash' else f'{m}: {v[f]}' for m, v in versions.items())})"
                     for f in differ)
            questions.append(f"{name}: different on {', '.join(versions)}: {'; '.join(shown)}")
        elif len(versions) < len(machines):
            questions.append(f"{name}: only on {', '.join(versions)}, and would get access on the other machines too")
        else:
            chosen[name] = next(iter(versions.values()))
    numbers = {}
    for name, person in chosen.items():
        if person["uid"] is not None:
            numbers.setdefault(person["uid"], []).append(name)
    questions += [f"{' and '.join(names)} have the same user number {uid}, so each could open the other's files"
                  for uid, names in numbers.items() if len(names) > 1]
    if not any(p["uid"] == OWNER_UID and p["enabled"] and p["is_admin"] and p["password_hash"] for p in chosen.values()):
        questions.append(f"the owner (user number {OWNER_UID}) would not be an administrator with a password any more")
    return chosen, questions


def sql(chosen):
    """One transaction that only adds. A name that is already there stops it, and nothing is changed."""
    rows = json.dumps([{"name": name, **person} for name, person in chosen.items()]).replace("'", "''")
    columns = ", ".join(("name", *FIELDS))
    return ("BEGIN;\nSET LOCAL standard_conforming_strings = on;\n"
            f"INSERT INTO account ({columns})\nSELECT {columns} FROM jsonb_populate_recordset(NULL::account, '{rows}');\nCOMMIT;\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("machines", nargs="+", metavar="machine=file")
    parser.add_argument("--take", action="append", default=[], metavar="person=machine")
    args = parser.parse_args()
    machines = {}
    for entry in args.machines:
        machine, _, path = entry.partition("=")
        with open(path, encoding="utf-8") as f:
            rows = json.load(f)
        machines[machine] = people(rows)
        print(f"{machine}: {len(machines[machine])} people, {len(rows or []) - len(machines[machine])} names of programs and data", file=sys.stderr)
    chosen, questions = compare(machines, dict(entry.split("=", 1) for entry in args.take))
    for question in questions:
        print("DECIDE  " + question, file=sys.stderr)
    if questions:
        return 1
    print("In the new login database: " + ", ".join(chosen), file=sys.stderr)
    sys.stdout.write(sql(chosen))
    return 0


if __name__ == "__main__":
    sys.exit(main())
