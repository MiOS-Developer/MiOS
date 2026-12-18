# AI-hint: The single shared Python resolver for the layered mios.toml SSOT -- the Python peer of tools/lib/userenv.sh.
# AI-doc: usr/share/doc/mios/manual/mios.md
"""Shared layered mios.toml resolver (vendor < host < user) + canonical palette defaults."""

from __future__ import annotations

import glob
import os
import re

try:
    import tomllib as _toml
except ImportError:  # py < 3.11
    try:
        import tomli as _toml  # type: ignore
    except ImportError:  # pragma: no cover
        _toml = None

def _default_vendor(root=""):
    """Vendor mios.toml path when no explicit override is set: root-relative when
    MIOS_TOML_ROOT is given; else the FHS install if present; else repo-relative to
    THIS file (source checkout / CI unit tests, where /usr/share/mios is absent) so
    SSOT reads still resolve. Only the PATH is derived here -- no value is hardcoded."""
    if root:
        return os.path.join(root, "usr/share/mios/mios.toml")
    fhs = "/usr/share/mios/mios.toml"
    if os.path.exists(fhs):
        return fhs
    return os.path.normpath(os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "..", "share", "mios", "mios.toml"))

_ROOT = os.environ.get("MIOS_TOML_ROOT", "")

def get_version(key: str, default: str = "") -> str:
    """Return a SSOT component version from [versions] (task_2214)."""
    data = load_merged()
    vers = data.get("versions") or {}
    return str(vers.get(key, default))

def _frags(dirpath):
    """The *.toml drop-in fragments in dirpath, sorted lexically by BASENAME
    (systemd .d ordering), or [] if the dir is absent. A missing mios.d/ makes
    this a no-op -- the whole drop-in layer collapses to nothing."""
    if not dirpath or not os.path.isdir(dirpath):
        return []
    return sorted(glob.glob(os.path.join(dirpath, "*.toml")),
                  key=os.path.basename)

def _tier_dirs(environ=None):
    """(vendor, vendor_d, host, host_d, user, user_d) resolved from the env at
    CALL time. Vendor FRAGMENTS live in /usr/lib/mios/mios.d (Law 1 USR-OVER-ETC
    + systemd's /usr/lib vendor convention), NOT beside the /usr/share monolith;
    admin/user fragments sit in a mios.d/ beside their monolith. `environ`
    overlays os.environ for one call (a caller retargeting MIOS_*_TOML inputs)."""
    env = dict(os.environ)
    env.update(environ or {})
    root = env.get("MIOS_TOML_ROOT", "")
    vendor = env.get("MIOS_VENDOR_TOML") or env.get("MIOS_TOML") or _default_vendor(root)
    host = env.get("MIOS_HOST_TOML", "/etc/mios/mios.toml")
    user = env.get("MIOS_USER_TOML") or os.path.join(
        env.get("XDG_CONFIG_HOME", os.path.expanduser("~/.config")), "mios/mios.toml")
    vendor_d = env.get("MIOS_VENDOR_TOML_D") or (
        os.path.join(root, "usr/lib/mios/mios.d") if root else "/usr/lib/mios/mios.d")
    host_d = env.get("MIOS_HOST_TOML_D") or os.path.join(os.path.dirname(host), "mios.d")
    user_d = env.get("MIOS_USER_TOML_D") or os.path.join(os.path.dirname(user), "mios.d")
    return vendor, vendor_d, host, host_d, user, user_d

def _uid_min(path="/etc/login.defs"):
    """login.defs UID_MIN (the first human uid), else the shadow-utils default."""
    try:
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                parts = line.split()
                if len(parts) >= 2 and parts[0] == "UID_MIN" and parts[1].isdigit():
                    return int(parts[1])
    except OSError:
        pass
    return 1000

class LayerError(ValueError):
    """A layer the caller depends on exists but cannot be read or parsed, or the
    operator tier cannot be located: the caller fails closed and writes nothing."""

def load_strict(paths):
    """deep_merge of every EXISTING path, lowest first. An absent path is skipped;
    one that exists but is not a readable regular file that parses raises LayerError
    naming the file (never its content) -- unlike _load_one, which degrades to {}."""
    if _toml is None:
        raise LayerError("no TOML parser (tomllib/tomli) is available")
    merged = {}
    for p in paths:
        if not p or not os.path.lexists(p):
            continue
        if not os.path.isfile(p):
            raise LayerError(f"{p}: not a regular file")
        try:
            with open(p, "rb") as fh:
                layer = _toml.load(fh)
        except OSError as exc:
            raise LayerError(f"{p}: unreadable ({exc.strerror})") from None
        except Exception:  # noqa: BLE001 -- any parse failure is a broken layer
            raise LayerError(f"{p}: does not parse as TOML") from None
        deep_merge(merged, normalize_mons_layer(layer))
    return merged

OPERATOR_MAX_BYTES = 1 << 20   # a mios.html tier is a few KiB; root never reads an unbounded file

def _read_owned(dfd, name, path, uids):
    """The bytes of `name` in dir fd `dfd`, or None when absent: never through a link,
    never blocking on a FIFO, a regular singly linked file owned by one of `uids`, at
    most OPERATOR_MAX_BYTES. Anything else raises LayerError naming the file."""
    import stat as _stat
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise LayerError(f"{path}: a symlink or unreadable ({exc.strerror})") from None
    try:
        st = os.fstat(fd)
        if not _stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
            raise LayerError(f"{path}: not a regular, singly linked file")
        if st.st_uid not in uids:
            raise LayerError(f"{path}: owned by uid {st.st_uid}, not by the operator")
        chunks, total = [], 0
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                return b"".join(chunks)
            total += len(chunk)
            if total > OPERATOR_MAX_BYTES:
                raise LayerError(f"{path}: larger than {OPERATOR_MAX_BYTES} bytes")
            chunks.append(chunk)
    finally:
        os.close(fd)

def load_operator_strict(op_file, uid):
    """load_strict for ROOT reading <home>/.config/mios/mios.toml and its mios.d, a tree
    the operator uid writes: the home is opened as given (root made the path to it),
    then each component below it with O_NOFOLLOW, and every file through _read_owned
    (owner: the operator or root). An absent .config/mios is an empty tier."""
    if _toml is None:
        raise LayerError("no TOML parser (tomllib/tomli) is available")
    cfg_dir = os.path.dirname(op_file)
    home = os.path.dirname(os.path.dirname(cfg_dir))
    flags = os.O_RDONLY | os.O_DIRECTORY
    try:
        dfd = os.open(home, flags)
    except OSError as exc:
        raise LayerError(f"{home}: the operator's home is not readable ({exc.strerror})") from None
    uids, merged = {uid, 0}, {}

    def parse(raw, path):
        try:
            return normalize_mons_layer(_toml.loads(raw.decode("utf-8")))
        except Exception:  # noqa: BLE001 -- any decode/parse failure is a broken layer
            raise LayerError(f"{path}: does not parse as TOML") from None

    def subdir(fd, name, path):
        try:
            return os.open(name, flags | os.O_NOFOLLOW, dir_fd=fd)
        except FileNotFoundError:
            return -1
        except OSError as exc:
            raise LayerError(f"{path}: a symlink or not a directory ({exc.strerror})") from None
    try:
        for part, path in ((".config", os.path.dirname(cfg_dir)), ("mios", cfg_dir)):
            nxt = subdir(dfd, part, path)
            if nxt < 0:
                return merged
            os.close(dfd)
            dfd = nxt
        raw = _read_owned(dfd, os.path.basename(op_file), op_file, uids)
        if raw is not None:
            deep_merge(merged, parse(raw, op_file))
        ddfd = subdir(dfd, "mios.d", os.path.join(cfg_dir, "mios.d"))
        if ddfd >= 0:
            try:
                for name in sorted(n for n in os.listdir(ddfd) if n.endswith(".toml") and not n.startswith(".")):
                    path = os.path.join(cfg_dir, "mios.d", name)
                    raw = _read_owned(ddfd, name, path, uids)
                    if raw is not None:
                        deep_merge(merged, parse(raw, path))
            finally:
                os.close(ddfd)
    finally:
        os.close(dfd)
    return merged

def _dotted_get(data, dotted):
    cur = data
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur

def _dotted_set(data, dotted, value):
    *parents, leaf = dotted.split(".")
    cur = data
    for part in parents:
        cur = cur.setdefault(part, {})
    cur[leaf] = value

def _expand_toggle(base, pattern):
    """The dotted keys `pattern` names where its parent tables exist in base; a '*'
    matches each sub-table base declares (the operator never creates a table)."""
    out = [("", base)]
    *parents, leaf = pattern.split(".")
    for part in parents:
        nxt = []
        for prefix, node in out:
            names = sorted(k for k, v in node.items() if isinstance(v, dict)) if part == "*" else [part]
            nxt += [(f"{prefix}{n}.", node[n]) for n in names if isinstance(node.get(n), dict)]
        out = nxt
    return [f"{prefix}{leaf}" for prefix, _node in out]

def _leaf_keys(data, prefix=""):
    for k, v in data.items():
        if isinstance(v, dict):
            yield from _leaf_keys(v, f"{prefix}{k}.")
        else:
            yield f"{prefix}{k}"

_CTRL = re.compile(r"[\x00-\x1f\x7f]")

def operator_account(base, getpw=None):
    """(username, home, uid) of the operator vendor/host [identity].username names, or LayerError."""
    username = str(((base or {}).get("identity") or {}).get("username") or "").strip()
    if not username:
        raise LayerError("no [identity].username in the vendor/host tiers names the operator")
    if getpw is None:
        import pwd
        getpw = pwd.getpwnam
    try:
        pw = getpw(username)
    except (KeyError, OSError):
        raise LayerError(f"operator account {username!r} (vendor/host [identity].username) is absent") from None
    return username, pw.pw_dir, int(getattr(pw, "pw_uid", -1))

