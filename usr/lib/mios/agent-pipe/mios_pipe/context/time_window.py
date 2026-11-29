# AI-hint: Requested publication window (news freshness intent) for the refiner: the prompt and JSON schema the classifier fills, validation of the model's bounds, and the narrow today/yesterday/tomorrow resolution. Moved verbatim out of context/grounding.py, which re-exports every name.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/grounding.py, usr/lib/mios/agent-pipe/mios_pipe/routing/refine.py, usr/lib/mios/agent-pipe/mios_pipe/lifecycle/verity.py, usr/lib/mios/agent-pipe/test_mios_refine.py
# AI-functions: _validate_requested_time_window, _temporal_reference_prompt, _refine_requested_time_window
# AI-doc: usr/share/doc/mios/manual/context.md

from __future__ import annotations

import datetime
import re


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


_REQUESTED_TIME_WINDOW_PROMPT = (
    "REQUESTED PUBLICATION WINDOW:\n"
    "Emit requested_time_window=null only when the user has not specified a publication/news-freshness interval.\n"
    "Otherwise emit {\"start_date\":\"YYYY-MM-DD\",\"end_date\":\"YYYY-MM-DD\",\"timezone\":\"IANA zone or null\"}.\n"
    "Bounds are inclusive calendar dates. Resolve relative periods against CURRENT_DATE and CURRENT_TIMEZONE\n"
    "from this request, including calendar-day, weekly and explicitly historical intervals; do not substitute\n"
    "the operator's default month filter or the date of retrieved material. A request for the current day\n"
    "has identical start/end dates equal to CURRENT_DATE. Keep historical bounds in their requested year.\n"
    "Use the caller timezone unless the user explicitly requests a different one; null means the existing\n"
    "caller/local timezone. If a requested interval cannot be resolved, emit an object with null unresolved\n"
    "bounds rather than null for the entire field. Never invent missing bounds or a timezone.\n"
    "These are publication/freshness bounds; an event date, article modification date or retrieval timestamp\n"
    "does not establish publication date. This is intent classification, not verification that news occurred.\n"
)


_REQUESTED_TIME_WINDOW_SCHEMA = {'type': ['object', 'null'],
 'additionalProperties': False,
 'description': 'Requested publication freshness interval; null only when unspecified.',
 'properties': {'start_date': {'type': ['string', 'null']},
                'end_date': {'type': ['string', 'null']},
                'timezone': {'type': ['string', 'null']}},
 'required': ['start_date', 'end_date', 'timezone']}


def _temporal_reference_prompt(reference):
    return ("\nCURRENT_DATE: " + reference["date"]
            + "\nCURRENT_TIMEZONE: " + str(reference["timezone"] or "local"))


def _refine_requested_time_window(parsed, reference, user_text=""):
    value = parsed.get("requested_time_window")
    window, error = _validate_requested_time_window(value, reference)
    if parsed.get("news") and value is None:
        # A nullable model field is not evidence that the original request
        # omitted a date. Resolve only unambiguous relative calendar days here;
        # richer intervals remain the classifier's validated responsibility.
        text = str(user_text or "")
        days = re.findall(r"\b(today|yesterday|tomorrow)\b", text, re.I)
        competing = re.search(
            r"\b(?:week|month|year|hour|minute|days?|before|after|since|until|between|"
            r"except|not|excluding|timezone|UTC|GMT)\b|\d|[A-Za-z_]+/[A-Za-z_]+",
            text, re.I)
        if days and not competing:
            try:
                current = datetime.date.fromisoformat(reference["date"])
                offsets = {"today": datetime.timedelta(), "yesterday": -datetime.timedelta(days=1),
                           "tomorrow": datetime.timedelta(days=1)}
                dates = [current + offsets[day.lower()] for day in days]
                window, error = _validate_requested_time_window({
                    "start_date": min(dates).isoformat(), "end_date": max(dates).isoformat(),
                    "timezone": reference.get("timezone")}, reference)
            except (ValueError, TypeError, KeyError):
                error = "The request's relative date could not be resolved against the caller clock."
        elif days:
            error = "The requested publication interval was not resolved; it includes additional date constraints."
        elif "requested_time_window" not in parsed:
            error = "The news refiner did not return date-window metadata."
    parsed["requested_time_window"] = window
    if error:
        parsed["_requested_time_window_error"] = error
