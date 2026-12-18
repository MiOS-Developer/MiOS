# AI-hint: Authentication / caller-key helpers extracted from server.py.
# AI-related: usr/lib/mios/agent-pipe/server.py, usr/lib/mios/agent-pipe/mios_pipe/access/authn.py
"""Authentication and caller key management module."""

from __future__ import annotations

import asyncio
import contextvars
import ipaddress
import json
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import socket
from typing import Optional

_BACKEND_KEY: str = ""
_INGRESS_KEY: str = ""
_API_REQUIRE_AUTH: bool = False
_CALLER_KEYS_PATH: str = "/etc/mios/ai/v1/caller-keys.json"
_AUTH_HOSTPORTS: set = set()
_AGENT_AUTH_BY_HOSTPORT: dict = {}

_CALLER_KEYS_CACHE: dict = {"mtime": -1.0, "keys": {}}

def configure(*, backend_key=None, ingress_key=None, api_require_auth=None,
              caller_keys_path=None, auth_hostports=None,
              agent_auth_by_hostport=None) -> None:
    """Inject configuration scalars and auth registries."""
    global _BACKEND_KEY, _INGRESS_KEY, _API_REQUIRE_AUTH
    global _CALLER_KEYS_PATH, _AUTH_HOSTPORTS, _AGENT_AUTH_BY_HOSTPORT

    if backend_key is not None:
        _BACKEND_KEY = backend_key
    if ingress_key is not None:
        _INGRESS_KEY = ingress_key
    if api_require_auth is not None:
        _API_REQUIRE_AUTH = api_require_auth
    if caller_keys_path is not None:
        _CALLER_KEYS_PATH = caller_keys_path
    if auth_hostports is not None:
        _AUTH_HOSTPORTS = auth_hostports
    if agent_auth_by_hostport is not None:
        _AGENT_AUTH_BY_HOSTPORT = agent_auth_by_hostport