def operator_inputs(getpw=None, euid=None, uid_min=None, base=None):
    """(operator mios.toml, its mios.d, reason, system): the user tier mios.html writes.
    MIOS_USER_TOML names it explicitly; a human caller (non-root, >= UID_MIN) keeps its
    own; a system caller (root or a service uid, whose "~" is not the operator's) takes
    [identity].username from the vendor + host tiers (base) ONLY and reads that account's
    ~/.config/mios. No operator named, or the account absent: LayerError."""
    euid = os.geteuid() if euid is None else euid
    uid_min = _uid_min() if uid_min is None else uid_min
    system = euid == 0 or euid < uid_min
    explicit = os.environ.get("MIOS_USER_TOML")
    if explicit:
        user_d = os.environ.get("MIOS_USER_TOML_D") or os.path.join(os.path.dirname(explicit), "mios.d")
        return explicit, user_d, "explicit MIOS_USER_TOML", system
    if not system:
        *_lower, user, user_d = _tier_dirs()
        return user, user_d, "human caller's own tier", system
    username, home, _uid = operator_account(base, getpw)
    if not os.path.isdir(home):
        # An absent operator file means "nothing saved yet"; an invisible HOME (a unit's
        # ProtectHome=, an unmounted /var/home) would look the same, so it fails closed.
        raise LayerError(f"operator {username!r}'s home is not visible to this process "
                         "(absent, or hidden by the unit's ProtectHome=)")
    cfg = os.path.join(home, ".config", "mios")
    return os.path.join(cfg, "mios.toml"), os.path.join(cfg, "mios.d"), f"operator tier of {username!r}", system

def base_view():
    """The vendor + host tiers (with their mios.d) merged strictly, [ports] NOT yet
    derived: what root code acts on that takes nothing from any user tier. A layer
    that exists but does not parse, or no layer at all, raises LayerError."""
    vendor, vendor_d, host, host_d, _user, _user_d = _tier_dirs()
    base = load_strict([vendor] + _frags(vendor_d) + [host] + _frags(host_d))
    if not base:
        raise LayerError("no vendor/host mios.toml layer could be read")
    return base

def operator_view(getpw=None, euid=None, uid_min=None):
    """(data, reason, taken) for code that acts on the operator's mios.html values.

    A system caller (root, a service uid) merges the vendor + host tiers in full and
    takes from the operator tier -- a file a lower-privileged uid writes -- ONLY what
    vendor/host [security.operator_tier] allow: `values` (credential strings without
    control characters), `lines` (strings of newline-separated entries, such as SSH
    public keys, each line without control characters) and `toggles` (booleans; '*'
    matches a table vendor/host declare). Usernames, surface lists, paths, units, hosts, ports and public_host
    therefore never come from the operator tier. A `values` key the operator set but
    that is refused raises LayerError: the operator's credential is present but
    unusable, and the vendor/host default must never replace it (a refused toggle
    keeps the vendor/host value -- they default off). Root reads the operator's own
    files through load_operator_strict (no link, owner, size cap). A human caller reads
    its own tier in full (no privilege is crossed). Every existing layer must parse.
    [ports] derive from [ports.categories] as load_merged does; no DB overlay.
    `taken` lists the dotted keys the operator tier supplied."""
    base = base_view()
    op_file, op_d, reason, system = operator_inputs(getpw, euid, uid_min, base)
    if system and not os.environ.get("MIOS_USER_TOML"):
        op = load_operator_strict(op_file, operator_account(base, getpw)[2])
    else:
        op = load_strict([op_file] + _frags(op_d))
    policy = (base.get("security") or {}).get("operator_tier") or {}
    values, toggles = policy.get("values"), policy.get("toggles")
    if not isinstance(values, list) or not isinstance(toggles, list):
        raise LayerError("[security.operator_tier] values/toggles are missing from the vendor/host tiers")
    lines = policy.get("lines", [])
    if not isinstance(lines, list):
        raise LayerError("[security.operator_tier] lines must be a list of dotted keys")
    taken = [d for d in values + lines if isinstance(_dotted_get(op, d), str) and _dotted_get(op, d)]
    if not system:
        deep_merge(base, op)
        return derive_ports(base), reason, frozenset(taken)
    taken, refused = [], []
    for dotted in values + lines:
        v = _dotted_get(op, dotted)
        if v is None or v == "":
            continue
        # A `lines` key may hold newline-separated entries; every entry is still a plain line.
        bad = (not isinstance(v, str) or any(_CTRL.search(part) for part in v.split("\n"))
               if dotted in lines else not isinstance(v, str) or _CTRL.search(v))
        if bad:
            why = "control characters" if isinstance(v, str) else f"a {type(v).__name__}, not a string"
            raise LayerError(f"{op_file}: the operator's {dotted} is refused ({why}) -- fix it in "
                             "mios.html; no surface falls back to the vendor/host default")
        _dotted_set(base, dotted, v)
        taken.append(dotted)
    for pattern in toggles:
        for dotted in _expand_toggle(base, pattern):
            v = _dotted_get(op, dotted)
            if v is None:
                continue
            if not isinstance(v, bool):
                refused.append(dotted)
                continue
            _dotted_set(base, dotted, v)
            taken.append(dotted)
    if refused:
        reason += "; refused toggle(s) (not a boolean; the vendor/host value is kept): " + ", ".join(refused)
    ignored = len(set(_leaf_keys(op)) - set(taken) - set(refused))
    if ignored:
        reason += f"; {ignored} other operator-tier key(s) ignored ([security.operator_tier] only)"
    return derive_ports(base), reason, frozenset(taken)

_EXPAND_CACHE = [None, None]

def expand_refs(data, value):
    """value with each ${MIOS_*} reference rendered exactly as install.env carries it
    (emit_exports over `data`, cached for that dict). An unresolved one: LayerError."""
    text = str(value)
    if "${" not in text:
        return text
    if _EXPAND_CACHE[0] is not data:
        _EXPAND_CACHE[0], _EXPAND_CACHE[1] = data, emit_exports(data)
    exports = _EXPAND_CACHE[1]
    out = re.sub(r"\$\{(MIOS_[A-Za-z0-9_]+)\}", lambda m: exports.get(m.group(1), m.group(0)), text)
    if "${" in out:
        raise LayerError(f"unresolved reference in {text!r}")
    return out

def layer_paths(environ=None):
    """The overlay layer paths, lowest precedence first, EXPANDED to include
    drop-in fragments. Resolved from the environment at CALL time (not import
    time) so a caller / test / CI on a non-FHS host can retarget a layer via
    MIOS_VENDOR_TOML / MIOS_HOST_TOML / MIOS_USER_TOML / MIOS_TOML_ROOT (and the
    *_TOML_D fragment-dir overrides) AFTER this module is imported.

    Ordering is TIER-MAJOR (vendor < host < user); within each tier the monolith
    seeds LOWEST, then that tier's mios.d/*.toml fragments (lexical basename)
    deep-merge over it. Tier is the primary precedence key -- a vendor fragment
    can NEVER outrank a higher tier (the XDG/git-config scope model, not
    systemd's global flat sort). NO-OP when no mios.d/ exists: every _frags()
    glob is empty and this returns exactly [vendor, host, user] as before."""
    vendor, vendor_d, host, host_d, user, user_d = _tier_dirs(environ)
    return ([vendor] + _frags(vendor_d)
            + [host] + _frags(host_d)
            + [user] + _frags(user_d))

def deep_merge(dst, src):
    """Recursively merge src into dst. Non-empty scalars/lists overwrite; an empty
    string never overrides a non-empty value below it (the mios.toml overlay rule)."""
    for k, v in src.items():
        if isinstance(v, dict) and isinstance(dst.get(k), dict):
            deep_merge(dst[k], v)
        elif isinstance(v, str) and v == "" and dst.get(k) not in (None, ""):
            continue
        else:
            dst[k] = v
    return dst

_PALETTE_VARIANTS = ("dark", "light")

def apply_named_palette(merged):
    """Lay the palette a tier selects over [colors]: [theme].palette_name = "<name>" takes
    [theme.palettes.<name>] (its strings, "label" aside) over [colors] and its dark / light
    tables over [theme.palette.dark] / [theme.palette.light]. "mios", "" or no selection, or a
    name with no table, keeps [colors] (a typo in a person's tier never blanks a desktop).
    Rust peer: tools/native/mios-resolver/src/palette.rs apply_named."""
    theme = merged.get("theme") if isinstance(merged, dict) else None
    if not isinstance(theme, dict):
        return merged
    name = theme.get("palette_name")
    if not isinstance(name, str) or name in ("", "mios"):
        return merged
    chosen = (theme.get("palettes") or {}).get(name) if isinstance(theme.get("palettes"), dict) else None
    if not isinstance(chosen, dict):
        return merged
    colors = merged.setdefault("colors", {})
    if isinstance(colors, dict):
        colors.update({k: v for k, v in chosen.items() if isinstance(v, str) and k != "label"})
    for variant in _PALETTE_VARIANTS:
        over = chosen.get(variant)
        if not isinstance(over, dict):
            continue
        palette = theme.setdefault("palette", {})
        if not isinstance(palette, dict):
            return merged
        target = palette.setdefault(variant, {})
        if isinstance(target, dict):
            target.update(over)
    return merged

def normalize_mons_layer(layer):
    """Normalize one raw game-schema input layer, never a completed tier fold.

    Canonical nonempty values win within this document. Normalizing before
    deep_merge preserves higher-tier preferences written with the legacy key.
    Typed catalogues/pointers are exact aliases; paths, prose, env and state
    values are not general replacement targets. Rust peer: merge.rs.
    """
    if not isinstance(layer, dict):
        return layer

    def rename(table):
        if "tamagotchi" in table:
            previous = table.pop("tamagotchi")
            if "mons" in table:
                current = table.pop("mons")
                if isinstance(previous, dict) and isinstance(current, dict):
                    previous = deep_merge(previous, current)
                elif current != "" or previous == "":
                    previous = current
            table["mons"] = previous

    def at(*path):
        current = layer
        for part in path:
            if not isinstance(current, dict):
                return None
            current = current.get(part)
        return current

    def tokens(items, old, new):
        if isinstance(items, list):
            for index, item in enumerate(items):
                if isinstance(item, str) and item == old:
                    items[index] = new

    rename(layer)
    categories = at("rust", "categories")
    if isinstance(categories, dict):
        rename(categories)
        for group in ("owners", "roles"):
            groups = categories.get(group)
            if isinstance(groups, dict):
                for members in groups.values():
                    tokens(members, "tamagotchi", "mons")
        tokens(categories.get("binaries"), "mios-tamagotchi", "mios-mons")
        for category in categories.values():
            if isinstance(category, dict):
                if category.get("binary") == "mios-tamagotchi":
                    category["binary"] = "mios-mons"
                tokens(category.get("crates"), "mios-tamagotchi", "mios-mons")
    tokens(at("generation", "walk", "excluded_sections"), "tamagotchi", "mons")
    # Retained canonical app lists must name the new real executable; custom
    # user executable registrations still require their existing strict proof.
    tokens(at("keybindings", "global", "controller", "nav", "apps", "mon", "exe"),
           "/usr/bin/mios-tamagotchi", "/usr/bin/mios-mons")
    native = at("build", "native")
    if isinstance(native, dict):
        for field in ("windows_only", "windows_shared"):
            tokens(native.get(field), "mios-tamagotchi", "mios-mons")
        categories = native.get("categories")
        if isinstance(categories, dict):
            for category in categories.values():
                if isinstance(category, dict):
                    tokens(category.get("binaries"), "mios-tamagotchi", "mios-mons")
        aliases = native.get("aliases")
        if isinstance(aliases, dict):
            for alias in aliases.values():
                if isinstance(alias, dict) and alias.get("binary") == "mios-tamagotchi":
                    alias["binary"] = "mios-mons"
    popups = at("terminal", "popups")
    if isinstance(popups, dict):
        for field in ("window_size_source", "menu_width_source", "menu_height_source",
                      "dialog_width_source", "dialog_height_source", "tooltip_width_source",
                      "tooltip_height_source", "font_width_source", "font_height_source", "aspect_source"):
            value = popups.get(field)
            if isinstance(value, str) and value.startswith("tamagotchi."):
                popups[field] = "mons." + value[len("tamagotchi."):]
    return layer

