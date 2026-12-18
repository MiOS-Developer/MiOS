# AI-hint: Pure DB-to-TOML projection contract for WS-VECTOR V5 (task_225) -- config_kv rows are the SSOT, mios.toml is a stamped, deterministic, drift-checkable generated export.
# AI-related: usr/lib/mios/mios_db_config.py, usr/libexec/mios/materialize-config-toml.py, usr/libexec/mios/seed-db-config.py, usr/share/mios/postgres/schema-init.sql, tests/test-task-225-vector-db-ssot-export.py
# AI-functions: decode_rows, project, canonical_digest, emit_toml, secret_paths, export, parse_stamp, check_export, assert_fresh
"""DB-SSOT export contract: PostgreSQL ``config_kv`` -> generated ``mios.toml``.

V5 inverts authority. The database rows are the source of truth and the TOML
file is a *projection* of them. This module is the contract that projection
must satisfy; it holds no database connection and reads no file, so every
clause is checkable from rows and text alone:

1. Deterministic -- the same row set yields byte-identical text whatever order
   the rows arrive in. Nothing time-, host- or locale-dependent is emitted.
2. Lossless -- parsing the export gives back exactly the projected tree, with
   JSON types preserved (``1`` is not ``1.0`` is not ``true``). A value TOML
   cannot carry (JSON ``null``, a non-finite float, an integer beyond i64, a
   lone surrogate) is refused, never coerced or dropped.
3. Escaped -- every string and key is a fully escaped TOML basic string; no
   value can open a table, start a comment or forge the stamp line.
4. Secret-free -- a ``[security.secret_keys]`` credential is never exported,
   and with no usable secret policy the export is refused (fail closed).
5. Drift-evident -- the export carries a stamp of the projection digest, so a
   file is classifiable as in_sync / stale / divergent / unmanaged / invalid
   against the live rows, reporting key paths only (never values).
"""

from __future__ import annotations

import hashlib
import json
import math
import re
from dataclasses import dataclass, field
from typing import Any, Iterable

try:
    import tomllib as _toml
except ImportError:  # py < 3.11
    try:
        import tomli as _toml  # type: ignore
    except ImportError:  # pragma: no cover
        _toml = None

SCHEMA_VERSION = 1
STAMP_PREFIX = "# mios-db-ssot-export:"
HEADER_LINES = (
    "# GENERATED FILE -- DO NOT EDIT. Source of truth: PostgreSQL config_kv (DB-SSOT).",
    "# Change the database and regenerate; a hand edit is detected as drift and overwritten.",
)

IN_SYNC = "in_sync"
STALE = "stale"
DIVERGENT = "divergent"
UNMANAGED = "unmanaged"
INVALID = "invalid"

_I64_MIN, _I64_MAX = -(2 ** 63), 2 ** 63 - 1
_BARE_KEY_RE = re.compile(r"^[A-Za-z0-9_-]+$")
_STAMP_RE = re.compile(
    r"^# mios-db-ssot-export: schema=(\d+) sha256=([0-9a-f]{64}) leaves=(\d+)$")
_SHORT_ESCAPES = {
    "\\": "\\\\", '"': '\\"', "\b": "\\b", "\t": "\\t",
    "\n": "\\n", "\f": "\\f", "\r": "\\r",
}
# Credential-shaped VALUES, whatever the key is called. A ${VAR} placeholder in
# the password slot of a URL is a reference to a secret, not the secret.
_SECRET_VALUE_RES = (
    re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9]{36,}\b"),
    re.compile(r"\bgithub_pat_[A-Za-z0-9_]{40,}\b"),
    re.compile(r"[a-z][a-z0-9+.-]*://[^\s/:@$]+:(?!\$\{)[^\s/@]+@", re.IGNORECASE),
)


class ExportError(ValueError):
    """The rows cannot be exported under the contract."""


class UnrepresentableValueError(ExportError):
    """A value has no lossless TOML form."""


class SecretLeakError(ExportError):
    """The export would carry a credential, or no secret policy is available."""


class DriftError(ExportError):
    """A generated file does not match the database projection."""

    def __init__(self, report: "DriftReport"):
        super().__init__(f"mios.toml export is {report.status}: {report.detail}")
        self.report = report


@dataclass(frozen=True)
class DriftReport:
    """How a TOML file relates to the database projection. Paths only, no values."""

    status: str
    detail: str = ""
    db_digest: str = ""
    file_digest: str = ""
    stamp_digest: str = ""
    added: tuple = field(default_factory=tuple)     # in the file, not in the DB
    removed: tuple = field(default_factory=tuple)   # in the DB, not in the file
    changed: tuple = field(default_factory=tuple)   # in both, different value

    @property
    def ok(self) -> bool:
        return self.status == IN_SYNC


