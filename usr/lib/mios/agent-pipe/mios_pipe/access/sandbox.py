# AI-hint: WS-A13 risk-tier dispatch-sandbox profile resolver. Pure-stdlib core that maps a verb's permission tier (read|write|interactive) to a Sandb...
# AI-doc: usr/share/doc/mios/manual/access.md

from __future__ import annotations

import contextlib
import ctypes
import fcntl
import hashlib
import os
import platform
import re
import tempfile
from typing import Dict, Iterator, Mapping, Optional, Sequence, Tuple

_TIER_PROFILE = {
    "read":        ("none",      False, False, True),
    "write":       ("workspace", True,  True,  True),
    "interactive": ("strict",    True,  True,  False),
}
_STRICT = ("strict", True, True, False)

_SECRET_ENV_KEY_RE = re.compile(
    r"(?:^|_)(?:PASSWORD|PASSWD|PASSPHRASE|SECRET|TOKEN|API_?KEY|"
    r"PRIVATE_?KEY|ACCESS_?KEY|AUTH_?KEY|SIGNING_?KEY|SESSION_?KEY|"
    r"ENCRYPTION_?KEY|MASTER_?KEY|CREDENTIAL|CREDENTIALS|AUTH_?TOKEN|"
    r"BEARER|COOKIE|PASSWORD_?HASH|API_?SECRET|CLIENT_?SECRET)(?:$|_)"
    r"|^(?:AUTHORIZATION|PGPASSWORD|MIOS_AI_KEY|SSH_AUTH_SOCK)$",
    re.IGNORECASE,
)

_SECRET_ENV_VAL_RE = re.compile(
    r"(?:[a-z][a-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@"
    r"|\bBearer\s+\S+"
    r"|\bBasic\s+[A-Za-z0-9+/=]{8,}"
    r"|-----BEGIN\s+[A-Z0-9 ]*PRIVATE KEY-----)",
    re.IGNORECASE,
)

_ARGV_SECRET_FLAG_NAMES = frozenset({
    "--password",
    "--passwd",
    "--passphrase",
    "--token",
    "--api-key",
    "--apikey",
    "--secret",
    "--private-key",
    "--credential",
    "--auth-token",
    "--bearer",
    "--authorization",
})

_TEXT_SECRET_FLAG_RE = re.compile(
    r"(--(?:password|passwd|passphrase|token|api-key|apikey|secret|"
    r"private-key|credential|auth-token|bearer|authorization))"
    r"(=|\s+)(\S+)",
    re.IGNORECASE,
)

_TEXT_AUTH_HEADER_RE = re.compile(
    r"(\b(?:Bearer|Basic)\s+)(\S+)",
    re.IGNORECASE,
)

_TEXT_URL_CRED_RE = re.compile(
    r"([a-z][a-z0-9+.-]*://[^/\s:@]+:)([^/\s@]+)(@)",
    re.IGNORECASE,
)

_SYS_LANDLOCK_CREATE_RULESET = {
    "x86_64": 444,
    "amd64": 444,
    "aarch64": 444,
    "arm64": 444,
}
_LANDLOCK_CREATE_RULESET_VERSION = 1

class SandboxProfile:
    """The confinement a dispatch should run under."""

    __slots__ = ("tier", "mechanism", "workspace", "read_only_root", "network")

    def __init__(self, tier: str, mechanism: str, workspace: bool,
                 read_only_root: bool, network: bool) -> None:
        self.tier = str(tier)
        self.mechanism = str(mechanism)      # none | workspace | strict (server maps to bwrap/podman)
        self.workspace = bool(workspace)     # needs a per-dispatch writable dir
        self.read_only_root = bool(read_only_root)
        self.network = bool(network)

    @property
    def confined(self) -> bool:
        return self.mechanism != "none"

    def to_dict(self) -> dict:
        return {"tier": self.tier, "mechanism": self.mechanism,
                "workspace": self.workspace, "read_only_root": self.read_only_root,
                "network": self.network, "confined": self.confined}

def resolve_profile(permission_tier: str, *, explicit: Optional[str] = None,
                    tiers: Sequence[str] = ("read", "write", "interactive")) -> SandboxProfile:
    if explicit:
        e = str(explicit).strip().lower()
        for tier, spec in _TIER_PROFILE.items():
            if e == spec[0] or e == tier:
                return SandboxProfile(tier, *spec)
        return SandboxProfile(f"explicit:{e}", *_STRICT)  # unknown override -> strict
    t = str(permission_tier or "").strip().lower()
    spec = _TIER_PROFILE.get(t)
    if spec is None:
        return SandboxProfile(t or "(none)", *_STRICT)
    return SandboxProfile(t, *spec)

def workspace_path(verb: str, uniq: str, *, base: str = "/var/lib/mios/ai/dispatch") -> str:
    """Per-dispatch writable workspace path: <base>/<verbhash>-<uniq>/. The verb
    is hashed (not embedded raw) so an odd verb name can't escape the base dir."""
    vh = hashlib.sha256(str(verb or "").encode()).hexdigest()[:12]
    safe_uniq = "".join(c for c in str(uniq or "") if c.isalnum() or c in "-_")[:36] or "0"
    return f"{base.rstrip('/')}/{vh}-{safe_uniq}"

