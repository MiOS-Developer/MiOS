# AI-hint: Declarative MCP server lifecycle manager and dynamic tool schema converter in agent-pipe.
# AI-doc: usr/share/doc/mios/manual/mcp.md, usr/share/doc/mios/manual/federation.md
"""Declarative Model Context Protocol (MCP) server lifecycle manager, JSON-RPC 2.0 client
transports (stdio subprocesses & SSE/HTTP endpoints), dynamic OpenAI tool schema converter,
and runtime tool execution dispatcher."""

from __future__ import annotations

import asyncio
import copy
import hashlib
import hmac
import secrets
from dataclasses import dataclass, field
import json
import logging
import os
import time
import mios_toml
from typing import Any, Callable, Dict, List, Optional, Union

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse

from mios_config import _toml_section
from mios_pipe.kernel.config import env_str
from mios_pipe.transport.mcp_manifest import validate_tool_manifest
from mios_pipe.transport.mcp_schema import (          # noqa: F401 -- re-exported: importers and tests use mios_mcp
    convert_mcp_to_openai_schema,
    canonical_mcp_arguments,
    McpWireContractError,
    make_schema_strict,
    _mcp_tool_to_openai_tool,
)
from mios_pipe.transport.mcp_transport import (       # noqa: F401 -- re-exported for the same reason
    MCP_PROTOCOL_VERSION,
    MCP_SANDBOX_ENABLE,
    MCP_SANDBOX_GATEKEEPER,
    _MCP_ENV_RE,
    _mcp_render_headers,
    _mcp_http_rpc,
    _McpHttpClient,
    _McpStdioClient,
)

log = logging.getLogger("mios-agent-pipe")


# Dependency injection for agent-pipe runtime
_get_client: Optional[Callable] = None
_MCP_CLIENT_TOOLS: dict = {}  # injected by reference: "mcp.<sid>.<tool>" -> tool metadata
_MCP_CLIENT_LOCK: asyncio.Lock = asyncio.Lock()
_mcp_embed_new_tools: Optional[Callable] = None
_invalidate_worker_cache: Callable = lambda: None
_elicitation_callback: Optional[Callable] = None

def configure(
    *,
    get_client: Optional[Callable] = None,
    mcp_client_tools: Optional[dict] = None,
    mcp_client_lock: Optional[asyncio.Lock] = None,
    mcp_embed_new_tools: Optional[Callable] = None,
    invalidate_worker_cache: Optional[Callable] = None,
    elicitation_callback: Optional[Callable] = None,
) -> None:
    """Inject server.py's runtime dependencies and optional MCP elicitation handler."""
    global _get_client, _MCP_CLIENT_TOOLS, _MCP_CLIENT_LOCK
    global _mcp_embed_new_tools, _invalidate_worker_cache
    global _elicitation_callback
    if get_client is not None:
        _get_client = get_client
    if mcp_client_tools is not None:
        _MCP_CLIENT_TOOLS = mcp_client_tools
    if mcp_client_lock is not None:
        _MCP_CLIENT_LOCK = mcp_client_lock
    if mcp_embed_new_tools is not None:
        _mcp_embed_new_tools = mcp_embed_new_tools
    if invalidate_worker_cache is not None:
        _invalidate_worker_cache = invalidate_worker_cache
    if elicitation_callback is not None:
        _elicitation_callback = elicitation_callback

# Registry file paths
_MCP_REGISTRY_PATHS = [
    "/usr/share/mios/ai/v1/mcp.json",  # vendor (lowest)
    "/etc/mios/ai/v1/mcp.json",  # host
    os.path.expanduser("~/.config/mios/ai/v1/mcp.json"),  # user (highest)
]

_MCP_CLIENT_SERVERS: dict = {}  # sid -> {status, protocolVersion, tools_count, ...}
_MCP_STDIO_CLIENTS: dict = {}  # sid -> _McpStdioClient (long-lived subprocess)
_MCP_HTTP_CLIENTS: dict = {}  # sid -> _McpHttpClient