def _load_one(path):
    if not path or not os.path.isfile(path) or _toml is None:
        return {}
    try:
        with open(path, "rb") as fh:
            return normalize_mons_layer(_toml.load(fh))
    except Exception:  # noqa: BLE001 -- a broken overlay layer must not crash a reader
        return {}

import json
import shutil
import subprocess

def _native_resolver_json():
    if os.environ.get("MIOS_RESOLVER_NATIVE") == "0":
        return None
    binary = shutil.which("mios-resolver")
    if not binary:
        return None
    try:
        # Require the raw-layer normalization capability explicitly. Versions
        # share one package number; an older installed binary must fail this
        # handshake and leave each raw file to the Python compatibility peer.
        res = subprocess.run([binary, "--require-mons-layer-normalization", "--emit=json"],
                             capture_output=True, text=True, timeout=5)
        if res.returncode == 0:
            return json.loads(res.stdout)
    except Exception:
        pass
    return None

_LOAD_MERGED_CACHE = None
_RESOLVED_EXPORTS_CACHE = None

def clear_cache():
    global _LOAD_MERGED_CACHE, _RESOLVED_EXPORTS_CACHE
    _LOAD_MERGED_CACHE = None
    _RESOLVED_EXPORTS_CACHE = None

def resolved_export(name: str) -> str:
    """One MIOS_* value exactly as the resolver renders it into install.env.

    The layered SSOT (layer_paths(): vendor < host < user, each tier with its
    mios.d fragments, plus the DB overlay when authoritative), the
    [ports.categories] derivation, the [ports].stack_id offset, non-empty
    MIOS_* process inputs (overlay_inputs) and ${MIOS_*} cross-references --
    the path `python3 mios_toml.py` prints, cached per process beside
    load_merged() and dropped by clear_cache().

    Raises KeyError when NAME is absent, empty or still names an unresolved
    ${...}: a consumer fails on a missing setting instead of substituting a
    literal of its own."""
    global _RESOLVED_EXPORTS_CACHE
    if _RESOLVED_EXPORTS_CACHE is None:
        import copy
        data = copy.deepcopy(load_merged())
        overlay_inputs(data)
        _RESOLVED_EXPORTS_CACHE = emit_exports(data)
    value = _RESOLVED_EXPORTS_CACHE.get(name, "")
    if not value or "${" in value:
        raise KeyError(f"{name} does not resolve from the layered mios.toml SSOT")
    return value

def derive_ports(merged):
    """Allocate every [ports] value from the [ports.categories] schema, IN PLACE.

    This runs AFTER layer merging, so it is the live runtime allocator: a
    factory/OEM default in the vendor mios.toml, an operator override in
    /etc/mios/mios.toml, or a user override in ~/.config/mios/mios.toml all feed
    the same derivation and the result is what every consumer sees -- userenv.sh
    exports, /etc/mios/install.env, the Quadlet render, the firewall phases and
    the Containerfile build args.

    A member's port is  base + index_in_members * stride.  Because `members` is
    ordered, adding or removing a service reallocates the category with no hand
    edit and no chance of a collision. `pinned` entries are protocol contracts
    (DNS/53) and are emitted verbatim.

    The flat [ports] table in the vendor file is a rendered projection kept for
    readability and drift-gating; the derivation OVERRIDES it, so an operator who
    retargets a category base is never silently beaten by a stale vendor literal.
    """
    ports = merged.get("ports")
    if not isinstance(ports, dict):
        return merged
    cats = ports.get("categories")
    if not isinstance(cats, dict):
        return merged

    for _cat, cfg in sorted(cats.items()):
        if not isinstance(cfg, dict):
            continue
        try:
            base = int(cfg.get("base", 0))
            stride = int(cfg.get("stride", 1))
        except (TypeError, ValueError):
            continue
        members = cfg.get("members")
        if isinstance(members, list):
            for idx, member in enumerate(members):
                if isinstance(member, str) and member:
                    ports[member] = base + idx * stride
        pinned = cfg.get("pinned")
        if isinstance(pinned, dict):
            for name, value in pinned.items():
                try:
                    ports[name] = int(value)
                except (TypeError, ValueError):
                    continue
    return merged

def load_merged(layers=None):
    """Full three-layer overlay (vendor < host < user), highest wins."""
    global _LOAD_MERGED_CACHE
    if layers is None and _LOAD_MERGED_CACHE is not None:
        return _LOAD_MERGED_CACHE

    # Native resolution supplies the file-layer baseline; the DB overlay and
    # derived ports still apply before caching, just as in the Python fallback.
    nat = _native_resolver_json() if layers is None else None
    # An older installed resolver may return both spellings after losing their
    # tier provenance. Detect that result and re-read individual raw files;
    # never merge the completed legacy and canonical roots after the fact.
    import copy
    native_canonical = (isinstance(nat, dict) and isinstance(nat.get("merged"), dict)
                        and normalize_mons_layer(copy.deepcopy(nat["merged"])) == nat["merged"])
    # A person's or a service's own layers, kept to see whether they set what only root decides ([settings_page].fixed).
    own, above = set(), []
    if layers is None:
        _, _, _, _, user, user_d = _tier_dirs()
        own = {user, *_frags(user_d)}
    if native_canonical:
        merged = nat["merged"]
        above = [_own_layer(p) for p in sorted(own) if os.path.isfile(p)]       # the resolver merged them already
    else:
        merged = {}
        for p in (layers if layers is not None else layer_paths()):
            layer = _load_one(p)
            deep_merge(merged, layer)
            if layers is None and p in own:
                above.append(layer)
        apply_named_palette(merged)       # the native resolver applies it in its own merge

    db_cfg, db_used = None, False
    if layers is None:
        try:
            import mios_db_config
            if mios_db_config.is_db_authoritative():
                db_cfg = mios_db_config.load_db_config()
                if db_cfg:
                    db_used = True
                    orig_packages = merged.get("packages")
                    deep_merge(merged, normalize_mons_layer(db_cfg))
                    if orig_packages:
                        if "packages" not in merged or not isinstance(merged["packages"], dict) or not merged["packages"]:
                            merged["packages"] = orig_packages
                        else:
                            for pkg_name, pkg_data in orig_packages.items():
                                if pkg_name not in merged["packages"]:
                                    merged["packages"][pkg_name] = pkg_data
        except Exception:
            pass

    if layers is None:      # what a person's or a service's own file, or the database, may not change
        keep_fixed(merged, above + ([db_cfg] if db_used else []))

    # Allocate ports from [ports.categories] AFTER every layer (and the DB
    # overlay) has merged, so operator/user overrides of a category base or
    # member list re-derive live instead of losing to the vendor flat table.
    derive_ports(merged)

    if layers is None:
        _LOAD_MERGED_CACHE = merged
    return merged

def load_vendor():
    """Vendor-only view (monolith + /usr/lib/mios/mios.d fragments) -- what the
    offline drift-gates intentionally read. Includes vendor fragments so that a
    section migrated out of the monolith into a mios.d/ fragment (R6) stays
    visible to the gates. No-op vs the old monolith-only view until the first
    vendor fragment exists."""
    vendor, vendor_d, *_ = _tier_dirs()
    merged = {}
    deep_merge(merged, _load_one(vendor))
    for p in _frags(vendor_d):
        deep_merge(merged, _load_one(p))
    return merged

def load_host():
    """The vendor and host tiers, which only root writes, without a user's tier and without the database: for settings
    that say who may do what. Like load_merged it reads past a broken file."""
    vendor, vendor_d, host, host_d, *_ = _tier_dirs()
    return load_merged([vendor, *_frags(vendor_d), host, *_frags(host_d)])

def _own_layer(path):
    """One file of a person's or a service's own tier, read only to see what it sets; {} when it does not parse."""
    try:
        with open(path, "rb") as fh:
            return _toml.load(fh)
    except Exception:  # noqa: BLE001 -- a broken layer sets nothing
        return {}

def fixed_paths(data):
    """[settings_page].fixed of data: the dotted settings that only the shipped file and the machine's own files set."""
    names = section(data, "settings_page").get("fixed")
    return [n for n in names if isinstance(n, str) and n] if isinstance(names, list) else []

def is_fixed(dotted, names):
    """True when the setting dotted is one of names, lies in one, or holds one."""
    return any(dotted == n or dotted.startswith(n + ".") or n.startswith(dotted + ".") for n in names)

def _touches(layer, dotted):
    """True when layer sets dotted, or puts a value in place of a table on the way to it."""
    for part in dotted.split("."):
        if not isinstance(layer, dict) or part not in layer:
            return False
        layer = layer[part]
        if not isinstance(layer, dict):
            return True
    return True