def sandbox_exec_prefix(profile: "SandboxProfile", *,
                        workspace: Optional[str] = None,
                        level: str = "enforce",
                        exe: str = "mios-sandbox-exec") -> "list[str]":
    if not profile.confined:
        return []
    out = [exe, "--level", level]
    if profile.network:
        out.append("--net")
    if profile.workspace and workspace:
        out += ["--workspace", workspace]
    out.append("--")
    return out


def is_secret_env(key: str, value: str = "") -> bool:
    """Return True if an environment key or value appears to carry secret material."""
    k = str(key or "").strip()
    if k in ("MIOS_CREDENTIAL_FD", "MIOS_SANDBOX_PASS_FDS"):
        return False
    if _SECRET_ENV_KEY_RE.search(k):
        return True
    if value and _SECRET_ENV_VAL_RE.search(str(value)):
        return True
    return False


def sanitize_child_env(
    base_env: Optional[Mapping[str, str]] = None,
    *,
    extra: Optional[Mapping[str, str]] = None,
    allow_keys: Sequence[str] = (),
    scrub_extra: bool = True,
) -> Dict[str, str]:
    """Build a child process environment with ambient secret variables stripped.

    By default, secret-shaped keys/values in both `base_env` and `extra` are
    dropped unless explicitly named in `allow_keys`. Callers that pass
    explicit per-service configuration overrides may set `scrub_extra=False`
    while still stripping ambient parent secrets from `base_env`.
    """
    allowed = {str(k) for k in (allow_keys or ())}
    src = os.environ if base_env is None else base_env
    clean: Dict[str, str] = {}
    for k, v in src.items():
        ks, vs = str(k), str(v)
        if ks in allowed or not is_secret_env(ks, vs):
            clean[ks] = vs
    if extra:
        for k, v in extra.items():
            ks, vs = str(k), str(v)
            if not scrub_extra or ks in allowed or not is_secret_env(ks, vs):
                clean[ks] = vs
    return clean


def redact_secret_text(text: str, secrets: Sequence[str] = ()) -> str:
    """Scrub explicit secret values and common credential patterns from text/logs."""
    out = str(text or "")
    for sec in secrets or ():
        if sec:
            out = out.replace(str(sec), "[REDACTED]")
    out = _TEXT_URL_CRED_RE.sub(r"\1[REDACTED]\3", out)
    out = _TEXT_AUTH_HEADER_RE.sub(r"\1[REDACTED]", out)
    out = _TEXT_SECRET_FLAG_RE.sub(r"\1\2[REDACTED]", out)
    return out


def redact_argv_for_log(argv: Sequence[str], secrets: Sequence[str] = ()) -> "list[str]":
    """Return an argv copy safe for structured logs and journals."""
    out: list[str] = []
    redact_next = False
    for raw in argv:
        arg = str(raw)
        if redact_next:
            out.append("[REDACTED]")
            redact_next = False
            continue
        low = arg.lower()
        if low in _ARGV_SECRET_FLAG_NAMES:
            out.append(arg)
            redact_next = True
            continue
        if "=" in arg and low.split("=", 1)[0] in _ARGV_SECRET_FLAG_NAMES:
            flag = arg.split("=", 1)[0]
            out.append(f"{flag}=[REDACTED]")
            continue
        out.append(redact_secret_text(arg, secrets))
    return out


def argv_contains_secret(argv: Sequence[str], secrets: Sequence[str] = ()) -> bool:
    """Return True if any command-line argument carries secret material."""
    non_empty_secrets = [str(s) for s in (secrets or ()) if s]
    expect_secret_val = False
    for raw in argv:
        arg = str(raw)
        if expect_secret_val:
            return True
        for sec in non_empty_secrets:
            if sec in arg:
                return True
        low = arg.lower()
        if low in _ARGV_SECRET_FLAG_NAMES:
            expect_secret_val = True
            continue
        if "=" in arg and low.split("=", 1)[0] in _ARGV_SECRET_FLAG_NAMES:
            if arg.split("=", 1)[1]:
                return True
        if _SECRET_ENV_VAL_RE.search(arg):
            return True
    return False


def set_cloexec(fd: int, cloexec: bool = True) -> None:
    """Explicitly set or clear FD_CLOEXEC on a file descriptor."""
    flags = fcntl.fcntl(fd, fcntl.F_GETFD)
    new_flags = (flags | fcntl.FD_CLOEXEC) if cloexec else (flags & ~fcntl.FD_CLOEXEC)
    fcntl.fcntl(fd, fcntl.F_SETFD, new_flags)
    os.set_inheritable(fd, not cloexec)


def is_cloexec(fd: int) -> bool:
    """Return True if FD_CLOEXEC is set on `fd`."""
    return bool(fcntl.fcntl(fd, fcntl.F_GETFD) & fcntl.FD_CLOEXEC)


