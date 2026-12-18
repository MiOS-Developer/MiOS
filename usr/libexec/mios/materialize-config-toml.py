#!/usr/bin/env python3
# AI-hint: Materializes mios.toml from the PostgreSQL SSOT tables (config_kv, verb, domain_verb, package_set): stdout projection, validated atomic replace (--output) and artifact drift gate (--check).
# AI-related: usr/libexec/mios/seed-db-config.py, usr/share/mios/mios.toml, usr/share/mios/postgres/schema-init.sql, tools/drift-checks.py
# AI-functions: escape_toml_key, format_toml_value, emit_toml, parse_layer_arg, deep_merge, verb_columns, materialize_from_db, materialize_fallback, carry_secrets, diff_paths, validate_toml, write_atomic, main

from __future__ import annotations

import argparse
import contextlib
import importlib.util
import json
import logging
import math
import os
import re
import stat
import sys
import tempfile

if hasattr(sys.stdout, "reconfigure"):
    try:
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    except Exception:
        pass

_HERE = os.path.dirname(os.path.abspath(__file__))
# Check both repo-relative and FHS locations for mios library
for _cand in (
    os.path.normpath(os.path.join(_HERE, "..", "..", "lib", "mios")),
    os.path.normpath(os.path.join(_HERE, "..", "..", "..", "usr", "lib", "mios")),
    "/usr/lib/mios",
):
    if os.path.isdir(_cand) and _cand not in sys.path:
        sys.path.insert(0, _cand)

from mios_db_login import login as get_pg_config, url  # noqa: E402

logging.basicConfig(level=logging.INFO, format="[materialize-config-toml] %(levelname)s: %(message)s")
log = logging.getLogger("materialize-config-toml")

# Exit statuses of --output / --check.
EXIT_OK = 0
EXIT_DRIFT = 1      # --check: the artifact differs from the database; also any hard error
EXIT_DEGRADED = 2   # the database is unreachable, so the artifact was left untouched

LAYER_MAP = {
    "0": 0, "vendor": 0,
    "1": 1, "host": 1, "admin": 1, "profile": 1,
    "2": 2, "user": 2,
    "3": 3, "machine": 3,
}

# Last-resort [packages.dev_overlay].sections when neither the database nor the vendor
# file carries one (best-effort mode only; --output/--check never use it).
_DEV_OVERLAY_SECTIONS = [
    "base", "security", "utils", "build-toolchain", "containers",
    "cockpit", "storage", "virt", "gpu-mesa", "gpu-nvidia",
    "gpu-amd-compute", "gpu-intel-compute", "gnome-flatpak-runtime",
    "ai", "sbom-tools", "self-build", "network-discovery", "updater",
    "cockpit-plugins-build", "k3s-selinux-build", "uki", "docgen",
]

# verb-table columns in the order the seeder writes and this script reads them.
_VERB_COLUMNS = (
    "sig", "desc", "tier", "permission", "cmd", "params", "section", "examples",
    "model_name", "hidden", "aliases", "conflict_group", "parallel_limit", "max_result_chars",
)
_VERB_JSON_COLUMNS = ("params", "examples", "aliases")

_BARE_KEY = re.compile(r"^[A-Za-z0-9_-]+$")
_TOML_ESCAPES = {"\\": "\\\\", '"': '\\"', "\b": "\\b", "\t": "\\t", "\n": "\\n", "\f": "\\f", "\r": "\\r"}

def parse_layer_arg(arg: str | int | None) -> int | None:
    if arg is None:
        return None
    val_str = str(arg).strip().lower()
    if val_str in LAYER_MAP:
        return LAYER_MAP[val_str]
    try:
        return int(val_str)
    except ValueError:
        raise ValueError(f"Unrecognized layer argument: {arg}")

def _toml_string(text: str) -> str:
    """A TOML basic string: every character TOML forbids raw is escaped."""
    out = []
    for ch in text:
        if ch in _TOML_ESCAPES:
            out.append(_TOML_ESCAPES[ch])
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append(f"\\u{ord(ch):04X}")
        else:
            out.append(ch)
    return '"' + "".join(out) + '"'

def escape_toml_key(k: str) -> str:
    k_str = str(k)
    if _BARE_KEY.match(k_str):
        return k_str
    return _toml_string(k_str)