def keep_fixed(data, above, trusted=None):
    """data with each fixed setting ([settings_page].fixed) as the vendor and host tiers have it, whenever one of the
    layers above them sets it: a person's or a service's own file, or the database. These settings widen what a service
    may run or who may reach it, so only root decides them. trusted: a configuration that already holds them so (else
    load_host() is read, and only when needed). Changes data in place and returns it."""
    import copy
    names = ["settings_page", *fixed_paths(data if trusted is None else trusted)]
    if not any(_touches(layer, n) for layer in above if isinstance(layer, dict) for n in names):
        return data
    trusted = load_host() if trusted is None else trusted
    for dotted in ["settings_page", *fixed_paths(trusted)]:
        *parents, leaf = dotted.split(".")
        want, node = _dotted_get(trusted, dotted), data
        for part in parents:
            if not isinstance(node.get(part), dict):
                if want is None:
                    break
                node[part] = {}
            node = node[part]
        else:
            if want is None:
                node.pop(leaf, None)
            else:
                node[leaf] = copy.deepcopy(want)
    return data

def section(data, name):
    """A [table] (or dotted [a.b]) sub-dict, or {} if absent."""
    cur = data
    for part in name.split("."):
        if not isinstance(cur, dict):
            return {}
        cur = cur.get(part, {})
    return cur if isinstance(cur, dict) else {}

def port_keys(data):
    """Numeric [ports] keys (stack_id is an offset, not a port): the ONE derivation both
    tools/check-ssot.py and tools/check-runtime.py gate on (WS-DEDUP task_3479)."""
    ports = (data or {}).get("ports") or {}
    return {k for k, v in ports.items() if isinstance(v, int) and k != "stack_id"}

def get(sect, key, default=None, data=None):
    """One [sect].key value from the merged overlay (or a supplied `data`)."""
    if data is None:
        try:
            import mios_db_config
            if mios_db_config.is_db_authoritative() and not is_fixed(f"{sect}.{key}", fixed_paths(load_merged())):
                db_cfg = mios_db_config.load_db_config()
                if db_cfg:
                    sect_dict = section(normalize_mons_layer(db_cfg), sect)
                    if key in sect_dict:
                        return sect_dict[key]
        except Exception:
            pass

    d = data if data is not None else load_merged()
    return section(d, sect).get(key, default)

PALETTE_DEFAULTS = {
    "bg": "#282262", "fg": "#E7DFD3", "accent": "#1A407F", "cursor": "#F35C15",
    "success": "#3E7765", "warning": "#F35C15", "error": "#DC271B", "info": "#1A407F",
    "muted": "#948E8E", "subtle": "#B7C9D7", "earth": "#734F39", "silver": "#E0E0E0",
    "ansi_0_black": "#282262", "ansi_1_red": "#DC271B", "ansi_2_green": "#3E7765",
    "ansi_3_yellow": "#F35C15", "ansi_4_blue": "#1A407F", "ansi_5_magenta": "#734F39",
    "ansi_6_cyan": "#B7C9D7", "ansi_7_white": "#E7DFD3", "ansi_8_bright_black": "#948E8E",
    "ansi_9_bright_red": "#FF6B5C", "ansi_10_bright_green": "#5FAA8E",
    "ansi_11_bright_yellow": "#FF8540", "ansi_12_bright_blue": "#3D6BA8",
    "ansi_13_bright_magenta": "#9D7660", "ansi_14_bright_cyan": "#E0E0E0",
    "ansi_15_bright_white": "#FFFFFF",
}

def is_dark_colour(colour):
    """White text reads better on this #RRGGBB colour than black text."""
    red, green, blue = (c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
                        for c in (int(colour[i:i + 2], 16) / 255 for i in (1, 3, 5)))
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue < 0.179


def colors(data=None):
    """Resolved palette: mios.toml [colors] over PALETTE_DEFAULTS (SSOT wins)."""
    if data is None:
        try:
            import mios_db_config
            if mios_db_config.is_db_authoritative():
                db_cfg = mios_db_config.load_db_config()
                if db_cfg:
                    c = section(db_cfg, "colors")
                    return {k: str(c.get(k, v)) for k, v in PALETTE_DEFAULTS.items()}
        except Exception:
            pass

    c = section(data if data is not None else load_merged(), "colors")
    return {k: str(c.get(k, v)) for k, v in PALETTE_DEFAULTS.items()}

def float_allowlist(data=None):
    """Resolved float allowlist table from mios.toml [build.float]."""
    d = data if data is not None else load_vendor()
    return section(d, "build.float")

class EdgeInsetsError(ValueError):
    """[theme].padding / [theme].scrollbar_state outside the grammar MiOS accepts."""

# The non-negative integer subset of the Windows Terminal profile `padding` grammar.
_WT_PADDING = re.compile(r"([0-9]+)(?: *, *([0-9]+)(?: *, *([0-9]+) *, *([0-9]+))?)?")  # fullmatch only
_WT_SCROLLBAR_STATES = ("visible", "hidden", "always")

def edge_insets(data):
    """The ONE parser of the terminal edge intent: {left, top, right, bottom,
    scrollbar_hidden} from [theme].padding ("#", "#, #" = left-right then
    top-bottom, or "#, #, #, #" = left, top, right, bottom) and
    [theme].scrollbar_state. Parity table: usr/share/mios/theme/fixtures/edge/padding-cases.tsv."""
    theme = section(data, "theme")
    raw = theme.get("padding")
    m = None if isinstance(raw, bool) or raw is None else _WT_PADDING.fullmatch(str(raw))
    if not m:
        raise EdgeInsetsError(f"[theme].padding: '{'' if raw is None else raw}' is not a non-negative integer WT padding")
    a, b, c, d = m.groups()
    if b is None:
        left = top = right = bottom = int(a)
    elif c is None:
        left = right = int(a)
        top = bottom = int(b)
    else:
        left, top, right, bottom = int(a), int(b), int(c), int(d)
    state = theme.get("scrollbar_state")
    if state not in _WT_SCROLLBAR_STATES:
        raise EdgeInsetsError(f"[theme].scrollbar_state: '{state}' is not one of "
                              + ", ".join(_WT_SCROLLBAR_STATES))
    return {"left": left, "top": top, "right": right, "bottom": bottom,
            "scrollbar_hidden": state == "hidden"}

def vendor_tree(root):
    """Vendor tier (monolith + usr/lib/mios/mios.d) of the tree at root; MIOS_VENDOR_TOML[_D] override it."""
    vendor = os.environ.get("MIOS_VENDOR_TOML") or os.path.join(root, "usr", "share", "mios", "mios.toml")
    frag_dir = os.environ.get("MIOS_VENDOR_TOML_D") or os.path.join(root, "usr", "lib", "mios", "mios.d")
    return load_merged([vendor] + _frags(frag_dir))

VENDORED_DIR = "usr/share/mios/vendored"   # tracked only as its bundles (*.tar); the image overlay unpacks them
_BUNDLE_SHA = {}

