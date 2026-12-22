# AI-hint: Read-only Open WebUI SQLite inventory for consolidation planning; opens the DB read-only and the CLI emits aggregate counts, never records or credentials.
"""Read-only Open WebUI SQLite inventory. The CLI emits counts, never records."""
import argparse
from collections import Counter, defaultdict
from contextlib import closing
import hashlib
import hmac
import json
from pathlib import Path
import sqlite3

from plan import normalize

# Include behavioral configuration in identity checks without emitting secret values.
FIELDS = {
    "tool": "name content specs meta valves version_id is_active",
    "model": "base_model_id name params meta is_active version_id",
    "function": "name type content meta valves is_active is_global version_id",
    "knowledge": "name description meta data",
}
JSON_FIELDS = {"specs", "meta", "valves", "params", "data"}


def read_inventory(db, identities, key):
    if len(key) < 32:
        raise ValueError("inventory key too short")
    def digest(payload):
        raw = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        return hmac.new(key, raw.encode(), hashlib.sha256).hexdigest()
    def json_field(value):
        return None if value is None else json.loads(value)
    counts = Counter()
    rows = []
    grants = defaultdict(list)
    with closing(sqlite3.connect(Path(db).resolve().as_uri() + "?mode=ro", uri=True)) as c:
        c.row_factory = sqlite3.Row
        c.execute("PRAGMA query_only = ON")
        c.execute("BEGIN")
        # These shapes are not supported by this first inventory version.
        for table in ("group", "knowledge_directory"):
            if c.execute(f'SELECT EXISTS(SELECT 1 FROM "{table}")').fetchone()[0]:
                raise ValueError("unsupported group or directory inventory")
        users = set(r[0] for r in c.execute('SELECT id FROM "user"'))
        counts["accounts"] = len(users)
        if set(identities) != users or len(set(identities.values())) != len(users):
            raise ValueError("account mapping incomplete or ambiguous")
        for kind, rid, typ, pid, perm in c.execute(
            "SELECT resource_type,resource_id,principal_type,principal_id,permission FROM access_grant"
        ):
            if typ != "user" or pid not in users:
                raise ValueError("unsupported or unknown grant principal")
            grants[kind, rid].append((typ, pid, perm))
            counts["explicit_grants"] += 1

        def add(kind, rid, owner, payload, inherited=()):
            explicit = grants.pop((kind, rid), [])
            if owner not in users:
                raise ValueError("unknown owner")
            rows.append(dict(kind=kind, id=rid, owner=owner, sha256=digest(payload),
                             grants=[*explicit, *inherited]))
            counts[kind] += 1

        knowledge = {}
        for kind, names in FIELDS.items():
            fields = names.split()
            for row in c.execute("SELECT id,user_id," + ",".join(fields) + f' FROM "{kind}"'):
                if kind == "knowledge":
                    knowledge[row["id"]] = (identities[row["user_id"]],
                        sorted((typ, identities[pid], perm) for typ, pid, perm
                               in grants.get((kind, row["id"]), ())))
                add(kind, row["id"], row["user_id"], {
                    f: json_field(row[f]) if f in JSON_FIELDS else row[f] for f in fields
                })
        links = defaultdict(list)
        for fid, kid, uid, directory in c.execute(
            "SELECT file_id,knowledge_id,user_id,directory_id FROM knowledge_file"
        ):
            if directory is not None or kid not in knowledge or uid not in users:
                raise ValueError("unsupported or orphaned knowledge link")
            links[fid].append((kid, identities[uid], knowledge[kid]))
        for fid, uid, name, recorded, data, meta in c.execute(
            "SELECT id,user_id,filename,hash,data,meta FROM file"
        ):
            membership = sorted(links.pop(fid, []))
            if not membership:
                # Upload bytes and effective visibility are not inferred from file rows.
                counts["uploads_need_separate_audit"] += 1
                if ("file", fid) in grants:
                    raise ValueError("unsupported upload grant")
                continue
            if ("file", fid) in grants or len(membership) != 1:
                raise ValueError("unsupported knowledge-file permission shape")
            body = (json_field(data) or {}).get("content")
            if not isinstance(body, str) or hashlib.sha256(body.encode()).hexdigest() != recorded:
                raise ValueError("missing or mismatched cached knowledge text")
            kid = membership[0][0]
            rid = digest([kid,name])
            add("knowledge_file", rid, uid, [recorded, membership, json_field(meta)])
        if links or grants:
            raise ValueError("orphaned link or unsupported resource grant")
    return normalize(rows, identities), dict(counts)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("database")
    args = cli.parse_args()
    try:
        import secrets
        # Counts-only audit; source IDs and randomized HMACs stay in this process.
        with closing(sqlite3.connect(Path(args.database).resolve().as_uri() + "?mode=ro", uri=True)) as c:
            ids = {r[0]: r[0] for r in c.execute('SELECT id FROM "user"')}
        _, counts = read_inventory(args.database, ids, secrets.token_bytes(32))
    except (ValueError, KeyError, TypeError, OSError, sqlite3.Error):
        print("Inventory blocked: unsupported schema, unverified data, or unresolved access.")
        return 2
    print(json.dumps(counts, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
