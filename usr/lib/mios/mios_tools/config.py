# AI-hint: config.load_typed() -- the typed accessor over the layered mios.toml; raw load_merged() stays the fallback.
# AI-related: usr/lib/mios/mios_tools/models.py, usr/lib/mios/mios_toml.py
# AI-functions: load_typed, from_dict, try_typed, typed_ports, secret_key_names
"""Typed loader. Raises pydantic.ValidationError on any shape or type error."""

from __future__ import annotations

from typing import Any, Dict, List, Optional

import os
import sys

_LIB = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if _LIB not in sys.path:
    sys.path.insert(0, _LIB)


def from_dict(data: Dict[str, Any]) -> Any:
    """Validate an already-merged mapping (strict: raises on malformed input)."""
    from mios_tools.models import MiosConfig  # lazy: callers catch ImportError
    return MiosConfig.model_validate(data)


def load_typed(layers: Optional[Any] = None) -> Any:
    """Deserialize the merged vendor<host<user overlay into MiosConfig."""
    import mios_toml
    merged: Dict[str, Any] = mios_toml.load_merged(layers)  # type: ignore[no-untyped-call]
    return from_dict(merged)


def try_typed(data: Dict[str, Any]) -> Any:
    """MiosConfig for `data`, or None when pydantic is absent (raw-dict fallback).
    Validation errors still raise: a bad SSOT must not degrade to defaults."""
    try:
        return from_dict(data)
    except ImportError:
        return None


def typed_ports(data: Dict[str, Any]) -> Dict[str, int]:
    """{key: int} of [ports] validated as ports; {} when the table is absent.
    A malformed table raises. Without pydantic, falls back to the raw scalar keys."""
    raw = data.get("ports") or {}
    try:
        from mios_tools.models import Ports
    except ImportError:
        return {k: v for k, v in raw.items() if isinstance(v, int)}
    return Ports.model_validate(raw).as_dict() if raw else {}


def secret_key_names(data: Dict[str, Any]) -> List[str]:
    """[security.secret_keys].keys, typed (list[str]); [] when absent."""
    sec = data.get("security")
    if not isinstance(sec, dict) or not sec.get("secret_keys"):
        return []
    try:
        from mios_tools.models import SecretKeys
    except ImportError:
        return [k for k in (sec["secret_keys"].get("keys") or []) if isinstance(k, str)]
    return list(SecretKeys.model_validate(sec["secret_keys"]).keys)