def _load_backend_key() -> str:
    """Loaded from MIOS_AGENT_PIPE_BACKEND_KEY env first, then /etc/mios/hermes/api.env."""
    env_key = env_str("MIOS_AGENT_PIPE_BACKEND_KEY", "").strip()
    if env_key:
        return env_key
    try:
        with open("/etc/mios/hermes/api.env", "r", encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if line.startswith("API_SERVER_KEY="):
                    return line.split("=", 1)[1].strip().strip('"')
    except (OSError, PermissionError):
        pass
    return ""

PRIORITY_HEADER = "X-MiOS-Priority"
_dispatch_prio_var: contextvars.ContextVar = contextvars.ContextVar("mios_dispatch_prio", default=None)

def apply_priority_body(payload: dict) -> dict:
    """Set the engine request-body "priority" (vLLM/SGLang: lower = more urgent) from the gate priority (higher = more urgent)."""
    _prio = _dispatch_prio_var.get()
    if _prio is not None and isinstance(payload, dict):
        payload["priority"] = -float(_prio)
    return payload

def _apply_outbound_auth(hdrs: dict, ep: str) -> None:
    """Attach the correct OUTBOUND credential for a dispatch to `ep`."""
    _hp = ep.split("://")[-1].split("/")[0] if ep else ""
    _prio = _dispatch_prio_var.get()
    if _prio is not None:
        hdrs[PRIORITY_HEADER] = f"{_prio:g}"   # engine-level priority (vLLM/SGLang); gate scale, higher = more urgent
    if _BACKEND_KEY and _hp in _AUTH_HOSTPORTS:
        for _k in [k for k in hdrs if k.lower() == "authorization"]:
            hdrs.pop(_k)
        hdrs["Authorization"] = f"Bearer {_BACKEND_KEY}"
        return
    _ahdr = _AGENT_AUTH_BY_HOSTPORT.get(_hp)
    if _ahdr and ":" in _ahdr:
        _hk, _hv = _ahdr.split(":", 1)
        _hk, _hv = _hk.strip(), _hv.strip()
        if _hk and _hv:
            for _k in [k for k in hdrs if k.lower() == _hk.lower()]:
                hdrs.pop(_k)
            hdrs[_hk] = _hv

def _load_caller_keys() -> dict:
    """mtime-cached caller-key store {token: {principal, scope/max_permission,...}}."""
    try:
        st = os.stat(_CALLER_KEYS_PATH)
    except OSError:
        _CALLER_KEYS_CACHE["keys"] = {}
        return {}
    if st.st_mtime != _CALLER_KEYS_CACHE["mtime"]:
        try:
            with open(_CALLER_KEYS_PATH, encoding="utf-8") as fh:
                data = json.load(fh)
            keys = data.get("keys", data) if isinstance(data, dict) else {}
            _CALLER_KEYS_CACHE["keys"] = keys if isinstance(keys, dict) else {}
            _CALLER_KEYS_CACHE["mtime"] = st.st_mtime
        except Exception:
            pass
    return _CALLER_KEYS_CACHE["keys"]

def _check_inbound_principal(token: str) -> Optional[dict]:
    """Resolve a bearer token to a scoped principal, or None if unrecognised."""
    t = (token or "").strip()
    if not t:
        return None
    if (_BACKEND_KEY and t == _BACKEND_KEY) or (_INGRESS_KEY and t == _INGRESS_KEY):
        return {"principal": "operator", "scope": "full", "via": "shared-key"}
    ent = _load_caller_keys().get(t)
    if not ent:
        return None
    entry = ent if isinstance(ent, dict) else {"principal": str(ent)}
    try:
        import mios_a2a
        if mios_a2a._caller_key_revoked(t, entry):
            return None
    except Exception:
        pass
    if isinstance(ent, dict):
        return {"principal": ent.get("principal") or "caller", "via": "caller-key", **ent}
    return {"principal": str(ent), "via": "caller-key"}

def _probe_auth_headers(ep: str) -> dict:
    """Bearer header for a liveness / model-list probe IFF the endpoint ENFORCES auth."""
    try:
        _hp = ep.split("://")[-1].split("/")[0] if ep else ""
        if _BACKEND_KEY and _hp in _AUTH_HOSTPORTS:
            return {"Authorization": f"Bearer {_BACKEND_KEY}"}
        _ahdr = _AGENT_AUTH_BY_HOSTPORT.get(_hp)
        if _ahdr and ":" in _ahdr:
            _hk, _hv = _ahdr.split(":", 1)
            if _hk.strip() and _hv.strip():
                return {_hk.strip(): _hv.strip()}
    except Exception:
        pass
    return {}

def _bind_host(require_auth: bool, override: str = "") -> str:
    """FED-G9 bind posture: bind to LOOPBACK by default, ALL interfaces when auth is ON."""
    ov = (override or "").strip()
    if ov:
        return ov
    return "0.0.0.0" if require_auth else "127.0.0.1"


# Off-box sign-in (mios_pipe/auth.py TailnetSignIn): the proofs besides a Portal session, [security] offbox_accept.
def _auth():
    from mios_pipe import auth
    return auth


TAILSCALED_UNIT = "tailscaled.service"     # the one forwarder whose X-Forwarded-For is the tailnet caller's own address


def _offbox_policy():
    """[security] offbox_accept, tailnet_allow_users/tags and tailscaled_socket. A Portal session always counts."""
    from mios_pipe.kernel.config import _toml_section
    sec = _toml_section("security") or {}
    return {"accept": frozenset(sec.get("offbox_accept") or ()), "users": frozenset(sec.get("tailnet_allow_users") or ()),
            "tags": frozenset(sec.get("tailnet_allow_tags") or ()),
            "socket": sec.get("tailscaled_socket") or "/run/tailscale/tailscaled.sock"}


def _loopback(address):
    try:
        ip = ipaddress.ip_address(address)
    except ValueError:
        return False
    return (getattr(ip, "ipv4_mapped", None) or ip).is_loopback


def _from_tailscaled(scope):
    """Whether the socket of this request belongs to the local tailscaled (root, in its own control group). Only then is
    the address X-Forwarded-For names the tailnet caller's; anyone else on this machine can write that header."""
    import mios_callers
    peer, here = scope.get("mios_peer"), scope.get("server")
    if not peer or not here or here[1] is None:
        return False
    found = mios_callers.owner(peer, here)
    try:
        return bool(found) and found[0] == 0 and os.stat(f"/sys/fs/cgroup/system.slice/{TAILSCALED_UNIT}").st_ino == found[1]
    except OSError:
        return False


async def _whois(address, socket_path):
    """What the local tailscaled answers for an address (LocalAPI whois over its unix socket), or None."""
    try:
        ipaddress.ip_address(address)
        async with asyncio.timeout(_auth().ANSWER_S):
            reader, writer = await asyncio.open_unix_connection(socket_path)
            try:
                writer.write(f"GET /localapi/v0/whois?addr={address} HTTP/1.0\r\nHost: local-tailscaled.sock\r\n"
                             "Sec-Tailscale: localapi\r\nConnection: close\r\n\r\n".encode())
                await writer.drain()
                raw = b""
                while len(raw) <= 1 << 20 and (chunk := await reader.read(65536)):     # to the end: one read may be a part
                    raw += chunk
            finally:
                writer.close()
        head, _, body = raw.partition(b"\r\n\r\n")
        if head.split(b" ", 2)[1:2] != [b"200"]:
            return None
        found = json.loads(body)
        return found if isinstance(found, dict) else None
    except (OSError, ValueError, IndexError, TimeoutError):
        return None


def _whois_identity(found, policy):
    """The principal an allowed whois answer names, or "". A tagged device is its tags, never the person who tagged it."""
    try:
        tags = list(found["Node"].get("Tags") or [])
        if tags:
            hit = sorted(policy["tags"].intersection(tags))
            return f"tailnet:{hit[0]}" if hit else ""
        login = found["UserProfile"]["LoginName"]
        return f"tailnet:{login}" if login in policy["users"] else ""
    except (KeyError, TypeError, AttributeError):
        return ""


def _named_by_us(conn):
    """The Host a whois-admitted page asked for: an address, this machine's name or a MagicDNS one, or allowlist_hosts.
    A name someone else points at a tailnet address must not borrow the device's identity (DNS rebinding)."""
    from mios_pipe.kernel.config import _toml_section
    host = (_auth()._url(f"//{conn.headers.get('host') or '[::]'}").hostname or "").lower()
    try:
        ipaddress.ip_address(host)
        return True
    except ValueError:
        pass
    me = socket.gethostname().lower()
    return (host in (me, *((_toml_section("security") or {}).get("allowlist_hosts") or ()))
            or host.startswith(me + ".") or host.endswith(".ts.net"))