def _vendored_cache(root):
    """$XDG_CACHE_HOME (else ~/.cache)/mios/vendored, or a per-uid temp dir when that is unwritable or inside the
    tree: unpacked members never land in a checkout below "/"."""
    import tempfile
    tree = os.path.realpath(root)
    for cand in (os.path.join(os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"), "mios", "vendored"),
                 os.path.join(tempfile.gettempdir(), f"mios-vendored-{os.getuid()}")):
        if tree != os.path.sep and os.path.commonpath([os.path.realpath(cand), tree]) == tree:
            continue
        try:
            os.makedirs(cand, mode=0o700, exist_ok=True)
        except OSError:
            continue
        if os.access(cand, os.W_OK):
            return cand
    raise OSError(f"no writable cache dir outside {root} for vendored members")

def _sha256_of(fh):
    import hashlib
    h = hashlib.sha256()
    for chunk in iter(lambda: fh.read(1 << 20), b""):
        h.update(chunk)
    return h.hexdigest()

def _sha256_path(path):
    with open(path, "rb") as fh:
        return _sha256_of(fh)

def vendored_member(root, rel):
    """The path of vendored file rel (tree-relative, e.g. usr/share/mios/vendored/fonts/geist-nerd.zip) under root.

    A loose file (an image, where 01-system-files-overlay.sh unpacked the bundles, or a checkout after
    mios-mcp-server --install-native) is returned as is. Otherwise the member is read from the
    usr/share/mios/vendored/*.tar bundle that holds it into a cache keyed by that bundle's sha256
    (_vendored_cache), so a rebuilt bundle never serves a stale member; a cached copy is served only
    when its sha256 matches the member's. Raises FileNotFoundError naming
    the member when rel leaves the tree, is not under the vendored dir, or no bundle holds it as a file."""
    import hashlib
    import shutil
    import tarfile
    import tempfile
    rel = os.path.normpath(str(rel).replace("\\", "/").lstrip("/")).replace(os.sep, "/")
    if rel == ".." or rel.startswith("../"):
        raise FileNotFoundError(f"{rel}: leaves the tree")
    loose = os.path.join(root, *rel.split("/"))
    if os.path.isfile(loose):
        return loose
    member = rel[len(VENDORED_DIR) + 1:] if rel.startswith(VENDORED_DIR + "/") else ""
    if not member:
        raise FileNotFoundError(f"{rel}: not a file in the tree and not a member under {VENDORED_DIR}/")
    vdir = os.path.join(root, *VENDORED_DIR.split("/"))
    for bundle in sorted(glob.glob(os.path.join(glob.escape(vdir), "*.tar"))):
        with tarfile.open(bundle) as tf:
            info = next((i for i in tf.getmembers() if i.name == member and i.isreg()), None)
            if info is None:
                continue
            st = os.stat(bundle)
            key = (os.path.realpath(bundle), st.st_size, st.st_mtime_ns, st.st_ino)
            if key not in _BUNDLE_SHA:   # memoised per process: hashing a bundle reads all of it
                with open(bundle, "rb") as fh:
                    _BUNDLE_SHA[key] = hashlib.sha256(fh.read()).hexdigest()
            dest = os.path.join(_vendored_cache(root), _BUNDLE_SHA[key][:32], *member.split("/"))
            # A cached copy is trusted only when its sha256 equals the member's: the cache sits in a
            # user-writable dir, and a same-size truncation or edit must not be served.
            want = _sha256_of(tf.extractfile(info))
            if not (os.path.isfile(dest) and _sha256_path(dest) == want):
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                fd, tmp = tempfile.mkstemp(dir=os.path.dirname(dest), prefix=".member.")
                try:
                    with os.fdopen(fd, "wb") as out:
                        shutil.copyfileobj(tf.extractfile(info), out, 1 << 20)
                    if _sha256_path(tmp) != want:
                        raise OSError(f"vendored member {member}: extracted copy does not match {bundle}")
                    os.chmod(tmp, 0o644)
                    os.replace(tmp, dest)
                finally:
                    if os.path.exists(tmp):
                        os.unlink(tmp)
            return dest
    raise FileNotFoundError(f"vendored member {member} is in no bundle under {vdir}")

def private_group(username, getpw=None, getgr=None, getall=None):
    """The gid of username's own group when no other account is in it (the private group useradd makes), else None.

    A file root writes as root:<this group> 0640 is readable by that login only; with None the caller keeps it 0600."""
    import grp
    import pwd
    getpw, getgr, getall = getpw or pwd.getpwnam, getgr or grp.getgrgid, getall or pwd.getpwall
    try:
        pw = getpw(str(username or ""))
        group = getgr(pw.pw_gid)
        others = set(group.gr_mem) - {pw.pw_name}
        others |= {a.pw_name for a in getall() if a.pw_gid == pw.pw_gid and a.pw_name != pw.pw_name}
    except (KeyError, OSError, TypeError, ValueError):
        return None
    return None if others or pw.pw_uid == 0 else pw.pw_gid

def write_atomic(path, text, *, mode=None, gid=None):
    """Atomically replace text; preserve the existing mode unless explicitly supplied. `gid`: the file's group."""
    import stat
    import tempfile
    parent = os.path.dirname(path) or "."
    os.makedirs(parent, exist_ok=True)
    if mode is None:
        mode = stat.S_IMODE(os.stat(path).st_mode) if os.path.exists(path) else 0o644
    fd, tmp = tempfile.mkstemp(dir=parent, prefix=".mios-write.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as fh:
            fh.write(text)
            fh.flush()
            # Durable before the rename: a reset after rename must not leave an empty file
            # (a hard reset once left mios.toml at 0 bytes and every login failed).
            os.fsync(fh.fileno())
        if gid is not None:
            os.chown(tmp, -1, gid)   # before it is readable by the group, and before it has its name
        os.chmod(tmp, mode)
        os.replace(tmp, path)
        dirfd = os.open(parent, os.O_RDONLY)
        try:
            os.fsync(dirfd)
        finally:
            os.close(dirfd)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)

def golden_diff(path, rendered):
    """None when path holds exactly rendered, else one line naming the file and its first differing line."""
    try:
        with open(path, encoding="utf-8", newline="") as fh:
            committed = fh.read()
    except OSError as exc:
        return f"{path}: cannot read the committed golden ({exc.strerror}); run --write-fixture"
    if committed == rendered:
        return None
    old, new = committed.splitlines() + ["<end of file>"], rendered.splitlines() + ["<end of file>"]
    i = next((i for i, pair in enumerate(zip(old, new)) if pair[0] != pair[1]), None)
    return f"{path}: differs from the generator only in line endings" if i is None else (
        f"{path}:{i + 1}: committed {old[i]!r}, generator renders {new[i]!r}")

def golden_gate(tag, root, renders, write=False):
    """Regenerate (write) or diff every root-relative path in renders; 1 after printing each drift to stderr."""
    import sys
    drift = 0
    for rel, text in renders.items():
        path = os.path.join(root, rel)
        if write:
            write_atomic(path, text)
        elif (msg := golden_diff(path, text)):
            print(f"[{tag}] DRIFT {msg}", file=sys.stderr)
            drift = 1
    return drift

def canonical_name(dotted_path: str) -> str:
    """Lexical peer of mios_resolver.names.canonical_name."""
    body = re.sub(r"[^A-Z0-9_]", "_", dotted_path.upper())
    return body if body.startswith("MIOS_") else "MIOS_" + body


_PORT_ALIAS_STEMS = None


def _port_alias_stems():
    """[ports] key -> alias stem, from reference/alias-derivation.tsv (peer of names.rs)."""
    global _PORT_ALIAS_STEMS
    if _PORT_ALIAS_STEMS is None:
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "share", "mios", "reference", "alias-derivation.tsv")
        stems = {}
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                cols = line.rstrip("\n").split("\t")
                if line.startswith("#") or len(cols) < 2:
                    continue
                stems[cols[0]] = cols[1]
        _PORT_ALIAS_STEMS = stems
    return _PORT_ALIAS_STEMS