def format_toml_value(val: any) -> str:
    if isinstance(val, bool):
        return "true" if val else "false"
    elif isinstance(val, int):
        return str(val)
    elif isinstance(val, float):
        if math.isnan(val):
            return "nan"
        if math.isinf(val):
            return "inf" if val > 0 else "-inf"
        return repr(val)
    elif isinstance(val, str):
        return _toml_string(val)
    elif isinstance(val, (list, tuple)):
        return "[" + ", ".join(format_toml_value(x) for x in val) + "]"
    elif isinstance(val, dict):
        items = [f"{escape_toml_key(k)} = {format_toml_value(v)}"
                 for k, v in sorted(val.items()) if v is not None]
        return "{" + ", ".join(items) + "}"
    # TOML has no null and no way to write an arbitrary object; printing str(val)
    # (as this function once did) produced a file that no longer parsed.
    raise TypeError(f"value of type {type(val).__name__} has no TOML form")

def deep_merge(dst: dict, src: dict) -> dict:
    """Recursively merge src into dst. Non-empty scalars/lists overwrite;
    an empty string never overrides a non-empty value below it (the mios.toml overlay rule)."""
    for k, v in src.items():
        if isinstance(v, dict) and isinstance(dst.get(k), dict):
            deep_merge(dst[k], v)
        elif isinstance(v, str) and v == "" and dst.get(k) not in (None, ""):
            continue
        else:
            dst[k] = v
    return dst

def _vendor() -> dict:
    """The vendor mios.toml, or {} when the file SSOT is out of reach."""
    try:
        import mios_toml
        data = mios_toml.load_vendor()
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}

def emit_toml(config_by_scope: dict, canonical_sections: list | None = None) -> str:
    """TOML text for `config_by_scope`. Tables follow `canonical_sections` (default: the
    vendor file's order), then name order; keys inside a table are sorted. Pass [] for
    output that depends on the data alone. A key whose value is None is omitted."""
    if canonical_sections is None:
        canonical_sections = list(_vendor().keys())

    def section_sort_key(sc: str):
        try:
            return (0, canonical_sections.index(sc))
        except ValueError:
            return (1, sc)

    all_scopes = sorted(config_by_scope.keys(), key=section_sort_key)
    out: list[str] = []

    def emit_table(parts: list[str], obj: dict):
        scalars = {k: v for k, v in sorted(obj.items()) if not isinstance(v, dict) and v is not None}
        sub_dicts = {k: v for k, v in sorted(obj.items()) if isinstance(v, dict)}

        if scalars or (not scalars and not sub_dicts):
            header = ".".join(escape_toml_key(p) for p in parts)
            out.append(f"[{header}]")
            for k, v in scalars.items():
                out.append(f"{escape_toml_key(k)} = {format_toml_value(v)}")
            out.append("")

        for k, v in sub_dicts.items():
            emit_table(parts + [k], v)

    for scope in all_scopes:
        scope_data = config_by_scope[scope]
        if isinstance(scope_data, dict):
            emit_table([scope], scope_data)

    return "\n".join(out).strip() + "\n"

def _decode(value):
    """A jsonb column as Python: psycopg already decodes it, a text cast does not."""
    if isinstance(value, str):
        try:
            return json.loads(value)
        except Exception:
            return value
    return value

def verb_columns(entry: dict, defaults: dict) -> dict:
    """The verb-table row seed-db-config.py derives from one [verbs.<name>] table. A column
    that still equals this projection was not edited in the database, so the table as it
    was written (which keys were spelled out, which were left to [verbs._defaults]) stands."""
    merged = dict(defaults)
    merged.update(entry)
    cmd = merged.get("cmd")
    return {
        "sig": str(merged.get("sig", "")),
        "desc": str(merged.get("desc", "")),
        "tier": str(merged.get("tier", "common")),
        "permission": str(merged.get("permission", "read")),
        "cmd": None if cmd is None else str(cmd),
        "params": merged.get("params") or {},
        "section": merged.get("section"),
        "examples": merged.get("examples"),
        "model_name": merged.get("model_name"),
        "hidden": bool(merged.get("hidden", False)),
        "aliases": merged.get("hidden_aliases") or merged.get("aliases"),
        "conflict_group": merged.get("conflict_group"),
        "parallel_limit": int(merged.get("parallel_limit", 0)),
        "max_result_chars": int(merged.get("max_result_chars", 0)),
    }

