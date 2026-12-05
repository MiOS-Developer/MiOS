# AI-hint: The settings of one person, their own ~/.config/mios/mios.toml: what is in use for them without its secrets, and changes that keep everything else in the file, comments included. mios-settings.service runs this in each administrator's own session, so that the Portal, which may not open anybody's home, can show and save them (usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py).
# AI-related: /usr/lib/mios/mios_toml.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, /usr/lib/mios/mios_credentials.py, /usr/lib/systemd/user/mios-settings.socket, /tests/test-settings-save.py
# AI-functions: in_use, about, changes, edited, staged, sign_in_keys, machine_keys, save, group_of, serve, main

from __future__ import annotations

import contextlib
import functools
import hashlib
import json
import logging
import os
import pwd
import re
import select
import socket
import stat
import struct
import sys
import tempfile
import tomllib
from typing import Any, NamedTuple

import mios_toml

log = logging.getLogger("mios-settings")

CHANGED_MEANWHILE = "The settings changed while this was being saved; nothing was written."
UNREADABLE = "One of the settings files has a mistake in it, so nothing was written. Correct that file, then save again."
HIDDEN_LIST = "This list has hidden passwords in it. Enter all of its passwords again to change it; nothing was written."
WHOLE_GROUP = "A group of settings cannot be replaced by a single value; nothing was written."
NO_GROUP = "This setting cannot be replaced by a group of settings; nothing was written."
NOT_SAVED = "Your settings file could not be changed; nothing was written."
SIGN_IN_KEYS = ("The keys that may sign in are not changed on this page. The owner writes them into [auth] existing_ssh_key of "
                "their own settings file, ~/.config/mios/mios.toml; nothing was written.")
FIXED = "{} is set only in this machine's own settings file, {}, so that nobody widens what a service may run; nothing was written."


class Refused(Exception):
    """Why nothing was saved, in words for the person, with the status of the answer."""

    def __init__(self, status: int, error: str, errors: list | None = None):
        super().__init__(error)
        self.answer = {"status": status, "error": error, **({"errors": errors} if errors else {})}


def _string(v: str) -> str:
    return json.dumps(v, ensure_ascii=False).replace("\x7f", "\\u007f")

def quote_key(k: str) -> str:
    return k if re.match(r"^[A-Za-z0-9_-]+$", k) else _string(k)

def _toml_inline(v) -> str:
    """v in TOML inline syntax; arrays nest and may hold inline tables."""
    import datetime
    if isinstance(v, bool):
        return str(v).lower()
    if isinstance(v, (int, float)):
        return str(v)
    if isinstance(v, str):
        return _string(v)
    if isinstance(v, (datetime.datetime, datetime.date, datetime.time)):
        return v.isoformat()
    if isinstance(v, list):
        return "[" + ", ".join(_toml_inline(x) for x in v) + "]"
    if isinstance(v, dict):
        return "{ " + ", ".join(f"{quote_key(k)} = {_toml_inline(x)}" for k, x in v.items()) + " }"
    raise TypeError(f"Unsupported list item type: {type(v)}")

def to_toml(d: dict, prefix: list = None) -> str:
    import datetime
    if prefix is None:
        prefix = []

    lines = []

    for k, v in sorted(d.items()):
        if isinstance(v, dict):
            continue
        if isinstance(v, list) and len(v) > 0 and isinstance(v[0], dict):
            continue

        k_str = quote_key(k)
        if isinstance(v, bool):
            lines.append(f"{k_str} = {str(v).lower()}")
        elif isinstance(v, (int, float)):
            lines.append(f"{k_str} = {v}")
        elif isinstance(v, str):
            lines.append(f"{k_str} = {_string(v)}")
        elif isinstance(v, (datetime.datetime, datetime.date, datetime.time)):
            lines.append(f"{k_str} = {v.isoformat()}")
        elif isinstance(v, list):
            lines.append(f"{k_str} = {_toml_inline(v)}")
        elif v is None:
            continue
        else:
            raise TypeError(f"Unsupported TOML type: {type(v)}")

    for k, v in sorted(d.items()):
        if isinstance(v, dict):
            new_prefix = prefix + [k]
            sect_name = ".".join(quote_key(p) for p in new_prefix)
            lines.append(f"\n[{sect_name}]")
            lines.append(to_toml(v, new_prefix))

    for k, v in sorted(d.items()):
        if isinstance(v, list) and len(v) > 0 and isinstance(v[0], dict):
            new_prefix = prefix + [k]
            sect_name = ".".join(quote_key(p) for p in new_prefix)
            for item in v:
                lines.append(f"\n[[{sect_name}]]")
                lines.append(to_toml(item, new_prefix))

    return "\n".join(lines)