def get_aliases(dotted_path):
    aliases = []

    if dotted_path.startswith("converge."):
        aliases.append("MIOS_CONV_" + dotted_path[len("converge."):].upper().replace(".", "_").replace("-", "_"))
    elif dotted_path.startswith("ai.vllm."):
        suffix = dotted_path[len("ai.vllm."):].upper().replace(".", "_").replace("-", "_")
        if suffix == "V1_ENGINE":
            aliases.append("MIOS_VLLM_USE_V1")
        else:
            aliases.append(f"MIOS_VLLM_{suffix}")
    elif dotted_path.startswith("ai.sglang."):
        suffix = dotted_path[len("ai.sglang."):].upper().replace(".", "_").replace("-", "_")
        if suffix == "UNIFIED_RADIX_TREE":
            aliases.append("MIOS_SGLANG_ENABLE_UNIFIED_RADIX_TREE")
        elif suffix == "HIERARCHICAL_CACHE":
            aliases.append("MIOS_SGLANG_ENABLE_HIERARCHICAL_CACHE")
        else:
            aliases.append(f"MIOS_SGLANG_{suffix}")

    elif dotted_path == "identity.username":
        aliases.extend(["MIOS_USER", "MIOS_DEFAULT_USER"])
    elif dotted_path == "identity.uid":
        aliases.extend(["MIOS_UID", "MIOS_USER_UID"])
    elif dotted_path == "identity.fullname":
        aliases.append("MIOS_USER_FULLNAME")
    elif dotted_path == "identity.hostname":
        aliases.extend(["MIOS_HOSTNAME", "MIOS_DEFAULT_HOST"])
    elif dotted_path == "identity.shell":
        aliases.extend(["MIOS_USER_SHELL", "MIOS_DEFAULT_SHELL"])
    elif dotted_path == "identity.groups":
        aliases.extend(["MIOS_USER_GROUPS", "MIOS_DEFAULT_GROUPS"])
    elif dotted_path == "identity.default_password":
        aliases.append("MIOS_DEFAULT_PASSWORD")
    elif dotted_path == "accounts.db_backed":
        aliases.append("MIOS_ACCOUNTS_DB_BACKED")

    elif dotted_path == "locale.timezone":
        aliases.extend(["MIOS_TIMEZONE", "MIOS_DEFAULT_TIMEZONE"])
    elif dotted_path == "locale.keyboard_layout":
        aliases.extend(["MIOS_KEYBOARD", "MIOS_DEFAULT_KEYBOARD"])
    elif dotted_path == "locale.language":
        aliases.extend(["MIOS_LOCALE", "MIOS_DEFAULT_LOCALE"])

    elif dotted_path == "auth.ssh_key_action":
        aliases.append("MIOS_SSH_KEY_ACTION")
    elif dotted_path == "auth.password_policy":
        aliases.append("MIOS_PASSWORD_POLICY")

    elif dotted_path == "network.firewalld_default_zone":
        aliases.append("MIOS_FIREWALLD_ZONE")

    elif dotted_path.startswith("portal."):
        suffix = dotted_path[len("portal."):].upper().replace(".", "_").replace("-", "_")
        if suffix == "PUBLIC_HOST":
            aliases.append("MIOS_PUBLIC_HOST")
        else:
            aliases.append(f"MIOS_PORTAL_{suffix}")

    elif dotted_path.startswith("a2a."):
        name = dotted_path[len("a2a."):].upper().replace(".", "_")
        if name == "DISCOVER_PORT":
            aliases.append("MIOS_A2A_DISCOVER_PORT")
        elif name == "PUBLIC_DOMAIN":
            aliases.append("MIOS_PUBLIC_DOMAIN")
        else:
            aliases.append(f"MIOS_A2A_{name}")

    elif dotted_path == "agents.hermes.endpoint":
        aliases.append("MIOS_HERMES_WORKER_ENDPOINT")

    elif dotted_path.startswith("ai.") and not dotted_path.startswith("ai.vllm.") and not dotted_path.startswith("ai.sglang."):
        suffix = dotted_path[len("ai."):].upper().replace(".", "_").replace("-", "_")
        if suffix == "API_KEY" or suffix == "KEY":
            aliases.append("MIOS_AI_KEY")
        elif suffix == "EMBED_MODEL":
            aliases.append("MIOS_VERB_EMBED_MODEL")
        elif suffix == "STACK_MODEL":
            aliases.append("MIOS_STACK_MODEL")
        elif suffix == "CHAT_VISION_MODEL":
            aliases.append("MIOS_AGENT_PIPE_VISION_MODEL")
        elif suffix == "AGENT_VENV":
            aliases.append("MIOS_HERMES_VENV")
        elif suffix == "AGENT_INSTALL_DIR":
            aliases.append("MIOS_HERMES_DIR")
        elif suffix == "MICRO_MODEL":
            aliases.append("MIOS_MICRO_MODEL")
        elif suffix == "MICRO_ENDPOINT":
            aliases.append("MIOS_MICRO_ENDPOINT")
        elif suffix == "OPENCODE_GATEWAY_WORKDIR":
            aliases.append("MIOS_OPENCODE_WORKDIR")
        elif suffix == "OPENCODE_GATEWAY_TIMEOUT_S":
            aliases.append("MIOS_OPENCODE_TIMEOUT_S")
        elif suffix.startswith("OPENCODE_"):
            aliases.append(f"MIOS_{suffix}")
        elif suffix in {"ENDPOINT", "MODEL"}:
            aliases.extend([f"MIOS_AI_{suffix}", f"MIOS_{suffix}"])
        elif suffix in {"SYSTEM_PROMPT_FILE", "TOKENIZER_BACKEND",
                        "TOKENIZER_ENCODING", "TOKENIZER_CACHE_DIR", "TOKENIZER_PATH",
                        "HERMES_AGENT_REPO", "HERMES_AGENT_REF", "HERMES_BACKEND_URL",
                        "MCP_REGISTRY"}:
            aliases.append(f"MIOS_{suffix}")

    elif dotted_path.startswith("build."):
        name = dotted_path[len("build."):].upper().replace(".", "_")
        # AI_RAM_FLOOR_GB is deliberately absent: [ai].ram_floor_gb owns that
        # name already, with a different value (task_964; aliases.rs twin).
        if name in {"LOCAL_TAG", "RECHUNK_MAX_LAYERS"}:
            aliases.append(f"MIOS_{name}")
        else:
            aliases.append(f"MIOS_BUILD_{name}")

    elif dotted_path.startswith("code_mode."):
        name = dotted_path[len("code_mode."):].upper()
        aliases.append(f"MIOS_CODEMODE_{name}")

    elif dotted_path.startswith("colors."):
        name = dotted_path[len("colors."):].upper()
        if name.startswith("ANSI_"):
            aliases.append(f"MIOS_{name}")
        else:
            aliases.append(f"MIOS_COLOR_{name}")

    elif dotted_path.startswith("frontier."):
        name = dotted_path[len("frontier."):].upper()
        if name == "STREAM_TO_REASONING":
            aliases.append("MIOS_A2O_STREAM_REASONING")
        else:
            aliases.append(f"MIOS_A2O_{name}")

    elif dotted_path.startswith("paths."):
        name = dotted_path[len("paths."):].upper()
        if name == "MIOS_TOML":
            aliases.append("MIOS_TOML")
        elif name == "WSL_FIRSTBOOT_DONE":
            aliases.append("MIOS_WSLBOOT_DONE")
        elif name in ("LAUNCHER_SOCKET", "MIOS_LAUNCHER_SOCKET"):
            aliases.append("MIOS_LAUNCHER_SOCKET")
        else:
            aliases.append(f"MIOS_{name}")

    elif dotted_path.startswith("units."):
        # [units].forge -> MIOS_UNIT_FORGE (the name every consumer already uses).
        # Unit names carry '-' and '.' (var-lib-nfs-rpc_pipefs.mount), neither of
        # which is legal in a shell identifier -- left raw, `export` rejects the
        # whole assignment and the var is silently never emitted.
        tail = dotted_path[len("units."):].upper()
        aliases.append("MIOS_UNIT_" + re.sub(r"[^A-Z0-9]", "_", tail))

    elif dotted_path.startswith("urls."):
        # [urls].forge -> MIOS_FORGE_URL; the two repo URLs keep their own shape.
        name = dotted_path[len("urls."):].upper()
        # task_957: non_addressable is a list of port KEYS, not a URL, and no
        # consumer reads either spelling. REPO/BOOTSTRAP_REPO matched the default.
        if name == "LOCAL_FORGE_REPO":
            aliases.append("MIOS_LOCAL_FORGE_REPO")
        elif name == "BOOTSTRAP_REPO":
            pass  # [bootstrap].bootstrap_repo writes MIOS_BOOTSTRAP_REPO_URL; this key names it (names.rs twin)
        elif name != "NON_ADDRESSABLE":
            aliases.append(f"MIOS_{name}_URL")

    elif dotted_path.startswith("pgvector.") or dotted_path.startswith("pg."):
        prefix_len = len("pgvector.") if dotted_path.startswith("pgvector.") else len("pg.")
        name = dotted_path[prefix_len:].upper().replace(".", "_").replace("-", "_")
        if name == "DB_BACKEND":
            aliases.append("MIOS_DB_BACKEND")
        elif name == "RLS_ENABLE":
            aliases.append("MIOS_DB_RLS_ENABLE")
        else:
            aliases.append(f"MIOS_PG_{name}")
            aliases.append(f"MIOS_PGVECTOR_{name}")

    elif dotted_path.startswith("routing.") and not dotted_path.startswith("routing.domains."):
        name = dotted_path[len("routing."):].upper().replace(".", "_")
        aliases.append(f"MIOS_{name}")

    elif dotted_path == "polish.timeout_seconds":
        aliases.append("MIOS_POLISH_TIMEOUT_S")

    elif dotted_path == "refine.timeout_seconds":
        aliases.append("MIOS_REFINE_TIMEOUT_S")

    elif dotted_path == "security.fapolicyd_observe.enable":
        aliases.append("MIOS_FAPOLICYD_OBSERVE_ENABLE")

    elif dotted_path == "uki.verity_uki_build":
        aliases.append("MIOS_UKI_VERITY_BUILD")

    elif dotted_path.startswith("verity."):
        name = dotted_path[len("verity."):].upper()
        aliases.append(f"MIOS_{name}")

    elif dotted_path == "user.hostname":
        aliases.append("MIOS_HOSTNAME")

    elif dotted_path == "user.name":
        aliases.append("MIOS_USER_FULLNAME")

    elif dotted_path == "flatpaks.install":
        aliases.append("MIOS_FLATPAKS")

    elif dotted_path.startswith("llamacpp."):
        name = dotted_path[len("llamacpp."):].upper()
        if name == "CPU_NODE_THREADS":
            aliases.append("MIOS_CPU_NODE_THREADS")
        else:
            aliases.append(f"MIOS_LLAMACPP_{name}")

    elif dotted_path == "meta.mios_version":
        aliases.append("MIOS_VERSION")

    elif dotted_path.startswith("network.quadlet."):
        name = dotted_path[len("network.quadlet."):].upper()
        if name == "CORE_GATEWAY":
            aliases.append("MIOS_CORE_NET_GATEWAY")
        elif name == "CORE_SUBNET":
            aliases.append("MIOS_CORE_NET_SUBNET")
        elif name == "NETWORK":
            aliases.append("MIOS_QUADLET_NETWORK")
        elif name == "SUBNET":
            aliases.append("MIOS_QUADLET_SUBNET")

    elif dotted_path == "fs_watcher.watch_dirs":
        aliases.append("MIOS_FS_WATCHER_DIRS")

    elif dotted_path.startswith("ports.categories."):
        # Allocation SCHEMA (base/stride/members/pinned), not a port. Emitting
        # MIOS_PORT_CATEGORIES_<CAT>_BASE would invent ports that have no
        # [ports].<name> key and trip the globals-parity gate. The derived
        # values themselves are emitted from the flat [ports] keys.
        pass

    elif dotted_path.startswith("ports."):
        stem = _port_alias_stems().get(dotted_path[len("ports."):])
        if stem:
            aliases.extend([f"MIOS_PORT_{stem}", f"MIOS_{stem}_PORT"])

    elif dotted_path.startswith("image.sidecars."):
        name = dotted_path[len("image.sidecars."):].upper().replace(".", "_").replace("-", "_")
        if name.endswith("_VERSION"):
            base = name[:-len("_VERSION")]
            aliases.append(f"MIOS_{base}_VERSION")
        else:
            aliases.extend([f"MIOS_{name}_IMAGE", f"MIOS_{name}_VERSION"])

    elif dotted_path.startswith("services."):
        parts = dotted_path.split(".")
        if len(parts) >= 3:
            service = parts[1].upper().replace("-", "_")
            key = "_".join(parts[2:]).upper().replace("-", "_")
            if service == "WEBTOOLS":
                if key in {"USER", "UID", "GID"}:
                    aliases.append(f"MIOS_WEBTOOLS_{key}")
                elif key == "CDP_URL":
                    aliases.append("MIOS_CRAWL_CDP_URL")
                elif key == "CAMOUFOX":
                    aliases.append("MIOS_CRAWL_CAMOUFOX")
                elif key == "MIN_CHARS":
                    aliases.append("MIOS_CRAWL_MIN_CHARS")
                elif key.startswith("FIRECRAWL_") or key.startswith("CRAWL4AI_"):
                    aliases.append(f"MIOS_{key}")
            elif service == "FORGE" and key == "IMAGE":
                pass  # [image.sidecars].forge is MIOS_FORGE_IMAGE's one writer (names.rs twin)
            else:
                aliases.append(f"MIOS_{service}_{key}")

    elif dotted_path.startswith("storage.cephfs."):
        key = dotted_path[len("storage.cephfs."):].upper().replace(".", "_").replace("-", "_")
        if key == "XDG_CACHE_HOME_OVERRIDE":
            aliases.append("MIOS_XDG_CACHE_LOCAL_PATH")
        else:
            aliases.append(f"MIOS_CEPHFS_{key}")

    elif dotted_path.startswith("wsl2."):
        key = dotted_path[len("wsl2."):].upper().replace(".", "_").replace("-", "_")
        if key == "DESKTOP_COMPAT_GDK_BACKEND":
            aliases.append("MIOS_WSLG_GDK_BACKEND")
        elif key == "DESKTOP_COMPAT_MOZ_WAYLAND":
            aliases.append("MIOS_WSLG_MOZ_WAYLAND")
        elif key == "DESKTOP_COMPAT_QT_PLATFORM":
            aliases.append("MIOS_WSLG_QT_PLATFORM")
        elif key == "DEV_VM_QUADLET_NETWORK_MODE":
            aliases.append("MIOS_QUADLET_DEV_NETWORK_MODE")
        else:
            aliases.append(f"MIOS_WSL2_{key}")

    elif dotted_path.startswith("converge."):
        pass

    elif dotted_path.startswith("image.") and not dotted_path.startswith("image.sidecars."):
        key = dotted_path[len("image."):].upper().replace(".", "_").replace("-", "_")
        if key == "BRANCH":
            aliases.append("MIOS_BRANCH")
        elif key == "BASE":
            aliases.append("MIOS_BASE_IMAGE")
        elif key == "BIB":
            aliases.append("MIOS_BIB_IMAGE")
        elif key == "LOCAL_TAG":
            aliases.append("MIOS_LOCAL_TAG")
        elif key in {"REF", "NAME", "TAG"}:
            aliases.append(f"MIOS_IMAGE_{key}")

    elif dotted_path.startswith("versions."):
        key = dotted_path[len("versions."):].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_VERSION_{key}")

    elif dotted_path.startswith("desktop."):
        key = dotted_path[len("desktop."):].upper().replace(".", "_").replace("-", "_")
        if key == "COLOR_SCHEME":
            aliases.append("MIOS_COLOR_SCHEME")
        elif key == "FLATPAKS":
            aliases.append("MIOS_FLATPAKS")
        elif key == "SESSION":
            aliases.append(f"MIOS_DESKTOP_{key}")

    elif dotted_path.startswith("bootstrap.dev_vm."):
        key = dotted_path[len("bootstrap.dev_vm."):].upper().replace(".", "_").replace("-", "_")
        if key == "MACHINE_NAME":
            aliases.append("MIOS_BUILDER_DISTRO")
        elif key == "WSL_DISTRO":
            aliases.append("MIOS_WSL_DISTRO")
        elif key == "DISK_SIZE_GB":
            aliases.append("MIOS_DEV_VM_DISK_GB")
        elif key == "GPU_PASSTHROUGH":
            aliases.append("MIOS_DEV_VM_GPU")
        elif key == "HOST_RESERVE_CPU_PCT":
            aliases.append("MIOS_DEV_VM_CPU_RESERVE_PCT")
        elif key == "HOST_RESERVE_CPU_MIN":
            aliases.append("MIOS_DEV_VM_CPU_RESERVE_MIN")
        elif key == "HOST_RESERVE_MEMORY_PCT":
            aliases.append("MIOS_DEV_VM_MEMORY_RESERVE_PCT")
        elif key == "HOST_RESERVE_MEMORY_GB":
            aliases.append("MIOS_DEV_VM_MEMORY_RESERVE_GB")
        elif key == "HOST_RESERVE_DISK_GB":
            aliases.append("MIOS_DEV_VM_DISK_RESERVE_GB")
        elif key in {"BASE_IMAGE", "CPUS", "MEMORY_MB"}:
            aliases.append(f"MIOS_DEV_VM_{key}")
    elif dotted_path.startswith("bootstrap.host_storage."):
        key = dotted_path[len("bootstrap.host_storage."):].upper().replace(".", "_").replace("-", "_")
        if key == "SHRINK_MB":
            aliases.append("MIOS_DATA_DISK_MB")
        elif key == "DRIVE_LETTER":
            aliases.append("MIOS_DATA_DISK_LETTER")
    elif dotted_path.startswith("bootstrap.") and not dotted_path.startswith("bootstrap.dev_vm.") and not dotted_path.startswith("bootstrap.host_storage."):
        key = dotted_path[len("bootstrap."):].upper().replace(".", "_").replace("-", "_")
        if key == "MIOS_REPO":
            aliases.append("MIOS_REPO_URL")
        elif key == "BOOTSTRAP_REPO":
            aliases.append("MIOS_BOOTSTRAP_REPO_URL")
        elif key == "MODE":
            aliases.append(f"MIOS_BOOTSTRAP_{key}")

    elif dotted_path.startswith("reliability."):
        key = dotted_path[len("reliability."):].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_RELIABILITY_{key}")

    elif dotted_path.startswith("routing."):
        key = dotted_path[len("routing."):].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_ROUTING_{key}")
        if key.startswith("LAUNCH_"):
            aliases.append(f"MIOS_{key}")

    elif dotted_path.startswith("mios-find.") or dotted_path.startswith("mios_find."):
        prefix_len = len("mios-find.") if dotted_path.startswith("mios-find.") else len("mios_find.")
        key = dotted_path[prefix_len:].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_FIND_{key}")

    elif dotted_path.startswith("mios."):
        key = dotted_path[len("mios."):].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_{key}")

    elif dotted_path.startswith("code_server."):
        key = dotted_path[len("code_server."):].upper().replace(".", "_").replace("-", "_")
        aliases.append(f"MIOS_CODE_SERVER_{key}")

    elif dotted_path.startswith("offline.backup_") or dotted_path.startswith("offline.backup."):
        key = dotted_path.split("backup", 1)[1].lstrip("_.").upper().replace(".", "_").replace("-", "_")
        aliases.extend([f"MIOS_PG_BACKUP_{key}", f"MIOS_OFFLINE_BACKUP_{key}"])

    elif dotted_path.startswith("postgres.") or dotted_path.startswith("db.") or dotted_path.startswith("pgvector."):
        key = dotted_path.split(".", 1)[1].upper().replace(".", "_").replace("-", "_")
        aliases.extend([f"MIOS_DB_{key}", f"MIOS_POSTGRES_{key}", f"MIOS_PG_{key}", f"MIOS_PGVECTOR_{key}"])

    # Metadata and exported values use one identifier grammar, including nested tables.
    return list(dict.fromkeys(canonical_name(alias) for alias in aliases))

