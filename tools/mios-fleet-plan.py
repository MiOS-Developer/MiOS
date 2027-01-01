# AI-hint: Resolve numbered task overrides to immutable task IDs before assigning workstreams to heads.
"""Project the MiOS task store into a deterministic rolling workspace queue."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def shard_scopes(records, eligible, heads):
    """Keep each workstream on one head, balancing dispatchable work first."""
    weights = Counter()
    sizes = Counter()
    for row in records:
        if row["status"] in ("completed", "cancelled"):
            continue
        scope = task_scope(row).casefold()
        sizes[scope] += 1
        weights[scope] += int(row["id"] in eligible)
    ready_load = Counter()
    total_load = Counter()
    owners = {}
    for scope in sorted(sizes, key=lambda key: (-weights[key], -sizes[key], key)):
        node = min(heads, key=lambda name: (ready_load[name], total_load[name]))
        owners[scope] = node
        ready_load[node] += weights[scope]
        total_load[node] += sizes[scope]
    return owners


def task_scope(row):
    return next(value.strip() for value in (row.get("workstream"), row.get("domain"), row["id"])
                if isinstance(value, str) and value.strip())


def project(root, release, nodes, heads, parallelism):
    def run(*args):
        return subprocess.check_output(args, cwd=root, text=True).strip()

    if run("git", "rev-parse", "HEAD") != release:
        raise ValueError("release mismatch")
    if len(set(nodes)) != len(nodes) or not set(heads) <= set(nodes) or len(set(heads)) != len(heads):
        raise ValueError("invalid fleet")
    if not heads or parallelism < 12:
        raise ValueError("at least twelve worker slots are required")
    raw = (root / "tasks.jsonl").read_bytes()
    records = [json.loads(line) for line in raw.splitlines() if line.strip()]
    by_id = {row["id"]: row for row in records}
    by_number = {f'task_{row["number"]}': row for row in records}
    if len(by_id) != len(records) or len(by_number) != len(records) or by_id.keys() & by_number.keys():
        raise ValueError("duplicate or ambiguous task ID or number")
    lookup = by_id | by_number
    doc = (root / "TASKS.md").read_text()
    overrides = doc.split("<!-- overrides:begin -->", 1)[1].split("<!-- overrides:end -->", 1)[0]
    for line in overrides.splitlines():
        line = line.strip().removeprefix("- ").lstrip()
        if line.startswith("{"):
            override = json.loads(line)
            key = override.pop("id")
            row = lookup[key]
            if override.keys() & {"object", "number", "provenance"}:
                raise ValueError(f"{key}: cannot override task identity or history")
            if "depends_on" in override:
                override["depends_on"] = [lookup[dep]["id"] for dep in override["depends_on"]]
            if "status" in override:
                override["status"] = {"done": "completed", "open": "pending", "blocked": "incomplete"}.get(
                    override["status"], override["status"])
            row.update(override)
    ready = json.loads(run("mios-task", "next", "--root", str(root), "--json", "--limit", str(len(records))))
    eligible = {r["id"]: i for i, r in enumerate(ready) if not r["owner"]}
    if not eligible.keys() <= by_id.keys():
        raise ValueError("task registry changed during projection")
    queue = []
    counts = Counter()
    shards = shard_scopes(records, eligible, heads)
    for row in sorted(records, key=lambda r: (eligible.get(r["id"], len(records)), r["number"])):
        if row["status"] in ("completed", "cancelled"):
            continue
        key = row["id"]
        scope = task_scope(row)
        node = shards[scope.casefold()]
        if key in eligible:
            counts[node] += 1
        brief = (f"Work on {key} (#{row['number']}) in the assigned worktree. Read the current "
                 "tasks.jsonl record and TASKS.md overrides for scope, dependencies and acceptance criteria. "
                 "Confirm ownership with the head. Coordinate shared paths. Implement the task, run the "
                 "specified checks, and return the revision, changed paths, evidence and any blockers "
                 "to the head. Keep external actions within operator authorization.")
        queue.append({**{k: row[k] for k in ("id", "number", "title", "status", "type", "owner", "depends_on", "priority")},
                      "node": node, "task": brief, "scope": scope})
    if raw != (root / "tasks.jsonl").read_bytes() or doc != (root / "TASKS.md").read_text():
        raise ValueError("registry changed during projection")
    manifest = dict(run_id="fleet-20261215-" + release[:8], release=release, required_nodes=nodes,
                    head_nodes=heads, parallelism=parallelism, tasks=queue,
                    registry_sha256=hashlib.sha256(raw).hexdigest())
    print("Total", len(records), "open", len(queue), "eligible unowned", dict(counts))
    return (json.dumps(manifest, ensure_ascii=False, separators=(",", ":")) + "\n").encode()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--release", required=True)
    parser.add_argument("--nodes", nargs="+", required=True)
    parser.add_argument("--heads", nargs="+", required=True)
    parser.add_argument("--parallelism", type=int, default=16)
    args = parser.parse_args()
    data = project(args.root.resolve(), args.release, args.nodes, args.heads, args.parallelism)
    with tempfile.NamedTemporaryFile(dir=args.output.parent, delete=False) as tmp:
        tmp.write(data)
    try:
        os.link(tmp.name, args.output)
    finally:
        os.unlink(tmp.name)
    print(hashlib.sha256(data).hexdigest(), args.output, len(data))