_VALIDATE_CRITICAL_SECTIONS = ("identity", "ports")

def too_big(toml_text: str) -> list:
    """Why toml_text is too big to be read, or nothing."""
    try:
        size = len(toml_text.encode("utf-8"))
    except Exception:
        size = len(toml_text or "")
    try:
        max_bytes = int(mios_toml.get("portal", "config_max_body_bytes"))
    except Exception:  # noqa: BLE001 -- no ceiling resolved: refuse
        log.warning("Portal configuration safety cap unavailable")
        return ["[portal].config_max_body_bytes did not resolve"]
    if size > max_bytes:
        return [f"Config too large: {size} bytes exceeds the {max_bytes}-byte safety cap ([portal].config_max_body_bytes)."]
    return []

def validate_config(toml_text: str, live_config: dict = None):
    errors: list = too_big(toml_text)
    if errors:
        return (False, errors)

    try:
        parsed = tomllib.loads(toml_text)
    except Exception:
        log.warning("Configuration TOML parse failed")
        return (False, ["Invalid TOML syntax"])

    live = live_config if isinstance(live_config, dict) else {}
    for sec in _VALIDATE_CRITICAL_SECTIONS:
        live_sec = live.get(sec)
        if isinstance(live_sec, dict) and live_sec:
            new_sec = parsed.get(sec)
            if not isinstance(new_sec, dict) or not new_sec:
                errors.append(
                    f"Refusing to drop critical [{sec}] section -- it is "
                    f"present in the live config and losing it bricks the deploy.")

    identity = parsed.get("identity")
    if isinstance(identity, dict) and "mios_user" in identity:
        mu = identity.get("mios_user")
        if not isinstance(mu, str) or not mu.strip():
            errors.append("[identity].mios_user must be a non-empty string.")

    ports = parsed.get("ports")
    if isinstance(ports, dict):
        for k, v in ports.items():
            if k == "stack_id":
                continue
            if isinstance(v, (dict, list)):
                continue  # nested table -- not a port scalar; leave it alone
            if isinstance(v, bool) or not isinstance(v, int):
                errors.append(
                    f"[ports].{k} must be an integer 1-65535.")
            elif not (1 <= v <= 65535):
                errors.append(
                    f"[ports].{k} is out of the valid 1-65535 range.")

    return (len(errors) == 0, errors)

# What miosd's GET /portal/config serves in place of every secret value.
REDACTED = "<redacted>"

def _redact_matches(value, names: set) -> None:
    """REDACT each value whose key is one of names: lowercase ASCII letters in UTF-8."""
    if isinstance(value, dict):
        for k, v in value.items():
            if k == "keys" and isinstance(v, list):
                continue
            if k.encode("utf-8").lower() in names:
                value[k] = REDACTED
            else:
                _redact_matches(v, names)
    elif isinstance(value, list):
        for item in value:
            _redact_matches(item, names)

def _redact_path(node, parts) -> None:
    """REDACT the value at a dotted path when it is present (never created); a segment
    that names an array of tables ([[autounattend.accounts]]) applies the rest to every row."""
    if isinstance(node, list):
        for row in node:
            _redact_path(row, parts)
    elif isinstance(node, dict) and parts[0] in node:
        if len(parts) == 1:
            node[parts[0]] = REDACTED
        else:
            _redact_path(node[parts[0]], parts[1:])

