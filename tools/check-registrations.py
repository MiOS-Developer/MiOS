#!/usr/bin/env python3
# AI-hint: Commit-time and tree-time assertion that no gate registration was silently dropped: every tools/check-* is called from somewhere, every check_ function is dispatched, no dispatch or negative-test registration vanished between HEAD and the index.
# AI-doc: usr/share/doc/mios/manual/tools.md
# AI-functions: main, snapshot, findings
"""Registration-loss gate (task 2346).

Two agents writing one working tree lose edits: a whole-file rewrite by one
drops the other's registration, the tool file stays behind, and nothing calls
it. The mechanism chosen is a commit-time assertion, because a lock or a
worktree-per-writer rule only prevents the race while this detects its result
whoever caused it.

  tree     the working tree must be self-consistent
  staged   the index must be self-consistent AND must not have lost a dispatch
           or negative-test registration that HEAD had (pre-commit)

A deliberate removal is named in MIOS_ALLOW_UNREGISTER (comma separated).
Settings live in usr/share/mios/mios.toml [tests.registration].
"""
import fnmatch
import os
import re
import subprocess
import sys
import tomllib

TOML = "usr/share/mios/mios.toml"
NEG_COVER = r'(?:_neg_gate|\.sh"|"\$[A-Za-z_]\w*")[\s\\]+"?(check_[a-z0-9_]+)\b'


