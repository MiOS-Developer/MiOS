# AI-hint: The ONE fail-closed credential resolution over the layered mios.toml SSOT (vendor < host < user + mios.d) -- account names, passwords, service account and persistent AutoLogon for every MiOS image pipeline (Windows answer files/DISM/UUP/ISO via the JSON projection, Linux image/installer/firstboot via the CLI).
# AI-related: usr/lib/mios/mios_toml.py, usr/libexec/mios/mios-credential, usr/libexec/mios/win/unattend_gen.py
# AI-functions: CredentialError, resolve, windows_projection, identity_field, sysrescue, password_hash, bake_password_hash, operator_load, secrets_env_path, surface_password, surface_user, portal_login, Ledger, enabled_surfaces, scrub_leftovers, inbox_submit, ingest_inbox, apply_lock, publish_operator_toggles, apply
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
  [auth]                     password_hash (sha512-crypt; wins for Linux /etc/shadow)
  [field.sysrescue]          username ("" -> identity.username), password ("" -> default_password)

Runtime admin surfaces (Portal, Forgejo, code-server, ttyd, Open WebUI, the Linux login)
resolve through operator_load() and surface_password(). For root code, operator_load takes
only the [security.operator_tier] credential values and enable toggles from the operator's
user tier (the file mios.html writes; a Portal save reaches it through ingest_inbox, run as
root); every username, path, unit, host and port is vendor/host. `mios-credential apply`
reconciles each surface whenever that value changes. No surface ever invents a value, and
an unparseable or unlocatable tier, or an operator credential it must refuse, fails closed.
ttyd is the one exception to the shared credential: it takes its login only on argv, which
every local uid can read in /proc, so it gets its OWN login ([ttyd].auth_pass or
MIOS_TTYD_AUTH_PASS, else a secret generated once), delivered by root through the credstore
-- never a credential another surface uses (follow-up: ttyd behind the Portal).
code-server (the IDE, [ide]) never serves the PUBLISHED vendor default: while the operator
credential still equals the vendor tier's own [identity].default_password, the IDE gets a
login generated once and kept 0600 root, which `mios-credential show code_server --reveal`
(`sudo mios ide credentials --show`) prints on request; an operator-set login replaces it.
"""

from __future__ import annotations

import configparser
import os
import stat
import shutil
import subprocess
import sys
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
    # The PowerShell twin (Resolve-MiOSCredentials) and unattend_gen refuse it identically.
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


def _flatten(prefix: str, node: dict, out: dict) -> None:
    for k, v in node.items():
        key = f"{prefix}.{k}" if prefix else str(k)
        if isinstance(v, dict):
            _flatten(key, v, out)
        elif isinstance(v, list):
            continue  # lists are projected explicitly (accounts) or not at all
        else:
            out[key] = _s(v)


def windows_projection(data: dict) -> dict:
    """The resolved-SSOT JSON document the PowerShell pipeline overlays (Read-MiosToml reads its path).
    Validates first, so a missing credential fails HERE on the build host."""
    resolve(data)
    scalars: dict = {}
    for sect in ("identity", "autounattend", "field.sysrescue"):
        node = _sect(data, sect)
        if node:
            _flatten(sect, node, scalars)
    au = _sect(data, "autounattend")
    raw_accts = au.get("accounts") if isinstance(au.get("accounts"), list) else []
    accounts = [{k: _s(v) for k, v in a.items() if not isinstance(v, (dict, list))}
                for a in raw_accts if isinstance(a, dict)]
    h = _s(_sect(data, "auth").get("password_hash"))
    if h:
        scalars["auth.password_hash"] = h
    return {"schema": "mios-resolved-credentials/1", "scalars": scalars,
            "accounts": accounts, "has_accounts": bool(accounts)}


IDENTITY_PUBLIC_KEYS = ("username", "fullname", "hostname", "shell", "email")


def identity_field(data: dict, key: str) -> str:
    """A NON-secret [identity] key from the merged layers, without validating the credential
    plane (installers prompt for what is missing). Secret keys are refused."""
    if key not in IDENTITY_PUBLIC_KEYS:
        raise CredentialError(f"identity.{key} is not a readable public identity key ({', '.join(IDENTITY_PUBLIC_KEYS)}).")
    return _s(_sect(data, "identity").get(key)).strip()


def sysrescue(data: dict) -> dict:
    cred = resolve(data)
    sr = _sect(data, "field.sysrescue")
    return {"username": _s(sr.get("username")).strip() or cred["username"],
            "password": _s(sr.get("password")) or cred["default_password"]}


def password_hash(data: dict, env: dict | None = None) -> str:
    """sha512-crypt for /etc/shadow: env MIOS_USER_PASSWORD_HASH (alias MIOS_PASSWORD_HASH),
    else [auth].password_hash, else openssl passwd -6 over [identity].default_password."""
    env = os.environ if env is None else env
    for var in ("MIOS_USER_PASSWORD_HASH", "MIOS_PASSWORD_HASH"):
        h = env.get(var, "")
        if h:
            if not h.startswith("$6$"):
                raise CredentialError(f"{var} is set but is not a sha512-crypt ($6$) hash.")
            return h
    h = _s(_sect(data, "auth").get("password_hash"))
    if h:
        if not h.startswith("$6$"):
            raise CredentialError("MiOS SSOT: [auth].password_hash is not a sha512-crypt ($6$) hash.")
        return h
    return _sha512_crypt(resolve(data)["default_password"])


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


def _hash_of(secret: str, setting: str) -> bool:
    """True when the sha512-crypt hash `setting` is the hash of `secret`. A hash this cannot
    verify raises: the bake cannot prove it is not a refused default, so it fails closed."""
    import hmac  # noqa: PLC0415
    import re  # noqa: PLC0415

    m = re.fullmatch(r"\$6\$([./0-9A-Za-z]{1,16})\$[./0-9A-Za-z]{86}", setting)
    if not m:
        raise CredentialError("the supplied image password hash is not a plain sha512-crypt hash "
                              "($6$<salt>$<86 characters>, no rounds=); the image bake cannot verify "
                              "it is not a refused default.")
    return hmac.compare_digest(_sha512_crypt(secret, m.group(1)), setting)


def bake_password_hash(env: dict | None = None) -> str:
    """sha512-crypt for the image's /etc/shadow (the Containerfile secret mios_user_password_hash).

    D0: an image carries the operator's own credential and nothing else. It is env
    MIOS_USER_PASSWORD_HASH (alias MIOS_PASSWORD_HASH), or [identity].default_password set
    in the operator's own tier (the file mios.html saves), read through operator_view. A
    credential found only in the vendor or host tiers, one equal to a vendor/host default,
    and the retired literal all refuse, as does a supplied hash of any of them. Errors name
    the fix, never a value."""
    import mios_toml  # noqa: PLC0415

    env = os.environ if env is None else env
    fix = "set your own password in mios.html ([identity].default_password in your operator tier)"
    try:
        base = mios_toml.base_view()
    except mios_toml.LayerError as exc:
        raise CredentialError(f"MiOS SSOT: vendor/host tiers unresolved: {exc}") from None
    refused = {pw for pw in (_s(_sect(base, "identity").get("default_password")),
                             _s(_sect(_vendor_tier(), "identity").get("default_password"))) if pw}
    refused.update(_RETIRED_PASSWORDS)
    for var in ("MIOS_USER_PASSWORD_HASH", "MIOS_PASSWORD_HASH"):
        h = env.get(var, "")
        if not h:
            continue
        if not h.startswith("$6$"):
            raise CredentialError(f"{var} is set but is not a sha512-crypt ($6$) hash.")
        if any(_hash_of(pw, h) for pw in sorted(refused)):
            raise CredentialError(f"{var} is the hash of a vendor/host or retired default password, "
                                  f"which an image never bakes (D0); {fix}.")
        return h
    data, _reason, taken = operator_load()
    if "identity.default_password" not in taken:
        raise CredentialError(f"MiOS image bake: no operator credential -- {fix}. The vendor/host "
                              "default is refused (D0).")
    pw = _s(_sect(data, "identity").get("default_password"))
    if pw in refused:
        raise CredentialError("MiOS image bake: the operator tier's password equals a vendor/host or "
                              f"retired default, which an image never bakes (D0); {fix}.")
    return _sha512_crypt(pw)


# ------------------------------------------------------------------ the mios.html tier + surfaces
# A system service resolving "~" reads its own home, never the tier mios.html writes; root
# code takes from that tier only [security.operator_tier] (mios_toml.operator_view).

SURFACES = ("portal", "forge", "code_server", "ttyd", "owui", "shadow", "guacamole", "login_db")
KEY_SURFACES = ("ssh", "ssh_ca", "ssh_host_trust", "second_factor")  # keys and code apps, not the password
RANDOM_OPT_IN = "__random__"          # explicit opt-in to a generated value (owui only)
_RANDOM_OK = ("owui",)
_SURFACE_ENV = {"forge": "MIOS_FORGE_ADMIN_PASSWORD", "owui": "MIOS_OWUI_ADMIN_PASSWORD",
                "portal": "MIOS_PORTAL_PASSWORD", "ttyd": "MIOS_TTYD_AUTH_PASS"}
_SURFACE_TOML = {"portal": ("portal", "password"), "ttyd": ("ttyd", "auth_pass")}
_SURFACE_USER_TOML = {"portal": ("portal", "user"), "forge": ("services.forge", "admin_user"), "ttyd": ("ttyd", "auth_user")}
_OWN_LOGIN = ("ttyd",)                # argv-only consumers: never the shared operator credential
OWN_GENERATED = "generated"           # tier of an _OWN_LOGIN surface with no own login set
GENERATED_FOR_DEFAULT = ("code_server",)  # surfaces that CAN get a generated login on the published default
# Which of them DO is the SSOT's: [security.credential_apply].own_login_on_default (owner, 5 December: [] --
# code-server takes the SSOT password like every other sign-in, until it is behind the Portal's sign-in).


def own_login_on_default(data) -> tuple:
    """[security.credential_apply].own_login_on_default; without the key, every GENERATED_FOR_DEFAULT surface."""
    cfg = ((data or {}).get("security") or {}).get("credential_apply") or {}
    want = cfg.get("own_login_on_default")
    if not isinstance(want, list):
        return GENERATED_FOR_DEFAULT
    return tuple(s for s in GENERATED_FOR_DEFAULT if s in want)
SECRETS_ENV_NAME = "secrets.env"      # Law 11: <[paths].etc_dir>/secrets.env, 0600 root
CREDSTORE_DIR = "/run/credstore"      # systemd's ImportCredential= search dir -- not a tunable
TOKEN_PREFIX = "mios-credential-apply-"
INBOX_MAX_BYTES = 65536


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


def _operator_set(tier: str, taken) -> bool:
    """True when the credential came from the operator (its user tier or secrets.env),
    not from a vendor/host default."""
    if tier.endswith("(secrets.env)") or tier.endswith("(environment)"):
        return True
    return tier.strip("[").replace("].", ".") in taken


def surface_user(surface: str, data: dict) -> str:
    """The login name a surface uses: its own TOML key when set, else [identity].username."""
    sk = _SURFACE_USER_TOML.get(surface)
    name = _s(_sect(data, sk[0]).get(sk[1])).strip() if sk else ""
    name = name or _s(_sect(data, "identity").get("username")).strip()
    if not name:
        raise _missing("identity.username", f"credential surface '{surface}'")
    return name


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


# ------------------------------------------------------------------ reconciler (mios-credential apply)

def _atomic(path: str, text: str, mode: int, uid: int = -1, gid: int = -1) -> None:
    import tempfile as _tf
    d = os.path.dirname(os.path.abspath(path))
    fd, tmp = _tf.mkstemp(prefix=".mios-cred.", dir=d)
    try:
        os.fchmod(fd, mode)
        if uid >= 0 or gid >= 0:
            os.fchown(fd, uid, gid)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass
        raise


def _as_owner(uid: int, gid: int, fn) -> str:
    """fn() in a forked child holding ONLY uid/gid (root drops to it; another caller runs
    as itself), so writing a less-privileged home can never reach a file its owner cannot.
    Returns fn's string result; the child's error message becomes a CredentialError."""
    r, w = os.pipe()
    pid = os.fork()
    if pid == 0:  # pragma: no cover -- the child reports through the pipe
        os.close(r)
        code, msg = 1, "err:child failed"
        try:
            if os.geteuid() == 0:
                os.setgroups([])
                os.setresgid(gid, gid, gid)
                os.setresuid(uid, uid, uid)
            code, msg = 0, "ok:" + fn()
        except BaseException as exc:  # noqa: BLE001 -- reported, never re-raised in the child
            msg = "err:" + (str(exc) or type(exc).__name__)
        os.write(w, msg.encode("utf-8", "replace")[:4096])
        os._exit(code)
    os.close(w)
    chunks = []
    while True:
        b = os.read(r, 4096)
        if not b:
            break
        chunks.append(b)
    os.close(r)
    os.waitpid(pid, 0)
    msg = b"".join(chunks).decode("utf-8", "replace")
    if msg.startswith("ok:"):
        return msg[3:]
    raise CredentialError(msg[4:] or "child failed")


def _dir_chain(root: str, parts, create: bool) -> int:
    """A dir fd for root/parts[0]/... opened component by component with O_NOFOLLOW: a
    symlinked or non-directory component is refused, a missing one created 0700 if `create`."""
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    try:
        fd = os.open(root, flags)
    except OSError as exc:
        raise CredentialError(f"refusing {root}: not a real directory ({exc.strerror})") from None
    path = root
    for part in parts:
        path = os.path.join(path, part)
        try:
            nxt = os.open(part, flags, dir_fd=fd)
        except FileNotFoundError:
            if not create:
                os.close(fd)
                return -1
            os.mkdir(part, 0o700, dir_fd=fd)
            nxt = os.open(part, flags, dir_fd=fd)
        except OSError as exc:
            os.close(fd)
            raise CredentialError(f"refusing {path}: a symlink or not a directory ({exc.strerror})") from None
        os.close(fd)
        fd = nxt
    return fd


def _read_at(dfd: int, name: str, path: str, max_bytes: int | None = None) -> str | None:
    """The text of a regular, singly linked file in dfd (never through a link), or None."""
    import stat as _stat
    if dfd < 0:
        return None
    try:   # O_NONBLOCK: a FIFO planted in a less-privileged home never blocks the open
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise CredentialError(f"refusing {path}: a symlink or unreadable ({exc.strerror})") from None
    st = os.fstat(fd)
    if not _stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
        os.close(fd)
        raise CredentialError(f"refusing {path}: not a regular, singly linked file")
    if max_bytes is not None and st.st_size > max_bytes:
        os.close(fd)
        raise CredentialError(f"refusing {path}: larger than {max_bytes} bytes")
    with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
        text = fh.read() if max_bytes is None else fh.read(max_bytes + 1)
        if max_bytes is not None and len(text.encode("utf-8")) > max_bytes:
            raise CredentialError(f"refusing {path}: larger than {max_bytes} bytes")
        return text


def _write_at(dfd: int, name: str, text: str, mode: int) -> None:
    tmp = f".{name}.{os.getpid()}.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=dfd)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, name, src_dir_fd=dfd, dst_dir_fd=dfd)
    except BaseException:
        try:
            os.unlink(tmp, dir_fd=dfd)
        except FileNotFoundError:
            pass
        raise


class Ledger:
    """HMAC fingerprints of what each surface's files last received, and of the value that last
    FAILED (with its backoff): a changed SSOT value is detected without the secret ever
    being stored a second time. Pending consumer activation is separate from prepared
    files; accepting a restart job does not prove application readiness. Root-only."""

    def __init__(self, directory: str, readonly: bool = False):
        self.dir = directory
        self.state_path = os.path.join(directory, "state.json")
        self._key = None
        self._state = None
        self.readonly = readonly

    def _load(self):
        import json as _json
        if self._state is None:
            if not self.readonly:
                os.makedirs(self.dir, mode=0o700, exist_ok=True)
            kp = os.path.join(self.dir, "key")
            try:
                with open(kp, "rb") as fh:
                    self._key = fh.read()
            except FileNotFoundError:
                self._key = b""
            if len(self._key) < 32:
                self._key = os.urandom(32)
                if not self.readonly:
                    fd = os.open(kp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0), 0o600)
                    with os.fdopen(fd, "wb") as fh:
                        fh.write(self._key)
            try:
                with open(self.state_path, encoding="utf-8") as fh:
                    self._state = _json.load(fh)
            except (OSError, ValueError):
                self._state = {}
        return self._state

    def fingerprint(self, surface: str, user: str, secret: str) -> str:
        import hashlib
        import hmac
        self._load()
        msg = "\0".join((surface, user, secret)).encode("utf-8")
        return hmac.new(self._key, msg, hashlib.sha256).hexdigest()

    def same(self, surface: str, fp: str) -> bool:
        return self._load().get(surface) == fp

    def _save(self):
        import json as _json
        if self.readonly:
            raise CredentialError("refusing to write a read-only credential ledger")
        _atomic(self.state_path, _json.dumps(self._load(), sort_keys=True), 0o600)

    def pending_restarts(self, surface: str) -> list:
        return list((self._load().get("_restart_pending") or {}).get(surface) or [])

    def queue_restart(self, surface: str, unit: str) -> None:
        pending = self._load().setdefault("_restart_pending", {}).setdefault(surface, [])
        if unit not in pending:
            pending.append(unit)
            self._save()

    def restart_queued(self, surface: str, unit: str) -> None:
        self._load()["_restart_pending"][surface].remove(unit)
        if not self._load()["_restart_pending"][surface]:
            (self._load().get("_pending_since") or {}).pop(surface, None)
        self._save()

    def pending_since(self, surface: str, now: float) -> int:
        """When this surface's activation began to wait (kept across runs; read-only ledgers report now)."""
        since = self._load().setdefault("_pending_since", {})
        if surface not in since:
            since[surface] = int(now)
            if not self.readonly:
                self._save()
        return int(since[surface])

    def managed_same(self, surface: str, fp: str, text: str) -> bool:
        return (self._load().get("_managed") or {}).get(surface) == self.fingerprint(surface + ":managed", fp, text)

    def record_managed(self, surface: str, fp: str, text: str) -> None:
        self._load().setdefault("_managed", {})[surface] = self.fingerprint(surface + ":managed", fp, text)
        self._save()

    def record(self, surface: str, fp: str, operator_set: bool | None = None) -> None:
        st = self._load()
        st[surface] = fp
        if operator_set is not None:
            st.setdefault("_operator_set", {})[surface] = bool(operator_set)
        (st.get("_failures") or {}).pop(surface, None)
        self._save()

    def has(self, surface: str) -> bool:
        return surface in self._load()

    def operator_set(self, surface: str) -> bool:
        """True when the value this surface last received was operator-set (its user tier,
        secrets.env or the environment), not a vendor/host default."""
        return bool((self._load().get("_operator_set") or {}).get(surface))

    def own_secret(self, surface: str, create: bool) -> str:
        """The generated login of an _OWN_LOGIN surface with none set (<dir>/<surface>.generated,
        0600 root): made once, then kept, so a reboot does not change it."""
        import secrets as _secrets
        self._load()
        path = os.path.join(self.dir, f"{surface}.generated")
        try:
            with open(path, encoding="utf-8") as fh:
                have = fh.read().strip()
        except FileNotFoundError:
            have = ""
        if have or not create:
            return have
        _atomic(path, _secrets.token_urlsafe(24), 0o600)
        with open(path, encoding="utf-8") as fh:
            return fh.read().strip()

    def backoff_until(self, surface: str, fp: str) -> float:
        """When the next attempt at THIS value is due after it failed (0: now)."""
        f = (self._load().get("_failures") or {}).get(surface) or {}
        return float(f.get("next", 0)) if f.get("fp") == fp else 0.0

    def record_failure(self, surface: str, fp: str, now: float, base_s: int, max_s: int) -> float:
        st = self._load()
        fails = st.setdefault("_failures", {})
        prev = fails.get(surface) or {}
        n = int(prev.get("n", 0)) + 1 if prev.get("fp") == fp else 1
        nxt = now + min(base_s * (2 ** (n - 1)), max_s)
        fails[surface] = {"fp": fp, "n": n, "next": nxt}
        self._save()
        return nxt


