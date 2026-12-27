#!/usr/bin/env python3
# AI-hint: Compares two rootfs trees from one commit and names the FIRST divergent path (reproducibility gate, task_1606).
# AI-related: usr/share/mios/mios.toml, tests/test-task-1606-rebuild-compare-digest-gate.py
"""Usage: mios-repro-compare.py ROOT_A ROOT_B [--toml FILE]. Exit 0 identical, 1 diverged, 2 usage."""
import fnmatch, hashlib, os, stat, sys

try:
    import tomllib
except ImportError:  # pragma: no cover
    tomllib = None


def load_cfg(toml_path):
    cfg = {"ignore": [], "compare_mtime": True}
    if toml_path and tomllib and os.path.isfile(toml_path):
        with open(toml_path, "rb") as f:
            cfg.update(tomllib.load(f).get("repro_gate", {}))
    return cfg


def entry(path, mtime):
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode):
        return ("symlink", os.readlink(path), st.st_mode & 0o7777, st.st_mtime_ns if mtime else 0)
    if stat.S_ISREG(st.st_mode):
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for blk in iter(lambda: f.read(1 << 20), b""):
                h.update(blk)
        return ("file", h.hexdigest(), st.st_mode & 0o7777, st.st_mtime_ns if mtime else 0)
    return ("dir" if stat.S_ISDIR(st.st_mode) else "special", "", st.st_mode & 0o7777, 0)


def listing(root, ignore, mtime):
    out = {}
    for d, dirs, files in os.walk(root):
        dirs.sort()
        for n in dirs + files:
            full = os.path.join(d, n)
            rel = os.path.relpath(full, root)
            if any(fnmatch.fnmatchcase(rel, p) for p in ignore):
                continue
            out[rel] = entry(full, mtime)
    return out


def first_divergence(a, b, ignore=(), mtime=True):
    la, lb = listing(a, ignore, mtime), listing(b, ignore, mtime)
    for rel in sorted(set(la) | set(lb)):
        if rel not in lb:
            return rel, "only in first build"
        if rel not in la:
            return rel, "only in second build"
        if la[rel] != lb[rel]:
            x, y = la[rel], lb[rel]
            what = [n for n, p, q in zip(("type", "content", "mode", "mtime"), x, y) if p != q]
            return rel, "differs in " + "/".join(what)
    return None


def main(argv):
    args = [x for x in argv if not x.startswith("--")]
    toml = None
    if "--toml" in argv:
        i = argv.index("--toml")
        toml = argv[i + 1]
        args = [x for x in args if x != toml]
    if len(args) != 2 or not all(os.path.isdir(x) for x in args):
        print("usage: mios-repro-compare.py ROOT_A ROOT_B [--toml FILE]", file=sys.stderr)
        return 2
    cfg = load_cfg(toml)
    r = first_divergence(args[0], args[1], cfg["ignore"], cfg["compare_mtime"])
    if r is None:
        print("reproducible: the two trees are identical")
        return 0
    print(f"NOT REPRODUCIBLE: first divergent path: /{r[0]} ({r[1]})")
    print("  help: a build phase embedded a timestamp, hostname, build path or random ordering here")
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