def _verb_from_row(row: dict, defaults: dict) -> dict:
    """A [verbs.<name>] table from the verb row alone (no config_kv projection of it)."""
    vcfg: dict[str, any] = {}
    if row["sig"]:
        vcfg["sig"] = row["sig"]
    if row["desc"]:
        vcfg["desc"] = row["desc"]
    if row["section"]:
        vcfg["section"] = row["section"]
    if row["examples"]:
        vcfg["examples"] = row["examples"]
    if row["tier"] and row["tier"] != defaults.get("tier", "common"):
        vcfg["tier"] = row["tier"]
    if row["permission"] and row["permission"] != defaults.get("permission", "read"):
        vcfg["permission"] = row["permission"]
    if row["cmd"] is not None:
        vcfg["cmd"] = row["cmd"]
    if row["model_name"]:
        vcfg["model_name"] = row["model_name"]
    if row["hidden"] != defaults.get("hidden", False):
        vcfg["hidden"] = bool(row["hidden"])
    if row["aliases"]:
        vcfg["hidden_aliases"] = row["aliases"]
    if row["conflict_group"]:
        vcfg["conflict_group"] = row["conflict_group"]
    if row["parallel_limit"] != defaults.get("parallel_limit", 0):
        vcfg["parallel_limit"] = int(row["parallel_limit"])
    if row["max_result_chars"] != defaults.get("max_result_chars", 0):
        vcfg["max_result_chars"] = int(row["max_result_chars"])
    if isinstance(row["params"], dict) and row["params"]:
        vcfg["params"] = row["params"]
    return vcfg

def _verb_from_base(row: dict, base: dict, defaults: dict) -> dict:
    """The config_kv projection of a verb with every database-edited column laid over it.
    The verb table is the authority for its columns; config_kv keeps the fields it has no
    column for and the exact spelling of the ones it does."""
    seeded = verb_columns(base, defaults)
    out = dict(base)
    for column in _VERB_COLUMNS:
        value = row[column]
        if value == seeded[column] and type(value) is type(seeded[column]):
            continue
        if column == "aliases":
            key = "aliases" if "aliases" in base and "hidden_aliases" not in base else "hidden_aliases"
            if not value:
                out.pop("aliases", None)
                out.pop("hidden_aliases", None)
                continue
        else:
            key = column
        if value is None:
            out.pop(key, None)
        else:
            out[key] = value
    return out

def _query(cur, strict: bool, what: str, sql: str, params: tuple | None = None):
    """Rows of one SSOT table, or None when the query failed in best-effort mode. In strict
    mode the failure propagates: an artifact must never be assembled around a table that
    could not be read. In best-effort mode each query runs in its own savepoint, so one
    unreadable table (a role without SELECT on it) does not abort the transaction and
    take the tables read after it down too."""
    savepoint = None if strict else getattr(getattr(cur, "connection", None), "transaction", None)
    try:
        with savepoint() if callable(savepoint) else contextlib.nullcontext():
            if params is None:
                cur.execute(sql)
            else:
                cur.execute(sql, params)
            return cur.fetchall()
    except Exception as e:
        if strict:
            raise
        log.warning("Could not query %s: %s", what, e)
        return None

