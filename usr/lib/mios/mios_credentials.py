# AI-hint: The fail-closed credential resolution over the layered mios.toml SSOT (vendor < host < user + mios.d) for the programs still in Python: the Portal's login, its session key and its credential inbox, and the accounts of the first boot. Everything else is the Rust library in src/mios-rs/mios-runtime/src/shared/mios_credentials.rs.
# AI-related: usr/lib/mios/mios_toml.py, src/mios-rs/mios-runtime/src/shared/mios_credentials.rs, usr/libexec/mios/mios-ai-firstboot, usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py
# AI-functions: CredentialError, load, resolve, operator_load, secrets_env_path, surface_password, portal_login, published_defaults, session_key, crypt_accepts, inbox_submit
"""Layered SSOT credential resolver. There is NO built-in credential default:
a missing or empty key raises CredentialError naming the key.

Keys (all read from the MERGED layers, so a host /etc/mios/mios.d/*.toml or a
user ~/.config/mios/mios.toml override wins over the vendor file):
  [identity]                 username (required), default_password (required), fullname
  [[autounattend.accounts]]  name (required per entry), password ("" -> default_password),
                             display_name, group
  [autounattend.service]     enable (default true), svc_user (required when enabled),
                             svc_password ("" -> default_password)
  [autounattend]             autologon_enable (default true),
                             autologon_user ("" -> identity.username; never svc_user),
                             autologon_persistent (default true),
                             autologon_count (required when not persistent)

Runtime admin surfaces (Portal, Forgejo, code-server, ttyd, Open WebUI, the Linux login)
resolve through operator_load() and surface_password(). For root code, operator_load takes
only the [security.operator_tier] credential values and enable toggles from the operator's
user tier (the file mios.html writes); every username, path, unit, host and port is
vendor/host. No surface ever invents a value, and an unparseable or unlocatable tier, or an
operator credential it must refuse, fails closed. `mios-credential apply` brings each surface
in line; it is Rust, and so is the program that reads the Portal's inbox as root.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import threading

PERSISTENT_LOGON_COUNT = 9999999


class CredentialError(RuntimeError):
    """A required SSOT credential key is missing/empty or inconsistent."""


def _missing(key: str, why: str = "") -> CredentialError:
    ctx = f" ({why})" if why else ""
    return CredentialError(
        f"MiOS SSOT: required credential key '{key}' is missing or empty{ctx}. Set it in "
        "mios.toml (vendor usr/share/mios/mios.toml, host /etc/mios/mios.toml or "
        "/etc/mios/mios.d/*.toml, user ~/.config/mios/mios.toml); there is no built-in default."
    )


def _s(v) -> str:
    if v is None:
        return ""
    if isinstance(v, bool):
        return "true" if v else "false"
    return str(v)


def _truthy(v, default: bool) -> bool:
    if v is None or _s(v) == "":
        return default
    return _s(v).strip().lower() in ("true", "1", "yes", "on")


def _sect(data: dict, dotted: str) -> dict:
    cur = data
    for part in dotted.split("."):
        cur = cur.get(part) if isinstance(cur, dict) else None
        if not isinstance(cur, dict):
            return {}
    return cur


def load(layers=None) -> dict:
    """The merged SSOT (mios_toml.load_merged -- native resolver first, same tiers)."""
    import mios_toml  # noqa: PLC0415 -- resolved from /usr/lib/mios or the repo tree

    if hasattr(mios_toml, "clear_cache"):
        mios_toml.clear_cache()
    data = mios_toml.load_merged(layers) if layers is not None else mios_toml.load_merged()
    if not isinstance(data, dict) or not data:
        raise CredentialError("MiOS SSOT: no mios.toml layer could be read; credentials cannot be resolved.")
    return data


def resolve(data: dict) -> dict:
    """Resolve every credential from the merged SSOT dict; raise CredentialError if any is missing."""
    ident = _sect(data, "identity")
    au = _sect(data, "autounattend")
    svc = _sect(data, "autounattend.service")

    username = _s(ident.get("username")).strip()
    if not username:
        raise _missing("identity.username")
    default_pw = _s(ident.get("default_password"))
    if not default_pw:
        raise _missing("identity.default_password")
    fullname = _s(ident.get("fullname")) or username

    src = au.get("accounts") if isinstance(au.get("accounts"), list) else []
    src = [a for a in src if isinstance(a, dict)]
    if not src:
        src = [{"name": username, "display_name": fullname, "group": "Administrators", "password": ""}]
    accounts = []
    for i, a in enumerate(src):
        name = _s(a.get("name")).strip()
        if not name:
            raise _missing(f"autounattend.accounts[{i}].name")
        accounts.append({
            "name": name,
            "display_name": _s(a.get("display_name")) or name,
            "group": _s(a.get("group")) or "Users",
            "password": _s(a.get("password")) or default_pw,
        })

    svc_enabled = _truthy(svc.get("enable"), True)
    svc_user = svc_pw = ""
    if svc_enabled:
        svc_user = _s(svc.get("svc_user")).strip()
        if not svc_user:
            raise _missing("autounattend.service.svc_user", "[autounattend.service].enable = true")
        svc_pw = _s(svc.get("svc_password")) or default_pw

    al_enable = _truthy(au.get("autologon_enable"), True)
    al_user = _s(au.get("autologon_user")).strip() or username
    # The console AutoLogon never signs in the service account: svc_user is the renamed
    # built-in Administrator (RID 500), which mios-setup-finalize disables once setup is done
    # (operator decision: a separate desktop admin account carries the persistent AutoLogon).
    # The PowerShell twin (Resolve-MiOSCredentials) and mios-install refuse it identically.
    if al_enable and svc_user and al_user.lower() == svc_user.lower():
        raise CredentialError(
            f"MiOS SSOT: autounattend.autologon_user '{al_user}' is the service account "
            "([autounattend.service].svc_user, the RID-500 Administrator disabled at setup finalize); "
            "AutoLogon must sign in a desktop account ([identity].username or an [[autounattend.accounts]] entry)."
        )
    al_pw = ""
    for a in accounts:
        if a["name"].lower() == al_user.lower():
            al_pw = a["password"]
            break
    if al_enable and not al_pw:
        raise CredentialError(
            f"MiOS SSOT: autounattend.autologon_user '{al_user}' is neither an [[autounattend.accounts]] "
            "entry nor [identity].username, so it has no SSOT password."
        )
    persistent = _truthy(au.get("autologon_persistent"), True)
    if persistent:
        count = PERSISTENT_LOGON_COUNT
    else:
        raw = _s(au.get("autologon_count")).strip()
        if not raw:
            raise _missing("autounattend.autologon_count", "autologon_persistent = false")
        if not raw.isdigit() or int(raw) < 1:
            raise CredentialError(f"MiOS SSOT: autounattend.autologon_count must be a positive integer (got '{raw}').")
        count = int(raw)

    return {
        "username": username,
        "fullname": fullname,
        "default_password": default_pw,
        "accounts": accounts,
        "service": {"enable": svc_enabled, "user": svc_user, "password": svc_pw},
        "autologon": {"enable": al_enable, "user": al_user, "password": al_pw,
                      "count": count, "persistent": persistent},
    }


def _sha512_crypt(pw: str, salt: str = "") -> str:
    """openssl passwd -6 over pw (stdin, never argv); `salt` pins the salt for a comparison."""
    openssl = shutil.which("openssl")
    if not openssl:
        raise CredentialError("openssl is required to hash [identity].default_password (sha512-crypt).")
    argv = [openssl, "passwd", "-6"] + (["-salt", salt] if salt else []) + ["-stdin"]
    res = subprocess.run(argv, input=pw + "\n", capture_output=True, text=True, timeout=30, check=False)
    out = res.stdout.strip()
    if res.returncode != 0 or not out.startswith("$6$"):
        raise CredentialError("openssl passwd -6 failed to hash [identity].default_password.")
    return out


# The literal every earlier installer path set as the account password. An image never bakes it.
_RETIRED_PASSWORDS = ("mios",)


# ------------------------------------------------------------------ the mios.html tier + surfaces
# A system service resolving "~" reads its own home, never the tier mios.html writes; root
# code takes from that tier only [security.operator_tier] (mios_toml.operator_view).

SURFACES = ("portal", "forge", "code_server", "ttyd", "owui", "shadow")
RANDOM_OPT_IN = "__random__"          # explicit opt-in to a generated value (owui only)
_RANDOM_OK = ("owui",)
_SURFACE_ENV = {"forge": "MIOS_FORGE_ADMIN_PASSWORD", "owui": "MIOS_OWUI_ADMIN_PASSWORD",
                "portal": "MIOS_PORTAL_PASSWORD", "ttyd": "MIOS_TTYD_AUTH_PASS"}
_SURFACE_TOML = {"portal": ("portal", "password"), "ttyd": ("ttyd", "auth_pass")}
_OWN_LOGIN = ("ttyd",)                # hand-started ttyd's own login: never the shared operator credential
OWN_GENERATED = "generated"           # tier of an _OWN_LOGIN surface with no own login set
SECRETS_ENV_NAME = "secrets.env"      # Law 11: <[paths].etc_dir>/secrets.env, 0600 root


def operator_load(getpw=None, euid=None) -> tuple:
    """(data, reason, taken) from mios_toml.operator_view: vendor + host in full and, for a
    system caller, only [security.operator_tier] from the operator's user tier. A broken
    layer or an operator tier that cannot be located raises CredentialError, so a caller
    writes nothing rather than falling back to the vendor default."""
    import mios_toml  # noqa: PLC0415

    try:
        return mios_toml.operator_view(getpw=getpw, euid=euid)
    except mios_toml.LayerError as exc:
        raise CredentialError(f"MiOS SSOT: operator tier unresolved: {exc}") from None


def _paths(data: dict, key: str) -> str:
    import mios_toml  # noqa: PLC0415

    val = _s(_sect(data, "paths").get(key)).strip()
    if not val:
        raise _missing(f"paths.{key}")
    try:
        return mios_toml.expand_refs(data, val)
    except mios_toml.LayerError as exc:
        raise CredentialError(f"MiOS SSOT: [paths].{key}: {exc}") from None


def secrets_env_path(data: dict) -> str:
    return os.path.join(_paths(data, "etc_dir"), SECRETS_ENV_NAME)


def _env_file(path: str, *, secret: bool) -> dict:
    """KEY=value pairs of an env file. A secret file must be a regular 0600 file owned by
    root (or by the caller) and is never followed through a link; an unreadable one is
    absent for this caller (a service user cannot read root's secrets.env)."""
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    except FileNotFoundError:
        return {}
    except PermissionError:
        return {}
    except OSError as exc:
        if secret:
            raise CredentialError(f"refusing {path}: not a regular file ({exc.strerror})") from None
        return {}
    import stat as _stat
    with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
        st = os.fstat(fh.fileno())
        if secret:
            if not _stat.S_ISREG(st.st_mode):
                raise CredentialError(f"refusing {path}: not a regular file")
            if _stat.S_IMODE(st.st_mode) != 0o600:
                raise CredentialError(f"refusing {path}: mode {_stat.S_IMODE(st.st_mode):04o}, want 0600")
            if st.st_uid not in (0, os.geteuid()):
                raise CredentialError(f"refusing {path}: owned by uid {st.st_uid}, want root")
        out = {}
        for line in fh:
            s = line.strip()
            if not s or s.startswith("#") or "=" not in s:
                continue
            k, _, v = s.partition("=")
            value = v.strip()
            if len(value) >= 2 and value[0] in ('"', "'") and value[-1] == value[0]:
                value = value[1:-1]
            out[k.strip()] = value
        return out


def surface_password(surface: str, data: dict, env=None, secrets_env=None, install_env=None) -> dict:
    """{value, tier, shadowed}: MIOS_OPERATOR_PASSWORD, then the surface override (_SURFACE_ENV),
    each from env or secrets.env; then [portal].password / [ttyd].auth_pass; then
    [identity].default_password. install.env is never a tier; nothing found raises
    CredentialError; "__random__" is owui only. `tier` and `shadowed` never hold the secret.
    An _OWN_LOGIN surface (ttyd) takes only its own login (MIOS_TTYD_AUTH_PASS, [ttyd].auth_pass):
    with none, value is "" and tier OWN_GENERATED -- apply() hands it a generated secret."""
    if surface not in SURFACES:
        raise CredentialError(f"unknown credential surface '{surface}' ({', '.join(SURFACES)})")
    env = os.environ if env is None else env
    if secrets_env is None:
        secrets_env = secrets_env_path(data) if _sect(data, "paths").get("etc_dir") else ""
    if install_env is None:
        install_env = _s(_sect(data, "paths").get("install_env")).strip()
    secrets = _env_file(secrets_env, secret=True) if secrets_env else {}
    leaked = set(_env_file(install_env, secret=False)) if install_env else set()

    def from_env(var):
        v = env.get(var, "")
        if v and var not in leaked:
            return v, f"{var} (environment)"
        v = secrets.get(var, "")
        return (v, f"{var} (secrets.env)") if v else ("", "")

    layered, layered_tier = "", ""
    sk = _SURFACE_TOML.get(surface)
    if sk:
        layered = _s(_sect(data, sk[0]).get(sk[1]))
        layered_tier = f"[{sk[0]}].{sk[1]}" if layered else ""
    if not layered and surface not in _OWN_LOGIN:
        layered = _s(_sect(data, "identity").get("default_password"))
        layered_tier = "[identity].default_password" if layered else ""

    value, tier = ("", "") if surface in _OWN_LOGIN else from_env("MIOS_OPERATOR_PASSWORD")
    if not value and surface in _SURFACE_ENV:
        value, tier = from_env(_SURFACE_ENV[surface])
    shadowed = bool(value) and bool(layered) and value != layered
    if not value:
        value, tier = layered, layered_tier
    if not value and surface in _OWN_LOGIN:
        return {"value": "", "tier": OWN_GENERATED, "shadowed": False}
    if not value:
        raise _missing("identity.default_password", f"credential surface '{surface}'")
    if value == RANDOM_OPT_IN and surface not in _RANDOM_OK:
        raise CredentialError(f"'{RANDOM_OPT_IN}' at {tier} is honoured only by {', '.join(_RANDOM_OK)}, not "
                              f"'{surface}': its login must be the operator credential")
    return {"value": value, "tier": tier, "shadowed": shadowed}


def _imported(env, name: str) -> str:
    """A credential systemd imported for this unit ($CREDENTIALS_DIRECTORY/<name>), or ''."""
    cdir = env.get("CREDENTIALS_DIRECTORY", "")
    if not cdir:
        return ""
    try:
        with open(os.path.join(cdir, name), encoding="utf-8") as fh:
            return fh.read()
    except OSError:
        return ""


def portal_login(data: dict, log, env=None) -> tuple:
    """(password, user) for the Portal: the credstore mios-credential apply writes
    ($CREDENTIALS_DIRECTORY, ImportCredential=), then MIOS_PORTAL_* from the environment
    unless install.env carries it. Never a vendor default: nothing applied refuses every login."""
    env = os.environ if env is None else env
    pw = _imported(env, "mios.portal.password")
    user = _imported(env, "mios.portal.user")
    if not (pw and user):
        install_env = _s(_sect(data, "paths").get("install_env")).strip()
        leaked = set(_env_file(install_env, secret=False)) if install_env else set()
        pw = pw or ("" if "MIOS_PORTAL_PASSWORD" in leaked else env.get("MIOS_PORTAL_PASSWORD", ""))
        user = user or ("" if "MIOS_PORTAL_USER" in leaked else env.get("MIOS_PORTAL_USER", ""))
    if not (pw and user):
        log.error("portal: no applied credential (mios.portal.* credstore) -- every portal login "
                  "is refused; run mios-credential apply portal")
        return "", ""
    return pw, user


def published_defaults(surface: str) -> set:
    """The credential values anyone can read in the image: the VENDOR tier's own
    [identity].default_password and the surface's own vendor key."""
    shipped = _vendor_tier()
    out = {_s(_sect(shipped, "identity").get("default_password"))}
    sk = _SURFACE_TOML.get(surface)
    if sk:
        out.add(_s(_sect(shipped, sk[0]).get(sk[1])))
    out.discard("")
    return out


SESSION_KEY = "/var/lib/mios/agent-pipe/portal-key"


def session_key(password: str) -> bytes | None:
    """This machine's own key for the Portal's sessions while the Portal still has a published password, else None."""
    if password not in published_defaults("portal") | set(_RETIRED_PASSWORDS):
        return None
    import fcntl
    try:
        with open(os.open(SESSION_KEY, os.O_CREAT | os.O_RDWR, 0o600), "r+b") as fh:
            fcntl.flock(fh, fcntl.LOCK_EX)
            key = fh.read()
            if len(key) != 32:      # new, or the power went out while it was written
                key = os.urandom(32)
                fh.seek(0)
                fh.truncate()
                fh.write(key)
                fh.flush()
                os.fsync(fh.fileno())
            return key
    except OSError:
        return os.urandom(32)       # no place for it: the sessions end with this process


_CRYPT = threading.Lock()       # crypt(3) answers in one buffer: without this, two logins at once could get each other's answer


def crypt_accepts(secret: str, have: str) -> bool:
    """True when the stored hash is the one of `secret` (libcrypt's crypt(3) over it -- yescrypt or sha512-crypt alike).
    A locked or empty field, or no libcrypt: False."""
    import ctypes
    import ctypes.util
    import hmac
    if not have.startswith("$"):
        return False
    try:
        lib = ctypes.CDLL(ctypes.util.find_library("crypt") or "libcrypt.so.1")
        lib.crypt.restype = ctypes.c_char_p
        lib.crypt.argtypes = (ctypes.c_char_p, ctypes.c_char_p)
        with _CRYPT:
            got = lib.crypt(secret.encode("utf-8"), have.encode("ascii"))
    except (OSError, AttributeError, UnicodeError):
        return False
    return bool(got) and hmac.compare_digest(got, have.encode("ascii"))


# ------------------------------------------------------------------ the Portal's inbox (operator decision Q7)

def _toml_render(v) -> str:
    import json as _json
    return ("true" if v else "false") if isinstance(v, bool) else _json.dumps(v, ensure_ascii=False)


INBOX_PROOF = "request.proof"


def _inbox_mac(rows, credential: str) -> str:
    """HMAC-SHA256 over a request's sorted `dotted = value` rows, keyed by the credential
    the Portal accepts: it proves the login without the credential ever being written."""
    import hashlib
    import hmac
    return hmac.new(credential.encode("utf-8"), "\n".join(rows).encode("utf-8"), hashlib.sha256).hexdigest()


def inbox_submit(data: dict, updates: dict, proof: str) -> str:
    """Queue a Portal save of [security.operator_tier] keys for the root reconciler: one
    0600 file of dotted keys in <[paths].run_credential_inbox_dir> under an unguessable
    name (its writers cannot list the inbox), renamed into place so a half-written request
    is never read. `proof` is the credential the Portal session logged in with: it keys the
    request's MAC and is never written; without it nothing is queued. Returns the name."""
    import secrets as _secrets
    import time as _time
    if not proof:
        raise CredentialError("a credential save needs a Portal login (no proof of the current credential)")
    inbox = _paths(data, "run_credential_inbox_dir")
    rows = [f"{dotted} = {_toml_render(v)}" for dotted, v in sorted(updates.items())]
    rows.append(f'{INBOX_PROOF} = "{_inbox_mac(rows, proof)}"')
    name = f"{_time.time_ns()}-{_secrets.token_hex(16)}.toml"
    tmp = os.path.join(inbox, f".{name}.tmp")
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write("\n".join(rows) + "\n")
        os.rename(tmp, os.path.join(inbox, name))
    except OSError as exc:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise CredentialError(f"the credential inbox is not writable ({exc.strerror})") from None
    return name


def _vendor_tier() -> dict:
    """The vendor tier alone (the image's published defaults), or {} when it does not load."""
    import mios_toml  # noqa: PLC0415
    vendor, vendor_d, *_rest = mios_toml._tier_dirs()
    try:
        return mios_toml.load_strict([vendor] + mios_toml._frags(vendor_d))
    except mios_toml.LayerError:
        return {}