def walk(d, prefix=""):
    results = []
    if not isinstance(d, dict):
        return results
    for k, v in d.items():
        path = f"{prefix}.{k}" if prefix else k
        if path == "routing.domains":
            continue
        if isinstance(v, dict):
            results.extend(walk(v, path))
        else:
            results.append((path, v))
    return results

def secret_projection(data):
    """(dotted paths, env names) that [security.secret_keys].keys of `data` covers: every
    listed name, plus every walked leaf whose canonical name or an alias is listed, with ALL
    of that leaf's spellings (identity.default_password -> MIOS_IDENTITY_DEFAULT_PASSWORD
    and MIOS_DEFAULT_PASSWORD). The list is read from `data` only -- no second copy here.
    Twin of names::secret_projection in mios-resolver (Law 13)."""
    sk = _dotted_get(data, "security.secret_keys") if isinstance(data, dict) else None
    keys = sk.get("keys") if isinstance(sk, dict) else None
    keys = frozenset(k for k in keys if isinstance(k, str)) if isinstance(keys, list) else frozenset()
    paths, names = set(), set(keys)
    for dotted, _ in walk(data):
        projected = {canonical_name(dotted), *get_aliases(dotted)}
        if projected & keys:
            paths.add(dotted)
            names |= projected
    return frozenset(paths), frozenset(names)

REDACTED = "<redacted>"

def _toml_key(raw):
    return ".".join(part.strip().strip("\"'") for part in raw.split("."))

def _bracket_delta(text):
    text = re.sub(r'"(?:\\.|[^"\\])*"|\'[^\']*\'', "", text).split("#", 1)[0]
    return text.count("[") + text.count("{") - text.count("]") - text.count("}")

def redact_toml_text(text, paths):
    """One raw TOML layer with the value at every dotted path in `paths` (and any inline
    table holding one) replaced by "<redacted>", comments and layout kept. Fails closed:
    unless the result parses and every path reads back absent or redacted, ValueError
    (naming the path, never a value) -- the caller withholds the layer instead."""
    paths = frozenset(paths)
    out, table, depth, mstr, skip = [], "", 0, None, False
    for line in text.splitlines(keepends=True):
        if mstr or depth > 0:
            if mstr:
                mstr = None if line.count(mstr) % 2 else mstr
            else:
                depth += _bracket_delta(line)
            if not skip:
                out.append(line)
            continue
        skip = False
        head = re.match(r"\s*\[\[?([^\[\]]+)\]\]?\s*(#.*)?$", line)
        if head:
            table = _toml_key(head.group(1))
            out.append(line)
            continue
        kv = re.match(r"(\s*)([A-Za-z0-9_\-.\"' ]+?)\s*=\s*(.*)$", line.rstrip("\r\n"))
        if not kv:
            out.append(line)
            continue
        value = kv.group(3)
        if value[:3] in ('"""', "'''") and value[3:].count(value[:3]) % 2 == 0:
            mstr = value[:3]
        elif value[:1] in ("[", "{"):
            depth = max(0, _bracket_delta(value))
        dotted = (table + "." if table else "") + _toml_key(kv.group(2))
        if dotted in paths or (value[:1] == "{" and any(p.startswith(dotted + ".") for p in paths)):
            out.append(f'{kv.group(1)}{kv.group(2)} = "{REDACTED}"\n')
            skip = True
        else:
            out.append(line)
    result = "".join(out)
    try:
        parsed = _toml.loads(result)
    except Exception:
        raise ValueError("the redacted layer does not parse as TOML") from None
    for dotted in sorted(paths):
        if _dotted_get(parsed, dotted) not in (None, REDACTED):
            raise ValueError(f"{dotted} survived redaction")
    return result

def process_val(dotted, v, stack_offset=0):
    if isinstance(v, bool):
        return "true" if v else "false"
    if dotted.startswith("ports.") and dotted != "ports.stack_id":
        try:
            if int(v) != 53:
                return int(v) + stack_offset
        except (ValueError, TypeError):
            pass
    if isinstance(v, list):
        # A list of scalars stays comma-joined and unquoted, which is what every
        # consumer of a MIOS_*_LIST expects. A list of TABLES or of lists is
        # rendered as TOML inline syntax, matching mios-resolver.
        #
        # str(dict) gives a PYTHON REPR -- {'ordinal': '01', 'fatal': True} --
        # which only Python can parse and which disagreed with the Rust
        # resolver's TOML inline tables on 12 keys. That was the whole residual
        # of check_resolver_differential_parity, sitting exactly at its ceiling
        # of 12 with no headroom (task_3361). TOML wins because it is a real
        # format and because Rust is the destination tier.
        #
        # A boolean member renders as TOML spells it (`true`), never Python's
        # `True`: mios-resolver joined `["ai", 7, true]` as `ai,7,true` while this
        # twin printed `ai,7,True` (Law 13; tests/test-resolver-dropin-parity.py).
        return ",".join(
            _toml_inline(x) if isinstance(x, (dict, list, bool)) else str(x) for x in v
        )
    return v


def _toml_inline(v):
    """Render a value as TOML inline syntax, byte-compatible with the toml crate.

    Key order inside a table is alphabetical among scalars and arrays, with
    nested TABLES emitted last -- that is what the Rust serializer does, and the
    comparison is byte-for-byte, so the order is part of the contract.
    """
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, str):
        # The toml crate prefers a LITERAL string (single quotes, no escaping)
        # when the content contains a backslash, because a basic string would
        # have to double every one. MIOS_DOCS_SANITIZE_PATH_REWRITES carries
        # Windows paths, so this is the difference between 'C:\MiOS\' and
        # "C:\\MiOS\\" -- both valid TOML, only one byte-equal to the resolver.
        if "\\" in v and "'" not in v and "\n" not in v and "\r" not in v:
            return "'" + v + "'"
        return '"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"'
    if isinstance(v, (int, float)):
        return str(v)
    if isinstance(v, list):
        return "[" + ", ".join(_toml_inline(x) for x in v) + "]"
    if isinstance(v, dict):
        plain = [(k, x) for k, x in v.items() if not isinstance(x, dict)]
        tables = [(k, x) for k, x in v.items() if isinstance(x, dict)]
        parts = ["%s = %s" % (k, _toml_inline(x)) for k, x in sorted(plain)]
        parts += ["%s = %s" % (k, _toml_inline(x)) for k, x in sorted(tables)]
        return "{ " + ", ".join(parts) + " }"
    return str(v)