def redact_secrets(merged: dict) -> dict:
    """A copy of merged with each secret REDACTED exactly as miosd's GET does: the fixed
    table keys, every [security.secret_keys].paths dotted path (a bare name such as
    default_password is too common to match by key), then the `keys` name matches."""
    import copy
    out = copy.deepcopy(merged)
    for table, key in (("portal", "password"), ("portal", "secret"), ("ai", "api_key")):
        if isinstance(out.get(table), dict) and key in out[table]:
            out[table][key] = REDACTED
    security = out.get("security")
    secret_keys = security.get("secret_keys") if isinstance(security, dict) else None
    paths = secret_keys.get("paths") if isinstance(secret_keys, dict) else None
    for dotted in paths if isinstance(paths, list) else []:
        if isinstance(dotted, str) and dotted:
            _redact_path(out, dotted.split("."))
    keys = secret_keys.get("keys") if isinstance(secret_keys, dict) else None
    keys = [k for k in keys if isinstance(k, str)] if isinstance(keys, list) else []
    _redact_matches(out, {k.encode("utf-8").lower() for key in keys for k in (key, key.removeprefix("MIOS_"))})
    return out

def has_redacted(value) -> bool:
    """True when value holds a REDACTED marker anywhere."""
    if isinstance(value, dict):
        return any(has_redacted(v) for v in value.values())
    if isinstance(value, list):
        return any(has_redacted(v) for v in value)
    return isinstance(value, str) and value == REDACTED

def _same_config_value(left, right) -> bool:
    """TOML equality without Python's bool/int or int/float coercions."""
    if type(left) is not type(right):
        return False
    if isinstance(left, dict):
        return left.keys() == right.keys() and all(
            _same_config_value(value, right[key]) for key, value in left.items())
    if isinstance(left, list):
        return len(left) == len(right) and all(
            _same_config_value(a, b) for a, b in zip(left, right))
    return left == right

def _unparsed_layers(paths) -> list:
    """The layer files in paths that exist but do not parse as TOML."""
    bad = []
    for p in paths:
        if p and os.path.isfile(p):
            try:
                with open(p, "rb") as fh:
                    tomllib.load(fh)
            except Exception:  # noqa: BLE001 -- any unreadable layer is unresolved
                bad.append(p)
    return bad

def operator_toggles_view(cfg: dict) -> dict:
    """{dotted: bool}: the [security.operator_tier] toggles as ROOT acts on them, from the
    file mios_credentials.publish_operator_toggles writes at <[paths].run_operator_toggles>;
    {} while none is readable."""
    path = str((cfg.get("paths") or {}).get("run_operator_toggles") or "")
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
    except (OSError, ValueError):
        return {}
    return {k: v for k, v in doc.items() if isinstance(v, bool)} if isinstance(doc, dict) else {}

def overlay_operator_toggles(merged: dict, waiting: dict | None = None) -> dict:
    """A copy of merged showing each published operator toggle where merged declares its
    table, so GET /portal/config renders what root acts on (mios.html may have set it);
    waiting: the ones that were saved and that root has not taken over yet."""
    import copy
    out = copy.deepcopy(merged)
    for dotted, value in {**operator_toggles_view(merged), **(waiting or {})}.items():
        *parents, leaf = dotted.split(".")
        node = out
        for part in parents:
            node = node.get(part) if isinstance(node, dict) else None
        if isinstance(node, dict):
            node[leaf] = value
    return out

class LowerTiers(NamedTuple):
    """vendor..host.d merged, their files, and the person's own layer above them."""
    base: dict
    paths: list
    user: str
    user_d: str

def lower_tiers() -> LowerTiers:
    """What applies without the person's own layer. Refused when a part of it cannot be read."""
    base_cfg = {}
    try:
        vendor, vendor_d, host, host_d, user, user_d = mios_toml._tier_dirs()
        paths = ([vendor] + mios_toml._frags(vendor_d)
                 + [host] + mios_toml._frags(host_d))
        if _unparsed_layers(paths):
            raise ValueError("a lower tier does not parse")
        for p in paths:
            mios_toml.deep_merge(base_cfg, mios_toml._load_one(p))
        # The posted config carries [ports] derived from [ports.categories]
        # (GET serves load_merged); derive the base the same way so a derived
        # value is not frozen into the user tier. miosd's save does the same.
        mios_toml.derive_ports(base_cfg)
    except Exception:  # noqa: BLE001
        raise Refused(500, UNREADABLE) from None
    return LowerTiers(base_cfg, paths, user, user_d)

_files: list = []       # the settings files as the settings in use were read from them


