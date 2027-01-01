# AI-hint: DNS-rebinding guard for agent-pipe: refuse a Host or Origin outside the SSOT allowlist (task_3562).
# AI-doc: usr/share/mios/mios.toml
# AI-related: mios_pipe/auth.py (peercred_auth_mw), mios_pipe/kernel/config.py (_toml_section)
"""Reject a request whose Host or Origin names a machine this one does not answer to.

A page on evil.example can point its name at 127.0.0.1 and call agent-pipe with the browser's reach. It cannot
hide the name: Host and Origin carry it. An IP literal cannot be rebound, so it passes; a name must be in
[security].allowlist_hosts + host_guard_extra_hosts, end in a host_guard_suffixes entry, or be this machine's own name.
The unix socket has no browser behind it and is not checked."""
from __future__ import annotations

import ipaddress
import socket
from urllib.parse import urlsplit



def _hostname(value: str) -> str:
    try:
        return (urlsplit(f"//{value}").hostname or "").lower()
    except ValueError:
        return ""


def _is_ip(name: str) -> bool:
    try:
        ipaddress.ip_address(name)
        return True
    except ValueError:
        return False


def settings(section: dict | None) -> dict:
    sec = section or {}
    names = {str(h).lower() for h in (*(sec.get("allowlist_hosts") or ()), *(sec.get("host_guard_extra_hosts") or ()))}
    try:
        names.add(socket.gethostname().lower())
    except OSError:
        pass
    return {"enabled": sec.get("host_guard", True) is not False, "names": names,
            "suffixes": tuple(str(s).lower() for s in (sec.get("host_guard_suffixes") or ()))}


def refusal(host: str | None, origin: str | None, cfg: dict) -> str | None:
    """Why the request is refused, or None when Host (and Origin, if sent) are allowed."""
    if not cfg["enabled"]:
        return None

    def ok(name: str) -> bool:
        return bool(name) and (_is_ip(name) or name in cfg["names"] or name.endswith(cfg["suffixes"]))
    if host is not None and not ok(_hostname(host)):
        return f"Host {host!r} is outside [security].allowlist_hosts"
    if origin not in (None, "") and origin != "null" and not ok(_hostname(origin.split("://", 1)[-1])):
        return f"Origin {origin!r} is outside [security].allowlist_hosts"
    if origin == "null":
        return "Origin 'null' is not allowed"
    return None


async def host_guard_mw(request, call_next):
    scope = request.scope
    if scope.get("is_unix_socket") is True:
        return await call_next(request)
    from fastapi.responses import JSONResponse
    from mios_pipe.errors import MiosConfigError
    from mios_pipe.kernel.config import _toml_section
    try:
        sec = _toml_section("security")
    except MiosConfigError:
        return JSONResponse(status_code=500, content={"error": {"message": "Configuration error", "type": "config_error", "code": 500}})
    why = refusal(request.headers.get("host"), request.headers.get("origin"), settings(sec))
    if why:
        return JSONResponse(status_code=403, content={"error": {"message": why, "type": "host_guard", "code": 403}})
    return await call_next(request)
