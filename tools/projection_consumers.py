# AI-hint: Law 8 consumer leg -- runs the validator each [laws.projection_registry] row names on that row's rendered output; driven only by the SSOT tables.
# AI-related: usr/share/mios/mios.toml [laws.projection_registry.consumers], tools/drift-checks.py check_projection_registry
"""Run each registry row's consumer validator and return findings naming the row."""
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib


def _files(root, pattern):
    hits = sorted(glob.glob(os.path.join(root, pattern)))
    return [h for h in hits if os.path.exists(h)]


def _enum_walk(node, key, allowed, where, out, skip=()):
    if isinstance(node, dict):
        v = node.get(key)
        if isinstance(v, str) and v not in allowed:
            out.append(f"{where}: {key}={v!r} is not one of {sorted(allowed)}")
        for k, child in node.items():
            if k not in skip:
                _enum_walk(child, key, allowed, where, out, skip)
    elif isinstance(node, list):
        for child in node:
            _enum_walk(child, key, allowed, where, out, skip)


def _ini_error(path, unique):
    """First syntax error of a section/key=value file (wsl.conf, systemd units), or None.

    Comments start with # or ;, a trailing backslash continues a value. `unique` also
    rejects a repeated section or key, which systemd allows and wsl.conf does not.
    """
    with open(path, encoding="utf-8") as f:
        lines = f.read().split("\n")
    section, seen, continued = None, set(), False
    for n, raw in enumerate(lines, 1):
        line = raw.strip()
        if continued:
            continued = line.endswith("\\")
            continue
        if not line or line[0] in "#;":
            continue
        if line.startswith("["):
            if not line.endswith("]") or not line[1:-1].strip() or "[" in line[1:-1] or "]" in line[1:-1]:
                return f"line {n}: malformed section header {line!r}"
            section = line[1:-1]
            if unique and ("", section) in seen:
                return f"line {n}: section [{section}] is repeated"
            seen.add(("", section))
            continue
        key, eq, _value = line.partition("=")
        key = key.strip()
        if not eq or not key or any(c.isspace() for c in key):
            return f"line {n}: neither a section, a comment nor key=value: {line!r}"
        if section is None:
            return f"line {n}: {key!r} is assigned before any [section]"
        if unique and (section, key) in seen:
            return f"line {n}: {key!r} is repeated in [{section}]"
        seen.add((section, key))
        continued = line.endswith("\\")
    return None


def _tools():
    """name -> built binary, as the drift gate resolved them (MIOS_PROJECTION_TOOLS=a=/p|b=/q)."""
    return dict(e.split("=", 1) for e in os.environ.get("MIOS_PROJECTION_TOOLS", "").split("|") if "=" in e)


def _call(root, call, at):
    """Run one [generation.sync]-shaped call with {root} = `at`: (exit code, last line), or (None, why)."""
    args = [a.replace("{root}", at) for a in call.get("args", [])]
    if call.get("script"):
        argv = [sys.executable, os.path.join(root, call["script"])] + args
    else:
        tool = call.get("tool", "")
        path = _tools().get(tool)
        if not path:
            return None, f"tool {tool!r} is not built"
        argv = [path] + args
    r = subprocess.run(argv, cwd=at, capture_output=True, text=True, timeout=300)
    return r.returncode, ((r.stderr or r.stdout).strip().splitlines() or [""])[-1]


def _scratch_root(root, rels):
    """A throwaway root where `rels` can be written without touching the tree: the
    directories leading to them are real, everything beside them links to the tree."""
    scratch = tempfile.mkdtemp(prefix="mios-projection-")
    real = {""}
    for rel in rels:
        parts = rel.split("/")[:-1]
        real.update("/".join(parts[:i]) for i in range(1, len(parts) + 1))
    for d in sorted(real, key=len):
        if d:
            os.mkdir(os.path.join(scratch, d))
        for e in os.listdir(os.path.join(root, d)):
            rel = f"{d}/{e}" if d else e
            if rel not in real and rel not in rels and e != ".git":
                os.symlink(os.path.join(root, rel), os.path.join(scratch, rel))
    return scratch