def fresh() -> None:
    """Read the settings again when one of their files changed: what another program wrote is not overwritten."""

    def state(path: str) -> tuple:
        try:
            st = os.stat(path)
            return path, st.st_ino, st.st_mtime_ns, st.st_size
        except OSError:
            return (path,)
    now = [state(p) for p in mios_toml.layer_paths()]
    if now != _files:
        _files[:] = now
        mios_toml.clear_cache()


def in_use(waiting: dict | None = None) -> tuple[str, str]:
    """The settings in use as TOML without their secrets, and their mark."""
    fresh()
    text = to_toml(redact_secrets(overlay_operator_toggles(mios_toml.load_merged(), waiting)))
    return text, '"' + hashlib.sha256(text.encode("utf-8")).hexdigest() + '"'


def own_values(own: dict, merged: Any, base: Any, below: Any, path: tuple = ()) -> list[dict]:
    """[{path, below}] of each value in the person's own layer that changes something; below is the value without that
    layer as TOML, None where there is none. merged and below hide their secrets, base and own compare the real ones."""
    out: list[dict] = []
    for key, value in own.items():
        at, has = path + (str(key),), isinstance(base, dict) and key in base
        if not isinstance(merged, dict) or key not in merged:
            continue
        if isinstance(value, dict) and (value or not has):
            out += own_values(value, merged[key], base[key] if has else None, below[key] if has else None, at)
        elif not has or not _same_config_value(value, base[key]):
            out.append({"path": list(at), "below": _toml_inline(below[key]) if has else None})
    return out


def masked(text: str, merged: dict) -> str:
    """The shipped file without the values of its secrets: only its comments and defaults are read from it."""
    secret = (merged.get("security") or {}).get("secret_keys") or {}
    names = {str(k).lower().removeprefix("mios_") for k in secret.get("keys") or []} | {str(p).rsplit(".", 1)[-1] for p in secret.get("paths") or []} | {"api_key"}
    return re.sub(r'(?m)^(\s*(?:' + "|".join(map(re.escape, sorted(names))) + r')\s*=\s*)"[^"\n]+"', r'\1"' + REDACTED + '"', text)


def about() -> dict:
    merged = overlay_operator_toggles(mios_toml.load_merged())
    tiers = lower_tiers()
    own: dict = {}
    for path in [tiers.user] + mios_toml._frags(tiers.user_d):
        mios_toml.deep_merge(own, mios_toml._load_one(path))
    for dotted, value in operator_toggles_view(merged).items():  # kept for the person by the root helper
        mios_toml.deep_merge(own, functools.reduce(lambda inner, key: {key: inner}, reversed(dotted.split(".")), value))
    base = redact_secrets(tiers.base)
    with open(mios_toml._tier_dirs()[0], encoding="utf-8") as fh:
        shipped = masked(fh.read(), merged)
    fixed = mios_toml.fixed_paths(tiers.base)      # in the person's file they change nothing
    return {"shipped": shipped, "own": [o for o in own_values(own, redact_secrets(merged), tiers.base, base)
                                        if not mios_toml.is_fixed(".".join(o["path"]), fixed)]}


def changes(view: Any, posted: dict, path: tuple = ()) -> list[tuple]:
    """(path, value) of everything that is different in posted; value None is what it leaves out. A placeholder changes nothing."""
    out: list[tuple] = []
    view = view if isinstance(view, dict) else {}
    for key in [*posted, *(k for k in view if k not in posted)]:
        at, was, now = path + (key,), view.get(key), posted.get(key)
        if now == REDACTED or _same_config_value(was, now):
            continue
        if isinstance(now, dict) and (now or was) or now is None and isinstance(was, dict):
            out += changes(was, now or {}, at)
        elif has_redacted(now):     # nobody can tell which row of the list each of them belongs to
            raise Refused(409, HIDDEN_LIST)
        else:
            out.append((at, now))
    return out


def _at(data: Any, path) -> Any:
    for key in path:
        if not isinstance(data, dict) or key not in data:
            return None
        data = data[key]
    return data


def _filled(data: Any) -> Any:
    """data without its empty tables: a heading without settings says nothing."""
    return {k: v for k, v in ((k, _filled(v)) for k, v in data.items()) if v != {}} if isinstance(data, dict) else data