# ---------------------------------------------------------------------------
# Declarative Specification & TOML Parsing
# ---------------------------------------------------------------------------

@dataclass
class McpServerSpec:
    """Declarative specification for an MCP server instance."""

    id: str
    transport: str = "stdio"  # "stdio", "sse", "http", "streamable-http"
    command: Optional[str] = None
    args: List[str] = field(default_factory=list)
    env: Dict[str, str] = field(default_factory=dict)
    cwd: Optional[str] = None
    url: Optional[str] = None
    headers: Dict[str, str] = field(default_factory=dict)
    enabled: bool = True
    tier: str = "common"  # "core", "common", "rare"
    namespace: str = ""
    taint: str = ""
    allowed_tools: List[str] = field(default_factory=list)
    label: Optional[str] = None
    examples: List[str] = field(default_factory=list)
    note: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        d: Dict[str, Any] = {
            "id": self.id,
            "transport": self.transport,
            "enabled": self.enabled,
            "tier": self.tier,
            "namespace": self.namespace,
            "taint": self.taint,
        }
        if self.command:
            d["command"] = self.command
        if self.args:
            d["args"] = list(self.args)
        if self.env:
            d["env"] = dict(self.env)
        if self.cwd:
            d["cwd"] = self.cwd
        if self.url:
            d["url"] = self.url
        if self.headers:
            d["headers"] = dict(self.headers)
        if self.allowed_tools:
            d["allowed_tools"] = list(self.allowed_tools)
        if self.label:
            d["label"] = self.label
        if self.examples:
            d["examples"] = list(self.examples)
        if self.note:
            d["note"] = self.note
        return d

    @classmethod
    def from_dict(cls, d: Dict[str, Any], sid: str = "") -> McpServerSpec:
        server_id = str(d.get("id") or d.get("server_label") or sid or "").strip()
        transport = str(d.get("transport") or ("http" if (d.get("url") or d.get("server_url")) else "stdio")).strip().lower()
        url = d.get("url") or d.get("server_url")
        args_raw = d.get("args") or []
        args = [str(a) for a in args_raw] if isinstance(args_raw, (list, tuple)) else []
        env_raw = d.get("env") or {}
        env = {str(k): str(v) for k, v in env_raw.items()} if isinstance(env_raw, dict) else {}
        headers_raw = d.get("headers") or {}
        headers = {str(k): str(v) for k, v in headers_raw.items()} if isinstance(headers_raw, dict) else {}
        allowed_raw = d.get("allowed_tools") or []
        allowed_tools = [str(t) for t in allowed_raw] if isinstance(allowed_raw, (list, tuple)) else []
        examples_raw = d.get("examples") or []
        examples = [str(e) for e in examples_raw] if isinstance(examples_raw, (list, tuple)) else []

        return cls(
            id=server_id,
            transport=transport,
            command=d.get("command"),
            args=args,
            env=env,
            cwd=d.get("cwd"),
            url=url,
            headers=headers,
            enabled=bool(d.get("enabled", True)),
            tier=str(d.get("tier") or "common"),
            namespace=str(d.get("namespace") or ""),
            taint=str(d.get("taint") or ""),
            allowed_tools=allowed_tools,
            label=d.get("label") or d.get("server_label") or server_id,
            examples=examples,
            note=d.get("note"),
        )