def materialize_from_db(conn, layer: int | None = None, merged: bool = True, strict: bool = False) -> dict:
    """The mios.toml document held by the database.

    config_kv carries every table as written (layered, lowest first). Three tables are the
    authority for what they hold and are laid over it: `verb` for the verb columns,
    `domain_verb` for [routing.domains] membership and descriptions, `package_set` for
    pkgs/enable/base_image_ref of a package set.

    strict=False (stdout, human inspection) backfills whatever the database lacks from the
    vendor file and tolerates an unreadable table. strict=True (--output/--check, the drift
    gate) reads the database only and raises on any failure."""
    with conn.cursor() as cur:
        # Request JSON text so string scalars are decoded exactly once.
        if layer is not None:
            cur.execute(
                """
                SELECT scope, key, value::text, layer FROM config_kv
                WHERE layer = %s
                ORDER BY scope, key;
                """,
                (layer,)
            )
        else:
            cur.execute(
                """
                SELECT scope, key, value::text, layer FROM config_kv
                ORDER BY layer ASC, scope ASC, key ASC;
                """
            )
        rows = cur.fetchall()

        config_by_scope: dict[str, dict] = {}
        verb_base: dict[str, any] = {}
        defaults: dict = {}

        for scope, key, value_json, _r_layer in rows:
            value_json = _decode(value_json)

            if scope == "verbs":
                if key == "_defaults":
                    value_json = _decode(value_json)
                    if isinstance(value_json, dict):
                        if merged:
                            deep_merge(defaults, value_json)
                        else:
                            defaults = value_json.copy()
                    continue
                target = verb_base
            else:
                target = config_by_scope.setdefault(scope, {})

            if merged:
                if isinstance(value_json, dict) and isinstance(target.get(key), dict):
                    deep_merge(target[key], value_json)
                elif isinstance(value_json, str) and value_json == "" and target.get(key) not in (None, ""):
                    pass  # Non-empty string not clobbered by empty string
                else:
                    target[key] = value_json
            else:
                target[key] = value_json

        vendor = {} if strict else _vendor()

        # 2. [packages]: config_kv projection with package_set laid over it.
        packages_dict: dict[str, any] = config_by_scope.get("packages") or {}
        if layer is not None:
            pkg_rows = _query(cur, strict, "package_set",
                """
                SELECT name, section, pkgs, enable, layer, base_image_ref
                FROM package_set
                WHERE layer = %s
                ORDER BY name;
                """,
                (layer,))
        else:
            pkg_rows = _query(cur, strict, "package_set",
                """
                SELECT name, section, pkgs, enable, layer, base_image_ref
                FROM package_set
                ORDER BY layer ASC, name ASC;
                """)
        for name, _sec_cat, pkgs, enable, _layer_val, base_image_ref in pkg_rows or ():
            pkgs = _decode(pkgs)
            if not isinstance(pkgs, list):
                pkgs = []
            has_base = isinstance(packages_dict.get(name), dict)
            entry: dict[str, any] = packages_dict[name] if has_base else {}

            # The seeder records an absent `enable` as true; do not invent the key for it.
            if enable is not None and ("enable" in entry or not has_base or not enable):
                entry["enable"] = bool(enable)

            if name == "dev_overlay":
                if pkgs:
                    entry["sections"] = pkgs
                elif "sections" not in entry:
                    entry["sections"] = list(_DEV_OVERLAY_SECTIONS)
            else:
                entry["pkgs"] = pkgs

            if base_image_ref:
                entry["base_image_ref"] = base_image_ref
            elif entry.get("base_image_ref"):
                del entry["base_image_ref"]

            packages_dict[name] = entry

        if not strict:
            # Best effort: restore what an unseeded or pre-projection database lacks.
            v_pkgs = vendor.get("packages") if isinstance(vendor.get("packages"), dict) else {}
            dev = packages_dict.get("dev_overlay")
            if not isinstance(dev, dict):
                packages_dict["dev_overlay"] = v_pkgs.get("dev_overlay") or {
                    "enable": True, "sections": list(_DEV_OVERLAY_SECTIONS)}
            elif "sections" not in dev and isinstance(v_pkgs.get("dev_overlay"), dict) \
                    and "sections" in v_pkgs["dev_overlay"]:
                dev["sections"] = v_pkgs["dev_overlay"]["sections"]
            for sub_name, sub_cfg in v_pkgs.items():
                if sub_name not in packages_dict:
                    packages_dict[sub_name] = sub_cfg

        if packages_dict or not strict:
            config_by_scope["packages"] = packages_dict

        # 3. [routing.domains]: domain_verb decides membership and description; the
        #    config_kv projection only supplies the written order of each verbs list.
        domain_rows = _query(cur, strict, "domain_verb",
            """
            SELECT domain, description, array_agg(verb_name ORDER BY verb_name)
            FROM domain_verb
            GROUP BY domain, description
            ORDER BY domain;
            """)
        if domain_rows is not None:
            routing = config_by_scope.get("routing")
            written = routing.get("domains") if isinstance(routing, dict) else None
            written = written if isinstance(written, dict) else {}
            members: dict[str, list] = {}
            descs: dict[str, str] = {}
            for domain, desc, verbs_list in domain_rows:
                members.setdefault(domain, []).extend(verbs_list or [])
                if desc:
                    descs[domain] = desc
            domains_out: dict[str, dict] = {}
            for domain, verbs_list in members.items():
                base = written.get(domain) if isinstance(written.get(domain), dict) else {}
                order = {v: i for i, v in enumerate(base.get("verbs") or [])}
                dom_dict = dict(base)
                if descs.get(domain):
                    dom_dict["desc"] = descs[domain]
                elif dom_dict.get("desc"):
                    del dom_dict["desc"]
                dom_dict["verbs"] = sorted(set(verbs_list), key=lambda v: (order.get(v, len(order)), v))
                domains_out[domain] = dom_dict
            if domains_out:
                config_by_scope.setdefault("routing", {})["domains"] = domains_out
            elif isinstance(routing, dict):
                routing.pop("domains", None)

        # 4. [verbs]: the verb table decides which verbs exist and what its columns hold.
        verbs_dict: dict[str, any] = {}
        if defaults:
            verbs_dict["_defaults"] = defaults

        verb_rows = _query(cur, strict, "verb table",
            """
            SELECT name, sig, desc_default, tier, permission, cmd, params,
                   section, examples, model_name, hidden, aliases,
                   conflict_group, parallel_limit, max_result_chars
            FROM verb
            ORDER BY name;
            """)
        for verb_row in verb_rows or ():
            vname = verb_row[0]
            row = dict(zip(_VERB_COLUMNS, verb_row[1:]))
            for column in _VERB_JSON_COLUMNS:
                row[column] = _decode(row[column])
            row["sig"] = row["sig"] or ""
            row["desc"] = row["desc"] or ""
            row["params"] = row["params"] if isinstance(row["params"], dict) else {}
            row["hidden"] = bool(row["hidden"])
            row["parallel_limit"] = int(row["parallel_limit"] or 0)
            row["max_result_chars"] = int(row["max_result_chars"] or 0)

            base = verb_base.get(vname)
            if isinstance(base, dict):
                verbs_dict[vname] = _verb_from_base(row, base, defaults)
            else:
                verbs_dict[vname] = _verb_from_row(row, defaults)

        if verbs_dict:
            config_by_scope["verbs"] = verbs_dict
        elif isinstance(vendor.get("verbs"), dict):
            config_by_scope["verbs"] = vendor["verbs"]

        # Best effort only: tables the database does not hold come from the vendor file.
        for sname, sdata in vendor.items():
            if sname not in config_by_scope and isinstance(sdata, dict):
                config_by_scope[sname] = sdata

    return config_by_scope