class _Statement(NamedTuple):
    start: int          # its lines, and where its value begins in them
    end: int
    path: tuple
    value: int          # 0: the heading of a table
    in_list: bool       # inside [[a list of tables]], which is changed as a whole


def _statements(lines: list) -> list:
    out: list[_Statement] = []
    table: tuple = ()
    lists: set = set()
    at = 0
    while at < len(lines):
        line = lines[at].strip()
        if not line or line[0] == "#":
            at += 1
            continue
        end, value = at + 1, 0
        if line[0] == "[":
            path, node = [], tomllib.loads(lines[at])
            while node:
                path.append(next(iter(node)))
                node = node[path[-1]]
                if isinstance(node, list):
                    lists.add(tuple(path))
                    node = node[0]
            full = table = tuple(path)
        else:
            while True:         # a value may take several lines
                text = "".join(lines[at:end])
                try:
                    tomllib.loads(text)
                    break
                except tomllib.TOMLDecodeError:
                    if end >= len(lines):
                        raise
                    end += 1
            for found in re.finditer("=", text):        # not one inside a quoted name
                try:
                    node, path = tomllib.loads(text[:found.end()] + "0"), []
                except tomllib.TOMLDecodeError:
                    continue
                while isinstance(node, dict):
                    path.append(next(iter(node)))
                    node = node[path[-1]]
                value = found.end()
                break
            full = table + tuple(path)
        out.append(_Statement(at, end, full, value, any(table[:n] in lists for n in range(1, len(table) + 1))))
        at = end
    return out


def _places(text: str, path: tuple, want: dict):
    """The text with the value of want at path, in each place it could have; the best one first."""
    lines = re.findall(r"[^\n]*\n|[^\n]+$", text)
    if lines and not lines[-1].endswith("\n"):
        lines[-1] += "\n"
    value = _at(want, path)
    found = _statements(lines)
    here = next((s for s in found if s.value and not s.in_list and path[:len(s.path)] == s.path), None)
    if here and (value is not None or len(here.path) < len(path)):     # its own line, or the { table } it is in
        old, comment = "".join(lines[here.start:here.end]), "\n"
        for mark in re.finditer(r"\s*#", old):
            with contextlib.suppress(tomllib.TOMLDecodeError):
                tomllib.loads(old[:mark.start()])
                comment = old[mark.start():]
                break
        new = old[:here.value] + " " + _toml_inline(_at(want, here.path)) + comment
        yield "".join(lines[:here.start] + [new] + lines[here.end:])
    gone = {n for s in found if s.path[:len(path)] == path for n in range(s.start, s.end)}
    lines = [line for n, line in enumerate(lines) if n not in gone]
    if value is None:
        yield "".join(lines)
        return
    found = _statements(lines)
    new_table = (["\n"] if lines else []) + ["[" + ".".join(map(quote_key, path[:-1])) + "]\n"]
    for depth in range(len(path) - 1, -1, -1):      # under the heading of its table, else of one around it
        row = ".".join(map(quote_key, path[depth:])) + " = " + _toml_inline(value) + "\n"
        rows = [n for n, s in enumerate(found) if not s.value and not s.in_list and s.path == path[:depth]] if depth else [-1]
        for n in rows:
            while n + 1 < len(found) and found[n + 1].value:
                n += 1
            end = found[n].end if n >= 0 else 0
            yield "".join(lines[:end] + [row] + lines[end:])
        if depth == len(path) - 1 and depth:
            yield "".join(lines + new_table + [row])


def edited(text: str, edits) -> str:
    """text with each (path, value) set, or taken out where value is None. Everything else stays as it is written."""
    for path, value in edits:
        want = tomllib.loads(text)
        *parents, leaf = path
        table = want
        for key in parents:
            if not isinstance(table.get(key), dict):
                if value is None:
                    break
                table[key] = {}
            table = table[key]
        else:
            if value is None:
                table.pop(leaf, None)
            else:
                table[leaf] = value
        for new in _places(text, tuple(path), want):
            with contextlib.suppress(tomllib.TOMLDecodeError):
                if _same_config_value(_filled(tomllib.loads(new)), _filled(want)):
                    text = new
                    break
        else:
            raise Refused(500, NOT_SAVED)
    return text