def load_servers_from_toml(toml_data: Union[dict, str, bytes]) -> List[McpServerSpec]:
    """Parse [mcp.servers] / [tools.mcp_servers] declarations from mios.toml.
    Accepts parsed dictionary, TOML string, or filesystem path."""
    parsed: dict = {}
    if isinstance(toml_data, (str, bytes)):
        content = toml_data.decode("utf-8") if isinstance(toml_data, bytes) else toml_data
        try:
            parser = mios_toml._toml
            if os.path.isfile(content):
                with open(content, "rb") as fh:
                    parsed = parser.load(fh) or {}
            else:
                parsed = parser.loads(content) or {}
        except Exception:
            parsed = {}
    elif isinstance(toml_data, dict):
        parsed = toml_data

    servers_section = (
        parsed.get("mcp", {}).get("servers")
        or parsed.get("mcp_servers")
        or parsed.get("tools", {}).get("mcp_servers")
        or parsed.get("servers")
        or {}
    )

    specs: List[McpServerSpec] = []
    if isinstance(servers_section, dict):
        for sid, cfg in servers_section.items():
            if isinstance(cfg, dict):
                specs.append(McpServerSpec.from_dict(cfg, sid=sid))
    elif isinstance(servers_section, list):
        for item in servers_section:
            if isinstance(item, dict):
                specs.append(McpServerSpec.from_dict(item))

    return specs

def _mcp_load_registry() -> list:
    """Layered registry read: vendor < /etc < user < mios.toml.
    Later overlays REPLACE earlier entries with the same id so operators
    can override or disable entries with enabled:false."""
    by_id: dict = {}

    # 1. Read JSON registries
    for p in _MCP_REGISTRY_PATHS:
        try:
            with open(p, "r", encoding="utf-8") as f:
                d = json.load(f) or {}
        except (OSError, json.JSONDecodeError):
            continue
        for s in d.get("servers") or []:
            if not isinstance(s, dict):
                continue
            sid = str(s.get("id") or s.get("server_label") or "").strip()
            if sid:
                by_id[sid] = s

    # 2. Read mios.toml [mcp.servers]
    toml_mcp = _toml_section("mcp") or {}
    toml_servers = toml_mcp.get("servers") or {}
    if isinstance(toml_servers, dict):
        for sid, cfg in toml_servers.items():
            if isinstance(cfg, dict):
                spec = McpServerSpec.from_dict(cfg, sid=sid)
                by_id[spec.id] = spec.to_dict()
    elif isinstance(toml_servers, list):
        for item in toml_servers:
            if isinstance(item, dict):
                spec = McpServerSpec.from_dict(item)
                by_id[spec.id] = spec.to_dict()

    return list(by_id.values())


# ---------------------------------------------------------------------------
# Server Probing & Tool Registration
# ---------------------------------------------------------------------------

# Bound discovery before publishing any part of an inventory.
_MCP_MAX_TOOL_PAGES = 32
_MCP_MAX_INVENTORY_TOOLS = 2048
_MCP_MAX_CURSOR_LENGTH = 4096


async def _mcp_list_inventory(list_page: Callable, state: dict) -> Optional[list]:
    tools: list = []
    names: set = set()
    cursors: set = set()
    cursor = None
    for _ in range(_MCP_MAX_TOOL_PAGES):
        page = await list_page() if cursor is None else await list_page(cursor)
        result = page.get("result") if isinstance(page, dict) and not page.get("error") else None
        batch = result.get("tools") if isinstance(result, dict) else None
        if not isinstance(batch, list) or len(tools) + len(batch) > _MCP_MAX_INVENTORY_TOOLS:
            break
        for tool in batch:
            manifest = validate_tool_manifest(tool)
            if manifest is None or manifest.name in names:
                break
            names.add(manifest.name)
            tools.append(tool)
        else:
            cursor = result.get("nextCursor")
            if cursor is None:
                return tools
            if isinstance(cursor, str) and 0 < len(cursor) <= _MCP_MAX_CURSOR_LENGTH and cursor not in cursors:
                cursors.add(cursor)
                continue
        break

    state["status"] = "tools-list-failed"
    state["error"] = "MCP tool inventory invalid, incomplete or exceeds discovery limits"
    return None


