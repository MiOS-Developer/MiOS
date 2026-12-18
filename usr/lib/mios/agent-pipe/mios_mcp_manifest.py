#!/usr/bin/env python3
# AI-hint: Typed pydantic wire models for a remote MCP tools/list manifest; malformed entries are rejected, not parsed.
# AI-related: mios_mcp, mios_mcp_schema
"""Boundary types for MCP tool discovery.

A remote MCP server advertises its tools as untyped JSON. This module validates
one advertised tool at the boundary so the inventory builder keeps only shapes it
can rely on. A rejection is a boolean, never an exception: discovery degrades
open to "tools-list-failed" for that server and the rest of the fleet keeps
working.
"""
from __future__ import annotations

from typing import Any, Dict, Optional

from pydantic import BaseModel, ConfigDict, StrictStr, ValidationError, field_validator


class McpToolManifest(BaseModel):
    """One tool entry from a remote `tools/list` result."""

    model_config = ConfigDict(extra="allow")

    name: StrictStr
    description: Optional[StrictStr] = None
    inputSchema: Dict[str, Any]
    outputSchema: Optional[Dict[str, Any]] = None

    @field_validator("name")
    @classmethod
    def _name_is_clean(cls, value: str) -> str:
        if not value or value != value.strip():
            raise ValueError("tool name must be non-empty and unpadded")
        return value


def validate_tool_manifest(raw: object) -> Optional[McpToolManifest]:
    """Return the typed tool, or None when the advertisement is malformed."""
    if not isinstance(raw, dict):
        return None
    try:
        return McpToolManifest.model_validate(raw)
    except ValidationError:
        return None
