# AI-hint: ROUTING layer extracted verbatim from server.py (refactor R2/mios_routing wave).
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import os
import re
from typing import Optional

log = None
_COMPOUND_ACTION_ALT = ""
_COMPOUND_CONNECTIVE_ALT = ""
_FASTPATH_VERBS = frozenset()
_LAUNCH_TRIGGERS = frozenset()
_LAUNCH_FILLERS = []
_LAUNCH_LEAD_WORDS = frozenset()
_LAUNCH_TRAIL_WORDS = frozenset()
_LAUNCH_FOLLOWUP_PHRASES: tuple = ()
_LAUNCH_RETRY_PHRASES: tuple = ()
_LAUNCH_FOLLOWUP_EXCLUDE_PHRASES: tuple = ()

_UNICODE_DASH_RE = re.compile(r"[\u2010\u2011\u2012\u2013\u2014\u2015\u2212\ufe58\ufe63\uff0d]")
_UNICODE_APOSTROPHE_RE = re.compile(r"[\u2018\u2019\u02bc]")
_UNICODE_QUOTE_RE = re.compile(r"[\u201c\u201d]")
_URI_TOKEN_RE = re.compile(r"[A-Za-z][A-Za-z0-9+.-]+:\S*")

def _normalize_span(span: str) -> str:
    s = _UNICODE_DASH_RE.sub("-", span).replace("\u00ad", "")
    s = _UNICODE_APOSTROPHE_RE.sub("'", s)
    return _UNICODE_QUOTE_RE.sub('"', s)

def _normalize_routing_text(text: str) -> str:
    if not text:
        return ""
    parts = []
    pos = 0
    for m in _URI_TOKEN_RE.finditer(text):
        if m.start() > pos:
            parts.append(_normalize_span(text[pos:m.start()]))
        parts.append(m.group(0))
        pos = m.end()
    if pos < len(text):
        parts.append(_normalize_span(text[pos:]))
    return " ".join("".join(parts).split())

def _normalize_phrase_list(phrases) -> tuple:
    if not phrases:
        return ()
    normed = {
        _normalize_routing_text(str(p)).lower().strip()
        for p in phrases
        if str(p).strip()
    }
    return tuple(sorted((p for p in normed if p), key=len, reverse=True))

def configure(*, logger=None, compound_action_alt=None, compound_connective_alt=None,
              fastpath_verbs=None,
              launch_triggers=None, launch_fillers=None, launch_lead_words=None,
              launch_trail_words=None, launch_followup_phrases=None,
              launch_retry_phrases=None, launch_followup_exclude_phrases=None) -> None:
    """Inject the server.py logger + the _VERB_CATALOG-derived fast-path verb
    sets / launch phrase frozensets the routing layer reads."""
    global log, _COMPOUND_ACTION_ALT, _COMPOUND_CONNECTIVE_ALT, _FASTPATH_VERBS, _LAUNCH_TRIGGERS
    global _LAUNCH_FILLERS, _LAUNCH_LEAD_WORDS, _LAUNCH_TRAIL_WORDS
    global _LAUNCH_FOLLOWUP_PHRASES, _LAUNCH_RETRY_PHRASES, _LAUNCH_FOLLOWUP_EXCLUDE_PHRASES
    if logger is not None:
        log = logger
    if compound_action_alt is not None:
        _COMPOUND_ACTION_ALT = compound_action_alt
    if compound_connective_alt is not None:
        _COMPOUND_CONNECTIVE_ALT = compound_connective_alt
    if fastpath_verbs is not None:
        _FASTPATH_VERBS = fastpath_verbs
    if launch_triggers is not None:
        _LAUNCH_TRIGGERS = launch_triggers
    if launch_fillers is not None:
        _LAUNCH_FILLERS = launch_fillers
    if launch_lead_words is not None:
        _LAUNCH_LEAD_WORDS = launch_lead_words
    if launch_trail_words is not None:
        _LAUNCH_TRAIL_WORDS = launch_trail_words
    if launch_followup_phrases is not None:
        _LAUNCH_FOLLOWUP_PHRASES = _normalize_phrase_list(launch_followup_phrases)
    if launch_retry_phrases is not None:
        _LAUNCH_RETRY_PHRASES = _normalize_phrase_list(launch_retry_phrases)
    if launch_followup_exclude_phrases is not None:
        _LAUNCH_FOLLOWUP_EXCLUDE_PHRASES = _normalize_phrase_list(launch_followup_exclude_phrases)