def _text(path: str) -> str:
    try:
        with open(path, encoding="utf-8", newline="") as fh:
            return fh.read()
    except FileNotFoundError:
        return ""


@contextlib.contextmanager
def staged(path: str, edits):
    """The file at path with the edits, ready beside it, and the function that puts it in its place. Leaving without
    calling that leaves everything as it was."""
    if not edits:
        yield lambda: None
        return
    path = os.path.realpath(path)
    before = _text(path)
    after = edited(before, edits)
    os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
    handle, temp = tempfile.mkstemp(dir=os.path.dirname(path), prefix=".mios.toml.")
    os.close(handle)

    def write(text: str) -> None:
        with open(temp, "w", encoding="utf-8", newline="") as fh:
            if os.path.exists(path):
                os.fchmod(fh.fileno(), stat.S_IMODE(os.stat(path).st_mode))
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())       # a power cut after the rename must not leave an empty file

    def commit() -> None:
        now = _text(path)
        if now != before:               # another program changed the file in the last moment: its change stays
            write(edited(now, edits))
        os.replace(temp, path)
    try:
        write(after)
        yield commit
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temp)


def sign_in_keys(base: dict) -> set:
    """The settings that hold the keys that may sign in ([security.operator_tier].lines). Root takes them only from the
    owner's own file as the owner wrote it; the Portal does not hand them over."""
    return set(((base.get("security") or {}).get("operator_tier") or {}).get("lines") or [])


def machine_keys(base: dict) -> set:
    """The settings root takes over from the operator ([security.operator_tier]). Only the root helper writes them, and
    only for somebody who proves the Portal's login (mios_credentials.inbox_submit)."""
    policy = (base.get("security") or {}).get("operator_tier") or {}
    return {*(policy.get("values") or []), *(policy.get("lines") or [])}.union(
        *(mios_toml._expand_toggle(base, str(pattern)) for pattern in policy.get("toggles") or []))


def save(ask: dict, confirmed) -> dict:
    """Save what is different in ask["toml"] into the person's own file, once confirmed(what will change) says so."""
    if too_big(ask["toml"]):         # a huge one is not even read
        raise Refused(422, "validation failed", too_big(ask["toml"]))
    try:
        posted = tomllib.loads(ask["toml"])
    except ValueError:
        raise Refused(400, "Invalid TOML syntax") from None
    tiers = lower_tiers()
    if _unparsed_layers([tiers.user] + mios_toml._frags(tiers.user_d)):
        raise Refused(500, UNREADABLE)
    if ask.get("mark") not in (None, in_use(ask.get("waiting"))[1]):
        raise Refused(412, CHANGED_MEANWHILE)
    live = mios_toml.load_merged()
    ok, errors = validate_config(ask["toml"], live)
    if not ok:
        raise Refused(422, "validation failed", errors)
    own, machine, edits, for_root = tomllib.loads(_text(tiers.user)), machine_keys(tiers.base), [], []
    fixed, keys = mios_toml.fixed_paths(tiers.base), sign_in_keys(tiers.base)
    for path, value in changes(redact_secrets(overlay_operator_toggles(live, ask.get("waiting"))), posted):
        if mios_toml.is_fixed(".".join(path), fixed):     # only root decides them, and only in its own files
            raise Refused(422, FIXED.format(".".join(path), mios_toml._tier_dirs()[2]))
        if any(mios_toml.is_fixed(".".join(path), [name]) for name in keys):
            raise Refused(422, SIGN_IN_KEYS)
        if ".".join(path) in machine:
            for_root.append(".".join(path))
            continue
        if any(name.startswith(".".join(path) + ".") for name in machine):      # it would take them away
            raise Refused(422, WHOLE_GROUP)
        if any(".".join(path).startswith(name + ".") for name in machine):      # it would put a group in their place
            raise Refused(422, NO_GROUP)
        below = _at(tiers.base, path)
        if value is not None and _same_config_value(value, below):
            value = None                # what applies without the person's file needs no place in it
        if value is not None or _at(own, path) is not None:
            edits.append((path, value))
    with staged(tiers.user, edits) as commit:
        was = os.stat(tiers.user).st_mtime_ns if os.path.exists(tiers.user) else 0
        if not confirmed({"ready": True, "for_root": for_root, "was": was, "edits": [[path, value is not None] for path, value in edits]}):
            raise Refused(500, NOT_SAVED)
        commit()
    return {"saved": True}


