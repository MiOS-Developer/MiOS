#!/usr/bin/env python3
# AI-hint: Event-sourced config history for the DB-authoritative SSOT (VECTOR-05): lists config_event rows and time-travels config_kv back to an earlier event or timestamp. Rollback is itself appended to config_event (the log is never rewritten); secrets are redacted in the log, so those rows are skipped, never restored.
# AI-related: /usr/share/mios/postgres/schema-init.sql, /usr/libexec/mios/materialize-config-toml.py, /usr/libexec/mios/seed-db-config.py
# AI-functions: split_key, plan_rollback, apply_events, list_events, rollback, main
"""Usage:
  config-history.py list [--limit N]
  config-history.py rollback (--to-event ID | --at TIMESTAMP) [--apply]
Without --apply the rollback is a dry run that prints the plan. After --apply, re-run
materialize-config-toml.py to refresh the mios.toml export."""
from __future__ import annotations

import argparse
import json
import os
import sys

REDACTED = "[REDACTED_SECRET]"
_HERE = os.path.dirname(os.path.abspath(__file__))
for _cand in (os.path.normpath(os.path.join(_HERE, "..", "..", "lib", "mios")), "/usr/lib/mios"):
    if os.path.isdir(_cand) and _cand not in sys.path:
        sys.path.insert(0, _cand)


def split_key(event_key: str) -> tuple[str, str]:
    """config_kv events record key as '<scope>.<key>'; scope never contains a dot."""
    scope, _, key = event_key.partition(".")
    return scope, key


def _has_redacted(v) -> bool:
    if v == REDACTED:
        return True
    if isinstance(v, dict):
        return any(_has_redacted(x) for x in v.values())
    if isinstance(v, list):
        return any(_has_redacted(x) for x in v)
    return isinstance(v, str) and v.endswith("=" + REDACTED)


def plan_rollback(later_events: list[dict]) -> dict:
    """Net inverse of config_kv events later than the target. later_events: dicts with
    id, scope, key, old_value, new_value (any order). Returns {(scope, key): ('set', value) |
    ('delete', None)} plus skipped keys whose history was redacted."""
    plan: dict = {}
    skipped: list = []
    # Oldest event per key holds the state at the target point: its old_value.
    for ev in sorted(later_events, key=lambda e: e["id"]):
        if ev["scope"] != "config_kv":
            continue
        ident = split_key(ev["key"])
        if ident in plan or ident in skipped:
            continue
        old = ev["old_value"]
        if old is not None and _has_redacted(old):
            skipped.append(ident)
        elif old is None:
            plan[ident] = ("delete", None)
        else:
            plan[ident] = ("set", old)
    return {"actions": plan, "skipped": skipped}


def apply_events(state: dict, events: list[dict]) -> dict:
    """Pure model of what the audit trigger records: replay events onto {(scope,key): value}."""
    out = dict(state)
    for ev in sorted(events, key=lambda e: e["id"]):
        if ev["scope"] != "config_kv":
            continue
        ident = split_key(ev["key"])
        if ev["new_value"] is None:
            out.pop(ident, None)
        else:
            out[ident] = ev["new_value"]
    return out


def _connect():
    import psycopg
    from mios_db_login import url
    return psycopg.connect(url())


def list_events(conn, limit: int) -> list:
    with conn.cursor() as cur:
        cur.execute("SELECT id, ts, scope, key, source FROM config_event ORDER BY id DESC LIMIT %s", (limit,))
        return cur.fetchall()


def rollback(conn, to_event: int | None, at: str | None, apply: bool) -> dict:
    with conn.cursor() as cur:
        if to_event is None:
            cur.execute("SELECT coalesce(max(id), 0) FROM config_event WHERE ts <= %s::timestamptz", (at,))
            to_event = cur.fetchone()[0]
        cur.execute("SELECT id, scope, key, old_value::text, new_value::text FROM config_event "
                    "WHERE id > %s AND scope = 'config_kv'", (to_event,))
        rows = [{"id": i, "scope": s, "key": k,
                 "old_value": json.loads(o) if o is not None else None,
                 "new_value": json.loads(n) if n is not None else None}
                for i, s, k, o, n in cur.fetchall()]
        plan = plan_rollback(rows)
        if apply:
            for (scope, key), (op, val) in plan["actions"].items():
                if op == "delete":
                    cur.execute("DELETE FROM config_kv WHERE scope = %s AND key = %s AND layer = 0", (scope, key))
                else:
                    cur.execute("INSERT INTO config_kv (scope, key, value, layer) VALUES (%s, %s, %s::jsonb, 0) "
                                "ON CONFLICT (scope, key, layer) DO UPDATE SET value = EXCLUDED.value",
                                (scope, key, json.dumps(val)))
            conn.commit()
    plan["to_event"] = to_event
    return plan


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    pl = sub.add_parser("list")
    pl.add_argument("--limit", type=int, default=20)
    pr = sub.add_parser("rollback")
    g = pr.add_mutually_exclusive_group(required=True)
    g.add_argument("--to-event", type=int)
    g.add_argument("--at")
    pr.add_argument("--apply", action="store_true")
    a = ap.parse_args(argv)
    conn = _connect()
    if a.cmd == "list":
        for row in list_events(conn, a.limit):
            print("\t".join(str(c) for c in row))
        return 0
    plan = rollback(conn, a.to_event, a.at, a.apply)
    print(f"rollback to event {plan['to_event']}: {len(plan['actions'])} key(s) "
          f"{'restored' if a.apply else 'would be restored (dry run)'}; {len(plan['skipped'])} redacted skipped")
    for (scope, key), (op, _v) in sorted(plan["actions"].items()):
        print(f"  {op} {scope}.{key}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