# --------------------------------------------------------------------------
# rows -> tree
# --------------------------------------------------------------------------

def decode_rows(rows: Iterable) -> list:
    """Decode ``SELECT scope, key, value::text, layer`` rows exactly once.

    A value that is not valid JSON text is an error: guessing that it was meant
    as a bare string would let a corrupt row change type on export.
    """
    out = []
    for scope, key, value_text, layer in rows:
        if value_text is None:
            value = None
        elif not isinstance(value_text, str):
            raise ExportError(f"config_kv value for {scope!r}.{key!r} is not JSON text")
        else:
            try:
                value = json.loads(value_text, parse_constant=_reject_constant)
            except ValueError as exc:
                raise ExportError(
                    f"config_kv value for {scope!r}.{key!r} is not valid JSON") from exc
        out.append((scope, key, value, layer))
    return out


def _reject_constant(name: str):
    raise ValueError(f"non-finite JSON constant {name}")


def _deep_merge(dst: dict, src: dict) -> dict:
    """The mios.toml overlay rule: tables merge, anything else replaces, and an
    empty string never overrides a non-empty value below it."""
    for k, v in src.items():
        if isinstance(v, dict) and isinstance(dst.get(k), dict):
            _deep_merge(dst[k], v)
        elif isinstance(v, str) and v == "" and dst.get(k) not in (None, ""):
            continue
        else:
            dst[k] = _copy(v)
    return dst