# Fingerprints stay in-process, cannot be exported from status, and cannot be
# used to guess a low-entropy credential after an inventory snapshot leaks.
_POOL_SCOPE_KEY = secrets.token_bytes(32)
_MAX_REUSED_PROJECTION_BYTES = 16 * 1024
_MAX_REUSED_PROJECTIONS_PER_SERVER = 64


def _pool_scope(cfg, transport):
    if transport == "stdio":
        settings = [cfg.get("command"), cfg.get("args") or [], cfg.get("cwd"),
                    {**os.environ, **_mcp_render_headers(cfg.get("env") or {})}]
    else:
        settings = [cfg.get("url") or cfg.get("server_url"),
                    _mcp_render_headers(cfg.get("headers") or {})]
    payload = json.dumps([transport, settings], sort_keys=True).encode()
    return hmac.new(_POOL_SCOPE_KEY, payload, hashlib.sha256).digest()


def _pool_matches(client, cfg, transport):
    return client._mios_scope == _pool_scope(cfg, transport)


def current_mcp_inventory_items(inventory):
    """Filter a registry snapshot against the current local transport authority."""
    status = {}
    for key, info in inventory.items():
        sid = info.get("server_id")
        transport = info.get("transport", "http")
        pool_key = (sid, transport)
        if pool_key not in status:
            clients = _MCP_STDIO_CLIENTS if transport == "stdio" else _MCP_HTTP_CLIENTS
            client = clients.get(sid)
            scope_cfg = getattr(client, "_mios_scope_config", None)
            status[pool_key] = scope_cfg is None or _pool_matches(client, scope_cfg, transport)
        if status[pool_key]:
            yield key, info


def _stash_projections(tools, sid):
    count = 0
    for key, info in tools.items():
        if info.get("server_id") != sid or count >= _MAX_REUSED_PROJECTIONS_PER_SERVER:
            continue
        try:
            value = convert_mcp_to_openai_schema(
                {"name": key, "description": info.get("description"),
                 "inputSchema": info.get("inputSchema")}, server_id=sid)
            blob = json.dumps(value, separators=(",", ":"))
        except (ValueError, TypeError, RecursionError):
            continue
        if len(blob) <= _MAX_REUSED_PROJECTION_BYTES:
            info["_mios_openai_projection"] = (key, blob)
            count += 1


