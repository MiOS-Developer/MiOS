# AI-hint: Law 8 consumer leg -- runs the validator each [laws.projection_registry] row names on that row's rendered output; driven only by the SSOT tables.
# AI-related: usr/share/mios/mios.toml [laws.projection_registry.consumers], tools/drift-checks.py check_projection_registry
"""Run each registry row's consumer validator and return findings naming the row."""
import glob
import json
import os
import re
import shutil
import subprocess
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


def check(root, registry):
    """Findings (list of str) and notes (skips) for a parsed [laws.projection_registry]."""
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
        for pat in paths:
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