def materialize_fallback(layer: int | None = None, merged: bool = True) -> str:
    """Graceful fallback to mios_toml when Postgres is unreachable."""
    try:
        import mios_toml
    except ImportError:
        log.error("mios_toml module not available for fallback.")
        return ""

    if layer is not None and layer == 0:
        data = mios_toml.load_vendor()
    elif layer is not None and layer != 0:
        # Load specific layer if available
        vendor, vendor_d, host, host_d, user, user_d = mios_toml._tier_dirs()
        tier_map = {0: vendor, 1: host, 2: user}
        target_path = tier_map.get(layer)
        if target_path and os.path.isfile(target_path):
            data = mios_toml._load_one(target_path)
        else:
            data = mios_toml.load_merged()
    else:
        data = mios_toml.load_merged()

    return emit_toml(data)

def _tomllib():
    try:
        import tomllib
    except ImportError:  # pragma: no cover - Python < 3.11
        import tomli as tomllib
    return tomllib

def _secret_paths(data: dict) -> set:
    """Dotted [security.secret_keys] leaves of `data`, by the seeder's own rule (the rule
    that keeps them out of the database), so there is no second copy of it here."""
    spec = importlib.util.spec_from_file_location(
        "mios_seed_db_config", os.path.join(_HERE, "seed-db-config.py"))
    if spec is None or spec.loader is None:
        raise RuntimeError("seed-db-config.py is not beside the materializer; the secret rule is unknown")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.secret_paths(data)

