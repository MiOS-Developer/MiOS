# AI-hint: Upstream FOSS MCP SDK v2 client transports for stdio, Streamable HTTP and legacy SSE.
# AI-related: mios_mcp, mios_mcp_schema, /usr/libexec/mios/mcp-server-runner
"""MCP clients use the upstream SDK for protocol discovery, validation and transport.

Both stateless peers and legacy handshake peers are negotiated by
mcp.Client. MiOS only owns registry policy, sandbox policy and result mapping.
"""
from __future__ import annotations

import asyncio
from bisect import bisect_left
import logging
import os
import re
import time
from typing import Optional

try:
    import httpx2
except ImportError:
    import httpx as httpx2
from mcp import Client, StdioServerParameters
from mcp import types
from mcp.client.sse import sse_client
from mcp.client.streamable_http import streamable_http_client

from mios_config import _toml_section
from mios_pipe.kernel.config import env_str

log = logging.getLogger("mios-agent-pipe")

_MCP_CONFIGURED_PROTOCOL_VERSION = (
    env_str("MIOS_MCP_PROTOCOL_VERSION")
    or (_toml_section("mcp") or {}).get("protocol_version")
)
MCP_PROTOCOL_VERSION = str(
    _MCP_CONFIGURED_PROTOCOL_VERSION or "2026-07-28"
).strip()
# Auto-negotiation selects the newest protocol supported by the peer. An
# operator override pins the SDK to that exact modern revision.
_MCP_CONNECT_MODE = (
    str(_MCP_CONFIGURED_PROTOCOL_VERSION).strip()
    if _MCP_CONFIGURED_PROTOCOL_VERSION else "auto"
)

_MCP_SANDBOX_CFG = (_toml_section("security") or {}).get("mcp_sandbox") or {}
if isinstance(_MCP_SANDBOX_CFG, str):
    _MCP_SANDBOX_CFG = {}
MCP_SANDBOX_ENABLE = (
    str(env_str("MIOS_MCP_SANDBOX") or _MCP_SANDBOX_CFG.get("enable", "false"))
    .strip().lower() not in {"false", "0", "no", "off", ""}
)
MCP_SANDBOX_GATEKEEPER = "/usr/libexec/mios/mcp-server-runner"
_MCP_ENV_RE = re.compile(r"\$\{([A-Z_][A-Z0-9_]*)\}")


def _mcp_render_headers(values: dict) -> dict:
    """Expand environment-backed values without persisting the expanded secret."""
    result = {}
    for key, value in (values or {}).items():
        result[key] = _MCP_ENV_RE.sub(
            lambda match: env_str(match.group(1), ""), str(value))
    return result


def _failure(error: Exception | str) -> dict:
    return {"error": {"code": -32000, "message": str(error)}}


async def _decline_elicitation(_context, _params):
    """Decline peer input requests unless the gateway injects an approved handler."""
    return types.ElicitResult(action="decline")


def _connected_info(client: Client) -> dict:
    info = client.server_info
    return {
        "protocolVersion": client.protocol_version,
        "serverInfo": info.model_dump(by_alias=True) if info is not None else None,
    }


_PHASE_METRICS_ENABLED = (_toml_section("mcp") or {}).get("phase_metrics") is True
_PHASE_BUCKETS_NS = (100_000, 500_000, 1_000_000, 5_000_000, 10_000_000,
                     50_000_000, 100_000_000, 500_000_000, 1_000_000_000,
                     5_000_000_000, 30_000_000_000)
# Process-local only. Keys come from this adapter, never from a peer.
_PHASE_METRICS: dict[tuple[str, str, str, str, str], list[int]] = {}


def _phase_metrics_snapshot() -> dict:
    """Return an in-process copy, with no export or tool surface."""
    return {"buckets_ns": _PHASE_BUCKETS_NS,
            "histograms": {key: tuple(value) for key, value in _PHASE_METRICS.items()}}


