#!/bin/bash
# AI-hint: Asserts the directory_lookup verb end to end -- catalogue template -> dispatch command -> mios-directory-lookup -> directory index -> ranked hits -- against a fixture index it builds itself, and fails naming the index when the index yields nothing.
# AI-doc: usr/share/doc/mios/manual/tests.md
# AI-related: usr/libexec/mios/mios-directory-lookup, usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py, usr/share/mios/mios.toml
#
# usage: test-directory-dispatch.sh            hermetic: the tree's shim over a fixture index
#        test-directory-dispatch.sh --live     the installed shim, the real index and the gateway
#
# The suite used to read hits[0] with no guard, so an unpopulated index either
# raised or printed `hits=0 root=` and carried on (task_2329). Zero hits is now
# a failure that names the index, and the suite proves that about itself: it
# puts its own assertion over an empty and an absent index and requires both to
# be refused by name.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
MODE="fixture"
case "${1:-}" in
    "")     ;;
    --live) MODE="live" ;;
    *)      echo "usage: test-directory-dispatch.sh [--live]" >&2; exit 2 ;;
esac

PYTHON_BIN="${MIOS_PYTHON_BIN:-python3}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

"$PYTHON_BIN" - "$ROOT" "$MODE" "$WORK" <<'PY'
import json
import os
import subprocess
import sys
import tomllib

ROOT, MODE, WORK = sys.argv[1], sys.argv[2], sys.argv[3]
QUERY = "mios.toml"
SHIM = os.path.join(ROOT, "usr/libexec/mios/mios-directory-lookup")
LIVE_SHIM_DIR = "/usr/libexec/mios"
LIVE_INDEX = ("the directory_entry table in PostgreSQL, which mios-daemon's "
              "index_loop populates and /usr/libexec/mios/mios-db --pg-json reads")

# The rows mios-daemon's index_loop would have written for a small tree.
FIXTURE_ROWS = [
    {"path": "/usr/share/mios/mios.toml", "parent": "/usr/share/mios",
     "basename": "mios.toml", "kind": "file", "size": 1024, "mtime": 0,
     "ext": ".toml", "summary": "vendor SSOT", "root_label": "mios-share"},
    {"path": "/etc/mios/mios.toml", "parent": "/etc/mios",
     "basename": "mios.toml", "kind": "file", "size": 64, "mtime": 0,
     "ext": ".toml", "summary": "host overlay", "root_label": "mios-config"},
    {"path": "/usr/share/doc/mios/mios.toml.md", "parent": "/usr/share/doc/mios",
     "basename": "mios.toml.md", "kind": "file", "size": 512, "mtime": 0,
     "ext": ".md", "summary": "reference", "root_label": "mios-share"},
    {"path": "/etc/mios/mios.toml.d", "parent": "/etc/mios",
     "basename": "mios.toml.d", "kind": "dir", "size": 0, "mtime": 0,
     "ext": "", "summary": "", "root_label": "mios-config"},
    {"path": "/etc/mios/install.env", "parent": "/etc/mios",
     "basename": "install.env", "kind": "file", "size": 32, "mtime": 0,
     "ext": ".env", "summary": "", "root_label": "mios-config"},
]

# Stands in for `mios-db --pg-json`: the same {sql, params} envelope on stdin,
# the same JSON row list on stdout, served from a JSON file instead of pg. An
# absent file exits non-zero, which is what an unreachable database looks like.
FAKE_DB = r'''
import json, os, re, sys
if sys.argv[1:] != ["--pg-json"]:
    sys.exit("fixture mios-db: expected --pg-json, got %r" % (sys.argv[1:],))
req = json.load(sys.stdin)
sql, params = req["sql"], req["params"]
index = os.environ["DIRECTORY_INDEX_FIXTURE"]
if not os.path.isfile(index):
    sys.exit("fixture mios-db: no index at " + index)
rows = json.load(open(index, encoding="utf-8"))
q = params[0]
rows = [r for r in rows if q in r["basename"].lower() or q in r["path"].lower()]
for col, n in re.findall(r"(root_label|ext|kind) = \$(\d+)", sql):
    rows = [r for r in rows if r[col] == params[int(n) - 1]]
limit = re.search(r"LIMIT (\d+)", sql)
print(json.dumps(rows[:int(limit.group(1))] if limit else rows))
'''