async def _mcp_probe_stdio(cfg: dict, state: dict, sid: str) -> None:
    """Initialize + tools/list an stdio subprocess MCP server; register its tools."""
    command = str(cfg.get("command") or "").strip()
    if not command:
        state["status"] = "config-error"
        state["error"] = "missing 'command' for stdio transport"
        return

    cli = _MCP_STDIO_CLIENTS.get(sid)
    scope = _pool_scope(cfg, "stdio")
    if cli is not None and cli._mios_scope != scope:
        state["status"] = "transport-scope-changed"
        state["error"] = "MCP transport scope changed; reconnect before reuse"
        return
    if cli is None:
        cli = _McpStdioClient(
            sid,
            command,
            cfg.get("args") or [],
            cfg.get("env") or {},
            cfg.get("cwd"),
            elicitation_callback=_elicitation_callback,
        )
        cli._mios_scope = scope
        cli._mios_scope_config = copy.deepcopy(cfg)
        _MCP_STDIO_CLIENTS[sid] = cli

    init = await cli.initialize()
    if not cli._inited:
        state["status"] = "init-failed"
        state["error"] = (init.get("error") if isinstance(init, dict) else None) or "stdio initialize failed"
        log.warning("mcp client(stdio): initialize failed for %s: %s", sid, state["error"])
        return

    state["protocolVersion"] = (init or {}).get("protocolVersion")
    state["serverInfo"] = (init or {}).get("serverInfo")

    tools = await _mcp_list_inventory(cli.list_tools, state)
    if tools is None:
        return
    if not _pool_matches(cli, cfg, state["transport"]):
        state["status"] = "transport-scope-changed"
        state["error"] = "MCP transport scope changed during discovery"
        return
    allowed = set(cfg.get("allowed_tools") or [])
    if allowed:
        tools = [t for t in tools if t.get("name") in allowed]

    async with _MCP_CLIENT_LOCK:
        if _MCP_CLIENT_SERVERS.get(sid) is not state:
            return  # A newer probe displaced this snapshot.
        for k in [k for k, v in _MCP_CLIENT_TOOLS.items() if v.get("server_id") == sid]:
            _MCP_CLIENT_TOOLS.pop(k, None)
        for t in tools:
            tn = str(t.get("name") or "").strip()
            if not tn:
                continue
            _MCP_CLIENT_TOOLS[f"mcp.{sid}.{tn}"] = {
                "server_id": sid,
                "tool": tn,
                "description": t.get("description"),
                "inputSchema": t.get("inputSchema"),
                **({"outputSchema": t["outputSchema"]} if "outputSchema" in t else {}),
                "transport": "stdio",
                "namespace": cfg.get("namespace") or "",
                "tier": cfg.get("tier") or "common",
                "taint": cfg.get("taint") or "",
                "examples": cfg.get("examples") or [],
            }
        _stash_projections(_MCP_CLIENT_TOOLS, sid)
        state["tools_count"] = sum(1 for v in _MCP_CLIENT_TOOLS.values() if v.get("server_id") == sid)

    state["status"] = "ready"
    _invalidate_worker_cache()
    if _mcp_embed_new_tools is not None:
        try:
            await _mcp_embed_new_tools()
        except Exception:
            pass
    log.info(
        "mcp client(stdio): %s ready (%d tools, protocol %s)",
        sid,
        state["tools_count"],
        state["protocolVersion"],
    )

async def _mcp_probe_http(cfg: dict, state: dict, sid: str) -> None:
    """Connect over Streamable HTTP or legacy SSE and register its tools."""
    url = (cfg.get("url") or cfg.get("server_url") or "").rstrip("/")
    if not url:
        state["status"] = "config-error"
        state["error"] = "missing url"
        return

    headers = cfg.get("headers") or {}
    transport = str(cfg.get("transport") or "http").lower()

    cli = _MCP_HTTP_CLIENTS.get(sid)
    scope = _pool_scope(cfg, transport)
    if cli is not None and cli._mios_scope != scope:
        state["status"] = "transport-scope-changed"
        state["error"] = "MCP transport scope changed; reconnect before reuse"
        return
    if cli is None:
        cli = _McpHttpClient(
            sid, url, headers=headers, transport=transport,
            elicitation_callback=_elicitation_callback,
        )
        cli._mios_scope = scope
        cli._mios_scope_config = copy.deepcopy(cfg)
        _MCP_HTTP_CLIENTS[sid] = cli

    init = await cli.initialize()
    if init.get("error"):
        state["status"] = "init-failed"
        state["error"] = init["error"].get("message")
        log.warning("mcp client: initialize failed for %s: %s", sid, state["error"])
        return

    state["protocolVersion"] = init.get("protocolVersion")
    state["serverInfo"] = init.get("serverInfo")

    tools = await _mcp_list_inventory(cli.list_tools, state)
    if tools is None:
        return
    if not _pool_matches(cli, cfg, state["transport"]):
        state["status"] = "transport-scope-changed"
        state["error"] = "MCP transport scope changed during discovery"
        return
    allowed = set(cfg.get("allowed_tools") or [])
    if allowed:
        tools = [t for t in tools if t.get("name") in allowed]

    async with _MCP_CLIENT_LOCK:
        if _MCP_CLIENT_SERVERS.get(sid) is not state:
            return  # A newer probe displaced this snapshot.
        for k in [k for k, v in _MCP_CLIENT_TOOLS.items() if v.get("server_id") == sid]:
            _MCP_CLIENT_TOOLS.pop(k, None)
        for t in tools:
            tn = str(t.get("name") or "").strip()
            if not tn:
                continue
            key = f"mcp.{sid}.{tn}"
            _MCP_CLIENT_TOOLS[key] = {
                "server_id": sid,
                "tool": tn,
                "description": t.get("description"),
                "inputSchema": t.get("inputSchema"),
                **({"outputSchema": t["outputSchema"]} if "outputSchema" in t else {}),
                "url": url,
                "headers_template": cfg.get("headers") or {},
                "transport": transport,
                "namespace": cfg.get("namespace") or "",
                "tier": cfg.get("tier") or "common",
                "taint": cfg.get("taint") or "",
                "examples": cfg.get("examples") or [],
            }
        _stash_projections(_MCP_CLIENT_TOOLS, sid)
        state["tools_count"] = sum(1 for v in _MCP_CLIENT_TOOLS.values() if v.get("server_id") == sid)

    state["status"] = "ready"
    _invalidate_worker_cache()
    if _mcp_embed_new_tools is not None:
        try:
            await _mcp_embed_new_tools()
        except Exception:
            pass
    log.info(
        "mcp client(%s): %s ready (%d tools, protocol %s)",
        transport,
        sid,
        state["tools_count"],
        state["protocolVersion"],
    )