def carry_secrets(config: dict, previous: dict) -> list:
    """Copy every [security.secret_keys] credential from `previous` (the artifact being
    replaced or checked) into `config`. A credential is never a database row, so the
    database cannot supply it and replacing the file must not erase it. Which leaves are
    secret is decided by the database's own [security.secret_keys]. Returns the dotted
    paths carried."""
    probe = dict(previous)
    probe["security"] = dict(previous.get("security") or {}) if isinstance(previous.get("security"), dict) else {}
    if isinstance(config.get("security"), dict) and "secret_keys" in config["security"]:
        probe["security"]["secret_keys"] = config["security"]["secret_keys"]
    carried = []
    for dotted in sorted(_secret_paths(probe)):
        *parents, leaf = dotted.split(".")
        src, dst = previous, config
        for part in parents:
            src = src[part]
            nxt = dst.get(part)
            if not isinstance(nxt, dict):
                nxt = dst[part] = {}
            dst = nxt
        dst[leaf] = src[leaf]
        carried.append(dotted)
    return carried

def _kind(value) -> str:
    if isinstance(value, dict):
        return "table"
    if isinstance(value, bool):
        return "boolean"
    return {int: "integer", float: "float", str: "string", list: "array"}.get(type(value), type(value).__name__)

def diff_paths(want, got, prefix: str = "") -> list:
    """Dotted paths where two documents differ, type-strictly (1 is not 1.0 is not true).
    Each entry is (path, kind of `want` or 'absent', kind of `got` or 'absent'); values are
    never returned, so a report cannot leak one."""
    if isinstance(want, dict) and isinstance(got, dict):
        out = []
        for key in sorted(set(want) | set(got)):
            path = f"{prefix}.{key}" if prefix else str(key)
            if key not in want:
                out.append((path, "absent", _kind(got[key])))
            elif key not in got:
                out.append((path, _kind(want[key]), "absent"))
            else:
                out.extend(diff_paths(want[key], got[key], path))
        return out
    if isinstance(want, list) and isinstance(got, list) and len(want) == len(got):
        if any(diff_paths(w, g, prefix) for w, g in zip(want, got)):
            return [(prefix, "array", "array")]
        return []
    if type(want) is type(got) and want == got:
        return []
    return [(prefix, _kind(want), _kind(got))]

def _without_none(value):
    if isinstance(value, dict):
        return {k: _without_none(v) for k, v in value.items() if v is not None}
    if isinstance(value, list):
        return [_without_none(v) for v in value]
    return value

def validate_toml(text: str, config: dict) -> dict:
    """Parse `text` and require it to say exactly what `config` says. The emitter is checked
    against a real TOML parser before any byte reaches the artifact."""
    parsed = _tomllib().loads(text)
    diffs = diff_paths(_without_none(config), parsed)
    if diffs:
        shown = ", ".join(path for path, _w, _g in diffs[:8])
        raise ValueError(f"emitted TOML does not parse back to the database content at: {shown}"
                         f"{' ...' if len(diffs) > 8 else ''}")
    return parsed

def write_atomic(path: str, text: str) -> bool:
    """Replace `path` with `text` so that a reader sees the old file or the new one, never a
    part of either: a temporary file in the same directory is written, flushed to disk, given
    the mode and owner of the file it replaces, and renamed over it. Returns False (and
    touches nothing) when the file already holds exactly these bytes."""
    path = os.path.realpath(path)
    directory = os.path.dirname(path)
    data = text.encode("utf-8")
    try:
        with open(path, "rb") as fh:
            if fh.read() == data:
                return False
        previous = os.stat(path)
    except FileNotFoundError:
        previous = None

    fd, tmp = tempfile.mkstemp(prefix="." + os.path.basename(path) + ".", suffix=".tmp", dir=directory)
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp, stat.S_IMODE(previous.st_mode) if previous else 0o644)
        if previous is not None:
            with contextlib.suppress(OSError):
                os.chown(tmp, previous.st_uid, previous.st_gid)
        os.replace(tmp, path)
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(tmp)
        raise
    with contextlib.suppress(OSError):
        dir_fd = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(dir_fd)
        finally:
            os.close(dir_fd)
    return True

def _load_artifact(path: str) -> dict | None:
    try:
        with open(path, "rb") as fh:
            return _tomllib().load(fh)
    except FileNotFoundError:
        return None

def _snapshot(conn) -> None:
    """Read every table from one consistent snapshot: the four SELECTs must not straddle a
    concurrent agent's commit. Skipped for connections that cannot express it (test doubles)."""
    try:
        import psycopg
        conn.isolation_level = psycopg.IsolationLevel.REPEATABLE_READ
        conn.read_only = True
    except Exception:
        pass

