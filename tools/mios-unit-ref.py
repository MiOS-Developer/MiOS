#!/usr/bin/env python3
# AI-hint: Python reference renderer for [units.*]; the rollback twin of the compiled mios-unit-gen projection (project_units / write_projection), selected per unit family by automation/33-generate-quadlets.sh from [migration].
# AI-doc: usr/share/doc/mios/manual/mios.md
# AI-related: tools/native/mios-unit-gen/src/lib.rs, automation/33-generate-quadlets.sh, usr/share/mios/mios.toml
"""mios-unit-ref: reference twin of `mios-unit-gen --write` for system units.

Subcommands (root = $MIOS_ROOT or --root, default: two levels above this file):
  plan                     print "<family> rust|python" per family, from [migration]
  render --out DIR         render every [units.*] entry to DIR/<name> (tracked projection)
  list                     print the declared unit names

Byte-identity contract: the output equals the compiled generator's tracked
projection (port/network placeholders stay for the bake renderer). A
placeholder that names no single SSOT value is refused (exit 3) rather than
guessed, so a family that needs it cannot be flipped to python.
"""
import argparse
import os
import sys
import tomllib

FAMILIES = ("service", "timer", "socket", "path", "mount", "slice", "target")
BAKE_PREFIXES = ("MIOS_PORTS_", "MIOS_PORT_", "MIOS_NETWORK_")
OWNED_PREFIXES = BAKE_PREFIXES + (
    "MIOS_AI_ENGINE_POLICY_",
    "MIOS_LLAMACPP_DISTRIBUTED_",
    "MIOS_LLAMACPP_SHARING_",
)


class Unrenderable(Exception):
    pass


def family_of(name):
    """Family = suffix of the unit (a drop-in follows the unit it extends)."""
    unit = name.split("/", 1)[0]
    if unit.endswith(".d"):
        unit = unit[:-2]
    suffix = unit.rsplit(".", 1)[-1]
    return suffix if suffix in FAMILIES else "other"


def plan(ssot):
    """{family: 'rust'|'python'}. use_rust_unit_gen=false is the master
    rollback (every family python); otherwise [migration.unit_families].<plural>
    = false flips that one family."""
    mig = ssot.get("migration", {})
    master = mig.get("use_rust_unit_gen", True) is not False
    fam = mig.get("unit_families", {})
    return {f: "rust" if master and fam.get(f + "s", True) is not False else "python"
            for f in FAMILIES + ("other",)}


def _int_lookup(table, *path):
    cur = table
    for p in path:
        if not isinstance(cur, dict) or p not in cur:
            return None
        cur = cur[p]
    return cur if isinstance(cur, int) and not isinstance(cur, bool) else None


def _lookup(ssot, name):
    if name.startswith("MIOS_AI_ENGINE_POLICY_"):
        v = _int_lookup(ssot, "ai", "engine_policy", name[22:].lower())
        return str(v) if v is not None and v > 0 else None
    for prefix, table in (("MIOS_LLAMACPP_DISTRIBUTED_", "distributed"),
                          ("MIOS_LLAMACPP_SHARING_", "sharing")):
        if name.startswith(prefix):
            v = _int_lookup(ssot, "llamacpp", table, name[len(prefix):].lower())
            return str(v) if v is not None and v > 0 else None
    if name == "MIOS_REMOTE_RDP_OPERATOR_UID":
        v = _int_lookup(ssot, "remote", "rdp", "operator_uid")
        return str(v) if v is not None and 0 < v < 2**32 - 1 else None
    if name == "MIOS_IDENTITY_USERNAME":
        u = ssot.get("identity", {}).get("username")
        if isinstance(u, str) and u.strip() and not any(ord(c) < 32 or ord(c) == 127 for c in u):
            return u
        return None
    if name.startswith(OWNED_PREFIXES) or not name.startswith("MIOS_"):
        return None  # bake mode: ports/network stay as written
    found = list(_named(ssot, name[5:].lower()))
    return found[0] if len(found) == 1 and found[0] and "${" not in found[0] else None


def _named(table, name):
    """Every text or number whose path, joined with _, is `name`."""
    for key, value in table.items():
        key = key.lower().replace("-", "_")
        if isinstance(value, dict):
            if name.startswith(key + "_"):
                yield from _named(value, name[len(key) + 1:])
        elif key == name and isinstance(value, (str, int)) and not isinstance(value, bool):
            yield str(value)


def with_base(sections, bases):
    """The unit with its [unit_bases] directives: `base` puts them after the
    description, `extends` fills each "@base" in place and appends the rest."""
    sections = dict(sections)
    base, ext = sections.pop("base", None), sections.pop("extends", None)
    for want in (base, ext):
        if want is not None and want not in bases:
            raise Unrenderable(f"unknown unit base {want}")
    for sec, kv in bases.get(base, {}).items():
        own = sections.get(sec, {})
        lead = {k: v for k, v in own.items() if k in ("Description", "Documentation", "comment")}
        shared = {k: v for k, v in kv.items() if k not in own}
        sections[sec] = {**lead, **shared, **{k: v for k, v in own.items() if k not in lead}}
    for sec, kv in bases.get(ext, {}).items():
        own = {k: kv.get(k, v) if v == "@base" else v for k, v in sections.get(sec, {}).items()}
        have = {k.split("#")[0] for k in own}
        sections[sec] = {**own, **{k: v for k, v in kv.items()
                                   if k.split("#")[0] not in have and not k.startswith("comment")}}
    for sec, table in sections.items():
        if isinstance(table, dict) and "@base" in table.values():
            raise Unrenderable(f"[{sec}] has an @base without a matching base")
    return sections