async def _mcp_probe_server(cfg: dict) -> None:
    """Initialize + tools/list ONE MCP server; register its tools in the catalog."""
    sid = str(cfg.get("id") or "").strip()
    if not sid:
        return

    state: dict = {
        "id": sid,
        "url": cfg.get("url") or cfg.get("server_url"),
        "status": "connecting",
        "protocolVersion": None,
        "tools_count": 0,
        "label": cfg.get("label") or cfg.get("server_label") or sid,
        "transport": str(cfg.get("transport") or "http").lower(),
    }
    async with _MCP_CLIENT_LOCK:
        _MCP_CLIENT_SERVERS[sid] = state
        for key in [key for key, info in _MCP_CLIENT_TOOLS.items() if info.get("server_id") == sid]:
            del _MCP_CLIENT_TOOLS[key]
    _invalidate_worker_cache()

    if not cfg.get("enabled", True):
        state["status"] = "disabled"
        return

    transport = (cfg.get("transport") or "http").lower()
    if transport == "stdio":
        await _mcp_probe_stdio(cfg, state, sid)
    elif transport in {"http", "sse", "streamable-http"}:
        await _mcp_probe_http(cfg, state, sid)
    else:
        state["status"] = "unsupported-transport"
        state["error"] = (
            f"unsupported transport {transport!r} "
            "(streamable-http/http/sse/stdio only)"
        )
        log.info("mcp client: %s skipped (%s)", sid, state["error"])

async def _mcp_client_startup() -> None:
    """Read all declarative registries, probe every enabled server concurrently."""
    if env_str("MIOS_MCP_CLIENT_DISABLED", "").strip().lower() in {"1", "true", "yes"}:
        log.info("mcp client: disabled by env (MIOS_MCP_CLIENT_DISABLED)")
        return
    servers = _mcp_load_registry()
    if not servers:
        log.info("mcp client: registry empty -- no external servers configured")
        return
    log.info("mcp client: probing %d external server(s)", len(servers))
    await asyncio.gather(*(_mcp_probe_server(s) for s in servers), return_exceptions=True)

# ---------------------------------------------------------------------------
# Dynamic Tool Call Dispatcher
# ---------------------------------------------------------------------------