def self_checks(root, registry):
    """Run every row's `self_check` (the generator's own compare mode) and name the row it fails."""
    findings, ran = [], 0
    for s in registry.get("surfaces", []):
        key = f"{s.get('generator', '')}::{s.get('check', '')}"
        call = s.get("self_check")
        if not call:
            if s.get("check") == "check_projection_self_checks":
                findings.append(f"self-check: row '{key}' names check_projection_self_checks but carries no `self_check`")
            continue
        rc, last = _call(root, call, root)
        ran += 1
        if rc is None:
            findings.append(f"self-check: row '{key}' could not run: {last}")
        elif rc != 0:
            findings.append(f"self-check: row '{key}' ({s.get('output', '')}) exit {rc}: {last}")
    if not ran:
        findings.append("self-check: no registry row carries a `self_check` -- nothing was compared")
    return findings


def _run_one(root, spec, path):
    """Return (error_or_None, skipped_reason_or_None) for one consumer on one path."""
    kind = spec.get("kind", "")
    rel = os.path.relpath(path, root)
    try:
        if kind == "parse-json":
            with open(path, "rb") as f:
                json.load(f)
        elif kind == "parse-toml":
            with open(path, "rb") as f:
                tomllib.load(f)
        elif kind == "json-enum":
            with open(path, "rb") as f:
                doc = json.load(f)
            bad = []
            for key, allowed in spec.get("enums", {}).items():
                _enum_walk(doc, key, set(allowed), rel, bad, spec.get("skip", []))
            if bad:
                return "; ".join(bad), None
        elif kind == "parse-yaml":
            # Kubernetes manifests: every document parses and says what it is. The API
            # server is the real consumer and a gate never reaches one, so this is the
            # part of its reading that needs no cluster.
            import yaml
            with open(path, encoding="utf-8") as f:
                docs = [d for d in yaml.safe_load_all(f) if d is not None]
            if not docs:
                return f"{rel}: no YAML document", None
            for i, d in enumerate(docs):
                missing = [k for k in spec.get("require", []) if not (isinstance(d, dict) and d.get(k))]
                if missing:
                    return f"{rel}: document {i + 1} has no {', '.join(missing)}", None
        elif kind == "parse-ini":
            err = _ini_error(path, spec.get("unique", False))
            if err:
                return f"{rel}: {err}", None
        elif kind == "html-json-block":
            # A page that carries its data as <script type="application/json"> blocks or as
            # <script data-ssot> `window.X = <JSON>;` blocks: each must parse, and at least one
            # must be present (the page reads nothing else).
            with open(path, encoding="utf-8") as f:
                html = f.read()
            blocks = re.findall(r'<script type="application/json"[^>]*>(.*?)</script>', html, re.S)
            blocks += re.findall(r'<script[^>]*\bdata-ssot\b[^>]*>\s*window\.\w+\s*=\s*(.*?);\s*</script>', html, re.S)
            if not blocks:
                return f"{rel}: no JSON data block (application/json or data-ssot)", None
            for b in blocks:
                json.loads(b)
        elif kind == "exec":
            argv = list(spec.get("argv", []))
            if not argv or shutil.which(argv[0]) is None and not os.path.exists(argv[0]):
                return None, f"validator {argv[:1]} is not installed"
            argv = [a.replace("{file}", path).replace("{dir}", path) for a in argv]
            env = dict(os.environ)
            for k, v in spec.get("env", {}).items():
                env[k] = v.replace("{file}", path).replace("{dir}", path)
            r = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=120)
            if r.returncode != 0:
                tail = (r.stderr or r.stdout).strip().splitlines()[-3:]
                return f"{rel}: {argv[0]} exit {r.returncode}: {' | '.join(tail)}", None
        else:
            return f"consumer kind {kind!r} is not implemented", None
    except (OSError, ValueError, subprocess.SubprocessError) as e:
        return f"{rel}: {type(e).__name__}: {e}", None
    return None, None


