# AI-hint: Pure MCP 2026-07-28 wire helpers for mios-mcp-server: structured tool output, Server Cards, local registry, elicitation gate.
# AI-related: usr/libexec/mios/mios-mcp-server, usr/share/mios/ai/v1/mcp.json, usr/lib/mios/agent-pipe/mios_mcp.py
"""MCP `2026-07-28` wire helpers (task_197 / STD26-01).

Everything here is pure over its inputs (no network, no SDK import at module
load) so it is unit-testable and cannot break the stdio/legacy path.

* ``structured_result``  -- agent-pipe dispatch dict -> (content, structuredContent, isError)
* ``with_output_schema`` -- add the JSON-Schema typed OUTPUT to tools that lack one
* ``server_card`` / ``registry`` -- `.well-known` Server Card and local MCP Registry
* ``elicit_gate``        -- human-in-the-loop confirmation via ``elicitation/create``
"""
from __future__ import annotations

import json
from typing import Any, Awaitable, Callable, Iterable, Optional

WIRE_VERSION = "2026-07-28"
LEGACY_VERSIONS = ("2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05")

#: Output contract of every verb/recipe/skill dispatched through agent-pipe.
DISPATCH_OUTPUT_SCHEMA: dict = {
    "type": "object",
    "properties": {
        "success": {"type": "boolean"},
        "result": {"description": "Tool-specific payload."},
        "error": {"type": ["string", "null"]},
    },
    "required": ["success"],
    "additionalProperties": True,
}

WELL_KNOWN_CARD = "/.well-known/mcp/server-card.json"
WELL_KNOWN_REGISTRY = "/.well-known/mcp/registry.json"


def structured_result(result: Any) -> dict:
    """Shape a dispatch reply as an MCP CallToolResult dict.

    ``structuredContent`` is always an object (spec requirement); the text block
    stays populated with the same JSON for legacy clients.
    """
    data = result if isinstance(result, dict) else {"success": True, "result": result}
    data = dict(data)
    data["success"] = bool(data.get("success", False))
    return {
        "content": [{"type": "text", "text": json.dumps(data, ensure_ascii=False)}],
        "structuredContent": data,
        "isError": not data["success"],
    }


def with_output_schema(tools: Iterable[dict], schema: Optional[dict] = None) -> list:
    """Return copies of ``tools`` with an ``outputSchema`` where none is declared."""
    schema = schema or DISPATCH_OUTPUT_SCHEMA
    out = []
    for tool in tools:
        row = dict(tool)
        if not row.get("outputSchema"):
            row["outputSchema"] = schema
        out.append(row)
    return out


def server_card(name: str, version: str, base_url: str, *, protocol_version: str = WIRE_VERSION,
                tools: Iterable[dict] = (), description: str = "") -> dict:
    """Server Card served at ``/.well-known/mcp/server-card.json``."""
    base = base_url.rstrip("/")
    return {
        "$schema": "https://modelcontextprotocol.io/schemas/server-card.json",
        "name": name,
        "version": version,
        "description": description or "MiOS verb, recipe and skill catalogue (local-only).",
        "protocolVersion": protocol_version,
        "supportedProtocolVersions": [protocol_version, *LEGACY_VERSIONS],
        "remotes": [{"type": "streamable-http", "url": base + "/mcp"}],
        "transports": ["streamable-http", "stdio"],
        "capabilities": {"tools": {}, "resources": {}, "elicitation": {}},
        "structuredOutput": True,
        "tools": [{"name": t.get("name"), "description": t.get("description", ""),
                   "hasOutputSchema": bool(t.get("outputSchema"))}
                  for t in tools if isinstance(t, dict) and t.get("name")],
    }


def registry(cards: Iterable[dict]) -> dict:
    """Local MCP Registry document: one entry per Server Card."""
    servers = [{"name": c["name"], "version": c.get("version", ""),
                "description": c.get("description", ""),
                "remotes": c.get("remotes", []),
                "card": WELL_KNOWN_CARD} for c in cards]
    return {"object": "mios.mcp.registry.local", "protocolVersion": WIRE_VERSION, "servers": servers}


def request_headers_ok(headers: dict, method: str, name: Optional[str]) -> bool:
    """Check the `Mcp-Method` / `Mcp-Name` routing headers mirror the JSON-RPC body.

    Absent headers are accepted (legacy clients); present headers must match.
    """
    lowered = {str(k).lower(): v for k, v in headers.items()}
    hm = lowered.get("mcp-method")
    hn = lowered.get("mcp-name")
    if hm is not None and hm != method:
        return False
    if hn is not None and name is not None and hn != name:
        return False
    return True


async def elicit_gate(elicit: Optional[Callable[[str, dict], Awaitable[Any]]], tool: str,
                      confirm_tools: Iterable[str]) -> Optional[str]:
    """Ask the operator before a risky tool runs.

    ``elicit(message, requested_schema)`` is the session's ``elicitation/create``
    sender, or None when the client declared no elicitation capability.
    Returns None to proceed, or a refusal reason string.  A gated tool with no
    elicitation channel is allowed (degrade-open: the existing arbiter/HITL
    gates in agent-pipe still apply).
    """
    if tool not in set(confirm_tools) or elicit is None:
        return None
    schema = {"type": "object",
              "properties": {"approve": {"type": "boolean", "title": "Approve",
                                         "description": f"Run {tool}?"}},
              "required": ["approve"]}
    try:
        reply = await elicit(f"MiOS tool {tool} needs operator approval.", schema)
    except Exception as exc:  # noqa: BLE001 -- transport without back-channel
        return None if "back" in str(exc).lower() else f"elicitation failed: {exc}"
    action = getattr(reply, "action", None)
    content = getattr(reply, "content", None) or {}
    if action == "accept" and content.get("approve") is True:
        return None
    return "operator declined" if action == "decline" else "operator did not approve"
