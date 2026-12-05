# AI-hint: Validates the publication window of a news request: whole dates, in order, not in the future.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/grounding.py, usr/lib/mios/agent-pipe/mios_pipe/lifecycle/verity.py
# AI-functions: _validate_requested_time_window
# AI-doc: usr/share/doc/mios/manual/context.md

from __future__ import annotations

import datetime


def _validate_requested_time_window(value, reference: dict):
    """Validate model-classified intent bounds; never replace invalid intent with defaults."""
    from zoneinfo import ZoneInfo
    if value is None:
        return None, ""
    if not isinstance(value, dict) or set(value) != {"start_date", "end_date", "timezone"}:
        return None, "The requested date interval is incomplete or malformed."
    try:
        start, end = value["start_date"], value["end_date"]
        if not isinstance(start, str) or not isinstance(end, str):
            raise ValueError("incomplete")
        first, last = datetime.date.fromisoformat(start), datetime.date.fromisoformat(end)
        if first.isoformat() != start or last.isoformat() != end:
            raise ValueError("noncanonical date")
        current = datetime.date.fromisoformat(reference["date"])
        timezone = value["timezone"]
        if timezone is None:
            timezone = reference.get("timezone")
        if timezone is not None:
            if not isinstance(timezone, str) or not timezone.strip():
                raise ValueError("invalid timezone")
            ZoneInfo(timezone)
    except (ValueError, TypeError, KeyError):
        return None, "The requested date interval or timezone could not be validated."
    if first > last:
        return None, "The requested date interval ends before it starts."
    if last > current:
        return None, "Future publication dates cannot be verified as completed news reports."
    return {"start_date": start, "end_date": end, "timezone": timezone}, ""