def _run(cmd, *, stdin=None, timeout=60):
    """A tool by name on PATH; stdout/stderr captured and never logged by callers."""
    kw = {"input": stdin} if stdin is not None else {"stdin": subprocess.DEVNULL}
    return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=False, **kw)


def _systemctl(ctx, unit: str) -> list:
    """systemctl for `unit`: a [quadlets.scope].user unit runs in the operator's user manager."""
    user = ((ctx or {}).get("user_units") or {}).get(unit)
    return ["systemctl", "--user", f"--machine={user}@.host"] if user else ["systemctl"]


def _user_units(data: dict) -> dict:
    """{unit: operator} for every [quadlets.scope].user Quadlet's generated .service."""
    user = _s(_sect(data, "identity").get("username")).strip()
    scope = _sect(data, "quadlets.scope").get("user") or []
    return {f"{_s(n).strip()}.service": user for n in scope if _s(n).strip()} if user else {}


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


def _generated_for_default(surface: str, got: dict, ledger, create: bool, data=None) -> dict:
    """A GENERATED_FOR_DEFAULT surface still on the published default gets its own login
    (<ledger dir>/<surface>.generated, 0600 root, made once) when the SSOT asks for it
    (own_login_on_default); any other value stands."""
    chosen = own_login_on_default(data) if data is not None else GENERATED_FOR_DEFAULT
    if surface not in chosen or got["value"] not in published_defaults(surface):
        return got
    return {"value": ledger.own_secret(surface, create=create), "tier": OWN_GENERATED, "shadowed": False}


def _stage_restarts(ctx) -> None:
    """Persist intent BEFORE changing files; a crash or failed enqueue must remain retryable."""
    if not ctx["check"]:
        for unit in ctx["restart_units"]:
            ctx["ledger"].queue_restart(ctx["surface"], unit)


def _inactive_consumer(unit: str, ctx=None) -> bool:
    try:
        res = _run(_systemctl(ctx, unit) + ["show", "--property=ActiveState", "--value", unit])
    except (OSError, subprocess.SubprocessError):
        return False              # unknown: keep activation pending without failing a pre-start hook
    return res.returncode == 0 and res.stdout.strip() in ("inactive", "failed")


def _connected(port: int, tables) -> int | None:
    """How many established TCP connections this machine's listener on `port` has, from the kernel's socket tables
    (/proc/net/tcp and tcp6: the local address's port and state 01); None when no table can be read, which counts
    as somebody connected."""
    seen, read = 0, False
    for table in tables:
        try:
            with open(table, encoding="ascii", errors="replace") as fh:
                rows = fh.read().splitlines()[1:]
        except OSError:
            continue
        read = True
        for row in rows:
            cols = row.split()
            if len(cols) > 3 and cols[3] == "01" and cols[1].rpartition(":")[2].upper() == f"{port:04X}":
                seen += 1
    return seen if read else None


def _idle_port(data: dict, surface: str) -> int | None:
    """[security.credential_apply].activate_when_idle: the [ports] key of the listener whose sessions this surface's
    consumer holds (the IDE's, Guacamole's); None for a surface that names none."""
    key = _s((_sect(data, "security.credential_apply").get("activate_when_idle") or {}).get(surface)).strip()
    port = _s(_sect(data, "ports").get(key)).strip() if key else ""
    return int(port) if port.isdigit() and 0 < int(port) < 65536 else None


def _retry_restarts(ctx) -> None:
    """Queue asynchronously (dependents are After= this oneshot); clear only accepted jobs. Under --no-restart a
    consumer that names an idle listener ([security.credential_apply].activate_when_idle) is restarted as soon as
    nobody is connected to it, so a changed password never waits for the next reboot; while somebody is, it waits."""
    if ctx["check"]:
        return
    for unit in ctx["ledger"].pending_restarts(ctx["surface"]):
        if not ctx["restart"]:
            if _inactive_consumer(unit, ctx):
                # Observe AFTER preparing files: a consumer starting during the write
                # stays pending rather than being mistaken for an inactive consumer.
                ctx["ledger"].restart_queued(ctx["surface"], unit)
                continue
            port = ctx.get("idle_port")
            if port is None:
                continue
            busy = _connected(port, ctx.get("tcp_tables") or ())
            if busy != 0:
                ctx["waiting"] = ("somebody is connected" if busy is None
                                  else f"{busy} connection{'s' if busy != 1 else ''} open")
                continue
        res = _run(_systemctl(ctx, unit) + ["--no-block", "try-restart", unit])
        ctx["restarted"].append(unit if res.returncode == 0 else f"{unit} (failed {res.returncode}; pending retry)")
        if res.returncode == 0:
            ctx["ledger"].restart_queued(ctx["surface"], unit)


