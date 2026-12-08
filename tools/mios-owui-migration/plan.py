# AI-hint: Pure, fail-closed manifest planner for Open WebUI consolidation.
# No import side effects, DB connection, credential fields, or deployment.
"""Compare normalized source manifests. This command prints only aggregate counts."""
import argparse
from collections import Counter
import json
import re


KINDS = {"knowledge_file", "upload", "knowledge", "tool", "model", "function"}
PERMISSIONS = {"read", "write"}
TYPES = {"user", "group", "anyone"}
DIGEST = re.compile(r"[a-f0-9]{64}")


def _grant(t, identity, permission):
    if t not in TYPES or permission not in PERMISSIONS or (identity == "*") != (t == "anyone"):
        raise ValueError("invalid grant")
    return t, identity, permission


def normalize(rows, identities):
    """Translate source principal IDs into verified target identities; no implicit sharing."""
    result = {}
    for row in rows:
        kind = row["kind"]
        if kind not in KINDS or not isinstance(row["id"], str) or not row["id"]:
            raise ValueError("invalid inventory record")
        key = (kind, row["id"])
        digest = row["sha256"]
        if key in result or not isinstance(digest, str) or not DIGEST.fullmatch(digest):
            raise ValueError("duplicate record or invalid SHA-256")
        owner = identities.get(row["owner"])
        if not owner:
            raise ValueError("unmapped owner")
        visibility = row["grants"]
        if not isinstance(visibility, list):
            raise ValueError("grant information missing")
        grants = set()
        for t, principal, permission in visibility:
            _grant(t, principal, permission)
            if t == "anyone":
                target = principal
            else:
                target = identities.get(principal)
                if not target:
                    raise ValueError("unmapped principal")
            grants.add(_grant(t, target, permission))
        result[key] = (digest, owner, frozenset(grants))
    return result


def plan(left, right):
    """Merge only byte-and-policy-identical records; never take a wider permission set."""
    outcome = Counter()
    for key in left.keys() | right.keys():
        if key not in left or key not in right:
            outcome["unique"] += 1
        elif left[key] == right[key]:
            outcome["identical"] += 1
        else:
            digest_a, owner_a, grants_a = left[key]
            digest_b, owner_b, grants_b = right[key]
            if digest_a != digest_b:
                outcome["content_conflict"] += 1
            if owner_a != owner_b or grants_a != grants_b:
                outcome["access_conflict"] += 1
            outcome["blocked_records"] += 1
    return dict(outcome)


def _read(path):
    with open(path, encoding="utf-8") as stream:
        item = json.load(stream)
    return normalize(item["records"], item["identities"])


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("left")
    cli.add_argument("right")
    args = cli.parse_args()
    try:
        totals = plan(_read(args.left), _read(args.right))
    except (OSError, ValueError, KeyError, TypeError):
        print("Invalid inventory or unresolved identity; nothing changed.")
        return 2
    print(json.dumps(totals, sort_keys=True))
    return int(bool(totals.get("blocked_records")))


if __name__ == "__main__":
    raise SystemExit(main())