def _load_routing_domains() -> tuple[dict, bool]:
    try:
        import mios_db_config
        rt = mios_db_config.section(None, "routing")
        enable = str(rt.get("router_enable", "false")).lower() in {"true", "1", "yes", "on"}
        domains: dict = {}
        for dom, cfg in (rt.get("domains") or {}).items():
            if isinstance(cfg, dict):
                domains[str(dom)] = {"desc": str(cfg.get("desc", "")),
                                     "verbs": [str(v) for v in (cfg.get("verbs") or [])]}
        try:
            import psycopg
            from psycopg.rows import dict_row
            from mios_pipe.memory.pg import pg_config
            pcfg = pg_config()
            conn_str = (f"postgresql://{pcfg['user']}:{pcfg['password']}"
                        f"@{pcfg['host']}:{pcfg['port']}/{pcfg['dbname']}")
            with psycopg.connect(conn_str, connect_timeout=2) as conn:
                with conn.cursor(row_factory=dict_row) as cur:
                    cur.execute("SELECT domain, verb_name FROM domain_verb;")
                    db_domains = {}
                    for r in cur.fetchall():
                        db_domains.setdefault(r["domain"], []).append(r["verb_name"])
                    for dom, verbs in db_domains.items():
                        if dom in domains:
                            domains[dom]["verbs"] = verbs
                        else:
                            domains[dom] = {"desc": f"Database domain {dom}", "verbs": verbs}
        except Exception as db_err:
            if log is not None:
                log.debug("Database routing domains overlay failed (using TOML baseline): %s", db_err)

        return domains, enable
    except Exception as e:
        if log is not None:
            log.warning("routing domains load failed: %s", e)
        else:
            import sys
            print(f"routing domains load failed: {e}", file=sys.stderr)
        return {}, False

def _load_routing_phrases(key: str) -> list:
    """Load a deterministic-launch SSOT phrase list from mios.toml [routing].<key>,
    lowercased + de-duplicated, longest-first (so multi-word phrases strip before
    their substrings). NO hardcoded English in code -- the lists are SSOT data.
    FAIL-SAFE: any error -> []."""
    try:
        import mios_db_config
        rt = mios_db_config.section(None, "routing")
        return sorted(
            {str(p).lower().strip() for p in (rt.get(key) or []) if str(p).strip()},
            key=len, reverse=True)
    except Exception as e:
        if log is not None:
            log.warning("routing phrases load failed (%s): %s", key, e)
        else:
            import sys
            print(f"routing phrases load failed ({key}): {e}", file=sys.stderr)
        return []

def _load_launch_fillers() -> list:
    """Trailing courtesy/location phrases (SSOT mios.toml [routing].launch_filler_
    phrases) stripped from a deterministic launch target so 'open notepad for me'
    -> open_app(name='notepad') and 'open spotify on my desktop' -> name='spotify'
 (e2e: filler bled into the app name, and 'on my desktop'
    forced the launch into the LLM path which mis-classified it as discovery)."""
    return _load_routing_phrases("launch_filler_phrases")