async def _transport_request(client, operation, invoke):
    # Baseline path intentionally reads no clock while disabled.
    enabled = _PHASE_METRICS_ENABLED
    if enabled:
        transport = ("stdio" if isinstance(client, _McpStdioClient)
                     else "sse" if client.transport == "sse" else "http")
        warmth = "warm" if client._inited else "cold"
        started = time.monotonic_ns()
        phases = []
    outcome = "aborted"
    try:
        depth = "initialize"
        init = await client.initialize()
        if enabled:
            phase_end = time.monotonic_ns()
            phases.append(("initialize", phase_end - started))
        if not client._inited:
            outcome = "init_error"
            return init
        try:
            depth = "sdk_roundtrip"
            result = await invoke()
            if enabled:
                roundtrip_end = time.monotonic_ns()
                phases.append(("sdk_roundtrip", roundtrip_end - phase_end))
            depth = "mapping"
            mapped = result.model_dump(
                by_alias=True, mode="json", exclude_none=True,
            )
            if enabled:
                phases.append(("mapping", time.monotonic_ns() - roundtrip_end))
            outcome = "tool_error" if operation == "call" and mapped.get("isError") is True else "returned"
            return {"result": mapped}
        except Exception as error:
            outcome = "rpc_error" if depth == "sdk_roundtrip" else "mapping_error"
            if operation == "call":
                # Once invoked, a transport exception or an undecodable reply
                # cannot tell us whether the server performed the operation.
                outcome = "unknown_effect"
                return {"error": {"code": -32001, "outcome": "unknown_effect",
                                  "message": "MCP call outcome unknown; reconcile before retrying"}}
            return _failure(error)
    except asyncio.CancelledError:
        outcome = "cancelled_wait"
        raise
    finally:
        if enabled:
            phases.append(("total", time.monotonic_ns() - started))
            for phase, elapsed in phases:
                key = (transport, operation, warmth, outcome, phase)
                bins = _PHASE_METRICS.get(key)
                if bins is None:
                    bins = _PHASE_METRICS[key] = [0] * (len(_PHASE_BUCKETS_NS) + 1)
                i = bisect_left(_PHASE_BUCKETS_NS, elapsed)
                if bins[i] < (1 << 63) - 1:
                    bins[i] += 1


class _McpHttpClient:
    """Long-lived SDK client for Streamable HTTP or legacy SSE."""

    def __init__(self, sid: str, url: str, headers: Optional[dict] = None,
                 transport: str = "http", elicitation_callback=None):
        self.sid = sid
        self.url = url.rstrip("/")
        self.headers = dict(headers or {})
        self.transport = transport
        self.elicitation_callback = elicitation_callback or _decline_elicitation
        self._lock = asyncio.Lock()
        self._sdk: Client | None = None
        self._http_client: httpx2.AsyncClient | None = None
        self._inited = False
        self._init_result: dict = {}

    async def initialize(self) -> dict:
        async with self._lock:
            if self._inited and self._sdk is not None:
                return self._init_result
            try:
                rendered = _mcp_render_headers(self.headers)
                if self.transport == "sse":
                    target = sse_client(self.url, headers=rendered)
                else:
                    self._http_client = httpx2.AsyncClient(
                        headers=rendered,
                        timeout=httpx2.Timeout(300.0, connect=30.0),
                    )
                    await self._http_client.__aenter__()
                    target = streamable_http_client(
                        self.url, http_client=self._http_client,
                    )
                self._sdk = Client(
                    target, client_info=types.Implementation(
                        name="mios-agent-pipe", version="2",
                    ),
                    mode=_MCP_CONNECT_MODE,
                    elicitation_callback=self.elicitation_callback,
                )
                await self._sdk.__aenter__()
                self._init_result = _connected_info(self._sdk)
                self._inited = True
                return self._init_result
            except Exception as error:
                await self._close_unlocked()
                return _failure(error)

    async def list_tools(self, cursor: Optional[str] = None) -> dict:
        return await _transport_request(self, "list", lambda: self._sdk.list_tools(cursor=cursor))

    async def call_tool(self, name: str, arguments: dict,
                        timeout_s: float = 120.0) -> dict:
        return await _transport_request(self, "call", lambda: self._sdk.call_tool(
            name, arguments or {}, read_timeout_seconds=timeout_s,
        ))

    async def _close_unlocked(self) -> None:
        if self._sdk is not None:
            try:
                await self._sdk.__aexit__(None, None, None)
            except Exception:
                pass
        if self._http_client is not None:
            await self._http_client.aclose()
        self._sdk = None
        self._http_client = None
        self._inited = False

    async def close(self) -> None:
        async with self._lock:
            await self._close_unlocked()