def open_non_stdio_fds() -> "list[int]":
    """Return sorted open file descriptors > 2 visible in /proc/self/fd."""
    if not os.path.isdir("/proc/self/fd"):
        return []
    fds: list[int] = []
    for name in os.listdir("/proc/self/fd"):
        if not name.isdigit():
            continue
        fd = int(name)
        if fd <= 2:
            continue
        try:
            os.fstat(fd)
            fds.append(fd)
        except OSError:
            continue
    return sorted(fds)


def enforce_cloexec_boundary(*, pass_fds: Sequence[int] = ()) -> Dict[str, object]:
    """Verify and enforce FD_CLOEXEC on open parent descriptors before spawn.

    Every open descriptor > 2 not listed in `pass_fds` is forced to FD_CLOEXEC
    so unrelated descriptors cannot leak across exec. Each descriptor in
    `pass_fds` must exist and remain FD_CLOEXEC in the parent (subprocess clears
    FD_CLOEXEC exclusively inside the forked child before exec).
    """
    passed = sorted({int(fd) for fd in (pass_fds or ())})
    for fd in passed:
        os.fstat(fd)
        if not is_cloexec(fd):
            set_cloexec(fd, True)

    enforced: list[int] = []
    leaked: list[int] = []
    for fd in open_non_stdio_fds():
        if fd in passed:
            continue
        try:
            if not is_cloexec(fd):
                set_cloexec(fd, True)
                enforced.append(fd)
            if not is_cloexec(fd):
                leaked.append(fd)
        except OSError:
            continue
    return {
        "cloexec_enforced": enforced,
        "pass_fds": passed,
        "leaked_inheritable": leaked,
    }


def _create_unlinked_cred_fd(payload: bytes) -> int:
    """Allocate an unlinked FD_CLOEXEC descriptor containing `payload` at offset 0."""
    fd = -1
    if hasattr(os, "memfd_create"):
        try:
            flags = getattr(os, "MFD_CLOEXEC", 0)
            fd = os.memfd_create("mios-cred", flags)
        except OSError:
            fd = -1
    if fd < 0:
        tmp = tempfile.TemporaryFile()
        try:
            fd = fcntl.fcntl(tmp.fileno(), fcntl.F_DUPFD_CLOEXEC, 3)
        finally:
            tmp.close()
    try:
        set_cloexec(fd, True)
        view = memoryview(payload)
        written = 0
        while written < len(view):
            written += os.write(fd, view[written:])
        os.lseek(fd, 0, os.SEEK_SET)
        return fd
    except Exception:
        try:
            os.close(fd)
        except OSError:
            pass
        raise


@contextlib.contextmanager
def credential_fd_handoff(secret: bytes | str) -> Iterator[int]:
    """Context manager yielding an FD_CLOEXEC anonymous descriptor for `pass_fds`.

    The secret is never placed on argv or in environment variables. The parent
    keeps FD_CLOEXEC set while holding the descriptor, passes it strictly via
    `close_fds=True, pass_fds=(fd,)`, and wipes + closes it on context exit.
    """
    payload = secret.encode("utf-8") if isinstance(secret, str) else bytes(secret)
    fd = _create_unlinked_cred_fd(payload)
    try:
        yield fd
    finally:
        try:
            if payload:
                os.lseek(fd, 0, os.SEEK_SET)
                os.write(fd, b"\x00" * len(payload))
            os.ftruncate(fd, 0)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass


def landlock_abi_version() -> Optional[int]:
    """Probe the running Linux kernel's Landlock ABI version, or None if unavailable."""
    nr = _SYS_LANDLOCK_CREATE_RULESET.get(platform.machine().lower())
    if nr is None:
        return None
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        abi = int(libc.syscall(nr, 0, 0, _LANDLOCK_CREATE_RULESET_VERSION))
        return abi if abi > 0 else None
    except Exception:
        return None


def child_confinement_posture() -> Dict[str, object]:
    """Report the active tool-child confinement posture (seccomp, Landlock, FD/env)."""
    from mios_pipe.access import seccomp as _seccomp

    machine = platform.machine()
    try:
        nrs = _seccomp.resolve_denylist(machine)
        seccomp_supported = True
    except _seccomp.SeccompUnsupported:
        nrs = []
        seccomp_supported = False
    lsm_active = False
    try:
        with open("/sys/kernel/security/lsm", "r", encoding="utf-8") as fh:
            lsm_active = "landlock" in fh.read().split(",")
    except OSError:
        lsm_active = False
    abi = landlock_abi_version()
    return {
        "arch": machine,
        "seccomp_arch_supported": seccomp_supported,
        "seccomp_baseline_count": len(nrs),
        "seccomp_denies_keyring": all(
            k in _seccomp.BASELINE_DENY for k in ("add_key", "keyctl", "request_key")
        ),
        "landlock_lsm_listed": lsm_active,
        "landlock_abi_version": abi,
        "fd_cloexec_default": True,
        "env_scrubbing": True,
        "argv_secrets_forbidden": True,
    }