async def dispatch_agent_command(command: str) -> dict:
    """Use the declared node-local MCP source; never discover a remote fallback."""
    cfg = (_toml_section("mcp") or {}).get("agents", {})
    sid = cfg.get("command_server") if cfg.get("enabled") else None
    if not sid:
        return {"error": "node-local agent command source is not configured"}
    key = f"mcp.{sid}.mios_agent_command"
    async with _MCP_CLIENT_LOCK:
        info = _MCP_CLIENT_TOOLS.get(key)
    if not info or info.get("transport") != "stdio":
        return {"error": "node-local agent command tool is unavailable"}
    # Chat carries no relay lease. Mutations requiring a private caller identity
    # fail closed in the MCP adapter until the authenticated binding is supplied.
    return await _mcp_call_tool(key, {"command": command})


async def dispatch_tool_call(server_id: str, tool_name: str, arguments: dict, timeout_s: float = 120.0) -> dict:
    """Dispatch an execution call directly to a target MCP server by ID and tool name."""
    sid = server_id.strip()
    tn = tool_name.strip()

    # Handle namespaced tool name if server_id omitted
    if not sid and tn.startswith("mcp."):
        parts = tn.split(".", 2)
        if len(parts) >= 3:
            sid = parts[1]
            tn = parts[2]

    key = f"mcp.{sid}.{tn}" if sid else tn
    async with _MCP_CLIENT_LOCK:
        info = _MCP_CLIENT_TOOLS.get(key)
    if not info:
        return {"error": f"unknown MCP server or tool: {sid}.{tn}", "code": -32601,
                "tool": tn, "server_id": sid}
    return await _mcp_call_tool(key, arguments, timeout_s=timeout_s)

async def _mcp_call_tool(key: str, args: dict, timeout_s: float = 120.0, *, from_model: bool = False) -> dict:
    """Forward a tools/call to the MCP server that owns this namespaced tool."""
    async with _MCP_CLIENT_LOCK:
        info = _MCP_CLIENT_TOOLS.get(key)
    if not info:
        return {"error": f"unknown MCP tool: {key}"}

    transport = info.get("transport", "http").lower()
    sid = info.get("server_id", "")
    target_tool = info.get("tool", key)

    clients = _MCP_STDIO_CLIENTS if transport == "stdio" else _MCP_HTTP_CLIENTS
    cli = clients.get(sid)
    if cli is None:
        return {"error": f"MCP client unavailable: {key}", "tool": key}
    scope_cfg = getattr(cli, "_mios_scope_config", None)
    if scope_cfg is not None and not _pool_matches(cli, scope_cfg, transport):
        return {"error": "MCP transport scope changed; reconnect before reuse",
                "code": -32001, "tool": key}
    try:
        wire = canonical_mcp_arguments(info.get("inputSchema"), args, from_model=from_model)
    except (ImportError, McpWireContractError):
        return {"error": "MCP arguments or admitted input schema failed validation",
                "code": -32602, "tool": key}
    resp = await cli.call_tool(target_tool, wire, timeout_s=timeout_s)
    async with _MCP_CLIENT_LOCK:
        if (_MCP_CLIENT_TOOLS.get(key) is not info
                or (scope_cfg is not None and not _pool_matches(cli, scope_cfg, transport))):
            return {"error": "MCP inventory changed after dispatch; operation outcome unknown",
                    "code": -32001, "tool": key, "outcome": "unknown_effect"}
    if resp.get("error"):
        error = resp["error"]
        result = {"error": error.get("message"), "code": error.get("code"), "tool": key}
        if error.get("outcome") == "unknown_effect":
            result["outcome"] = "unknown_effect"
        return result
    return resp.get("result") or {}

# ---------------------------------------------------------------------------
# Declarative MCP Gateway Manager Class
# ---------------------------------------------------------------------------