class _McpStdioClient:
    """Long-lived SDK client with the MiOS sandbox gatekeeper retained."""

    def __init__(self, sid: str, command: str, args: Optional[list[str]] = None,
                 env: Optional[dict] = None, cwd: Optional[str] = None,
                 elicitation_callback=None):
        self.sid = sid
        self.command = command
        self.args = list(args or [])
        self.env = dict(env or {})
        self.cwd = cwd
        self.elicitation_callback = elicitation_callback or _decline_elicitation
        self._lock = asyncio.Lock()
        self._sdk: Client | None = None
        self._inited = False
        self._init_result: dict = {}

    async def initialize(self) -> dict:
        async with self._lock:
            if self._inited and self._sdk is not None:
                return self._init_result
            command, args = self.command, list(self.args)
            from mios_pipe.access.sandbox import sanitize_child_env
            child_env = sanitize_child_env(
                os.environ,
                extra=_mcp_render_headers(self.env),
                scrub_extra=False,
            )
            if MCP_SANDBOX_ENABLE and os.path.isfile(MCP_SANDBOX_GATEKEEPER):
                child_env["MIOS_MCP_SANDBOX"] = "true"
                allowed = _MCP_SANDBOX_CFG.get("write_allowed_paths") or []
                if isinstance(allowed, list):
                    child_env["MIOS_WRITE_ALLOWED_PATHS"] = ":".join(map(str, allowed))
                command, args = MCP_SANDBOX_GATEKEEPER, [command, *args]
            try:
                self._sdk = Client(
                    StdioServerParameters(
                        command=command, args=args, env=child_env, cwd=self.cwd,
                    ),
                    client_info=types.Implementation(
                        name="mios-agent-pipe", version="2",
                    ),
                    mode=_MCP_CONNECT_MODE,
                    elicitation_callback=self.elicitation_callback,
                )
                await self._sdk.__aenter__()
                self._init_result = _connected_info(self._sdk)
                self._inited = True
                return self._init_result
            except Exception as error:
                await self._close_unlocked()
                return _failure(error)

    async def _rpc(self, method: str, params: Optional[dict] = None,
                   timeout_s: float = 30.0) -> dict:
        if method == "tools/list":
            return await self.list_tools((params or {}).get("cursor"))
        if method == "tools/call":
            payload = params or {}
            return await self.call_tool(
                payload.get("name", ""), payload.get("arguments") or {}, timeout_s,
            )
        return {"error": {"code": -32601, "message": f"unsupported MCP method: {method}"}}

    async def list_tools(self, cursor: Optional[str] = None) -> dict:
        return await _transport_request(self, "list", lambda: self._sdk.list_tools(cursor=cursor))

    async def call_tool(self, name: str, arguments: dict,
                        timeout_s: float = 120.0) -> dict:
        return await _transport_request(self, "call", lambda: self._sdk.call_tool(
            name, arguments or {}, read_timeout_seconds=timeout_s,
        ))

    async def _close_unlocked(self) -> None:
        if self._sdk is not None:
            try:
                await self._sdk.__aexit__(None, None, None)
            except Exception:
                pass
        self._sdk = None
        self._inited = False

    async def close(self) -> None:
        async with self._lock:
            await self._close_unlocked()


async def _mcp_http_rpc(url: str, headers: dict, method: str,
                        params: Optional[dict] = None, rid: int = 1,
                        timeout_s: float = 30.0) -> dict:
    """Compatibility entry for callers; SDK owns the wire and negotiation."""
    del rid
    client = _McpHttpClient("", url, headers)
    try:
        init = await client.initialize()
        if not client._inited:
            return init
        if method == "initialize":
            return {"result": init}
        if method == "notifications/initialized":
            return {}
        if method == "tools/list":
            return await client.list_tools((params or {}).get("cursor"))
        if method == "tools/call":
            payload = params or {}
            return await client.call_tool(
                payload.get("name", ""), payload.get("arguments") or {}, timeout_s,
            )
        if method == "ping":
            try:
                result = await client._sdk.ping()
                return {"result": result.model_dump(
                    by_alias=True, mode="json", exclude_none=True,
                )}
            except Exception as error:
                return _failure(error)
        return {"error": {"code": -32601, "message": f"unsupported MCP method: {method}"}}
    finally:
        await client.close()