def _http(method: str, url: str, *, basic=None, token=None, body=None, timeout=10):
    """(status, json-or-None) over loopback; credentials ride headers and the body only."""
    import base64
    import json as _json
    import urllib.error
    import urllib.request
    data = _json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Accept", "application/json")
    if body is not None:
        req.add_header("Content-Type", "application/json")
    if basic:
        req.add_header("Authorization", "Basic " + base64.b64encode(f"{basic[0]}:{basic[1]}".encode()).decode())
    if token:
        req.add_header("Authorization", f"token {token}")
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, req, fp, code, msg, headers, newurl):
            return None             # never forward Authorization or a credential-bearing body

    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read()
            try:
                return resp.status, _json.loads(raw or b"null")
            except ValueError:
                return resp.status, None
    except urllib.error.HTTPError as exc:
        return exc.code, None
    except (urllib.error.URLError, OSError, ValueError):
        return 0, None


def _forge_base(data: dict) -> str:
    """http://<[network].loopback>:<[ports].forge_http> -- refused unless a loopback address,
    so the admin credential never leaves the host."""
    import ipaddress
    host = _s(_sect(data, "network").get("loopback")).strip()
    port = _s(_sect(data, "ports").get("forge_http")).strip()
    try:
        loop = ipaddress.ip_address(host).is_loopback
    except ValueError:
        loop = False
    if not loop or not port.isdigit() or not 0 < int(port) < 65536:
        raise CredentialError("MiOS SSOT: [network].loopback must be a loopback address and "
                              "[ports].forge_http a port (forge surface)")
    return f"http://{host}:{port}" if ":" not in host else f"http://[{host}]:{port}"


def _forge_sweep(base: str, user: str, secret: str) -> int:
    """Revoke legacy TOKEN_PREFIX tokens using the working admin password.
    Returns how many were revoked."""
    import urllib.parse
    status, toks = _http("GET", f"{base}/api/v1/users/{urllib.parse.quote(user)}/tokens", basic=(user, secret))
    n = 0
    for t in toks if status == 200 and isinstance(toks, list) else []:
        name = str((t or {}).get("name") or "")
        if name.startswith(TOKEN_PREFIX):
            st, _ = _http("DELETE", f"{base}/api/v1/users/{urllib.parse.quote(user)}/tokens/{t.get('id')}",
                          basic=(user, secret))
            n += st in (200, 204)
    return n


def _forge_cli(data, args: list[str], *, secret: str | None = None):
    """The local admin CLI, with secret input confined to its inherited stdin."""
    import re
    unit = _s(_sect(data, "units").get("forge"))
    home = _s(_sect(data, "services.forge").get("home"))
    ini = _s(_sect(data, "services.forge").get("app_ini"))
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*\.service", unit) or not all(os.path.isabs(x) for x in (home, ini)):
        raise CredentialError("MiOS SSOT: Forgejo container/config identity is invalid")
    command = ["podman", "exec"] + (["--interactive"] if secret is not None else [])
    command += ["-e", "HOME=" + home, "--", unit[:-8], "forgejo", "--config", ini, *args]
    return _run(command, stdin=None if secret is None else secret + "\n" + secret + "\n", timeout=60)


def _forge_cli_account_id(data, user: str) -> int | None:
    result = _forge_cli(data, ["admin", "user", "list"])
    if result.returncode:
        raise CredentialError("Forgejo account inventory failed; no account was changed")
    rows = result.stdout.splitlines()
    if not any(row.split()[:2] == ["ID", "Username"] for row in rows):
        raise CredentialError("Forgejo account inventory format was not recognized")
    found = []
    for row in rows:
        fields = row.split()
        if len(fields) >= 2 and fields[1].casefold() == user.casefold():
            if not fields[0].isdigit() or int(fields[0]) <= 0:
                raise CredentialError("Forgejo account identity was not recognized")
            found.append(int(fields[0]))
    if len(found) > 1:
        raise CredentialError("Forgejo account identity was ambiguous")
    return found[0] if found else None


def _forge_storage_id(data) -> str:
    """A recreated persistent database invalidates prior account ownership."""
    import re
    unit = _s(_sect(data, "units").get("forge"))
    path = _s(_sect(data, "services.forge").get("database_path"))
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*\.service", unit) or not os.path.isabs(path):
        raise CredentialError("MiOS SSOT: Forgejo database identity is incomplete")
    result = _run(["podman", "exec", "--", unit[:-8], "stat", "-Lc", "%d:%i", path], timeout=30)
    identity = result.stdout.strip()
    if result.returncode or not re.fullmatch(r"[0-9]+:[1-9][0-9]*", identity):
        raise CredentialError("Forgejo persistent database identity could not be verified")
    return identity