def _deterministic_action_route(user_text: str) -> Optional[dict]:
    t = _normalize_routing_text(user_text)
    if not t or "?" in t:
        return None
    if _COMPOUND_ACTION_ALT and "pc_type" in _FASTPATH_VERBS:
        _Q = "\"'‘’“”"
        _av = r"(?:" + _COMPOUND_ACTION_ALT + r")"
        _typ = None
        _mq = re.match(
            r"^\s*(?:\w+\s+){0,2}?" + _av + r"\b[\s:.\-]*["
            + _Q + r"](.+?)[" + _Q + r"]", t, re.IGNORECASE)
        if _mq:
            _typ = _mq.group(1).strip()
        else:
            _mh = re.match(
                r"^\s*" + _av + r"\b[\s:.\-]+(.+?)\s+\b(?:into|in)\b\s+\S",
                t, re.IGNORECASE)
            if _mh:
                _typ = _mh.group(1).strip().strip(_Q).strip()
        if _typ:
            return {"intent": "dispatch", "tool": "pc_type",
                    "args": {"text": _typ}, "_deterministic": True}
    if not t or len(t) > 80:
        return None
    words = t.split()
    if len(words) < 2:
        return None
    head = words[0].lower().strip(".,:;!\"'")
    if head not in _LAUNCH_TRIGGERS or "open_app" not in _FASTPATH_VERBS:
        return None
    rest = " ".join(words[1:]).strip()
    rest = rest.rstrip(" .,!;:")
    _low = rest.lower()
    _changed = True
    while _changed and rest:
        _changed = False
        for _f in _LAUNCH_FILLERS:
            if _f and _low.endswith(_f):
                rest = rest[:len(rest) - len(_f)].rstrip(" ,.")
                _low = rest.lower()
                _changed = True
                break
    _rw = rest.split()
    while _rw and _rw[0].lower() in _LAUNCH_LEAD_WORDS:
        _rw.pop(0)
    while _rw and _rw[-1].lower() in _LAUNCH_TRAIL_WORDS:
        _rw.pop()
    rest = " ".join(_rw).strip()
    _low = rest.lower()
    if not rest or len(rest.split()) > 3:
        return None
    # A remaining location is an explicit target request, not part of an app
    # name. Let the schema-aware route resolve its runtime session argument.
    if re.search(r"\s+(?:on|in)\s+\S", rest, re.IGNORECASE):
        return None
    if _COMPOUND_CONNECTIVE_ALT and re.search(
            r"\b(?:" + _COMPOUND_CONNECTIVE_ALT + r")\b", _low):
        return None
    if _low.startswith(("http://", "https://", "file://",
                        "javascript:", "vbscript:", "data:")):
        return None
    if "://" in rest and not re.fullmatch(r"[A-Za-z][A-Za-z0-9+.-]*://\S+", rest):
        return None
    return {"intent": "dispatch", "tool": "open_app",
            "args": {"name": rest}, "_deterministic": True}

def _contains_bound_phrase(text: str, phrases: tuple) -> Optional[str]:
    for phrase in phrases:
        if not phrase:
            continue
        if re.search(r"(?<![a-z0-9])" + re.escape(phrase) + r"(?![a-z0-9])", text):
            return phrase
    return None

def match_launch_followup(user_text: str, last_attempt: Optional[dict]) -> Optional[dict]:
    """Match configured SSOT launch retry/follow-up phrases when a prior launch
    attempt exists in the session/chat."""
    if not isinstance(last_attempt, dict) or not user_text:
        return None
    norm_full = _normalize_routing_text(user_text).lower().strip()
    norm = norm_full.strip(" ?!.,;:\"'")
    if not norm or len(norm) > 120:
        return None
    if _LAUNCH_FOLLOWUP_EXCLUDE_PHRASES and _contains_bound_phrase(
        norm, _LAUNCH_FOLLOWUP_EXCLUDE_PHRASES
    ):
        return None
    words = norm.split()
    matched_retry = _contains_bound_phrase(norm, _LAUNCH_RETRY_PHRASES)
    if matched_retry and "?" not in norm_full:
        phrase_words = len(matched_retry.split())
        extra_words = len(words) - phrase_words
        max_extra = 2 if phrase_words == 1 else 3
        if extra_words <= max_extra:
            verb = str(last_attempt.get("verb") or "open_app").strip()
            target_args = dict(last_attempt.get("args") or {})
            target_name = str(
                last_attempt.get("target_name")
                or target_args.get("name")
                or target_args.get("app")
                or target_args.get("url")
                or ""
            ).strip()
            if target_name and not any(target_args.get(k) for k in ("name", "app", "url", "title")):
                target_args["name"] = target_name
            if target_args or target_name:
                if verb in _FASTPATH_VERBS:
                    return {
                        "intent": "dispatch",
                        "tool": verb,
                        "args": target_args,
                        "_deterministic": True,
                        "followup_kind": "retry",
                        "matched_phrase": matched_retry,
                        "last_attempt": dict(last_attempt),
                    }
                return {
                    "intent": "agent",
                    "followup_kind": "retry",
                    "matched_phrase": matched_retry,
                    "last_attempt": dict(last_attempt),
                }
    matched_followup = _contains_bound_phrase(norm, _LAUNCH_FOLLOWUP_PHRASES)
    if matched_followup and not _deterministic_action_route(user_text):
        phrase_words = len(matched_followup.split())
        extra_words = len(words) - phrase_words
        if len(words) <= 8 and extra_words <= 5:
            return {
                "intent": "agent",
                "followup_kind": "status",
                "matched_phrase": matched_followup,
                "last_attempt": dict(last_attempt),
            }
    return None