class McpGateway:
    """Encapsulated Declarative MCP Server Lifecycle Manager and Schema Converter."""

    def __init__(self, specs: Optional[List[McpServerSpec]] = None):
        self.specs: Dict[str, McpServerSpec] = {}
        if specs:
            for s in specs:
                self.specs[s.id] = s

    def add_server(self, spec: McpServerSpec) -> None:
        self.specs[spec.id] = spec

    def load_from_toml(self, toml_source: Union[dict, str, bytes]) -> None:
        for spec in load_servers_from_toml(toml_source):
            self.specs[spec.id] = spec

    async def startup(self) -> None:
        for s in self.specs.values():
            await _mcp_probe_server(s.to_dict())

    async def shutdown(self) -> None:
        for cli in list(_MCP_STDIO_CLIENTS.values()):
            try:
                await cli.close()
            except Exception:
                pass
        _MCP_STDIO_CLIENTS.clear()
        for cli in list(_MCP_HTTP_CLIENTS.values()):
            try:
                await cli.close()
            except Exception:
                pass
        _MCP_HTTP_CLIENTS.clear()

    def get_servers(self) -> List[dict]:
        return [dict(v) for v in _MCP_CLIENT_SERVERS.values()]

    def get_tools(self) -> List[dict]:
        return [
            {
                "name": k,
                "description": v.get("description"),
                "inputSchema": v.get("inputSchema"),
                "server_id": v.get("server_id"),
                "tier": v.get("tier"),
                "namespace": v.get("namespace"),
            }
            for k, v in current_mcp_inventory_items(_MCP_CLIENT_TOOLS)
        ]

    def get_openai_tools(self) -> List[dict]:
        return [
            _mcp_tool_to_openai_tool(k, v)
            for k, v in current_mcp_inventory_items(_MCP_CLIENT_TOOLS)
        ]

    async def dispatch(self, server_id: str, tool_name: str, arguments: dict) -> dict:
        return await dispatch_tool_call(server_id, tool_name, arguments)

# ---------------------------------------------------------------------------
# FastAPI Router & Endpoint Logic
# ---------------------------------------------------------------------------

async def mcp_clients_logic() -> JSONResponse:
    """Inspect consumer-side MCP clients: server status, tools_count, protocolVersion."""
    async with _MCP_CLIENT_LOCK:
        servers = [dict(v) for v in _MCP_CLIENT_SERVERS.values()]
        total = len(_MCP_CLIENT_TOOLS)
    return JSONResponse({"object": "mios.mcp.clients", "servers": servers, "tools_total": total})

async def mcp_tools_list_logic() -> JSONResponse:
    """List discovered external MCP tools namespaced as 'mcp.<server>.<tool>'."""
    async with _MCP_CLIENT_LOCK:
        tools = [
            {
                "name": k,
                "description": v.get("description"),
                "inputSchema": v.get("inputSchema"),
                "server_id": v.get("server_id"),
            }
            for k, v in current_mcp_inventory_items(_MCP_CLIENT_TOOLS)
        ]
    return JSONResponse({"object": "mios.mcp.tools", "tools": tools})

async def mcp_dispatch_logic(request: Request) -> JSONResponse:
    """Forward tools/call to target MCP server: body {tool: 'mcp.<server>.<tool>', args: {...}}."""
    try:
        body = await request.json()
    except Exception:
        return JSONResponse({"error": "invalid json"}, status_code=400)

    if not isinstance(body, dict):
        return JSONResponse({"error": "request must be an object"}, status_code=400)
    tool = str(body.get("tool") or body.get("name") or "").strip()
    args = body.get("args", body.get("arguments", {}))
    if not tool:
        return JSONResponse({"error": "missing 'tool'"}, status_code=400)

    res = await _mcp_call_tool(tool, args)
    return JSONResponse(res)

mcp_router = APIRouter()

@mcp_router.get("/v1/mcp/clients")
async def mcp_clients() -> JSONResponse:
    return await mcp_clients_logic()

@mcp_router.get("/v1/mcp/tools")
async def mcp_tools_list() -> JSONResponse:
    return await mcp_tools_list_logic()

@mcp_router.post("/v1/mcp/dispatch")
async def mcp_dispatch(request: Request) -> JSONResponse:
    return await mcp_dispatch_logic(request)