def _apply(conn, layer: int | None, merged: bool, output: str | None, check: str | None) -> int:
    """Materialize strictly from `conn`, then replace (--output) or compare (--check)."""
    target = output or check
    config = materialize_from_db(conn, layer=layer, merged=merged, strict=True)
    if not config:
        log.error("the database holds no configuration; %s left untouched", target)
        return EXIT_DRIFT
    previous = _load_artifact(target)
    if previous is not None:
        carried = carry_secrets(config, previous)
        if carried:
            log.info("%d credential(s) kept from %s (never stored in the database)", len(carried), target)
    text = emit_toml(config, canonical_sections=[])
    parsed = validate_toml(text, config)

    if check:
        if previous is None:
            log.error("drift: %s does not exist", check)
            return EXIT_DRIFT
        diffs = diff_paths(previous, parsed)
        for path, in_file, in_db in diffs[:50]:
            log.error("drift: %s (file %s -> database %s)", path, in_file, in_db)
        if diffs:
            log.error("%s differs from the database at %d path(s); run with --output to re-materialize",
                      check, len(diffs))
            return EXIT_DRIFT
        log.info("%s matches the database", check)
        return EXIT_OK

    if write_atomic(output, text):
        log.info("%s replaced atomically from the database (%d tables)", output, len(parsed))
    else:
        log.info("%s already matches the database; not rewritten", output)
    return EXIT_OK

def main(argv: list[str] | None = None, conn=None) -> int:
    parser = argparse.ArgumentParser(description="Materialize mios.toml configuration from PostgreSQL SSOT tables.")
    parser.add_argument("--layer", help="Specific layer to materialize (0/vendor, 1/host, 2/user, 3/machine).")
    parser.add_argument("--merged", action="store_true", default=True, help="Materialize merged configuration across all layers (default).")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--output", metavar="PATH",
                        help="Atomically replace PATH with the database content (database only: no file "
                             "fallback; exits 2 and leaves PATH untouched when the database is unreachable).")
    target.add_argument("--check", metavar="PATH",
                        help="Drift gate: exit 1 when PATH differs from the database content, naming each "
                             "differing key (values withheld); exits 2 when the database is unreachable.")

    args = parser.parse_args(argv)
    layer = parse_layer_arg(args.layer) if args.layer is not None else None
    merged = (layer is None)
    strict = bool(args.output or args.check)

    if conn is not None:
        try:
            if strict:
                return _apply(conn, layer, merged, args.output, args.check)
            config = materialize_from_db(conn, layer=layer, merged=merged)
            print(emit_toml(config))
            return 0
        except Exception as e:
            log.error("Materialization with provided connection failed: %s", e)
            return 1

    try:
        import psycopg
    except ImportError:
        if strict:
            log.error("DEGRADED: psycopg not installed; %s left untouched", args.output or args.check)
            return EXIT_DEGRADED
        log.warning("psycopg not installed; gracefully falling back to mios_toml.load_merged()")
        print(materialize_fallback(layer=layer, merged=merged), end="")
        return 0

    cfg = get_pg_config()
    conn_str = url(cfg)

    try:
        db_conn = psycopg.connect(conn_str, connect_timeout=3)
    except Exception as e:
        if strict:
            log.error("DEGRADED: Postgres unavailable (%s); %s left untouched", e, args.output or args.check)
            return EXIT_DEGRADED
        log.warning("Postgres unavailable (%s); gracefully falling back to mios_toml.load_merged()", e)
        print(materialize_fallback(layer=layer, merged=merged), end="")
        return 0

    try:
        with db_conn:
            _snapshot(db_conn)
            if strict:
                return _apply(db_conn, layer, merged, args.output, args.check)
            config = materialize_from_db(db_conn, layer=layer, merged=merged)
            print(emit_toml(config))
            return 0
    except Exception as e:
        if strict:
            # The file fallback is for reading a config, never for writing the artifact:
            # replacing mios.toml from mios.toml would launder file state as database state.
            log.error("materialization from the database failed (%s); %s left untouched",
                      e, args.output or args.check)
            return EXIT_DRIFT
        log.warning("Postgres unavailable (%s); gracefully falling back to mios_toml.load_merged()", e)
        print(materialize_fallback(layer=layer, merged=merged), end="")
        return 0

if __name__ == "__main__":
    sys.exit(main())
