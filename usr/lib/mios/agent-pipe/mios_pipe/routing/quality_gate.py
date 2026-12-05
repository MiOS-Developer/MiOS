# AI-hint: Pure deterministic quality gate producer for smartroute escalation decisions.
# AI-related: mios_pipe/routing/smartroute.py, mios_pipe/routing/native_loop.py, mios_pipe/routing/lanes_resolver.py, test_mios_slo.py
"""Pure deterministic quality gate for local lane output evaluation."""

from __future__ import annotations

import json
import logging
from typing import Any, Dict, Optional, Tuple

log = logging.getLogger("mios-agent-pipe")

_DEFAULT_MIN_LENGTH = 5
_DEFAULT_CHECK_EMPTY = True
_DEFAULT_CHECK_JSON = True

def _load_quality_config() -> Dict[str, Any]:
    """Load [agent_pipe.quality] settings from mios_db_config resolver if available."""
    try:
        import mios_db_config
        sec = mios_db_config.section(None, "agent_pipe.quality")
        if isinstance(sec, dict) and sec:
            return sec
        sec_get = mios_db_config.get("agent_pipe", "quality", {})
        if isinstance(sec_get, dict) and sec_get:
            return sec_get
    except Exception:
        pass
    return {}

def evaluate_quality(output: str, config: Optional[Dict[str, Any]] = None) -> Tuple[bool, str]:
    try:
        cfg = config if config is not None else _load_quality_config()
        min_length = int(cfg.get("min_length", _DEFAULT_MIN_LENGTH))
        check_empty = bool(cfg.get("check_empty", _DEFAULT_CHECK_EMPTY))
        check_json = bool(cfg.get("check_json", _DEFAULT_CHECK_JSON))

        text = output or ""
        stripped = text.strip()

        if check_empty and not stripped:
            return False, "empty_output"

        if len(stripped) < min_length:
            return False, "below_min_length"

        if check_json and (stripped.startswith("{") or stripped.startswith("[")):
            try:
                json.loads(stripped)
            except ValueError:
                try:
                    from mios_pipe.utils.jsonsalvage import salvage_json
                    salvaged = salvage_json(stripped)
                    if salvaged is None:
                        return False, "malformed_json"
                except Exception:
                    return False, "malformed_json"

        return True, "quality_ok"
    except Exception as e:
        log.warning("quality_gate evaluation failed open: %s", e)
        return True, "degrade_open"
