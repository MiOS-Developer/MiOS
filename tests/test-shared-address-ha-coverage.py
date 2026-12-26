#!/usr/bin/env python3
# AI-hint: Two-sided test of `mios-gate shared-address-ha`: the clean SSOT passes, and each planted failure (a shared name with no mode, a missing record, replicas at the floor, a stale pending entry, ...) exits 1 naming the planted name. Every name, mode and floor is read from mios.toml.
# AI-related: src/mios-rs/mios-gate/src/shared_address_ha.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/drift-gate-negatives.sh
"""Every shared svc: name declares how it stays available; `--plant NAME` shows the gate catch one failure.

    test-shared-address-ha-coverage.py                 clean tree and every plant; exit 0 when all behave
    test-shared-address-ha-coverage.py --list          the plants
    test-shared-address-ha-coverage.py --plant NAME    run the gate on one plant; exit 1 = caught, naming it

The gate runs on a copy of mios.toml in a temporary root, so the checkout is never changed.
Exit 2: the gate could not run (not built, or the SSOT gives a plant nothing to work on).
Exit 3: the gate did not go red on the plant, or went red without naming the planted name.
"""
import argparse, json, os, re, subprocess, sys, tempfile, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = "usr/share/mios/mios.toml"
CHECK = "shared-address-ha"
SHARED = "tailscale.services"
TABLE = "tailscale.availability"
PLANTED = "zz-planted-shared-name"   # a name no SSOT table holds


class CannotRun(Exception):
    pass


def gate_bin():
    built = [ROOT / "src/mios-rs/target" / kind / "mios-gate" for kind in ("debug", "release")]
    if os.environ.get("CARGO_TARGET_DIR"):
        built += [Path(os.environ["CARGO_TARGET_DIR"]) / kind / "mios-gate" for kind in ("debug", "release")]
    built = sorted((p for p in built if os.access(p, os.X_OK)), key=lambda p: p.stat().st_mtime, reverse=True)
    found = os.environ.get("MIOS_GATE_BIN") or (str(built[0]) if built else "")
    if not found or not os.access(found, os.X_OK):
        raise CannotRun("mios-gate is not built -- cd src/mios-rs && cargo build -p mios-gate")
    return found


def at(cfg, dotted):
    for key in dotted.split("."):
        cfg = cfg[key]
    return cfg


class Tree:
    """The SSOT text, what it says, and the edits a plant makes to it."""

    def __init__(self, text):
        self.text = text
        self.cfg = tomllib.loads(text)
        self.shared = [k for k, v in at(self.cfg, SHARED).items() if isinstance(v, dict)]
        table = at(self.cfg, TABLE)
        self.names, self.modes, self.pending = table["names"], table["modes"], table["pending"]

    def record(self, table, name, name_key):
        """The key of the record of `table` that belongs to `name`, as the gate finds it."""
        for key, rec in at(self.cfg, table).items():
            if isinstance(rec, dict) and (rec.get(name_key) == name if name_key else key == name):
                return key
        return None

    def mode(self, **want):
        """The one mode that has (True) or lacks (False) each named field."""
        found = [m for m, t in self.modes.items() if all((k in t) == v for k, v in want.items())]
        if len(found) != 1:
            raise CannotRun(f"[{TABLE}.modes] has {len(found)} modes with {want}, the plant needs one")
        return found[0]

    def first(self, what, names):
        for name in names:
            return name
        raise CannotRun(f"the SSOT has no {what} to plant on")

    def section(self, header):
        start = self.text.index(f"\n[{header}]\n") + 1
        end = self.text.find("\n[", start + 1)
        return start, len(self.text) if end < 0 else end + 1

    def edit(self, header, pattern, replacement):
        start, end = self.section(header)
        body, count = re.subn(pattern, replacement, self.text[start:end], count=1, flags=re.M)
        if count != 1:
            raise CannotRun(f"[{header}] has no line matching {pattern}")
        return self.text[:start] + body + self.text[end:]

    def set_mode(self, name, mode):
        return self.edit(f"{TABLE}.names", rf"^{re.escape(name)}[ \t]*=.*$", f'{name} = "{mode}"')

    def set_pending(self, names):
        return self.edit(TABLE, r"^pending[ \t]*=.*$", "pending = " + json.dumps(names))


# Each plant returns (the changed SSOT text, the words the gate must use to name it).
def uncovered_name(t):
    name = t.first("shared name with a mode", (n for n in t.shared if n in t.names))
    return t.edit(f"{TABLE}.names", rf"^{re.escape(name)}[ \t]*=.*\n", ""), [f"svc:{name}", "no availability mode"]


def undefined_mode(t):
    name = t.first("shared name with a mode", (n for n in t.shared if n in t.names))
    return t.set_mode(name, PLANTED), [f"svc:{name}", PLANTED]


def _without_record(t, mode):
    spec = t.modes[mode]
    name = t.first(f"shared name without a [{spec['record']}] record",
                   (n for n in t.shared if t.names.get(n) != mode and not t.record(spec["record"], n, spec.get("name_key"))))
    return t.set_mode(name, mode), [f"svc:{name}", f"is {mode}", f"no [{spec['record']}] record"]