# The service. One request at a time, so nobody saves between another one's check and their save.
WAIT_S = 20             # for the rest of a request
IDLE_S = 300            # without one, the service ends until systemd starts it again
MAX_LINE = 1 << 26


def peer(conn: socket.socket) -> int:
    """The user number at the other end, as the kernel knows it."""
    return struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1]


def _pid(pidfd: int) -> int:
    with open(f"/proc/self/fdinfo/{pidfd}", encoding="ascii") as fh:
        return next((int(line.split()[1]) for line in fh if line.startswith("Pid:")), -1)


def group_of(conn: socket.socket) -> str:
    """The control group of the program at the other end, '' when it ended meanwhile. Only root moves a program into
    the group of a system service, so it tells the Portal apart from every other program of its account."""
    try:
        pidfd = conn.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_PEERPIDFD", 77))
    except OSError:                     # it ended before it was asked
        return ""
    try:
        pid = _pid(pidfd)
        with open(f"/proc/{pid}/cgroup", encoding="utf-8") as fh:
            found = [line[3:] for line in fh.read().splitlines() if line.startswith("0::")]
        return found[0] if pid > 0 and found and _pid(pidfd) == pid else ""      # not another one with its number
    except OSError:
        return ""
    finally:
        os.close(pidfd)


def unit_group(unit: str, service: dict) -> str:
    """Where systemd runs a system unit: /system.slice/<unit>, or under the slice its [Service] names."""
    parts = str(service.get("Slice") or "system.slice").removesuffix(".slice").split("-")
    return "".join("/" + "-".join(parts[:n]) + ".slice" for n in range(1, len(parts) + 1)) + "/" + unit


def _answer(ask: dict, confirmed) -> dict:
    if ask.get("do") == "save":
        return save(ask, confirmed)
    if ask.get("do") == "about":
        fresh()
        return about()
    text, mark = in_use(ask.get("waiting"))
    return {"toml": text, "mark": mark}


def serve(listening: socket.socket, portal: int, group: str, idle: float = IDLE_S) -> None:
    """Answer the Portal: its account (portal) in its own control group (group). Any program can open the socket, and
    the Portal's account also runs the AI services, which must not change anybody's settings."""
    while select.select([listening], [], [], idle)[0]:
        try:
            conn, _ = listening.accept()
        except ConnectionAbortedError:  # it hung up first
            continue
        with conn, conn.makefile("rb") as line:
            if peer(conn) != portal or group_of(conn) != group:
                continue
            conn.settimeout(WAIT_S)

            def say(what: dict) -> None:
                conn.sendall(json.dumps(what).encode() + b"\n")

            def confirmed(what: dict) -> bool:
                say(what)
                return line.readline(MAX_LINE) == b"go\n"
            try:
                try:
                    answer = _answer(json.loads(line.readline(MAX_LINE)), confirmed)
                except Refused as why:
                    answer = why.answer
                except Exception as exc:  # noqa: BLE001 -- the answer and the log name no value
                    log.error("The settings could not be read or changed (%s)", type(exc).__name__)
                    answer = {"status": 500, "error": NOT_SAVED}
                say(answer)
            except OSError:
                pass                            # the Portal hung up


@functools.lru_cache(maxsize=1)
def address() -> str:
    """Where each person's service listens, with %U for their number: the same as in its unit."""
    return mios_toml.load_host()["user_units"]["mios-settings.socket"]["Socket"]["ListenStream"]


def main() -> int:
    logging.basicConfig(level=logging.WARNING, format="%(message)s")
    if os.environ.get("LISTEN_PID") != str(os.getpid()):
        print("mios_settings: systemd starts this (mios-settings.socket)", file=sys.stderr)
        return 2
    service = mios_toml.load_host()["units"]["mios-agent-pipe.service"]["Service"]
    serve(socket.socket(fileno=3), pwd.getpwnam(service["User"]).pw_uid, unit_group("mios-agent-pipe.service", service))
    return 0


if __name__ == "__main__":
    sys.exit(main())