def check(root, registry, untracked=()):
    """Findings (list of str) and notes (skips) for a parsed [laws.projection_registry].

    `untracked` is the SSOT's list of files the build renders and git ignores. Such a
    file is rendered afresh into a scratch root by the row's `render` call and the
    consumer reads that; what happens to lie on disk is never trusted, so a fresh
    clone and a synced tree get the same verdict.
    """
    consumers = registry.get("consumers", {})
    exempt = set(registry.get("consumer_exempt", []))
    findings, notes = [], []
    max_ex = registry.get("max_consumer_exempt")
    if not isinstance(max_ex, int):
        findings.append("[laws.projection_registry].max_consumer_exempt is absent")
    elif len(exempt) > max_ex:
        findings.append(f"{len(exempt)} consumer-exempt row(s) against a ceiling of {max_ex} -- the list only shrinks")
    rows = {}
    for s in registry.get("surfaces", []):
        rows.setdefault(f"{s.get('generator', '')}::{s.get('check', '')}", []).append(s)
    for s in registry.get("surfaces", []):
        key = f"{s.get('generator', '')}::{s.get('check', '')}"
        name = s.get("consumer", "")
        if not name:
            if key not in exempt:
                findings.append(f"consumer: row '{key}' names no `consumer` and is not in consumer_exempt")
            continue
        if key in exempt and all(r.get("consumer") for r in rows[key]):
            findings.append(f"consumer: row '{key}' declares a consumer but is still in consumer_exempt -- drop it")
        spec = consumers.get(name)
        if spec is None:
            findings.append(f"consumer: row '{key}' names consumer '{name}', which is not in [laws.projection_registry.consumers]")
            continue
        paths = s.get("consumer_paths", [])
        if not paths:
            findings.append(f"consumer: row '{key}' (consumer '{name}') lists no consumer_paths")
            continue
        if spec.get("kind") == "empty-set":
            # An assertion, not an exemption: the row projects nothing today, and the
            # first file that appears fails here until the row names what reads it.
            for pat in paths:
                for f in _files(root, pat):
                    findings.append(
                        f"consumer: row '{key}' is declared empty but {os.path.relpath(f, root)} exists"
                        " -- name the consumer that reads it"
                    )
            continue
        for pat in paths:
            if pat in untracked:
                if not s.get("render"):
                    findings.append(f"consumer: row '{key}' path '{pat}' is rendered and untracked but the row has no `render` call")
                    continue
                scratch = _scratch_root(root, [pat])
                try:
                    rc, last = _call(root, s["render"], scratch)
                    fresh = os.path.join(scratch, pat)
                    if rc is None:
                        findings.append(f"consumer: row '{key}' could not render '{pat}': {last}")
                    elif rc != 0 or not os.path.isfile(fresh) or os.path.islink(fresh):
                        findings.append(f"consumer: row '{key}' render of '{pat}' failed (exit {rc}): {last}")
                    else:
                        err, skip = _run_one(scratch, spec, fresh)
                        if err:
                            findings.append(f"consumer '{name}' rejected row '{key}' fresh rendering {err}")
                        if skip:
                            notes.append(f"consumer '{name}' skipped for row '{key}': {skip}")
                finally:
                    shutil.rmtree(scratch, ignore_errors=True)
                continue
            files = _files(root, pat)
            if not files:
                findings.append(f"consumer: row '{key}' path '{pat}' matches nothing on disk")
            for f in files:
                err, skip = _run_one(root, spec, f)
                if err:
                    findings.append(f"consumer '{name}' rejected row '{key}' output {err}")
                if skip:
                    notes.append(f"consumer '{name}' skipped for row '{key}': {skip}")
                    break
    return findings, notes


def main(argv):
    root = os.environ.get("MIOS_DRIFT_ROOT", ".")
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as f:
        registry = tomllib.load(f).get("laws", {}).get("projection_registry", {})
    if argv[1:] == ["tools"]:
        calls = [s.get(k) for s in registry.get("surfaces", []) for k in ("self_check", "render")]
        print("\n".join(sorted({c["tool"] for c in calls if c and c.get("tool")})))
        return 0
    if argv[1:] == ["self-checks"]:
        findings = self_checks(root, registry)
        for f in findings:
            sys.stderr.write(f"    {f}\n")
        return 1 if findings else 0
    sys.stderr.write("usage: projection_consumers.py tools | self-checks\n")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
