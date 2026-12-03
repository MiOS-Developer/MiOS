# AI-hint: Consume only the native SSHSIG shared-pool lease carried on existing cluster health. Never infer routing authority from HTTP metadata alone.
# AI-related: tools/native/mios-gen/src/native_sharing.rs, mios_pipe/kernel/clusterhealth.py
from __future__ import annotations
import asyncio
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

MAX_CARRIER_BYTES = 65536

class NativePoolUnavailable(RuntimeError):
    """A configured shared native pool has no currently verified serving lease."""

def config() -> dict:
    from mios_config import _toml_section
    value = (_toml_section("llamacpp") or {}).get("sharing", {})
    return value if isinstance(value, dict) else {}

def enabled() -> bool:
    return config().get("enabled") is True

def primary_enabled() -> bool:
    return enabled() and config().get("route_primary") is True

def _protected(path: Path) -> bytes:
    if not path.is_absolute() or path.resolve(strict=True) != path:
        raise ValueError("native sharing metadata must use a canonical absolute path")
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022 or info.st_size > MAX_CARRIER_BYTES:
        raise ValueError("native sharing metadata is not a bounded protected file")
    for parent in path.parents:
        info = parent.stat()
        if info.st_uid != 0 or info.st_mode & 0o022:
            raise ValueError("native sharing metadata has an unprotected parent")
    data = path.read_bytes()
    if len(data) > MAX_CARRIER_BYTES:
        raise ValueError("native sharing metadata is oversized")
    return data

def local_carrier():
    """Expose only the signed non-secret field, never the native MCP mesh surface."""
    try:
        cfg = config()
        if cfg.get("producer") is not True:
            return None
        value = json.loads(_protected(Path(str(cfg["receipt_file"]))))
        if set(value) != {"payload", "signature"} or not all(isinstance(v, str) for v in value.values()):
            return None
        if len(json.dumps(value).encode()) > MAX_CARRIER_BYTES:
            return None
        return value
    except (OSError, ValueError, KeyError, TypeError):
        return None

def _verify(envelope: dict) -> dict:
    if set(envelope) != {"payload", "signature"} or not all(isinstance(v, str) for v in envelope.values()):
        raise ValueError("invalid native lease carrier")
    raw = json.dumps(envelope, separators=(",", ":")).encode()
    if len(raw) > MAX_CARRIER_BYTES:
        raise ValueError("oversized native lease carrier")
    with tempfile.NamedTemporaryFile(prefix="mios-native-lease-", suffix=".json") as source:
        source.write(raw)
        source.flush()
        # The native verifier independently reads protected pinned public-key and complete
        # process/model/plan/session bindings from SSOT. Network input controls no program/path.
        result = subprocess.run(["/usr/bin/mios-gen", "distributed-inference", "verify-shared", "--envelope", source.name],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=8, check=True)
    value = json.loads(result.stdout)
    if value.get("state") != "verified" or not isinstance(value.get("endpoint"), str) or not isinstance(value.get("model"), str):
        raise ValueError("native verifier did not admit a route")
    return value

_cache = {"route": None, "checked": -1e9, "captured": 0, "nonce": ""}
_lock = None

async def selected(client) -> tuple[str, str] | None:
    """Select the one pinned pool. An enabled but invalid lease fails closed."""
    global _lock
    cfg = config()
    if cfg.get("enabled") is not True:
        return None
    if _lock is None:
        _lock = asyncio.Lock()
    async with _lock:
        now = time.time()
        cached = _cache["route"]
        if (cached and time.monotonic() - _cache["checked"] < 5 and cached["expires_unix_s"] > now + 1
                and (not primary_enabled() or cached.get("primary_qualified") is True)):
            return cached["endpoint"], cached["model"]
        _cache["route"] = None
        try:
            if cfg.get("producer") is True:
                envelope = local_carrier()
            else:
                # The carrier location is provisioned locally, not taken from unsigned payload.
                health_url = str(cfg.get("health_url") or "")
                url = urlsplit(health_url)
                import ipaddress
                address = ipaddress.ip_address(url.hostname or "")
                tailnet = (address in ipaddress.ip_network("100.64.0.0/10") if address.version == 4
                           else address in ipaddress.ip_network("fd7a:115c:a1e0::/48"))
                if url.scheme != "http" or not tailnet or url.path != "/v1/cluster/health" or url.username or url.password or url.query or url.fragment:
                    raise ValueError("native carrier must be the provisioned tailnet cluster health path")
                async with client.stream("GET", health_url, timeout=5, follow_redirects=False) as response:
                    response.raise_for_status()
                    raw = bytearray()
                    async for block in response.aiter_bytes():
                        raw.extend(block)
                        if len(raw) > 262144:
                            raise ValueError("oversized cluster health carrier")
                envelope = json.loads(raw).get("native_distributed")
            if not isinstance(envelope, dict):
                raise ValueError("no current native lease")
            verified = await asyncio.to_thread(_verify, envelope)
            if primary_enabled() and verified.get("primary_qualified") is not True:
                raise ValueError("the shared model has no verified primary tool/context/concurrency qualification")
            payload = json.loads(envelope["payload"])
            captured = int(payload["captured_unix_s"])
            if captured < _cache["captured"] or (captured == _cache["captured"] and _cache["nonce"] and verified["nonce"] != _cache["nonce"]):
                raise ValueError("native lease moved backwards")
            if verified["expires_unix_s"] <= time.time() + 1:
                raise ValueError("native lease expired during verification")
            _cache.update(route=verified, checked=time.monotonic(), captured=captured, nonce=verified["nonce"])
            return verified["endpoint"], verified["model"]
        except Exception as exc:
            raise NativePoolUnavailable("the shared native inference pool has no verified current lease") from exc