def resolve(key, value, ssot):
    exec_key = key.startswith("Exec")
    out = []
    rest = value
    while True:
        start = rest.find("${")
        if start < 0:
            break
        end = rest.find("}", start)
        if end < 0:
            break
        placeholder = rest[start:end + 1]
        if rest[:start].endswith("$"):
            out.append(rest[:end + 1])
            rest = rest[end + 1:]
            continue
        inner = placeholder[2:-1]
        name, sep, _ = inner.partition(":-")
        has_default = bool(sep)
        out.append(rest[:start])
        resolved = None
        if has_default or not exec_key:
            resolved = _lookup(ssot, name)
            if resolved is None and not name.startswith(OWNED_PREFIXES) \
                    and name not in ("MIOS_REMOTE_RDP_OPERATOR_UID", "MIOS_IDENTITY_USERNAME"):
                raise Unrenderable(f"{placeholder} names no single value in mios.toml")
        out.append(resolved if resolved is not None else placeholder)
        rest = rest[end + 1:]
    out.append(rest)
    return "".join(out)


def _rank(sec):
    low = sec.lower()
    if low == "unit":
        return 0
    if low in ("service", "path", "timer", "socket", "mount", "automount", "swap", "slice", "scope"):
        return 1
    if low == "install":
        return 2
    return 3


def _directive(key):
    name, sep, n = key.rpartition("#")
    return name if sep and name and n and n.isascii() and n.isdigit() else key


def _block(out, text):
    out.append(text if text.endswith("\n") else text + "\n")


def render_unit(sections, ssot):
    out = []
    cur = lambda: "".join(out)
    if isinstance(sections.get("comment"), str):
        _block(out, sections["comment"])
    for sec in sorted((k for k in sections if k != "comment"), key=lambda k: (_rank(k), k)):
        table = sections[sec]
        if not isinstance(table, dict):
            continue
        body = cur()
        if body and not body.endswith("\n\n"):
            out.append("\n")
        if isinstance(table.get("comment"), str):
            _block(out, table["comment"])
        out.append(f"[{sec}]\n")
        for k, v in table.items():
            if k == "comment":
                continue
            if k.startswith("comment") and isinstance(v, str):
                _block(out, v)
                continue
            k = _directive(k)
            if isinstance(v, str):
                out.append(f"{k}={resolve(k, v, ssot)}\n")
            elif isinstance(v, list):
                for item in v:
                    if isinstance(item, str):
                        out.append(f"{k}={resolve(k, item, ssot)}\n")
            elif isinstance(v, bool):
                out.append(f"{k}={'yes' if v else 'no'}\n")
            elif isinstance(v, int):
                out.append(f"{k}={v}\n")
    return cur()


def render_all(ssot, families=None):
    """({name: body}, {name: reason}) for the units in `families` (None = all)."""
    rendered, refused = {}, {}
    for name, sections in ssot.get("units", {}).items():
        if not isinstance(sections, dict) or (families is not None and family_of(name) not in families):
            continue
        try:
            body = render_unit(with_base(sections, ssot.get("unit_bases", {})), ssot)
        except Unrenderable as e:
            refused[name] = str(e)
            continue
        if body:
            rendered[name] = body if body.endswith("\n") else body + "\n"
    return rendered, refused


def load(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="mios-unit-ref")
    ap.add_argument("cmd", choices=("plan", "render", "list"))
    ap.add_argument("--root", default=os.environ.get("MIOS_ROOT") or
                    os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    ap.add_argument("--out")
    ap.add_argument("--families", help="comma list; render/list only these families")
    a = ap.parse_args(argv)
    ssot = load(a.root)
    if a.cmd == "plan":
        for f, how in plan(ssot).items():
            print(f, how)
        return 0
    fams = set(a.families.split(",")) if a.families else None
    rendered, refused = render_all(ssot, fams)
    for name, why in refused.items():
        print(f"mios-unit-ref: refusing to guess {name}: {why}", file=sys.stderr)
    if a.cmd == "list":
        print("\n".join(rendered))
        return 3 if refused else 0
    if not a.out:
        print("mios-unit-ref: render needs --out DIR", file=sys.stderr)
        return 2
    register = set(ssot.get("unit_projection", {}).get("drift", []))
    for name, body in rendered.items():
        if name in register or name.startswith("/") or ".." in name:
            continue  # the same skips write_projection makes
        path = os.path.join(a.out, name)
        if os.path.exists(path) and open(path, encoding="utf-8", newline="").read() == body:
            continue
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="") as fh:
            fh.write(body)
    return 3 if refused else 0


if __name__ == "__main__":
    sys.exit(main())