# The tree's shim, unmodified, with only its database path pointed at the
# stand-in. The stand-in runs under this interpreter rather than by its own
# exec bit, so the suite does not depend on the temp dir being mounted exec.
WRAPPER = r'''
import importlib.machinery, importlib.util, os, subprocess, sys
loader = importlib.machinery.SourceFileLoader("mios_directory_lookup", os.environ["DIRECTORY_LOOKUP_SHIM"])
mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(mod)
mod.MIOS_DB = os.environ["DIRECTORY_LOOKUP_FAKE_DB"]
_run = subprocess.run
def _run_db(cmd, *a, **k):
    if cmd and cmd[0] == mod.MIOS_DB:
        cmd = [sys.executable, *cmd]
    return _run(cmd, *a, **k)
subprocess.run = _run_db
sys.exit(mod.main())
'''


class NoHits(Exception):
    """The lookup ran and the index gave it nothing."""


def fail(msg):
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def write_text(path, body):
    with open(path, "w", encoding="utf-8") as f:
        f.write(body)


def write_index(name, rows):
    path = os.path.join(WORK, name)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(rows, f)
    return path


def run(cmd, env):
    """Run one command line the way the launcher broker does: through bash.
    Against the fixture, `mios-directory-lookup` resolves to the tree's shim."""
    script = cmd
    if MODE == "fixture":
        script = ('mios-directory-lookup() { "$DIRECTORY_LOOKUP_PYTHON" '
                  '"$DIRECTORY_LOOKUP_WRAPPER" "$@"; }\n' + cmd)
    p = subprocess.run(["bash", "-c", script], env=env, capture_output=True,
                       text=True, timeout=60)
    if p.returncode != 0:
        fail(f"`{cmd}` exited {p.returncode}: {p.stderr.strip()[:300]}")
    try:
        return json.loads(p.stdout)
    except ValueError:
        fail(f"`{cmd}` printed no JSON envelope: {p.stdout.strip()[:300]!r}")


def require_hits(doc, step, index_desc):
    """The assertion the suite exists for. Zero hits is never a pass: it means
    the index held nothing to find, and the message has to say which index."""
    hits = doc.get("hits")
    if not isinstance(hits, list) or not hits:
        raise NoHits(
            f"{step}: 0 hits for {QUERY!r} -- the directory index is empty or "
            f"unreachable: {index_desc}. Populate the index before running "
            "this suite; an empty result is not a pass.")
    return hits


def env_for(index_path):
    env = dict(os.environ)
    if MODE == "live":
        env["PATH"] = LIVE_SHIM_DIR + os.pathsep + env.get("PATH", "")
        return env
    env["DIRECTORY_INDEX_FIXTURE"] = index_path
    env["DIRECTORY_LOOKUP_SHIM"] = SHIM
    env["DIRECTORY_LOOKUP_PYTHON"] = sys.executable
    env["DIRECTORY_LOOKUP_WRAPPER"] = os.path.join(WORK, "lookup-wrapper.py")
    env["DIRECTORY_LOOKUP_FAKE_DB"] = os.path.join(WORK, "fake-mios-db.py")
    return env


def dispatch_cmd(args):
    """Render the verb exactly as the gateway does: [verbs.directory_lookup].cmd
    from the SSOT through the dispatcher's own command builder."""
    cmd = builder._build_dispatch_cmd("directory_lookup", dict(args))
    if not cmd:
        fail(f"the dispatcher built no command for directory_lookup {args} -- "
             "[verbs.directory_lookup].cmd is missing from usr/share/mios/mios.toml")
    return cmd


def _report(kind, exc, tb):
    if issubclass(kind, NoHits):
        fail(str(exc))
    sys.__excepthook__(kind, exc, tb)


sys.excepthook = _report
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios/agent-pipe"))
from mios_pipe.routing import dispatch_cmd as builder  # noqa: E402

with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
    builder.configure(verb_catalog=tomllib.load(f).get("verbs") or {},
                      sandbox_enforce=False)

if MODE == "live":
    index, index_desc = "", LIVE_INDEX
    if not os.access(os.path.join(LIVE_SHIM_DIR, "mios-directory-lookup"), os.X_OK):
        fail(f"--live needs {LIVE_SHIM_DIR}/mios-directory-lookup, which is not "
             "installed on this host")
else:
    write_text(os.path.join(WORK, "fake-mios-db.py"), FAKE_DB)
    write_text(os.path.join(WORK, "lookup-wrapper.py"), WRAPPER)
    index = write_index("directory-index.json", FIXTURE_ROWS)
    index_desc = f"the fixture index {index} this suite builds"
env = env_for(index)

print("── direct shim ──")
doc = run(f"mios-directory-lookup {QUERY} --limit 2 --json", env)
hits = require_hits(doc, "direct shim", index_desc)
if doc.get("ok") is not True or doc.get("query") != QUERY:
    fail(f"direct shim: envelope is not ok/query={QUERY!r}: {json.dumps(doc)[:300]}")