def _git(root, *args):
    r = subprocess.run(["git", "-C", root, *args], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None


class Source:
    """Reads files from the working tree, the index (':') or a commit."""

    def __init__(self, root, where):
        self.root, self.where = root, where

    def files(self):
        if self.where == "tree":
            out = _git(self.root, "ls-files", "--cached", "--others", "--exclude-standard")
        elif self.where == "index":
            out = _git(self.root, "ls-files", "--cached")
        else:
            out = _git(self.root, "ls-tree", "-r", "--name-only", self.where)
        return (out or "").splitlines()

    def read(self, rel):
        if self.where == "tree":
            try:
                with open(os.path.join(self.root, rel), encoding="utf-8", errors="replace") as fh:
                    return fh.read()
            except OSError:
                return None
        return _git(self.root, "show", (":" if self.where == "index" else self.where + ":") + rel)


def settings(root):
    with open(os.path.join(root, TOML), "rb") as fh:
        cfg = tomllib.load(fh)["tests"]["registration"]
    return cfg


def _active(text):
    return "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))


def negative_inventory(harness):
    """Only registered wrappers forwarding a literal check to a two-sided probe count."""
    covered = set(re.findall(NEG_COVER, harness))
    invoked = set(re.findall(r"^[ \t]*(?:_run_test[ \t]+)?(test_[a-z0-9_]+)[ \t]*$", harness, re.M))
    inventory = dict(neg_defined=set(re.findall(r"^(test_[a-z0-9_]+)\(\)", harness, re.M)),
                     neg_invoked=invoked, neg_covered=covered)
    # Earlier fixtures embed their own example main().
    main, _, tail = harness.rpartition("\nmain() {\n")[2].partition("\n}\n")
    if 'main "$@"' not in tail.splitlines():
        return inventory

    def body(name, opening="{", end="}"):
        block = harness.partition(f"\n{name}() {opening}\n")[2].partition("\n" + end)
        return [line.strip() for line in block[0].splitlines()] if block[1] else []

    def ordered(lines, *prefixes):
        commands = iter(lines)
        return all(any(line.startswith(prefix) for line in commands) for prefix in prefixes)

    if '( "$1" ) || rc=$?' not in body("_run_test"):
        return inventory
    ssot = ('bash "${ROOT}/automation/98-drift-checks.sh" "$1" 2>&1)"' in body("_neg_gate")
            and ordered(body("_ssot_plant_case"), 'local check="$1" ', '_neg_gate "$check" || die ',
                        'sed -i -E "$sedexpr" "$toml"', 'if _neg_gate "$check"; then', 'die ', 'fi',
                        'cp -p "$backup" "$toml" && ', '_neg_gate "$check" || die '))
    names = ordered(body("_test_names_registry_readonly", "(", ")"), 'local gate="$1" ',
                    '_names_fixture_gate() {', 'MIOS_DRIFT_CHECK_ROOT="$fixture" bash "$ROOT/automation/98-drift-checks.sh" "$gate"',
                    '_names_fixture_gate >/dev/null || die ', 'rm "$fixture/consumer.sh"',
                    'if output="$(_names_fixture_gate 2>&1)"; then', 'die ', 'fi', 'printf ',
                    '_names_fixture_gate >/dev/null || die ')
    for suffix in re.findall(r"^[ \t]*_run_test test_([a-z0-9_]+)[ \t]*$", main, re.M):
        command = next((s for s in body("test_" + suffix) if s and not s.startswith(("#", "log "))), "")
        check = "check_" + suffix
        if ((ssot and command.startswith(f"_ssot_plant_case {check} ")) or
                (names and command.startswith(f"_test_names_registry_readonly {check} || die "))):
            covered.add(check)
    return inventory


def snapshot(src, cfg):
    files = set(src.files())
    gate = src.read(cfg["gate"]) or ""
    harness = src.read(cfg["harness"]) or ""
    body = re.search(r"^main\(\) \{(.*?)^\}", gate, re.S | re.M)
    consumers = {}
    for rel in files:
        base = os.path.basename(rel)
        if base.startswith(("test_", "test-")) or rel in cfg.get("not_consumers", []):
            continue
        if any(fnmatch.fnmatchcase(rel, g) for g in cfg["consumers"]):
            txt = src.read(rel)
            if txt is not None:
                consumers[rel] = _active(txt)
    return {
        "tools": sorted(f for f in files if any(fnmatch.fnmatchcase(f, g) for g in cfg["tool_globs"])),
        "consumers": consumers,
        "defined": set(re.findall(r"^(check_[a-z0-9_]+)\(\)", gate, re.M)),
        "dispatched": set(re.findall(r"^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)[ \t]*$", body.group(1), re.M)) if body else set(),
        **negative_inventory(harness),
        "has_main": body is not None,
    }


def findings(cur, prev, cfg, allow):
    out = []
    if not cur["has_main"]:
        out.append("%s: main() not found -- the dispatch list is the subject" % cfg["gate"])
    for tool in cur["tools"]:
        name = os.path.basename(tool)
        if name in cfg.get("exempt", []):
            continue
        if not any(name in txt for rel, txt in cur["consumers"].items() if rel != tool):
            out.append("%s is called by nothing (no gate, Justfile target or script names it)" % tool)
    for chk in sorted(cur["defined"] - cur["dispatched"]):
        out.append("%s is defined in %s but not dispatched from main()" % (chk, cfg["gate"]))
    if prev:
        for chk in sorted(prev["dispatched"] - cur["dispatched"]):
            out.append("%s was dispatched at HEAD and is no longer" % chk)
        for chk in sorted((prev["neg_covered"] & cur["dispatched"]) - cur["neg_covered"]):
            out.append("negative test coverage of %s was dropped" % chk)
        for t in sorted(prev["neg_invoked"] - cur["neg_invoked"]):
            out.append("%s was invoked at HEAD and is no longer" % t)
        for tool in sorted(set(prev["tools"]) - set(cur["tools"])):
            out.append("%s existed at HEAD and is gone" % tool)
    return [f for f in out if not any(a and a in f for a in allow)]


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    mode = argv[0] if argv else "tree"
    if mode not in ("tree", "staged"):
        print("usage: check-registrations.py tree|staged", file=sys.stderr)
        return 2
    root = os.environ.get("MIOS_DRIFT_ROOT") or os.getcwd()
    try:
        cfg = settings(root)
    except (OSError, KeyError) as exc:
        print("cannot read [tests.registration] from %s: %s" % (TOML, exc))
        return 1
    allow = [a.strip() for a in os.environ.get("MIOS_ALLOW_UNREGISTER", "").split(",") if a.strip()]
    if mode == "staged":
        cur = snapshot(Source(root, "index"), cfg)
        head = Source(root, "HEAD")
        prev = snapshot(head, cfg) if head.files() else None
    else:
        cur, prev = snapshot(Source(root, "tree"), cfg), None
    bad = findings(cur, prev, cfg, allow)
    for line in bad:
        print("registration lost: " + line)
    if bad:
        print("a whole-file rewrite by a concurrent writer drops registrations; restore them, "
              "or name a deliberate removal in MIOS_ALLOW_UNREGISTER")
        return 1
    print("[check-registrations] %s: %d tool(s) called, %d check(s) dispatched, none lost"
          % (mode, len(cur["tools"]), len(cur["dispatched"])), file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
