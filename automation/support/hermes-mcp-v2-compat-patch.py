#!/usr/bin/env python3
# AI-hint: Makes Hermes' MCP client work with the mcp 2.x library phase 72 installs: mcp 2.x names model fields in snake_case (is_error, input_schema, mime_type) where Hermes reads the 1.x camelCase names, so every MCP tool call failed and every MCP tool lost its parameter schema.
# AI-related: automation/72-hermes-agent.sh, /usr/lib/mios/agents/hermes-agent/tools/mcp_tool.py, usr/libexec/mios/test_mios_hermes_surface.py
# AI-functions: patch, main
"""Append a camelCase read alias for every aliased mcp.types field to Hermes' tools/mcp_tool.py.

Idempotent (marker MIOS-PATCH: mcp-v2-compat). With mcp 1.x the names already exist
and nothing is added. Usage: hermes-mcp-v2-compat-patch.py <hermes-agent source tree>
"""
from __future__ import annotations

import sys
from pathlib import Path

MARKER = "MIOS-PATCH: mcp-v2-compat"
BLOCK = '''

def _mios_mcp_camel_aliases():  # MIOS-PATCH: mcp-v2-compat
    """mcp 2.x names its model fields in snake_case (is_error, input_schema, mime_type); this
    module reads the mcp 1.x camelCase names. Give each mcp.types model a read-only camelCase
    property per aliased field, so result.isError and getattr(tool, "inputSchema") work on both."""
    try:
        import mcp.types as types
        from pydantic import BaseModel
    except ImportError:
        return
    for model in vars(types).values():
        if not (isinstance(model, type) and issubclass(model, BaseModel)):
            continue
        for name, field in model.model_fields.items():
            alias = field.alias
            if alias and alias != name and alias.isidentifier() and not alias.startswith("_") \\
                    and not hasattr(model, alias):
                setattr(model, alias, property(lambda self, _field=name: getattr(self, _field)))


_mios_mcp_camel_aliases()
'''


def patch(root: Path) -> int:
    path = root / "tools" / "mcp_tool.py"
    try:
        src = path.read_text(encoding="utf-8")
    except OSError as error:
        print(f"[mcp-v2-compat-patch] cannot read {path}: {error}")
        return 1
    if MARKER in src:
        print(f"[mcp-v2-compat-patch] already patched: {path}")
        return 0
    path.write_text(src.rstrip("\n") + "\n" + BLOCK, encoding="utf-8")
    print(f"[mcp-v2-compat-patch] patched {path}")
    return 0


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: hermes-mcp-v2-compat-patch.py <hermes-agent source tree>")
        return 2
    return patch(Path(sys.argv[1]))


if __name__ == "__main__":
    sys.exit(main())