def _forge_receipt(data, ctx, base: str, user: str, account_id: int | None = None) -> dict | None:
    """Remember a verified account ID, never a password or token.

    Password rotation requires this protected, authenticated provenance. A new
    database or an unrelated account with the same name cannot be adopted.
    """
    import json as _json
    import hmac
    ledger = ctx["ledger"]
    storage = _forge_storage_id(data)
    fd = os.open(ledger.dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        st = os.fstat(fd)
        if st.st_uid != os.geteuid() or st.st_mode & 0o077:
            raise CredentialError("Forgejo account provenance directory is not private")
        if account_id is None:
            raw = _read_at(fd, "forge-account.json", "Forgejo account provenance", max_bytes=16384)
            if not raw:
                return None
            try:
                value = _json.loads(raw)
                identity = int(value["id"])
                expected = ledger.fingerprint("forge-account", base + "\0" + user + "\0" + storage, str(identity))
                valid = (identity > 0 and value["base"] == base and value["user"] == user and value.get("storage") == storage
                         and hmac.compare_digest(str(value["proof"]), expected))
            except (ValueError, TypeError, KeyError):
                valid = False
            if not valid:
                raise CredentialError("Forgejo account provenance does not match this configured account")
            return value
        value = {"base": base, "user": user, "id": account_id, "storage": storage,
                 "proof": ledger.fingerprint("forge-account", base + "\0" + user + "\0" + storage, str(account_id))}
        _write_at(fd, "forge-account.json", _json.dumps(value, sort_keys=True) + "\n", 0o600)
        return value
    finally:
        os.close(fd)


def _forge_write_password(data, user: str, secret: str, *, create: bool) -> None:
    action = "create" if create else "change-password"
    probe = _forge_cli(data, ["admin", "user", action, "--help"])
    if probe.returncode or "--password-stdin" not in probe.stdout:
        raise CredentialError("Forgejo image lacks verified stdin-password support; no account was changed")
    args = ["admin", "user", action, "--username", user, "--password-stdin", "--must-change-password=false"]
    if create:
        email = _s(_sect(data, "identity").get("email")).strip()
        if not email or any(ord(c) < 32 for c in email):
            raise CredentialError("MiOS SSOT: [identity].email is required for Forgejo bootstrap")
        args += ["--email", email, "--admin"]
    result = _forge_cli(data, args, secret=secret)
    if result.returncode:
        # Upstream diagnostics may echo rejected input. Never forward them.
        raise CredentialError(f"Forgejo {action} failed (exit {result.returncode}); check password policy and container logs")


def _forge_initial_repo(data, base: str, user: str, secret: str, ctx) -> bool:
    import urllib.parse
    forge = _sect(data, "services.forge")
    repo = _s(forge.get("initial_repo")).strip()
    branch = _s(forge.get("initial_branch")).strip()
    private = forge.get("initial_repo_private")
    if not repo or any(c in repo for c in "/\\") or not branch or not isinstance(private, bool):
        raise CredentialError("MiOS SSOT: Forgejo initial repository/branch/privacy is incomplete")
    url = f"{base}/api/v1/repos/{urllib.parse.quote(user, safe='')}/{urllib.parse.quote(repo, safe='')}"
    status, value = _http("GET", url, basic=(user, secret))
    created = False
    if status == 404:
        status, _ = _http("POST", f"{base}/api/v1/user/repos", basic=(user, secret),
                          body={"name": repo, "description": "MiOS deployed root (reviewed source history).",
                                "private": private, "auto_init": False, "default_branch": branch})
        if status not in (201, 409):
            raise CredentialError(f"Forgejo initial repository creation failed (HTTP {status})")
        created = status == 201
        status, value = _http("GET", url, basic=(user, secret))
    if (status != 200 or not isinstance(value, dict)
            or str(value.get("name", "")).casefold() != repo.casefold()
            or str((value.get("owner") or {}).get("login", "")).casefold() != user.casefold()
            or (value.get("permissions") or {}).get("push") is not True
            or value.get("archived") is True):
        raise CredentialError(f"Forgejo initial repository verification failed (HTTP {status})")
    ctx["notes"].append("forge: initial repository " + ("created and verified" if created else "verified; existing content preserved"))
    return created


def _reconcile_forge(data, user, secret, ctx):
    """Bootstrap absent accounts directly from operator SSOT through stdin.

    Existing accounts must authenticate or match a previously verified private
    receipt before rotation. No CLI access token, unknown-password adoption,
    direct database write, or source publication is part of reconciliation.
    """
    import time as _time
    if not ctx["operator_set"]:
        ctx["no_record"] = True
        if ctx.get("explicit_bootstrap"):
            return "failed (Forgejo bootstrap requires an operator-set credential)"
        return "skipped (no operator-set credential: the Forgejo admin keeps its own password)"
    if ctx["fp_same"] and not ctx["verify"] and not ctx["bootstrap"]:
        return "unchanged"
    base = _forge_base(data)
    forge = _sect(data, "services.forge")
    deadline = _time.monotonic() + (int(_s(forge.get("ready_timeout_s")) or 0) if ctx["wait"] else 0)
    while True:
        status, _ = _http("GET", f"{base}/api/v1/version", timeout=5)
        if status == 200 or _time.monotonic() >= deadline:
            break
        _time.sleep(2)
    if status != 200:
        ctx["no_record"] = True
        return "failed (forge not reachable for bootstrap)" if ctx.get("explicit_bootstrap") else "skipped (forge not reachable)"
    status, identity = _http("GET", f"{base}/api/v1/user", basic=(user, secret))
    changed = False
    if status == 401:
        current_id = _forge_cli_account_id(data, user)
        if current_id is None:
            if not ctx["bootstrap"]:
                return "failed (Forgejo account missing; explicit bootstrap is required)"
            _forge_write_password(data, user, secret, create=True)
        else:
            receipt = _forge_receipt(data, ctx, base, user)
            if not receipt or receipt["id"] != current_id:
                return "failed (Forgejo credential rejected and account provenance is absent or changed; existing account preserved)"
            _forge_write_password(data, user, secret, create=False)
        changed = True
        status, identity = _http("GET", f"{base}/api/v1/user", basic=(user, secret))
    if (status != 200 or not isinstance(identity, dict) or type(identity.get("id")) is not int
            or identity["id"] <= 0 or str(identity.get("login", "")).casefold() != user.casefold()
            or identity.get("is_admin") is not True):
        return f"failed (Forgejo configured admin verification failed; HTTP {status})"
    _forge_receipt(data, ctx, base, user, identity["id"])
    swept = _forge_sweep(base, user, secret)
    if swept:
        ctx["notes"].append(f"forge: revoked {swept} {TOKEN_PREFIX}* token(s)")
    if ctx["bootstrap"]:
        changed = _forge_initial_repo(data, base, user, secret, ctx) or changed
    return "changed" if changed else "unchanged"


def _apply_forge(data, user, secret, ctx):
    try:
        return _reconcile_forge(data, user, secret, ctx)
    except CredentialError as exc:
        # Keep ordinary surface failure bookkeeping/backoff for bootstrap errors.
        return f"failed ({exc})"


_ARGON2 = {"t": 3, "m": 65536, "p": 4, "salt": 16, "len": 32}   # argon2-cffi's RFC 9106 low-memory profile


def _code_server_hash(secret: str) -> str:
    """code-server's salted argon2id hashed-password (a PHC string): argon2-cffi when it is
    installed, else python3-cryptography's Argon2id (the image ships it). With neither the
    surface FAILS: an unsalted SHA-256 of the one operator credential is never written."""
    try:
        import argon2  # type: ignore  # noqa: PLC0415
        return argon2.PasswordHasher().hash(secret)
    except ImportError:
        pass
    try:
        from cryptography.hazmat.primitives.kdf.argon2 import Argon2id  # noqa: PLC0415
    except ImportError:
        raise CredentialError("no argon2 implementation (python3-cryptography >= 44 or python3-argon2-cffi): "
                              "refusing to write an unsalted code-server hash of the operator credential") from None
    import base64
    a = _ARGON2
    salt = os.urandom(a["salt"])
    raw = Argon2id(salt=salt, length=a["len"], iterations=a["t"], lanes=a["p"],
                   memory_cost=a["m"]).derive(secret.encode("utf-8"))
    b64 = lambda b: base64.b64encode(b).decode("ascii").rstrip("=")  # noqa: E731 -- PHC: unpadded
    return f"$argon2id$v=19$m={a['m']},t={a['t']},p={a['p']}${b64(salt)}${b64(raw)}"


def _apply_code_server(data, user, secret, ctx):
    import stat as _stat
    home = _paths(data, "var_ide_dir")   # the IDE home ([ide]); the mios-ide Quadlet reads its config.yaml
    try:
        hst = os.lstat(home)
    except FileNotFoundError:
        return "skipped (no IDE home)"
    if not _stat.S_ISDIR(hst.st_mode):
        raise CredentialError(f"refusing {home}: a symlink or not a directory")
    ledger, fp = ctx["ledger"], ctx["fingerprint"]
    managed = {"auth", "password", "hashed-password"}

    def work(replacement=None):  # runs as the IDE home's owner, never following a link
        dfd = _dir_chain(home, (".config", "code-server"), create=replacement is not None)
        try:
            text = _read_at(dfd, "config.yaml", os.path.join(home, ".config/code-server/config.yaml"))
            lines = (text or "").splitlines()
            rows = [ln for ln in lines if ln.split(":", 1)[0].strip() in managed]
            if replacement is None and ledger.managed_same("code_server", fp, "\n".join(rows)):
                return "unchanged"
            if replacement is None:
                return "drift"
            keep = [ln for ln in lines if ln.split(":", 1)[0].strip() not in managed]
            keep += replacement
            _write_at(dfd, "config.yaml", "\n".join(keep) + "\n", 0o600)
            return "changed"
        finally:
            if dfd >= 0:
                os.close(dfd)

    state = _as_owner(hst.st_uid, hst.st_gid, work)
    if state == "unchanged" or ctx["check"]:
        return state
    replacement = ["auth: password", f'hashed-password: "{_code_server_hash(secret)}"']
    _stage_restarts(ctx)
    state = _as_owner(hst.st_uid, hst.st_gid, lambda: work(replacement))
    ledger.record_managed("code_server", fp, "\n".join(replacement))
    return state


def credstore_dir() -> str:
    return CREDSTORE_DIR


def _credstore_sync(want: dict, ctx) -> str:
    """Bring each <credstore>/<name> (0400 root; a unit's ImportCredential= reads it) to its
    text: unchanged | drift (check) | changed. Compared to the files, so a fresh /run is refilled."""
    store = credstore_dir()
    have = {}
    for name in want:
        try:
            with open(os.path.join(store, name), encoding="utf-8") as fh:
                have[name] = fh.read()
        except OSError:
            have[name] = None
    if have == want:
        return "unchanged"
    if ctx["check"]:
        return "drift"
    _stage_restarts(ctx)
    os.makedirs(store, mode=0o700, exist_ok=True)
    for name, text in want.items():
        _atomic(os.path.join(store, name), text, 0o400, *((0, 0) if os.geteuid() == 0 else (-1, -1)))
    return "changed"


def _apply_portal(data, user, secret, ctx):
    return _credstore_sync({"mios.portal.password": secret, "mios.portal.user": user}, ctx)


def _apply_ttyd(data, user, secret, ctx):
    """ttyd's OWN login into the credstore its units import; one equal to a shared
    credential (ttyd's argv is readable in /proc) is refused and withdrawn, and a ttyd
    still running on the withdrawn login is restarted (exec ttyd then exits 3)."""
    if ctx.get("collides"):
        ctx["no_record"] = True
        if not ctx["check"]:
            paths = [os.path.join(credstore_dir(), name)
                     for name in ("mios.ttyd.password", "mios.ttyd.user")]
            for path in paths:
                try:
                    os.lstat(path)
                except FileNotFoundError:
                    continue
                # Stage before withdrawal, including dangling links. Once the files
                # are gone, only a previously pending activation needs retrying.
                _stage_restarts(ctx)
                break
            for path in paths:
                try:
                    os.unlink(path)
                except FileNotFoundError:
                    pass
        return ("failed (ttyd's own login equals a credential another surface uses -- refused and "
                "withdrawn; set a distinct [ttyd].auth_pass in mios.html)")
    return _credstore_sync({"mios.ttyd.password": secret, "mios.ttyd.user": user}, ctx)


# mios-owui-bootstrap-admin exit codes (its docstring): 0 reconciled, 2 no credential,
# 4 no admin row matches [identity].email (left as it is), 5 database not ready.
_OWUI_EXIT = {2: "failed (no SSOT credential for the Open WebUI admin)",
              4: "failed (no Open WebUI admin matches [identity].email; the admin was left as it is)"}


def _apply_owui(data, user, secret, ctx):
    """A changed credential re-runs the bootstrap; --verify re-checks an applied one with
    `mios-owui-bootstrap-admin --verify`, which writes nothing while the admin row exists and
    re-creates it when the database was recreated (its first-signup seat would be open)."""
    verify_only = ctx["fp_same"]
    if verify_only and (ctx["check"] or not ctx["verify"]):
        return "unchanged"
    if ctx["check"]:
        return "drift"
    tool = os.path.join(_paths(data, "libexec_dir"), "mios-owui-bootstrap-admin")
    if not os.access(tool, os.X_OK):
        return "skipped (mios-owui-bootstrap-admin absent)"
    res = _run([tool] + (["--verify"] if verify_only else []), timeout=180)
    if res.returncode == 5:
        ctx["no_record"] = True
        return "skipped (Open WebUI database not ready)"
    if res.returncode != 0:
        return _OWUI_EXIT.get(res.returncode, f"failed (mios-owui-bootstrap-admin exit {res.returncode})")
    if verify_only:
        if "admin user created" in (res.stderr or ""):
            ctx["notes"].append("owui: --verify re-created the admin (its database was recreated)")
        return "unchanged"
    return "changed"


SHADOW_FILE = "/etc/shadow"
WSL_CONF_FILE = "/etc/wsl.conf"


def _is_wsl() -> bool:
    try:
        with open("/proc/sys/kernel/osrelease", encoding="ascii") as fh:
            return "microsoft" in fh.read().lower()
    except OSError:
        return False


def _wsl_default_user(wsl_conf: str | None = None, *, getpw=None):
    """Only the protected WSL default interactive account aliases the operator.

    A user-writable file, link, system account or non-WSL host grants nothing.
    """
    import pwd
    if not _is_wsl():
        return None
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        fd = os.open(wsl_conf or WSL_CONF_FILE, flags)
        try:
            st = os.fstat(fd)
            if (not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != 0
                    or st.st_mode & 0o022 or st.st_size > 65536):
                return None
            with os.fdopen(fd, "rb", closefd=False) as fh:
                raw = fh.read(65537)
            if len(raw) > 65536:
                return None
        finally:
            os.close(fd)
        cp = configparser.ConfigParser(interpolation=None)
        cp.read_string(raw.decode("utf-8"))
        name = cp.get("user", "default", fallback="").strip()
        if not name or any(c.isspace() or ord(c) < 32 or c in ":/\\" for c in name):
            return None
        pw = (getpw or pwd.getpwnam)(name)
    except (OSError, UnicodeError, configparser.Error, ValueError, KeyError):
        return None
    if (pw.pw_uid < 1000 or not os.path.isabs(pw.pw_dir)
            or os.path.basename(pw.pw_shell) in ("false", "nologin") or not pw.pw_shell):
        return None
    return name, pw.pw_dir, int(pw.pw_uid), int(pw.pw_gid)


def _shadow_targets(user: str) -> list[str]:
    import pwd
    try:
        pwd.getpwnam(user)
    except KeyError:
        return [user]
    account = _wsl_default_user()
    return [user] + ([account[0]] if account and account[0] != user else [])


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


def _shadow_accepts(user: str, secret: str) -> bool:
    """True when the account's current shadow hash already verifies `secret`. Unreadable shadow: False, so the
    caller sets the login."""
    try:
        with open(SHADOW_FILE, encoding="utf-8", errors="replace") as fh:
            have = next((ln.split(":")[1] for ln in fh if ln.split(":")[0] == user and ln.count(":") >= 2), "")
    except OSError:
        return False
    return crypt_accepts(secret, have)


def _apply_shadow(data, user, secret, ctx):
    """Project an operator-set credential to the SSOT login and protected WSL default.

    Vendor/host defaults never rotate either account. A login that already accepts
    the operator credential is left unchanged.
    """
    if not ctx["operator_set"]:
        ctx["no_record"] = True
        return "skipped (no operator-set credential: the image's login is kept)"
    if ctx["fp_same"]:
        return "unchanged"
    need = [name for name in _shadow_targets(user) if not _shadow_accepts(name, secret)]
    if not need:
        return "unchanged"
    if ctx["check"]:
        return "drift"
    res = _run(["openssl", "passwd", "-6", "-stdin"], stdin=secret + "\n", timeout=30)
    h = (res.stdout or "").strip()
    if res.returncode != 0 or not h.startswith("$6$"):
        return "failed (openssl passwd -6)"
    for target in need:
        res = _run(["chpasswd", "-e"], stdin=f"{target}:{h}\n")
        if res.returncode != 0:
            return f"failed (chpasswd exit {res.returncode})"
    return "changed"


SSH_KEYS_KEY = "auth.existing_ssh_key"
_SSH_BEGIN = "# >>> mios-credential ssh: managed from [auth].existing_ssh_key (mios.html); edits here are replaced"
_SSH_END = "# <<< mios-credential ssh"
_SSH_UNCHANGED, _SSH_CHANGED, _SSH_DRIFT, _SSH_UNTERMINATED = 0, 10, 20, 30


def _ssh_keys(data: dict, taken) -> list:
    """The operator tier's SSH public keys, one per line ('#' and blank lines dropped). Keys
    the vendor or host tiers carry never count: no Blade authorizes a key the operator did
    not set (the vendor tier ships in the public image). A line that is not an
    authorized_keys entry (options allowed) refuses the whole surface, naming the line."""
    if SSH_KEYS_KEY not in taken:
        return []
    raw = _s(_sect(data, "auth").get("existing_ssh_key"))
    keys = [ln.strip() for ln in raw.split("\n") if ln.strip() and not ln.strip().startswith("#")]
    keygen = shutil.which("ssh-keygen")
    if keys and not keygen:
        raise CredentialError("ssh-keygen is required to validate [auth].existing_ssh_key")
    for number, key in enumerate(keys, 1):
        res = subprocess.run([keygen, "-l", "-f", "-"], input=key + "\n", capture_output=True,
                             text=True, timeout=30, check=False)
        if res.returncode != 0:
            raise CredentialError(f"[auth].existing_ssh_key line {number} is not an SSH public key "
                                  "(authorized_keys format); fix it in mios.html")
    return keys


def _ssh_merged(current: str, keys: list) -> str | None:
    """`current` with the managed block replaced by `keys` (dropped when there are none), every
    other line kept as it is. None: the block has no end marker, so nothing is guessed."""
    out, inside = [], False
    for line in current.splitlines():
        if line == _SSH_BEGIN and not inside:
            inside = True
        elif line == _SSH_END and inside:
            inside = False
        elif not inside:
            out.append(line)
    if inside:
        return None
    while out and not out[-1].strip():
        out.pop()
    if keys:
        out += ([""] if out else []) + [_SSH_BEGIN, *keys, _SSH_END]
    return "\n".join(out) + "\n" if out else ""


def _as_account(uid: int, gid: int, fn) -> int:
    """fn() run holding only uid/gid: root forks and drops to the login before touching its
    home, so a link the login planted can never redirect a root write. fn returns a small
    status code; the child's exit code carries it (99: the child failed)."""
    if os.geteuid() != 0 or uid == os.geteuid():
        return fn()
    pid = os.fork()
    if pid == 0:
        code = 99
        try:
            os.setgroups([])
            os.setgid(gid)
            os.setuid(uid)
            code = fn()
        finally:
            os._exit(code)
    _pid, status = os.waitpid(pid, 0)
    return os.waitstatus_to_exitcode(status)


def _apply_ssh_account(home: str, uid: int, gid: int, keys: list, *, check=False) -> int:
    """Repair only .ssh metadata; never change a home or follow its links."""
    path = os.path.join(home, ".ssh", "authorized_keys")
    if not keys and not os.path.lexists(os.path.join(home, ".ssh")):
        return _SSH_UNCHANGED
    fds, repairs = [], []
    try:
        hfd = os.open(home, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        fds.append(hfd)
        hst = os.fstat(hfd)
        if hst.st_uid != uid or hst.st_mode & 0o022:
            raise CredentialError("refusing SSH projection: account home owner/mode needs administrator repair")
        try:
            dfd = os.open(".ssh", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=hfd)
        except FileNotFoundError:
            dfd = -1
        if dfd >= 0:
            fds.append(dfd)
            st = os.fstat(dfd)
            if st.st_uid not in (0, uid):
                raise CredentialError("refusing SSH directory owned by another account")
            if (st.st_uid, st.st_gid, stat.S_IMODE(st.st_mode)) != (uid, gid, 0o700):
                repairs.append((dfd, 0o700))
            try:
                fd = os.open("authorized_keys", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
            except FileNotFoundError:
                fd = -1
            if fd >= 0:
                fds.append(fd)
                st = os.fstat(fd)
                if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid not in (0, uid):
                    raise CredentialError("refusing SSH keys: not a regular singly linked account file")
                if (st.st_uid, st.st_gid, stat.S_IMODE(st.st_mode)) != (uid, gid, 0o600):
                    repairs.append((fd, 0o600))
            current = _read_at(dfd, "authorized_keys", path, max_bytes=4 * 1024 * 1024) or ""
        else:
            current = ""
        merged = _ssh_merged(current, keys)
        if merged is None:
            return _SSH_UNTERMINATED
        if check:
            return _SSH_DRIFT if repairs or merged != current else _SSH_UNCHANGED
        for fd, mode in repairs:
            st = os.fstat(fd)
            if (st.st_uid, st.st_gid) != (uid, gid):
                os.fchown(fd, uid, gid)
            os.fchmod(fd, mode)
    except (OSError, CredentialError):
        return 99
    finally:
        for fd in reversed(fds):
            os.close(fd)

    def reconcile() -> int:
        # Privilege drop remains mandatory even after metadata repair. A concurrent
        # user rename cannot redirect a root read/write into an unrelated path.
        dfd = _dir_chain(home, (".ssh",), create=bool(merged))
        try:
            current = _read_at(dfd, "authorized_keys", path, max_bytes=4 * 1024 * 1024) or ""
            updated = _ssh_merged(current, keys)
            if updated is None:
                return _SSH_UNTERMINATED
            if updated == current:
                return _SSH_UNCHANGED
            _write_at(dfd, "authorized_keys", updated, 0o600)
            return _SSH_CHANGED
        finally:
            if dfd >= 0:
                os.close(dfd)

    code = _as_account(uid, gid, reconcile)
    return _SSH_CHANGED if code == _SSH_UNCHANGED and repairs else code


def _apply_ssh_keys(data: dict, taken, *, check: bool = False, account=None) -> str:
    """Project operator keys to the SSOT login and protected WSL default login.

    Each account retains its unmanaged keys. Metadata repair never changes homes,
    authorizes vendor keys, follows links, or writes key content with root privileges.
    """
    keys = _ssh_keys(data, taken)
    if account is None:
        import pwd
        import mios_toml
        try:
            username, home, uid = mios_toml.operator_account(data)
        except mios_toml.LayerError as exc:
            raise CredentialError(f"MiOS SSOT: {exc}") from None
        accounts = [(home, uid, pwd.getpwnam(username).pw_gid)]
        wsl = _wsl_default_user()
        if wsl and wsl[0] != username and (wsl[1], wsl[2]) != (home, uid):
            accounts.append((wsl[1], wsl[2], wsl[3]))
    else:
        accounts = [account]
    states = {_SSH_UNCHANGED: "unchanged", _SSH_CHANGED: "changed", _SSH_DRIFT: "drift",
              _SSH_UNTERMINATED: "failed (authorized_keys has a managed block with no end marker; "
                                 "fix it by hand, nothing was changed)"}
    codes = []
    for acc in accounts:
        code = _apply_ssh_account(*acc, keys, check=check)
        if code not in (_SSH_UNCHANGED, _SSH_CHANGED, _SSH_DRIFT):
            return states.get(code, "failed (SSH account path, ownership or write was refused)")
        codes.append(code)
    return "drift" if _SSH_DRIFT in codes else "changed" if _SSH_CHANGED in codes else "unchanged"


def _ssh_ca_key(data: dict) -> str:
    """[ssh.ca].public_key while [ssh.ca].enabled, else "": the MiOS user CA every Blade's sshd
    trusts for the [ssh].user login only. A system-wide trust anchor, so it comes from the
    vendor/host tiers alone (operator_view never takes it from the operator tier). One plain
    public key; a certificate, a second line or anything ssh-keygen cannot read refuses."""
    ca = _sect(data, "ssh.ca")
    if ca.get("enabled") is not True:
        return ""
    key = _s(ca.get("public_key")).strip()
    if not key:
        return ""
    if any(ord(c) < 32 or ord(c) == 127 for c in key) or key.split()[0].endswith("-cert-v01@openssh.com"):
        raise CredentialError("[ssh.ca].public_key must be one plain SSH public key on one line")
    keygen = shutil.which("ssh-keygen")
    if not keygen:
        raise CredentialError("ssh-keygen is required to validate [ssh.ca].public_key")
    res = subprocess.run([keygen, "-l", "-f", "-"], input=key + "\n", capture_output=True,
                         text=True, timeout=30, check=False)
    if res.returncode != 0:
        raise CredentialError("[ssh.ca].public_key is not an SSH public key")
    return key


def _apply_ssh_ca(data: dict, *, check: bool = False) -> str:
    """[ssh.ca].ca_file (sshd's TrustedUserCAKeys) holds exactly the CA key, 0644 root; with no
    key (disabled or empty) it is removed, so no CA is trusted. A ca_file that is not a regular
    file is left alone and reported."""
    import stat  # noqa: PLC0415

    key = _ssh_ca_key(data)
    path = _s(_sect(data, "ssh.ca").get("ca_file"))
    if not os.path.isabs(path) or os.path.basename(path) in ("", ".", ".."):
        raise CredentialError("[ssh.ca].ca_file must be an absolute file path")
    want = key + "\n" if key else ""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        st = None
    if st is not None and not stat.S_ISREG(st.st_mode):
        return "failed ([ssh.ca].ca_file is not a regular file; nothing was changed)"
    current = None
    if st is not None:
        with open(path, encoding="utf-8") as fh:
            current = fh.read()
    if not want:
        if current is None:
            return "unchanged"
        if check:
            return "drift"
        os.unlink(path)
        return "changed (no CA trusted)"
    if current == want:
        return "unchanged"
    if check:
        return "drift"
    tmp = path + ".mios-credential.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o644)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        os.fchmod(fh.fileno(), 0o644)
        fh.write(want)
    os.replace(tmp, path)
    return "changed"


_KNOWN_HOSTS_BEGIN = "# >>> mios-credential ssh_host_trust: managed from [ssh.host_ca] and [ssh.mesh]; edits here are replaced"
_KNOWN_HOSTS_END = "# <<< mios-credential ssh_host_trust"


def _validate_ssh_pubkey(key: str, label: str) -> str:
    if (
        not key
        or "\n" in key
        or "\r" in key
        or any(ord(c) < 32 or ord(c) == 127 for c in key)
        or key.split()[0].endswith("-cert-v01@openssh.com")
    ):
        raise CredentialError(f"{label} must be one plain SSH public key on one line")
    keygen = shutil.which("ssh-keygen")
    if not keygen:
        raise CredentialError(f"ssh-keygen is required to validate {label}")
    res = subprocess.run([keygen, "-l", "-f", "-"], input=key + "\n", capture_output=True,
                         text=True, timeout=30, check=False)
    if res.returncode != 0 or "-CERT)" in res.stdout:
        raise CredentialError(f"{label} is not a plain SSH public key")
    return key


def _known_hosts_merged(current: str, entries: list[str]) -> str | None:
    out, inside = [], False
    for line in current.splitlines():
        if line == _KNOWN_HOSTS_BEGIN and not inside:
            inside = True
        elif line == _KNOWN_HOSTS_END and inside:
            inside = False
        elif not inside:
            out.append(line)
    if inside:
        return None
    while out and not out[-1].strip():
        out.pop()
    if entries:
        out += ([""] if out else []) + [_KNOWN_HOSTS_BEGIN, *entries, _KNOWN_HOSTS_END]
    return "\n".join(out) + "\n" if out else ""


def _ssh_host_trust_entries(data: dict) -> tuple[str, str, list[str]]:
    host_ca = _sect(data, "ssh.host_ca")
    mesh = _sect(data, "ssh.mesh")
    known_hosts_file = _s(mesh.get("known_hosts_file") or host_ca.get("known_hosts_file") or "/etc/ssh/ssh_known_hosts").strip()
    ssh_config_dropin = _s(mesh.get("ssh_config_dropin") or host_ca.get("ssh_config_dropin") or "/etc/ssh/ssh_config.d/40-mios-mesh.conf").strip()
    for path_label, path_val in (("[ssh.mesh].known_hosts_file", known_hosts_file),
                                 ("[ssh.mesh].ssh_config_dropin", ssh_config_dropin)):
        if (
            not os.path.isabs(path_val)
            or os.path.basename(path_val) in ("", ".", "..")
            or any(ord(c) < 32 or ord(c) == 127 for c in path_val)
        ):
            raise CredentialError(f"{path_label} must be an absolute file path")
    entries: list[str] = []
    if host_ca.get("enabled") is True:
        ca_pub = _s(host_ca.get("public_key")).strip()
        if ca_pub:
            ca_pub = _validate_ssh_pubkey(ca_pub, "[ssh.host_ca].public_key")
            patterns = _s(host_ca.get("hostname_glob") or "*").strip()
            if not patterns or any(c.isspace() or ord(c) < 32 or ord(c) == 127 for c in patterns):
                raise CredentialError("[ssh.host_ca].hostname_glob must be a non-empty host pattern")
            entries.append(f"@cert-authority {patterns} {ca_pub}")
    hosts = mesh.get("hosts") or []
    if not isinstance(hosts, list):
        raise CredentialError("[ssh.mesh].hosts must be an array of tables")
    for idx, item in enumerate(hosts):
        if not isinstance(item, dict):
            raise CredentialError(f"[ssh.mesh].hosts[{idx}] must be a table")
        raw_patterns = item.get("patterns")
        if isinstance(raw_patterns, list):
            pat_list = [_s(p).strip() for p in raw_patterns]
        elif isinstance(raw_patterns, str):
            pat_list = [p.strip() for p in raw_patterns.split(",")]
        else:
            raise CredentialError(f"[ssh.mesh].hosts[{idx}].patterns must be a string or list")
        if not pat_list or any(
            not p or any(c.isspace() or ord(c) < 32 or ord(c) == 127 for c in p)
            for p in pat_list
        ):
            raise CredentialError(f"[ssh.mesh].hosts[{idx}].patterns contains an invalid pattern")
        port = item.get("port")
        if port is not None:
            if isinstance(port, bool) or not isinstance(port, int) or not 1 <= port <= 65535:
                raise CredentialError(f"[ssh.mesh].hosts[{idx}].port must be a valid TCP port")
            if port != 22:
                pat_list = [f"[{p}]:{port}" if not p.startswith("[") else p for p in pat_list]
        pub = _validate_ssh_pubkey(_s(item.get("public_key")).strip(), f"[ssh.mesh].hosts[{idx}].public_key")
        entries.append(f"{','.join(pat_list)} {pub}")
    return known_hosts_file, ssh_config_dropin, entries


def _read_regular_text(path: str) -> tuple[bool, str | None]:
    import stat  # noqa: PLC0415

    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return True, None
    if not stat.S_ISREG(st.st_mode):
        return False, None
    with open(path, encoding="utf-8") as fh:
        return True, fh.read()


def _write_atomic_0644(path: str, content: str) -> None:
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, mode=0o755, exist_ok=True)
    tmp = path + ".mios-credential.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o644)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        os.fchmod(fh.fileno(), 0o644)
        fh.write(content)
    os.replace(tmp, path)


def _apply_ssh_host_trust(data: dict, *, check: bool = False) -> str:
    known_hosts_file, ssh_config_dropin, entries = _ssh_host_trust_entries(data)
    ok_kh, cur_kh = _read_regular_text(known_hosts_file)
    if not ok_kh:
        return "failed ([ssh.mesh].known_hosts_file is not a regular file; nothing was changed)"
    ok_cfg, cur_cfg = _read_regular_text(ssh_config_dropin)
    if not ok_cfg:
        return "failed ([ssh.mesh].ssh_config_dropin is not a regular file; nothing was changed)"
    want_kh = _known_hosts_merged(cur_kh or "", entries)
    if want_kh is None:
        return "failed (unterminated mios-credential block in ssh_known_hosts; nothing was changed)"
    want_cfg = (
        "# Generated by mios-credential apply ssh_host_trust: global mesh host-key trust.\n"
        "Host *\n"
        f"    GlobalKnownHostsFile {known_hosts_file}\n"
        "    StrictHostKeyChecking yes\n"
    ) if entries else ""
    kh_matches = (cur_kh is None and want_kh == "") or (cur_kh == want_kh)
    cfg_matches = (cur_cfg is None and want_cfg == "") or (cur_cfg == want_cfg)
    if kh_matches and cfg_matches:
        return "unchanged"
    if check:
        return "drift"
    if not kh_matches:
        if want_kh == "":
            if cur_kh is not None:
                os.unlink(known_hosts_file)
        else:
            _write_atomic_0644(known_hosts_file, want_kh)
    if not cfg_matches:
        if want_cfg == "":
            if cur_cfg is not None:
                os.unlink(ssh_config_dropin)
        else:
            _write_atomic_0644(ssh_config_dropin, want_cfg)
    return "changed" if entries else "changed (no mesh host trust)"


# ------------------------------------------------------------------ guacamole and login_db (ADR-0033 D1)
GUACAMOLE_KEY = "MIOS_GUACAMOLE_PASSWORD"       # [guacamole].login_password_keys names it first


def _apply_guacamole(data, user, secret, ctx):
    """Guacamole's file login takes the operator credential, as forge does: its renderer (`mios-gen render-guacamole`,
    the unit's ExecStartPre) reads the first of [guacamole].login_password_keys from secrets.env and keeps only its
    SHA-256, with the connections (mios, gnome, mios-live, ...) under that login. This surface owns that one line of
    secrets.env (0600 root); a restart renders it again. Only an operator-set credential is written, never a vendor
    default."""
    import stat as _stat
    if not ctx["operator_set"]:
        ctx["no_record"] = True
        return "skipped (no operator-set credential: Guacamole keeps its own login)"
    keys = [_s(k) for k in (_sect(data, "guacamole").get("login_password_keys") or [])]
    if not keys or keys[0] != GUACAMOLE_KEY:
        return f"failed ([guacamole].login_password_keys must name {GUACAMOLE_KEY} first, or the file login would not read it)"
    path = secrets_env_path(data)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    except FileNotFoundError:
        fd = -1
    lines = []
    if fd >= 0:
        with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
            st = os.fstat(fh.fileno())
            if not _stat.S_ISREG(st.st_mode) or _stat.S_IMODE(st.st_mode) != 0o600 or st.st_uid not in (0, os.geteuid()):
                raise CredentialError(f"refusing {path}: not a regular 0600 file of root")
            lines = fh.read().splitlines()
    want = f"{GUACAMOLE_KEY}={secret}"
    if "\n" in secret or "\r" in secret:
        return "failed (the credential holds a line break, which secrets.env cannot keep)"
    have = [ln for ln in lines if ln.split("=", 1)[0].strip() == GUACAMOLE_KEY]
    if have == [want]:
        return "unchanged"
    if ctx["check"]:
        return "drift"
    keep = [ln for ln in lines if ln.split("=", 1)[0].strip() != GUACAMOLE_KEY]
    _stage_restarts(ctx)
    _atomic(path, "\n".join(keep + [want]) + "\n", 0o600, *((0, 0) if os.geteuid() == 0 else (-1, -1)))
    return "changed"


def _portal_sign_in(form: dict, timeout: float = 10, path: str = "/portal/sign-in/password") -> str:
    """One question to this machine's Portal over its root-only socket (mios-sign-in.socket): the first line of the
    answer, or "" when the Portal does not answer. The hash travels here, never the password."""
    import http.client
    import socket as _socket
    import urllib.parse
    import mios_sign_in  # noqa: PLC0415

    class Unix(http.client.HTTPConnection):
        def connect(self):
            self.sock = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
            self.sock.settimeout(timeout)
            self.sock.connect(mios_sign_in.SOCKET)
    try:
        conn = Unix("localhost", timeout=timeout)
        conn.request("POST", path, urllib.parse.urlencode(form),
                     {"Content-Type": "application/x-www-form-urlencoded", "Accept": "text/plain"})
        answer = conn.getresponse()
        text = answer.read(65536).decode("utf-8", "replace")
        return text.splitlines()[0] if answer.status == 200 and text else ""
    except (OSError, http.client.HTTPException):
        return ""


def _shadow_hash(user: str) -> str:
    try:
        with open(SHADOW_FILE, encoding="utf-8", errors="replace") as fh:
            return next((ln.split(":")[1] for ln in fh if ln.split(":")[0] == user and ln.count(":") >= 2), "")
    except OSError:
        return ""


def _apply_login_db(data, user, secret, ctx):
    """The owner's row (uid 1000) of the shared login database gets the hash of the operator credential, so the Portal of
    every machine checks the same password; the other machines take that hash for shadow (and so for every service that
    asks PAM). The password is never sent as text and never logged.
      * the credential changed here since the last run: its hash goes to the database;
      * otherwise, when the database has another hash, the password was changed on another machine: this machine takes
        it for shadow. Its own services that keep a copy of the text (Forge, code-server, Guacamole, the Portal's
        own login) keep the old one until the owner sets the password here too: a hash cannot give them the text;
      * the first run on a machine takes the database's hash: an older password never overwrites a newer one;
      * the database does not answer: this machine keeps the hash it has, and says so.
    Every run tells the database which password this machine has, so the Settings page can name the machines that
    still have the old one."""
    if not ctx["operator_set"]:
        ctx["no_record"] = True
        return "skipped (no operator-set credential: the image's login is kept)"
    import hashlib
    mine = ctx["ledger"].has(ctx["surface"]) and not ctx["fp_same"]
    if ctx["check"]:
        return "unchanged" if ctx["fp_same"] else "drift"
    if mine:
        h = _sha512_crypt(secret)
        answer = _portal_sign_in({"set": h})
        if answer != "saved":
            ctx["no_record"] = answer == ""
            return ("failed (the login database does not answer: this machine keeps its password, the others keep the "
                    "old one until it does)" if answer in ("", "unavailable") else f"failed (the login database: {answer})")
        return "changed"
    answer = _portal_sign_in({"get": "1"})
    if not answer.startswith("hash "):
        ctx["no_record"] = True
        return ("skipped (the login database does not answer: this machine keeps the password it has)"
                if answer in ("", "unavailable") else f"failed (the login database: {answer})")
    h = answer[5:].strip()
    if crypt_accepts(secret, h):
        _portal_sign_in({"have": hashlib.sha256(h.encode()).hexdigest()[:16]})
        return "unchanged"
    if not h.startswith("$"):
        return "failed (the login database holds no usable hash for the owner)"
    # Whoever can write the owner's row would otherwise set a password anyone can read in the image, on every machine.
    if any(crypt_accepts(published, h) for published in published_defaults(ctx["surface"]) | set(_RETIRED_PASSWORDS)):
        return "failed (the login database holds a published password for the owner: this machine keeps its own)"
    targets = [name for name in _shadow_targets(user) if _shadow_hash(name) != h]
    for target in targets:
        res = _run(["chpasswd", "-e"], stdin=f"{target}:{h}\n")
        if res.returncode != 0:
            return f"failed (chpasswd exit {res.returncode})"
    _portal_sign_in({"have": hashlib.sha256(h.encode()).hexdigest()[:16]})
    ctx["notes"].append("login_db: the password was changed on another machine; this machine's sign-in takes it. "
                        "Set it here too so Forge, code-server, Guacamole and the Portal's own login follow")
    return "changed" if targets else "unchanged"


def _apply_second_factor(data, *, check=False):
    """ADR-0033 D2, the owner's choice of 5 December 04:50: one code app per person for all machines. The Portal copies
    the secrets from the shared login database into its store (only it reads them there), then PAM's root-only code files
    are rendered from that store, as `mios-credential sign-in render` does, without touching any PAM stack. A machine
    that cannot reach the database keeps the codes it has. Never prints a secret."""
    import mios_sign_in  # noqa: PLC0415
    try:
        s = mios_sign_in.settings(data)
    except mios_sign_in.SignInError as exc:
        return f"failed ({exc})"
    told = ""
    if not check:
        answer = _portal_sign_in({"sync": "1"}, path="/portal/sign-in/second-factor")
        if answer in ("", "unavailable"):
            told = "; the login database does not answer: this machine keeps the code apps it has"
        elif answer not in ("local",) and not answer.startswith("synced "):
            return f"failed (the Portal: {answer})"
    changed = mios_sign_in.render_codes(s, "/", check=check)
    if check:
        return "drift" if changed else "unchanged"
    return ("changed" if changed else "unchanged") + told


_APPLY = {"portal": _apply_portal, "forge": _apply_forge, "code_server": _apply_code_server,
          "ttyd": _apply_ttyd, "owui": _apply_owui, "shadow": _apply_shadow,
          "guacamole": _apply_guacamole, "login_db": _apply_login_db}
_RESTART_KEYS = {"portal": ("agent_pipe",), "code_server": ("code_server",),
                 "ttyd": ("ttyd_bash", "ttyd_powershell")}
_RESTART_CONTAINERS = {"guacamole": "mios-guacamole"}    # a [containers.<name>] Quadlet's own unit


def enabled_surfaces(data: dict) -> list:
    """[security.credential_apply].surfaces (vendor/host) -- what `apply --all` reconciles."""
    raw = _sect(data, "security.credential_apply").get("surfaces")
    if not isinstance(raw, list) or not raw:
        raise _missing("security.credential_apply.surfaces")
    bad = [s for s in raw if s not in SURFACES + KEY_SURFACES]
    if bad:
        raise CredentialError(f"[security.credential_apply].surfaces names unknown surface(s): {', '.join(map(str, bad))}")
    return [str(s) for s in raw]


ROOT_REPO = "/"          # the deployed root IS the repository (.git IS /)
_STALE_SECRET = "MIOS_IDENTITY_DEFAULT_PASSWORD"


def _strip_userinfo(url: str, forge_user: str = "", forge_hosts=()) -> tuple:
    """(url, state) for the deployed root's origin: state none | stripped | foreign (userinfo
    on an origin that is not this Forgejo's admin -- an operator's token: left as it is) |
    unparsed (an '@' this cannot place: left as it is). Only the shape the old
    forge-firstboot wrote, http://<forge admin>:<pw>@<forge host:port>/..., is stripped, and
    it is matched first from its LAST '@<forge host:port>/': a raw password may hold '/',
    '@' or ':', which end urlsplit's authority early."""
    import urllib.parse as _up
    scheme, sep, rest = url.partition("://")
    if not sep or scheme not in ("http", "https") or "@" not in rest:
        return url, "none"
    if forge_user and rest.startswith(f"{forge_user}:"):
        for hp in forge_hosts:
            at = rest.rfind(f"@{hp}/")
            if at >= 0:
                return f"{scheme}://{rest[at + 1:]}", "stripped"
    try:
        u = _up.urlsplit(url)
        hostport = f"{u.hostname}:{u.port}" if u.port else str(u.hostname or "")
    except ValueError:
        return url, "unparsed"
    if "@" not in u.netloc:
        return url, "unparsed"
    if hostport not in forge_hosts or not forge_user or u.username != forge_user:
        return url, "foreign"
    clean = _up.urlunsplit((u.scheme, u.netloc.rpartition("@")[2], u.path, u.query, u.fragment))
    return (url, "unparsed") if "@" in clean.partition("://")[2].partition("/")[0] else (clean, "stripped")


def scrub_leftovers(data: dict, log, check=False) -> int:
    """Remove the copies of the credential the pre-reconciler code left behind, once:
    the random MIOS_IDENTITY_DEFAULT_PASSWORD rotate-quadlet-secrets wrote into
    secrets.env, and userinfo (user:password@) in the deployed root's origin URL. The
    old URL is never put on a command line; logs name what was removed, never a value."""
    import stat as _stat
    n = 0
    path = secrets_env_path(data)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    except OSError:
        fd = -1
    if fd >= 0:
        with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
            st = os.fstat(fh.fileno())
            lines = fh.read().splitlines(keepends=True) if _stat.S_ISREG(st.st_mode) else []
        keep = [ln for ln in lines if not ln.lstrip().startswith(_STALE_SECRET + "=")]
        if len(keep) != len(lines) and st.st_uid == 0 and _stat.S_IMODE(st.st_mode) == 0o600:
            try:
                if not check:
                    _atomic(path, "".join(keep), 0o600, 0, 0)
                n += 1
                log(f"scrub: {'would remove' if check else 'removed'} the stale {_STALE_SECRET} from {path}")
            except OSError as exc:   # e.g. a caller whose sandbox keeps /etc/mios read-only
                log(f"scrub: could not remove the stale {_STALE_SECRET} from {path} "
                    f"({exc.strerror or type(exc).__name__}); retried on the next run")
    if os.path.isdir(os.path.join(ROOT_REPO, ".git")) and shutil.which("git"):
        res = _run(["git", "-C", ROOT_REPO, "remote", "get-url", "origin"])
        url = (res.stdout or "").strip() if res.returncode == 0 else ""
        port = _s(_sect(data, "ports").get("forge_http")).strip()
        hosts = [f"{h}:{port}" for h in (_s(_sect(data, "network").get("loopback")).strip(), "localhost") if h and port]
        clean, state = _strip_userinfo(url, _s(_sect(data, "identity").get("username")).strip(), hosts)
        if state == "unparsed":
            log(f"scrub: the origin URL of {ROOT_REPO} carries an '@' this scrub cannot place -- it may "
                "still hold a password: check it with `git -C / remote get-url origin`")
        elif state == "foreign":
            log(f"scrub: the origin URL of {ROOT_REPO} carries userinfo for a host or user that is not "
                "this Forgejo's admin -- left as it is (not ours to remove)")
        elif state == "stripped":
            ok = check or _run(["git", "-C", ROOT_REPO, "remote", "set-url", "origin", clean]).returncode == 0
            n += ok
            log(f"scrub: {'would remove' if check else 'removed' if ok else 'could not remove'} userinfo "
                f"from the origin URL of {ROOT_REPO}" + ("" if ok else "; retried on the next run"))
    return n


# ------------------------------------------------------------------ the Portal's inbox (operator decision Q7)

def _toml_render(v) -> str:
    import json as _json
    return ("true" if v else "false") if isinstance(v, bool) else _json.dumps(v, ensure_ascii=False)


def _upsert_toml(text: str, updates: dict) -> str:
    """text with each dotted key set; everything else stays as the operator wrote it."""
    import tomllib
    import mios_settings  # noqa: PLC0415
    try:
        return mios_settings.edited(text, [(tuple(dotted.split(".")), v) for dotted, v in updates.items()])
    except tomllib.TOMLDecodeError:
        raise CredentialError("the operator tier does not parse; the Portal save was not merged") from None
    except mios_settings.Refused:
        raise CredentialError("the operator tier's layout cannot be edited safely; the Portal save was not merged") from None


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


def _inbox_proved(req: dict) -> bool:
    """True when the request's MAC verifies under the credential the Portal accepts NOW
    (the applied credstore) over EVERY row it carries: a process that can write the inbox
    cannot change a login it does not hold, nor add a key to a request it saw."""
    import hmac
    import mios_toml  # noqa: PLC0415
    proof = mios_toml._dotted_get(req, INBOX_PROOF)
    try:
        with open(os.path.join(credstore_dir(), "mios.portal.password"), encoding="utf-8") as fh:
            want = fh.read()
    except OSError:
        return False
    if not (isinstance(proof, str) and want):
        return False
    rows = [f"{d} = {_toml_render(mios_toml._dotted_get(req, d))}"
            for d in sorted(mios_toml._leaf_keys(req)) if d != INBOX_PROOF]
    return hmac.compare_digest(proof.encode("utf-8"), _inbox_mac(rows, want).encode("ascii"))


def _inbox_read(path: str) -> tuple:
    """(bytes, mtime_ns) of an inbox entry, or (None, 0) for anything but a regular, singly
    linked file of at most INBOX_MAX_BYTES (fstat BEFORE any read: a directory or FIFO never
    reaches read). The mtime is when the Portal queued it."""
    import stat as _stat
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError:
        return None, 0
    try:
        st = os.fstat(fd)
        if not _stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_size > INBOX_MAX_BYTES:
            return None, 0
        raw = os.read(fd, INBOX_MAX_BYTES + 1)
        return (raw, st.st_mtime_ns) if len(raw) <= INBOX_MAX_BYTES else (None, 0)
    finally:
        os.close(fd)


def ingest_inbox(data: dict, log, check=False, getpw=None) -> int:
    """Merge each queued Portal save (<[paths].run_credential_inbox_dir>/*.toml, oldest
    first) into the operator's user tier, as the operator uid: a request must prove the
    Portal's current credential, only [security.operator_tier] keys of the right type are
    taken, and a request is removed once merged or refused -- one that could not be
    written stays queued with every later one, so saves always land in order. Returns the
    count merged; logs carry file names and key names only."""
    import tomllib
    import mios_toml  # noqa: PLC0415
    inbox = _paths(data, "run_credential_inbox_dir")
    try:
        names = sorted(n for n in os.listdir(inbox) if n.endswith(".toml"))
    except FileNotFoundError:
        return 0
    except OSError as exc:
        log(f"inbox: {inbox} cannot be listed ({exc.strerror}); no Portal save merged this run")
        return 0
    if not names or check:
        if names:
            log(f"inbox: {len(names)} queued Portal save(s) not merged (--check)")
        return 0
    policy = _sect(data, "security.operator_tier")
    values, toggles = list(policy.get("values") or []), list(policy.get("toggles") or [])
    try:
        op_file, op_d, _reason, system = mios_toml.operator_inputs(getpw=getpw, base=data)
    except mios_toml.LayerError as exc:
        raise CredentialError(f"MiOS SSOT: operator tier unresolved: {exc}") from None
    if system and getpw is None and not os.environ.get("MIOS_USER_TOML"):
        import pwd
        pw = pwd.getpwnam(_s(_sect(data, "identity").get("username")).strip())
        uid, gid = pw.pw_uid, pw.pw_gid
    else:
        anchor = os.path.dirname(os.path.dirname(op_file))
        st = os.stat(anchor if os.path.isdir(anchor) else os.path.dirname(anchor))
        uid, gid = st.st_uid, st.st_gid
    # A save queued before a hand edit of the tier loses to it; inbox.mtime marks the
    # mtime our own merge left, which is not a hand edit.
    mark = os.path.join(_paths(data, "var_credential_apply_dir"), "inbox.mtime")
    try:
        edited = os.lstat(op_file).st_mtime_ns
    except OSError:
        edited = 0
    try:
        with open(mark, encoding="utf-8") as fh:
            edited = 0 if fh.read().strip() == str(edited) else edited
    except OSError:
        pass
    merged = 0
    for name in names:
        path = os.path.join(inbox, name)

        def drop(path=path, name=name):  # the entry itself; a link's target is never touched
            try:
                os.unlink(path)
            except IsADirectoryError:
                try:
                    os.rmdir(path)
                except OSError:
                    log(f"inbox: {name}: a non-empty directory -- left for root to remove")
            except OSError:
                pass
        try:   # a directory, FIFO or socket planted under a *.toml name is refused, never read
            raw, queued = _inbox_read(path)
            req = tomllib.loads(raw.decode("utf-8")) if raw is not None else None
        except (UnicodeDecodeError, tomllib.TOMLDecodeError):
            req, raw = None, b""
        except Exception as exc:  # noqa: BLE001 -- one entry never stops the run
            log(f"inbox: {name}: refused ({type(exc).__name__})")
            drop()
            continue
        if raw is None:
            log(f"inbox: {name}: refused (a symlink, or not a regular file of at most {INBOX_MAX_BYTES} bytes)")
            drop()
            continue
        if req is None:
            log(f"inbox: {name}: refused (does not parse as TOML)")
            drop()
            continue
        if not _inbox_proved(req):
            log(f"inbox: {name}: refused (no proof of the Portal's current credential)")
            drop()
            continue
        if edited and queued < edited:
            log(f"inbox: {name}: dropped (queued before the operator tier was last edited by hand; "
                "that newer edit wins)")
            drop()
            continue
        updates = {}
        for dotted in values:
            v = mios_toml._dotted_get(req, dotted)
            if isinstance(v, str) and v and not mios_toml._CTRL.search(v):
                updates[dotted] = v
        for pattern in toggles:
            for dotted in mios_toml._expand_toggle(data, pattern):
                v = mios_toml._dotted_get(req, dotted)
                if isinstance(v, bool):
                    updates[dotted] = v
        if not updates:
            log(f"inbox: {name}: nothing an operator-tier save may carry")
            drop()
            continue

        def work(updates=updates):  # as the operator: its own file, never through a link
            cfg_dir = os.path.dirname(op_file)
            dfd = _dir_chain(os.path.dirname(os.path.dirname(cfg_dir)),
                             (os.path.basename(os.path.dirname(cfg_dir)), os.path.basename(cfg_dir)), create=True)
            try:
                text = _read_at(dfd, os.path.basename(op_file), op_file) or ""
                # A later user fragment wins over this monolith. Do not acknowledge a
                # save whose requested value could never become effective.
                flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
                try:
                    ffd = os.open(os.path.basename(op_d), flags, dir_fd=dfd) if os.path.dirname(op_d) == cfg_dir else os.open(op_d, flags)
                except FileNotFoundError:
                    ffd = -1
                try:
                    fragments = {}
                    if ffd >= 0:
                        for frag in sorted(n for n in os.listdir(ffd) if n.endswith(".toml") and not n.startswith(".")):
                            body = _read_at(ffd, frag, os.path.join(op_d, frag), mios_toml.OPERATOR_MAX_BYTES)
                            if body is not None:
                                mios_toml.deep_merge(fragments, mios_toml.normalize_mons_layer(tomllib.loads(body)))
                    shadowed = []
                    for dotted, value in updates.items():
                        override = mios_toml._dotted_get(fragments, dotted)
                        if override is not None and (type(override) is not type(value) or override != value):
                            shadowed.append(dotted)
                    if shadowed:
                        raise CredentialError("the Portal save is shadowed by the operator's mios.d for "
                                              + ", ".join(sorted(shadowed)) + "; nothing merged")
                finally:
                    if ffd >= 0:
                        os.close(ffd)
                _write_at(dfd, os.path.basename(op_file), _upsert_toml(text, updates), 0o600)
                return str(os.stat(os.path.basename(op_file), dir_fd=dfd, follow_symlinks=False).st_mtime_ns)
            finally:
                os.close(dfd)

        try:
            left = _as_owner(uid, gid, work)
        except (CredentialError, OSError) as exc:
            log(f"inbox: {name}: not merged ({exc if isinstance(exc, CredentialError) else type(exc).__name__}); "
                "it and every later request stay queued for the next run")
            break
        try:
            _atomic(mark, left, 0o600)
        except OSError as exc:
            log(f"inbox: the merge's mtime mark was not written ({exc.strerror}); a later save may be "
                "taken for one older than a hand edit")
        drop()
        merged += 1
        log(f"inbox: {name}: merged {', '.join(sorted(updates))} into the operator tier")
    return merged


def apply_lock(data: dict) -> int:
    """An exclusive flock on <[paths].var_credential_apply_dir>/lock, held (by the returned fd,
    until the process exits) across the inbox merge and every surface: the timer's run, a
    unit's ExecStartPre and forge-firstboot never interleave (no lost ledger update, no older
    Portal save merged after a newer one). A second caller waits for the first."""
    import fcntl
    d = _paths(data, "var_credential_apply_dir")
    os.makedirs(d, mode=0o700, exist_ok=True)
    fd = os.open(os.path.join(d, "lock"), os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX)
    return fd


def publish_operator_toggles(data: dict, log) -> None:
    """<[paths].run_operator_toggles>: {dotted: bool} for every [security.operator_tier]
    toggle as ROOT's view resolves it (0644, booleans only, never a credential). The Portal
    renders and diffs a save against it, since its own uid never reads the operator tier."""
    import json as _json
    import mios_toml  # noqa: PLC0415
    view = {}
    for pattern in _sect(data, "security.operator_tier").get("toggles") or []:
        for dotted in mios_toml._expand_toggle(data, str(pattern)):
            value = mios_toml._dotted_get(data, dotted)
            if isinstance(value, bool):
                view[dotted] = value
    try:
        path = _paths(data, "run_operator_toggles")
        text = _json.dumps(view, sort_keys=True) + "\n"
        try:
            with open(path, encoding="utf-8") as fh:
                if fh.read() == text:
                    return
        except OSError:
            pass
        os.makedirs(os.path.dirname(path), mode=0o755, exist_ok=True)
        _atomic(path, text, 0o644)
    except (CredentialError, OSError) as exc:
        log(f"toggles: the Portal's view of the operator toggles was not published ({exc})")


def _vendor_tier() -> dict:
    """The vendor tier alone (the image's published defaults), or {} when it does not load."""
    import mios_toml  # noqa: PLC0415
    vendor, vendor_d, *_rest = mios_toml._tier_dirs()
    try:
        return mios_toml.load_strict([vendor] + mios_toml._frags(vendor_d))
    except mios_toml.LayerError:
        return {}


def apply(surfaces, data: dict, *, check=False, verify=False, wait=False, bootstrap=False,
          restart=True, log=None, env=None, taken=frozenset(), now=None, base=None) -> int:
    """Reconcile each surface to its SSOT credential. Logs carry only the surface name and
    changed / unchanged / skipped / drift / shadowed / failed -- never a value. A failed
    value is retried only after [security.credential_apply].retry_backoff_s (doubling to
    retry_backoff_max_s); a ledger that cannot be written is reported for its surface.
    `base` is the vendor/host view (read on demand when the operator tier supplied
    [identity].default_password): an _OWN_LOGIN surface may equal none of its credentials.
    A surface whose last value was operator-set is never moved to a vendor/host default:
    the whole run is refused (CredentialError, exit 3) and nothing is written. Returns 0
    when every surface's files are in sync (or were brought in sync), 1 on a failure or,
    with check=True, on drift. --no-restart preserves active sessions: pending activation
    is retained and reported, but does not fail a unit's own ExecStartPre. An explicit
    restart-enabled apply retries it; queue acceptance is not application acceptance."""
    import time as _time
    log = log or (lambda m: print(f"[mios-credential] {m}", file=sys.stderr))
    now = _time.time() if now is None else now

    def vendor_host():
        nonlocal base
        if base is None and "identity.default_password" not in taken:
            return data
        if base is None:
            import mios_toml  # noqa: PLC0415
            try:
                base = mios_toml.base_view()
            except mios_toml.LayerError as exc:
                raise CredentialError(f"MiOS SSOT: vendor/host tiers unresolved: {exc}") from None
        return base
    enabled = enabled_surfaces(data)
    policy = _sect(data, "security.credential_apply")
    base_s = int(_s(policy.get("retry_backoff_s")) or 0)
    max_s = int(_s(policy.get("retry_backoff_max_s")) or 0)
    ledger = Ledger(_paths(data, "var_credential_apply_dir"), readonly=check)
    downgraded = []
    for surface in (s for s in surfaces if s in enabled and s not in _OWN_LOGIN + KEY_SURFACES):
        try:
            got = surface_password(surface, data, env=env)
            fp = ledger.fingerprint(surface, surface_user(surface, data), got["value"])
        except CredentialError:
            continue                    # reported by the surface's own pass below
        if ledger.operator_set(surface) and not _operator_set(got["tier"], taken) and not ledger.same(surface, fp):
            downgraded.append(surface)
    if downgraded:
        raise CredentialError(f"refusing to move {', '.join(downgraded)} from the operator's credential back to "
                              "the vendor/host default (the operator tier no longer sets one): set a credential "
                              "in mios.html; nothing was changed")
    rc = 0
    pending: dict = {}
    for surface in surfaces:
        if surface not in enabled:
            log(f"{surface}: skipped (not in [security.credential_apply].surfaces)")
            continue
        if surface in KEY_SURFACES:
            try:
                state = (_apply_ssh_keys(data, taken, check=check) if surface == "ssh"
                         else _apply_ssh_ca(data, check=check) if surface == "ssh_ca"
                         else _apply_second_factor(data, check=check) if surface == "second_factor"
                         else _apply_ssh_host_trust(data, check=check))
            except CredentialError as exc:
                state = f"failed ({exc})"
            except (OSError, subprocess.SubprocessError) as exc:
                state = f"failed ({type(exc).__name__})"
            if state.startswith("failed") or (check and state == "drift"):
                rc = 1
            log(f"{surface}: {state}")
            continue
        try:
            got = _generated_for_default(surface, surface_password(surface, data, env=env), ledger,
                                         create=not check, data=data)
            user = surface_user(surface, data)
            collides = False
            if surface in _OWN_LOGIN:
                if not got["value"]:
                    got["value"] = ledger.own_secret(surface, create=not check)
                shared = {_s(_sect(view, "identity").get("default_password"))
                          for view in (data, vendor_host(), _vendor_tier())}
                for other in SURFACES:
                    if other not in _OWN_LOGIN:
                        try:
                            shared.add(surface_password(other, data, env=env)["value"])
                        except CredentialError:
                            pass
                collides = bool(got["value"]) and got["value"] in shared
            fp_user = ",".join(_shadow_targets(user)) if surface == "shadow" else user
            fp = ledger.fingerprint(surface, fp_user, got["value"])
            due = ledger.backoff_until(surface, fp)
            if due > now and not check:
                log(f"{surface}: failed (this value failed before; retried after {int(due - now)} s)")
                rc = 1
                continue
            ctx = {"check": check, "verify": verify, "wait": wait,
                   "bootstrap": surface == "forge" and (bootstrap or not ledger.has(surface)),
                   "explicit_bootstrap": surface == "forge" and bootstrap,
                   "fp_same": ledger.same(surface, fp), "restarted": [], "notes": [], "no_record": False,
                   "restart": restart, "collides": collides,
                   "operator_set": _operator_set(got["tier"], taken),
                   "ledger": ledger, "surface": surface, "fingerprint": fp,
                   "user_units": _user_units(data),
                   "idle_port": _idle_port(data, surface),
                   "tcp_tables": [_s(t) for t in (policy.get("tcp_tables") or [])],
                   "restart_units": [_s(_sect(data, "units").get(key)).strip()
                                     for key in _RESTART_KEYS.get(surface, ())
                                     if _s(_sect(data, "units").get(key)).strip()]
                                    + [f"{name}.service" for name in [_RESTART_CONTAINERS.get(surface)]
                                       if name and name in (_sect(data, "containers") or {})]}
            if (surface in _OWN_LOGIN or got["tier"] == OWN_GENERATED) and not got["value"]:
                state = "drift"                 # --check before the first apply generated it
            elif check and surface == "forge":
                state = "unchanged" if ctx["fp_same"] or not ctx["operator_set"] else "drift"
            else:
                state = _APPLY[surface](data, user, got["value"], ctx)
            if state in ("changed", "unchanged") or collides:
                _retry_restarts(ctx)
        except CredentialError as exc:
            log(f"{surface}: failed ({exc})")
            rc = 1
            continue
        except (OSError, subprocess.SubprocessError) as exc:
            log(f"{surface}: failed ({type(exc).__name__})")
            rc = 1
            continue
        try:
            if ledger.pending_restarts(surface):
                if check:
                    ctx["notes"].append(f"{surface}: consumer activation pending (--check; no change)")
                    rc = 1
                else:
                    ctx["notes"].append(f"{surface}: files prepared; consumer activation pending "
                                        + ("(restart enqueue will be retried)" if restart
                                           else f"(--no-restart; it waits until nobody is connected: {ctx['waiting']})"
                                           if ctx.get("waiting") else "(--no-restart; active sessions kept)"))
                    pending[surface] = {"since": ledger.pending_since(surface, now),
                                        "why": "connected" if ctx.get("waiting") else "running"}
                if restart and not check:
                    ctx["no_record"] = True
                    rc = 1
            if state in ("changed", "unchanged") and not check and not ctx["no_record"]:
                ledger.record(surface, fp, ctx["operator_set"])
            if state.startswith("failed") and not check and not ctx["no_record"]:
                ledger.record_failure(surface, fp, now, base_s, max_s)
        except OSError as exc:   # e.g. a caller's sandbox keeps the ledger read-only
            ctx["notes"].append(f"{surface}: the ledger was not written ({exc.strerror or type(exc).__name__}); "
                                "the next run applies this surface again")
            rc = 1
        if state.startswith("failed") or (check and state == "drift"):
            rc = 1
        extra = f"; shadowed: {got['tier']} masks the operator tier" if got["shadowed"] else ""
        restarted = f"; restart queued: {' '.join(ctx['restarted'])}" if ctx["restarted"] else ""
        log(f"{surface}: {state}{extra}{restarted}")
        for note in ctx["notes"]:
            log(note)
    if not check:
        publish_status(data, pending, [s for s in surfaces if s in enabled], log)
    return rc


def publish_status(data: dict, pending: dict, ran, log) -> None:
    """<[paths].run_credential_status> (0644): which surfaces of this run still wait to take the new password, since
    when and why ("connected": somebody uses it, "running": it keeps its sessions until a restart). Names and times
    only, never a credential; the Portal reads it to say so. Surfaces this run did not look at keep their entry."""
    import json as _json
    try:
        path = _paths(data, "run_credential_status")
    except CredentialError:
        return
    try:
        try:
            with open(path, encoding="utf-8") as fh:
                old = (_json.load(fh) or {}).get("pending") or {}
        except (OSError, ValueError, AttributeError):
            old = {}
        keep = {k: v for k, v in old.items() if k not in ran} if isinstance(old, dict) else {}
        text = _json.dumps({"pending": {**keep, **pending}}, sort_keys=True) + "\n"
        try:
            with open(path, encoding="utf-8") as fh:
                if fh.read() == text:
                    return
        except OSError:
            pass
        os.makedirs(os.path.dirname(path), mode=0o755, exist_ok=True)
        _atomic(path, text, 0o644)
    except (CredentialError, OSError) as exc:
        log(f"status: the Portal's view of pending credentials was not published ({exc.__class__.__name__})")


def login_report(surface: str, data: dict, *, reveal: bool = False, env=None) -> list:
    """The lines `mios-credential show` prints (root): the login name and where its secret
    comes from. The value is printed only with reveal=True and only for a GENERATED login;
    an operator-set one is the operator's own mios.html credential and is never echoed."""
    if surface not in GENERATED_FOR_DEFAULT:
        raise CredentialError(f"show reports {', '.join(GENERATED_FOR_DEFAULT)}, not '{surface}'")
    ledger = Ledger(_paths(data, "var_credential_apply_dir"), readonly=True)
    got = _generated_for_default(surface, surface_password(surface, data, env=env), ledger, create=False, data=data)
    lines = [f"user: {surface_user(surface, data)}"]
    if got["tier"] != OWN_GENERATED:
        return lines + [f"source: the operator credential ({got['tier']}), your mios.html login"]
    if not got["value"]:
        return lines + [f"source: a generated login, not made yet (`mios-credential apply {surface}` makes it)"]
    lines.append(f"source: a generated login, kept 0600 root in {os.path.join(ledger.dir, surface + '.generated')}")
    lines.append(f"password: {got['value']}" if reveal else "password: not shown (add --reveal)")
    return lines