def _copy(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: _copy(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_copy(v) for v in value]
    return value


def project(rows: Iterable, layer: int | None = None) -> dict:
    """Fold decoded ``(scope, key, value, layer)`` rows into the ``{scope: {key:
    value}}`` tree, lower layers first. ``layer`` restricts to one layer.

    The result depends only on the SET of rows: they are ordered here, and two
    rows for the same (scope, key, layer) are refused rather than letting
    arrival order pick a winner.
    """
    seen = set()
    ordered = []
    for row in rows:
        try:
            scope, key, value, row_layer = row
        except (TypeError, ValueError) as exc:
            raise ExportError("config_kv row is not (scope, key, value, layer)") from exc
        if not isinstance(scope, str) or not isinstance(key, str):
            raise ExportError("config_kv scope and key must be strings")
        row_layer = 0 if row_layer is None else row_layer
        if isinstance(row_layer, bool) or not isinstance(row_layer, int):
            raise ExportError(f"config_kv layer for {scope!r}.{key!r} is not an integer")
        ident = (row_layer, scope, key)
        if ident in seen:
            raise ExportError(
                f"duplicate config_kv row for {scope!r}.{key!r} at layer {row_layer}")
        seen.add(ident)
        if layer is None or row_layer == layer:
            ordered.append((row_layer, scope, key, value))
    ordered.sort(key=lambda r: r[:3])

    tree: dict = {}
    for _row_layer, scope, key, value in ordered:
        _deep_merge(tree.setdefault(scope, {}), {key: value})
    return tree


# --------------------------------------------------------------------------
# tree -> canonical digest / TOML
# --------------------------------------------------------------------------

def _validate(value: Any, path: str) -> int:
    """Refuse anything without a lossless TOML form; return the leaf count."""
    if isinstance(value, dict):
        leaves = 0
        for k, v in value.items():
            if not isinstance(k, str):
                raise UnrepresentableValueError(f"non-string key under {path or '<root>'}")
            _check_text(k, f"key under {path or '<root>'}")
            leaves += _validate(v, f"{path}.{k}" if path else k)
        return leaves
    if isinstance(value, list):
        for i, v in enumerate(value):
            _validate(v, f"{path}[{i}]")
        return 1
    if value is None:
        raise UnrepresentableValueError(f"{path}: JSON null has no TOML form")
    if isinstance(value, bool):
        return 1
    if isinstance(value, int):
        if not _I64_MIN <= value <= _I64_MAX:
            raise UnrepresentableValueError(f"{path}: integer outside the TOML i64 range")
        return 1
    if isinstance(value, float):
        if not math.isfinite(value):
            raise UnrepresentableValueError(f"{path}: non-finite float")
        return 1
    if isinstance(value, str):
        _check_text(value, path)
        return 1
    raise UnrepresentableValueError(f"{path}: unsupported type {type(value).__name__}")


def _check_text(text: str, where: str) -> None:
    for ch in text:
        if 0xD800 <= ord(ch) <= 0xDFFF:
            raise UnrepresentableValueError(f"{where}: lone surrogate is not a Unicode scalar")


def _json_default(obj: Any) -> str:
    # Only reachable for a hand-written file (TOML dates); never equals a DB value.
    return f"<{type(obj).__name__}:{obj}>"


def canonical_digest(tree: dict) -> str:
    """sha256 of the type-preserving canonical JSON of ``tree``."""
    blob = json.dumps(tree, sort_keys=True, separators=(",", ":"),
                      ensure_ascii=True, allow_nan=False, default=_json_default)
    return hashlib.sha256(blob.encode("ascii")).hexdigest()


def _basic_string(text: str) -> str:
    out = []
    for ch in text:
        if ch in _SHORT_ESCAPES:
            out.append(_SHORT_ESCAPES[ch])
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append(f"\\u{ord(ch):04X}")
        else:
            out.append(ch)
    return '"' + "".join(out) + '"'


def _key(key: str) -> str:
    return key if _BARE_KEY_RE.match(key) else _basic_string(key)


def _value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        text = repr(value)
        return text if any(c in text for c in ".e") else text + ".0"
    if isinstance(value, str):
        return _basic_string(value)
    if isinstance(value, list):
        return "[" + ", ".join(_value(v) for v in value) + "]"
    if isinstance(value, dict):
        return "{" + ", ".join(f"{_key(k)} = {_value(value[k])}" for k in sorted(value)) + "}"
    raise UnrepresentableValueError(f"unsupported type {type(value).__name__}")


def _emit_body(tree: dict) -> list:
    lines: list = []

    def table(parts: list, obj: dict) -> None:
        plain = [k for k in sorted(obj) if not isinstance(obj[k], dict)]
        subs = [k for k in sorted(obj) if isinstance(obj[k], dict)]
        if plain or not subs:
            lines.append("")
            lines.append("[" + ".".join(_key(p) for p in parts) + "]")
            for k in plain:
                lines.append(f"{_key(k)} = {_value(obj[k])}")
        for k in subs:
            table(parts + [k], obj[k])

    for scope in sorted(tree):
        if not isinstance(tree[scope], dict):
            raise ExportError(f"top-level {scope!r} is not a table")
        table([scope], tree[scope])
    return lines


def emit_toml(tree: dict) -> str:
    """The stamped, canonical TOML text of ``tree``. No secret policy is applied
    here -- ``export`` is the entry point that enforces the whole contract."""
    leaves = _validate(tree, "")
    stamp = f"{STAMP_PREFIX} schema={SCHEMA_VERSION} sha256={canonical_digest(tree)} leaves={leaves}"
    return "\n".join([*HEADER_LINES, stamp, *_emit_body(tree)]) + "\n"


# --------------------------------------------------------------------------
# secrets
# --------------------------------------------------------------------------

def canonical_env_name(dotted: str) -> str:
    """The MIOS_* name of a dotted leaf: [^A-Z0-9_] -> _, MIOS_ prefix. The same
    lexical rule seed-db-config.py uses to keep credentials out of config_kv."""
    return re.sub(r"^(?!MIOS_)", "MIOS_", re.sub(r"[^A-Z0-9_]", "_", dotted.upper()))


def _policy_keys(tree: dict, secret_keys: Iterable | None) -> set:
    """The secret key names in force: the caller's, plus the projection's own
    [security.secret_keys].keys. No usable list is an error, not an empty set."""
    keys = {k for k in (secret_keys or ()) if isinstance(k, str)}
    security = tree.get("security")
    policy = security.get("secret_keys") if isinstance(security, dict) else None
    floor = 1
    if isinstance(policy, dict):
        listed = policy.get("keys")
        if isinstance(listed, list):
            keys |= {k for k in listed if isinstance(k, str)}
        min_keys = policy.get("min_keys")
        if isinstance(min_keys, int) and not isinstance(min_keys, bool):
            floor = max(floor, min_keys)
    if len(keys) < floor:
        raise SecretLeakError(
            f"secret policy has {len(keys)} key(s), fewer than the required {floor}; "
            "refusing to export without knowing what is secret")
    return keys


def secret_paths(tree: dict, secret_keys: Iterable | None = None) -> set:
    """Dotted leaves of ``tree`` that must never be exported: those whose
    canonical MIOS_* name is a secret key, and those whose value is
    credential-shaped."""
    keys = _policy_keys(tree, secret_keys)
    found: set = set()

    def scan_value(value: Any) -> bool:
        if isinstance(value, str):
            return any(rx.search(value) for rx in _SECRET_VALUE_RES)
        if isinstance(value, list):
            return any(scan_value(v) for v in value)
        if isinstance(value, dict):
            return any(scan_value(v) for v in value.values())
        return False

    def walk(prefix: str, table: dict) -> None:
        for k, v in table.items():
            dotted = f"{prefix}.{k}" if prefix else k
            if canonical_env_name(dotted) in keys:
                found.add(dotted)
            elif isinstance(v, dict):
                walk(dotted, v)
            elif scan_value(v):
                found.add(dotted)

    walk("", tree)
    return found


# --------------------------------------------------------------------------
# the contract entry points
# --------------------------------------------------------------------------

def _loads(text: str) -> dict:
    if _toml is None:  # pragma: no cover
        raise ExportError("no TOML parser available to verify the export")
    return _toml.loads(text)


def export(rows: Iterable, *, layer: int | None = None,
           secret_keys: Iterable | None = None) -> str:
    """Rows -> the generated mios.toml text, or an ExportError.

    Enforces every clause of the contract, and proves losslessness on the
    actual output before returning it: the text is parsed back and must have
    the digest of the projection it was generated from.
    """
    tree = project(rows, layer=layer)
    _validate(tree, "")
    leaked = secret_paths(tree, secret_keys)
    if leaked:
        raise SecretLeakError(
            "config_kv holds credential leaves that must not be exported: "
            + ", ".join(sorted(leaked)))
    text = emit_toml(tree)
    if canonical_digest(_loads(text)) != canonical_digest(tree):
        raise ExportError("export does not round-trip to the database projection")
    return text


def parse_stamp(text: str) -> tuple | None:
    """``(schema, sha256, leaves)`` from the one stamp line of an export, or
    None when the text carries no stamp. More than one stamp is an error."""
    stamps = [line for line in text.splitlines() if line.startswith(STAMP_PREFIX)]
    if not stamps:
        return None
    if len(stamps) > 1:
        raise ExportError("more than one export stamp")
    match = _STAMP_RE.match(stamps[0])
    if not match:
        raise ExportError("malformed export stamp")
    return int(match.group(1)), match.group(2), int(match.group(3))


def _leaves(tree: Any, prefix: str = "") -> dict:
    """Dotted path -> canonical JSON of each non-table leaf (and empty table)."""
    if isinstance(tree, dict) and tree:
        out: dict = {}
        for k, v in tree.items():
            out.update(_leaves(v, f"{prefix}.{k}" if prefix else k))
        return out
    return {prefix: json.dumps(tree, sort_keys=True, default=_json_default)}


def check_export(rows: Iterable, text: str, *, layer: int | None = None,
                 secret_keys: Iterable | None = None) -> DriftReport:
    """Classify ``text`` against the database rows.

    in_sync    byte-identical to what the rows export to now
    stale      an untouched export of an OLDER row set (the DB moved on)
    divergent  edited after generation: content, stamp or bytes disagree
    unmanaged  valid TOML with no export stamp (a hand-written file)
    invalid    not parseable, or the stamp is malformed
    """
    expected = export(rows, layer=layer, secret_keys=secret_keys)
    db_tree = _loads(expected)
    db_digest = canonical_digest(db_tree)

    try:
        file_tree = _loads(text)
    except Exception as exc:  # tomllib.TOMLDecodeError and friends
        return DriftReport(INVALID, f"not valid TOML: {type(exc).__name__}", db_digest)
    file_digest = canonical_digest(file_tree)
    try:
        stamp = parse_stamp(text)
    except ExportError as exc:
        return DriftReport(INVALID, str(exc), db_digest, file_digest)

    db_leaves, file_leaves = _leaves(db_tree), _leaves(file_tree)
    diff = dict(
        added=tuple(sorted(set(file_leaves) - set(db_leaves))),
        removed=tuple(sorted(set(db_leaves) - set(file_leaves))),
        changed=tuple(sorted(p for p in set(db_leaves) & set(file_leaves)
                             if db_leaves[p] != file_leaves[p])),
    )
    if stamp is None:
        return DriftReport(UNMANAGED, "no export stamp; not a generated file",
                           db_digest, file_digest, "", **diff)
    schema, stamp_digest, _stamp_leaves = stamp
    common = (db_digest, file_digest, stamp_digest)
    if schema != SCHEMA_VERSION:
        return DriftReport(INVALID, f"unknown export schema {schema}", *common, **diff)
    if text == expected:
        return DriftReport(IN_SYNC, "", *common)
    if file_digest != stamp_digest:
        return DriftReport(DIVERGENT, "content does not match its own stamp (edited after generation)",
                           *common, **diff)
    if file_digest != db_digest:
        return DriftReport(STALE, "export predates the current database rows", *common, **diff)
    return DriftReport(DIVERGENT, "content matches the database but the bytes are not the canonical export",
                       *common, **diff)


def assert_fresh(rows: Iterable, text: str, **kwargs) -> DriftReport:
    """``check_export`` that raises DriftError unless the file is in_sync."""
    report = check_export(rows, text, **kwargs)
    if not report.ok:
        raise DriftError(report)
    return report