if len(hits) > 2:
    fail(f"direct shim: --limit 2 returned {len(hits)} hits")
for h in hits:
    if QUERY not in (h.get("path") or "").lower():
        fail(f"direct shim: hit does not match {QUERY!r}: {h}")
    if not h.get("root_label"):
        fail(f"direct shim: hit carries no root_label: {h}")
if MODE == "fixture":
    # Ranking: both exact basenames outrank mios.toml.md and mios.toml.d.
    got = sorted(h["path"] for h in hits)
    want = ["/etc/mios/mios.toml", "/usr/share/mios/mios.toml"]
    if got != want:
        fail(f"direct shim: exact-basename hits must rank first; want {want}, got {got}")
print(f"  hits={len(hits)} root={hits[0]['root_label']} top={hits[0]['path']}")

print()
print("── verb dispatch ──")
cmd = dispatch_cmd({"query": QUERY, "limit": 2})
if not cmd.startswith("mios-directory-lookup "):
    fail(f"directory_lookup no longer dispatches to mios-directory-lookup: {cmd!r}")
dhits = require_hits(run(cmd, env), f"verb dispatch `{cmd}`", index_desc)
if [h.get("path") for h in dhits] != [h.get("path") for h in hits]:
    fail("verb dispatch and the direct shim disagree for the same query: "
         f"{[h.get('path') for h in dhits]} vs {[h.get('path') for h in hits]}")
print(f"  {cmd}")
print(f"  hits={len(dhits)} top={dhits[0]['path']}")

if MODE == "fixture":
    # A filter argument has to survive the template into the query.
    cmd = dispatch_cmd({"query": QUERY, "kind": "dir"})
    fhits = require_hits(run(cmd, env), f"verb dispatch `{cmd}`", index_desc)
    if [h["path"] for h in fhits] != ["/etc/mios/mios.toml.d"]:
        fail(f"`{cmd}` must return only the directory entry, got {[h['path'] for h in fhits]}")
    print(f"  {cmd}")
    print(f"  hits={len(fhits)} top={fhits[0]['path']}")

    # The suite must be able to fail. Put the same lookup and the same
    # assertion over an index with no rows and over no index at all: each has
    # to be refused by name. Anything else raised here -- an unguarded
    # subscript included -- is a crash, and takes the suite down with it.
    print()
    print("── negative control: the assertion fails on an empty index ──")
    cases = {
        "empty": write_index("empty-index.json", []),
        "absent": os.path.join(WORK, "absent-index.json"),
    }
    for label, path in cases.items():
        desc = f"the fixture index {path}"
        try:
            require_hits(run(f"mios-directory-lookup {QUERY} --limit 2 --json",
                             env_for(path)), "direct shim", desc)
        except NoHits as e:
            if "directory index" not in str(e) or path not in str(e):
                fail(f"negative control ({label} index): the failure does not "
                     f"name the index {path}: {e}")
            print(f"  {label} index -> refused: {str(e)[:150]}")
        else:
            fail(f"negative control ({label} index): the assertion PASSED with no "
                 "hits -- the suite cannot fail, so it proves nothing")

if MODE == "live":
    # The gateway half: the same verb asked for over the OpenAI-compatible surface.
    import re
    import urllib.error
    import urllib.request
    print()
    print("── gateway chat completion ──")
    port = os.environ.get("MIOS_PORTS_AGENT_PIPE", "8700")
    key = "dummy"
    try:
        m = re.search(r"API_SERVER_KEY=([a-f0-9]+)",
                      open("/etc/mios/hermes/api.env", encoding="utf-8").read())
        key = m.group(1) if m else key
    except OSError:
        pass
    url = f"http://127.0.0.1:{port}/v1/chat/completions"
    req = urllib.request.Request(
        url, method="POST",
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
        data=json.dumps({"model": "mios-agent", "stream": False, "messages": [
            {"role": "user", "content": f"directory_lookup query {QUERY}"}]}).encode())
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            body = r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", "replace")
    except OSError as e:
        fail(f"gateway: {url} is unreachable ({e})")
    try:
        d = json.loads(body)
    except ValueError:
        fail(f"gateway: {url} answered with no JSON: {body[:200]!r}")
    choices = d.get("choices") or []
    content = ((choices[0].get("message") or {}).get("content") or "") if choices else ""
    if not content:
        fail(f"gateway: {url} returned no completion for the directory_lookup "
             f"request: {json.dumps(d)[:200]}")
    print(f"  content len: {len(content)} chars")
    print(f"  preview: {content[:300]}")

print()
print(f"PASS: directory_lookup dispatch ({MODE})")
PY