def replicas_no_record(t):
    return _without_record(t, t.mode(record=True, replicas_key=True))


def pinned_no_record(t):
    return _without_record(t, t.mode(record=True, replicas_key=False))


def replicas_at_floor(t):
    mode = t.mode(record=True, replicas_key=True)
    spec = t.modes[mode]
    name = t.first(f"{mode} name", (n for n in t.shared if t.names.get(n) == mode))
    key = t.record(spec["record"], name, spec.get("name_key"))
    replicas = at(t.cfg, spec["record"])[key][spec["replicas_key"]]
    header, _, field = spec["replicas_above"].rpartition(".")
    text = t.edit(header, rf"^({re.escape(field)}[ \t]*=[ \t]*)\d+", rf"\g<1>{replicas}")
    return text, [f"svc:{name}", f"{spec['replicas_key']} = {replicas}", f"not above {spec['replicas_above']} = {replicas}"]


def per_blade_with_workload(t):
    mode = t.mode(no_record=True)
    spec = t.modes[mode]
    name = t.first(f"shared name with a [{spec['no_record']}] record",
                   (n for n in t.shared if t.names.get(n) != mode and t.record(spec["no_record"], n, spec.get("name_key"))))
    key = t.record(spec["no_record"], name, spec.get("name_key"))
    return t.set_mode(name, mode), [f"svc:{name}", f"is {mode}", f"[{spec['no_record']}.{key}] is a record for it"]


def stale_pending(t):
    name = t.first("delivered shared name", (n for n in t.shared if n in t.names and n not in t.pending))
    return t.set_pending(t.pending + [name]), [f"pending entry {name}", "no longer needed"]


def undelivered_not_pending(t):
    name = t.first("pending name", t.pending)
    return t.set_pending([n for n in t.pending if n != name]), [f"svc:{name}", "not in", "pending"]


def pending_unknown_name(t):
    return t.set_pending(t.pending + [PLANTED]), [f"pending entry {PLANTED}", "no longer needed"]


def mode_for_unknown_name(t):
    mode = t.first("mode", t.modes)
    start, _ = t.section(f"{TABLE}.names")
    cut = t.text.index("\n", start) + 1
    return t.text[:cut] + f'{PLANTED} = "{mode}"\n' + t.text[cut:], [f"names].{PLANTED}", f"not a [{SHARED}] name"]


PLANTS = {
    "uncovered-name": uncovered_name,
    "undefined-mode": undefined_mode,
    "replicas-no-record": replicas_no_record,
    "replicas-at-floor": replicas_at_floor,
    "pinned-no-record": pinned_no_record,
    "per-blade-with-workload": per_blade_with_workload,
    "stale-pending": stale_pending,
    "undelivered-not-pending": undelivered_not_pending,
    "pending-unknown-name": pending_unknown_name,
    "mode-for-unknown-name": mode_for_unknown_name,
}


def run_gate(text):
    with tempfile.TemporaryDirectory(prefix="mios-shared-address-ha-") as root:
        target = Path(root) / SSOT
        target.parent.mkdir(parents=True)
        target.write_text(text, encoding="utf-8")
        r = subprocess.run([gate_bin(), CHECK, "--root", root], capture_output=True, text=True, check=False)
    return r.returncode, r.stdout + r.stderr


def plant(name, clean):
    """-> (exit code for this script, the gate's output, the words it had to say)."""
    text, words = PLANTS[name](Tree(clean))
    if text == clean:
        raise CannotRun(f"plant {name} changed nothing")
    tomllib.loads(text)
    code, out = run_gate(text)
    named = any(all(w in line for w in words) for line in out.splitlines())
    return (1 if code == 1 and named else 3), out, words


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--plant", choices=sorted(PLANTS))
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print("\n".join(PLANTS))
        return 0
    clean = (ROOT / SSOT).read_text(encoding="utf-8")
    try:
        if args.plant:
            code, out, words = plant(args.plant, clean)
            sys.stdout.write(out)
            if code != 1:
                print(f"plant {args.plant}: the gate did not fail naming {words}", file=sys.stderr)
            return code
        code, out = run_gate(clean)
        sys.stdout.write(out)
        failed = [] if code == 0 else [f"clean tree: gate exit {code}"]
        tree = Tree(clean)
        if set(tree.names) != set(tree.shared):
            failed.append("clean tree: the names with a mode are not the shared names")
        for name in PLANTS:
            code, out, words = plant(name, clean)
            print(f"{'ok  ' if code == 1 else 'FAIL'} plant {name}: {' ... '.join(words)}")
            if code != 1:
                failed.append(f"plant {name}: the gate did not fail naming {words}\n{out}")
        if (ROOT / SSOT).read_text(encoding="utf-8") != clean:
            failed.append("the checkout's mios.toml changed")
    except CannotRun as why:
        print(f"cannot run: {why}", file=sys.stderr)
        return 2
    for line in failed:
        print(line, file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
