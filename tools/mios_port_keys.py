# AI-hint: Derives the numeric [ports] keys that the service-url gate (tools/check-runtime.py) counts.
# AI-related: tools/check-runtime.py, usr/share/mios/mios.toml
# AI-functions: port_keys
"""Numeric [ports] keys of a parsed mios.toml. stack_id is an offset, not a port."""
from __future__ import annotations


def port_keys(data: dict) -> set:
    ports = data.get("ports") or {}
    return {k for k, v in ports.items() if isinstance(v, int) and k != "stack_id"}