def walk_rules(data):
    """The SSOT walk rules ([generation.walk]) of the tree being projected:
    (excluded_sections, mostly_dead_sections, emit_keep) as frozensets.

    The lists live in mios.toml and nowhere else; mios-ssot-walk reads the same
    table for mios-resolver, so the twins share one copy (Law 13). Malformed
    shapes read exactly as WalkRules::from_ssot reads them: a value that is not a
    table or not an array contributes nothing, and a non-string member is skipped.
    A tree without the table has no rules -- nothing excluded, nothing suppressed."""
    gen = data.get("generation") if isinstance(data, dict) else None
    tbl = gen.get("walk") if isinstance(gen, dict) else None
    tbl = tbl if isinstance(tbl, dict) else {}

    def _strings(key):
        v = tbl.get(key)
        return frozenset(x for x in v if isinstance(x, str)) if isinstance(v, list) else frozenset()

    return _strings("excluded_sections"), _strings("mostly_dead_sections"), _strings("emit_keep")

def emit_exports(data=None) -> dict[str, str]:
    """Emit all derived MIOS_* environment variables from SSOT layers (or from `data`, a merged table)."""
    import re as _re
    _re_unsafe = _re.compile(r"[^A-Za-z0-9_]")
    data = load_merged() if data is None else data
    ports = data.get("ports") or {}
    try:
        stack_offset = int(ports.get("stack_id", 0)) * 10000
    except (TypeError, ValueError):
        stack_offset = 0

    excluded_sections, mostly_dead, emit_keep = walk_rules(data)
    exports: dict[str, str] = {}
    legacy: dict[str, str] = {}
    for dotted, val in walk(data):
        sec_name = dotted.split(".")[0]
        if sec_name in excluded_sections:
            continue
        processed = process_val(dotted, val, stack_offset)
        if processed == "":
            continue
        canonical = canonical_name(dotted)
        if not (sec_name in mostly_dead and canonical not in emit_keep):
            exports[canonical] = str(processed)
        for alias in get_aliases(dotted):
            # image.sidecars.* emits BOTH MIOS_<X>_IMAGE and MIOS_<X>_VERSION
            # from one key (get_aliases / aliases.rs), so without this split the
            # two names carry an identical value and the tree gains 23 new
            # duplicate-value groups -- exactly what value-dup-baseline.tsv says
            # to collapse rather than record. Dropping the split here was tried
            # and reverted for that reason.
            #
            # It is still the ONLY one of three emitters that splits, which is
            # task_3363's real finding: the fix is to stop emitting the redundant
            # _VERSION alias in both twins, not to change how it is rendered.
            # That removes 23 keys and needs its own change.
            if alias.endswith("_VERSION") and dotted.startswith("image.sidecars."):
                legacy[_re_unsafe.sub("_", alias)] = str(processed).rsplit(":", 1)[1] if ":" in str(processed) else "latest"
            else:
                legacy[_re_unsafe.sub("_", alias)] = str(processed)

    for name, value in legacy.items():
        exports.setdefault(name, value)

    for name, value in (colors(data) or {}).items():
        k = name.upper() if name.upper().startswith("MIOS_COLOR_") else "MIOS_COLOR_" + name.upper()
        exports.setdefault(_re_unsafe.sub("_", k), str(value))

    env_tbl = section(data, "env")
    if isinstance(env_tbl, dict):
        for k, v in sorted(env_tbl.items()):
            vp = process_val("env." + k, v, stack_offset)
            if vp is not None and vp != "":
                exports[_re_unsafe.sub("_", k)] = str(vp)

    resolve_cross_references(exports)
    return exports


def input_aliases(data: dict) -> dict[str, list[str]]:
    """Metadata-only compatibility boundary, matching native names::registry."""
    owners: dict[str, set[str]] = {}
    entries = []
    canonical_owners = {}
    exports = emit_exports(data)
    for key, _ in walk(data):
        canonical = canonical_name(key)
        if canonical in canonical_owners:
            raise ValueError(f"canonical variable collision {canonical}: {canonical_owners[canonical]} and {key}")
        canonical_owners[canonical] = key
        owners.setdefault(canonical, set()).add(key)
        aliases = [alias for alias in get_aliases(key) + _input_only_aliases(key) if alias != canonical]
        for alias in aliases:
            owners.setdefault(alias, set()).add(key)
        entries.append((key, canonical, aliases))
    return {
        canonical: [alias for alias in aliases if len(owners[alias]) == 1
                    and not (key.startswith("image.sidecars.") and alias.endswith("_VERSION"))]
        for key, canonical, aliases in entries if canonical in exports
    }


def _input_only_aliases(dotted_path):
    """Accept the existing category input names without re-emitting them."""
    prefix = "rust.categories.mons."
    if dotted_path.startswith(prefix):
        return [canonical_name("rust.categories.tamagotchi." + dotted_path[len(prefix):])]
    return []


def overlay_inputs(data: dict, environment=os.environ.get) -> None:
    """Normalize process inputs without persisting values or revealing conflicts."""
    overrides = {}
    input_only = {alias for key, _ in walk(data) for alias in _input_only_aliases(key)}
    for canonical, aliases in input_aliases(data).items():
        value = environment(canonical)
        if not value:
            chosen = None
            for alias in aliases:
                candidate = environment(alias)
                if not candidate:
                    continue
                if chosen is not None and value != candidate:
                    raise ValueError(f"conflicting legacy inputs {chosen} and {alias}; set {canonical}")
                value, chosen = candidate, alias
        if value:
            overrides[canonical] = value
            overrides.update((alias, value) for alias in aliases if alias not in input_only)
    if overrides:
        env = data.setdefault("env", {})
        if not isinstance(env, dict):
            raise ValueError("SSOT env must be a table")
        env.update(overrides)


def resolve_cross_references(exports: dict[str, str]) -> None:
    """Resolve ${MIOS_*} that one emitted value makes to another.

    Twin of resolve_cross_references in tools/native/mios-resolver/src/emit.rs
    (Law 13), and public because both the resolver and the drift gate call it.

    Apply it where the consumer CANNOT expand: systemd EnvironmentFile= and
    podman --env-file read a value literally, so an emitted
    MIOS_AI_ENDPOINT=http://localhost:${MIOS_PORT_AGENT_PIPE}/v1 means one thing
    to bash and another to them. It is also why system-sync-env.sh DROPPED that
    variable rather than emitting it: its filter rejects any value containing
    `$` (task_997).

    Do NOT apply it to the export map that renders automation/lib/globals.{sh,ps1}.
    Those are sourced by bash and PowerShell, which expand at load time, and the
    live reference is the feature: exporting MIOS_PORT_AGENT_PIPE before sourcing
    propagates into MIOS_AI_ENDPOINT. render-globals.build_exports() therefore
    returns the unexpanded map.

    Reads a snapshot so the result does not depend on dict order, leaves `$$`
    alone because systemd owns it, and leaves an unresolvable name verbatim
    rather than blanking it so a caller can report it.
    """
    import re as _re2

    snapshot = dict(exports)
    _MAX_DEPTH = 16

    def _expand(text: str, depth: int = 0) -> str:
        if depth > _MAX_DEPTH or "${" not in text:
            return text
        out = []
        i = 0
        n = len(text)
        while i < n:
            if text.startswith("$$", i):
                out.append("$$")
                i += 2
                continue
            if text.startswith("${", i):
                close = _matching_brace(text, i)
                if close is not None:
                    inner = text[i + 2 : close]
                    name, default = _split_default(inner)
                    if _re2.fullmatch(r"MIOS_[A-Za-z0-9_]*", name):
                        val = snapshot.get(name)
                        if val:
                            out.append(_expand(val, depth + 1))
                        elif default is not None:
                            out.append(_expand(default, depth + 1))
                        else:
                            out.append(text[i : close + 1])
                        i = close + 1
                        continue
            out.append(text[i])
            i += 1
        return "".join(out)

    def _matching_brace(text: str, open_at: int):
        depth = 0
        i = open_at
        while i < len(text):
            if text.startswith("${", i):
                depth += 1
                i += 2
                continue
            if text[i] == "}":
                depth -= 1
                if depth == 0:
                    return i
            i += 1
        return None

    def _split_default(inner: str):
        depth = 0
        i = 0
        while i < len(inner):
            if inner.startswith("${", i):
                depth += 1
                i += 2
                continue
            if inner[i] == "}":
                depth = max(0, depth - 1)
                i += 1
                continue
            if depth == 0 and inner.startswith(":-", i):
                return inner[:i], inner[i + 2 :]
            i += 1
        return inner, None

    for key, value in list(exports.items()):
        if "${" in value:
            exports[key] = _expand(value)

if __name__ == "__main__":
    import json
    import shlex
    import sys
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    for arg in sys.argv[1:]:
        if arg.startswith("--redact-toml="):
            # system-sync-env.sh --show-source: one raw layer, secret values replaced.
            try:
                paths, names = secret_projection(load_merged())
                if not names:  # no vendor tier, no list: never print a layer unfiltered
                    raise ValueError("[security.secret_keys] is unresolved")
                with open(arg.split("=", 1)[1], encoding="utf-8") as fh:
                    sys.stdout.write(redact_toml_text(fh.read(), paths))
            except (OSError, ValueError, LayerError) as error:
                print(f"[mios-resolver] layer withheld: {error}", file=sys.stderr)
                raise SystemExit(1)
            raise SystemExit(0)
    data = load_merged()
    try:
        overlay_inputs(data)
    except ValueError as error:
        print(f"[mios-resolver] {error}", file=sys.stderr)
        raise SystemExit(1)
    exports = emit_exports(data)
    fmt = "shell"
    for arg in sys.argv[1:]:
        if arg.startswith("--emit="):
            fmt = arg.split("=", 1)[1]

    if fmt == "json":
        print(json.dumps(exports, indent=2))
    else:
        # A login shell exports to every process it starts: no [security.secret_keys] name,
        # nor any spelling of a leaf that projects to one (emit_shell twin).
        secret_names = secret_projection(data)[1]
        for k, v in sorted(exports.items()):
            if k not in secret_names:
                print(f"export {k}={shlex.quote(str(v))}")
