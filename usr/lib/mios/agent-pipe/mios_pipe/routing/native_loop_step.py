# AI-hint: Pure answer-guard helpers split out of native_loop.py (punt test, anti-fabrication grounding); no module state, re-imported there under the same names.
# AI-doc: usr/share/doc/mios/manual/routing.md
# AI-related: ./native_loop.py

from __future__ import annotations

import logging
import os
import re

from mios_pipe.kernel.config import env_str

log = logging.getLogger("mios-agent-pipe")

def _is_punt(_out: str) -> bool:
    t = (_out or "").strip().lower()
    if not t:
        return True
    _markers = (
        "no specific", "no information", "no data", "not available",
        "provided context", "cannot provide", "i cannot", "unable to",
        "no relevant", "i do not have enough", "don't have enough",
        "would you like me to", "rephrase the search", "search again",
        "no direct information", "not present in the current context",
        "don't have access", "do not have access",
    )
    if not any(m in t for m in _markers):
        return False
    _facty = bool(re.search(r"\[\d+\]|\b20\d\d\b|\b\d{3,}\b", t)) or len(t) > 600
    return not _facty

_ANTIFAB_ENABLE = env_str(
    "MIOS_VERITY_ANTIFAB_ENABLE", "true").strip().lower() not in {"false", "0", "no", "off"}

def _antifab_min_entities() -> int:
    """Minimum candidate entities a section must carry before its grounding is
    judged; below this the signal is too thin to trust -> degrade-open. SSOT:
    [verity].antifab_min_entities -> MIOS_VERITY_ANTIFAB_MIN_ENTITIES (live)."""
    try:
        return int(env_str("MIOS_VERITY_ANTIFAB_MIN_ENTITIES", "").strip() or 3)
    except ValueError:  # malformed override -> fall back to the degrade-open default
        return 3

def _antifab_ground_min() -> float:
    """Minimum grounded fraction a judged section must clear to survive; below it
    the section's named entities are mostly absent from every fetched source ->
    fabricated. SSOT: [verity].antifab_ground_min -> MIOS_VERITY_ANTIFAB_GROUND_MIN."""
    try:
        return float(env_str("MIOS_VERITY_ANTIFAB_GROUND_MIN", "").strip() or 0.34)
    except ValueError:
        return 0.34

_RE_EVIDENCE_SENTINEL = re.compile(r'🤝[^\n]*output.*?(?=\n\n|\Z)', re.DOTALL)
_RE_SUCCESS_JSON = re.compile(
    r'\{[^{}]*"success"\s*:\s*true[^{}]*"tool"\s*:\s*"[^"]+"[^{}]*\}', re.DOTALL)

def _strip_synth_evidence(ans: str) -> str:
    """FAB-01 (synthesized answer): strip EVERY executor-evidence block. Verb
    membership is irrelevant -- a synthesized answer is prose, so any sentinel or
    success-JSON block is model-authored (e.g. a duplicate invented 'apps' block
    for an already-fired verb). Lossless for real answers: the sentinel never
    legitimately reaches synthesized prose."""
    _san = _RE_EVIDENCE_SENTINEL.sub("", ans)
    _san = _RE_SUCCESS_JSON.sub("", _san)
    return _san

def _real_tool_output(m2) -> dict:
    """verb-name -> REAL captured output, from the secondary loop's role:"tool"
    messages (the in-scope ground truth for what each verb actually returned)."""
    return {str(_mm.get("name")): str(_mm.get("content") or "")
            for _mm in (m2 or [])
            if isinstance(_mm, dict) and _mm.get("role") == "tool"}

def _keep_matching_success_json(ans: str, real_out: dict) -> str:
    """FAB-01 (raw-evidence path): the answer IS surfaced executor evidence, so a
    success-JSON block is legitimate ONLY if it byte-matches the real captured
    output for its verb in `real_out`; a non-matching one is fabricated -> drop.
    The sentinel form never appears on this path."""
    def _keep(_m):
        _blk = _m.group(0)
        _mv = re.search(r'"tool"\s*:\s*"([^"]+)"', _blk)
        _vn = _mv.group(1) if _mv else ""
        return _blk if (_vn and _blk.strip() in str(real_out.get(_vn) or "")) else ""
    return _RE_SUCCESS_JSON.sub(_keep, ans)

def _guard_fabricated_execution(ans, *, surfaced_raw_evidence, m2, enable):
    """FAB-01 guard body (extracted). SYNTHESIZED answer -> strip all evidence
    blocks; RAW-evidence answer -> keep only success-JSON matching real tool
    output. Degrade-OPEN: disabled / empty / error -> return `ans` byte-identical."""
    if not (ans and enable):
        return ans
    try:
        if not surfaced_raw_evidence:
            _san = _strip_synth_evidence(ans)
            if _san != ans:
                log.warning("native-loop: stripped executor-evidence block(s) from "
                            "synthesized answer (anti-fab)")
                return _san.strip()
            return ans
        _san = _keep_matching_success_json(ans, _real_tool_output(m2))
        if _san != ans:
            log.warning("native-loop: dropped success-JSON block not matching "
                        "captured tool output (anti-fab)")
            return _san.strip()
        return ans
    except Exception:  # noqa: BLE001 -- degrade-open
        return ans

def _norm(s: str) -> str:
    """Casefold + reduce to word chars for a language-neutral substring test."""
    return re.sub(r"\W+", " ", str(s or ""), flags=re.UNICODE).casefold()

def _entity_tokens(text: str) -> set:
    """Structural, UNICODE-aware candidate entities (Law 7: NO English word list).
    Bare registrable domains/hosts, digit-bearing tokens (years / versions /
    counts), and proper-noun-shaped word tokens (unicode upper-initial or all-caps).
    A caseless script (e.g. CJK) yields few/none -> callers see too-few entities
    and degrade-open rather than strip."""
    text = str(text or "")
    ents = set()
    for _m in re.findall(r"\b[\w-]+(?:\.[\w-]+)+\b", text):          # domains / hosts
        if re.search(r"\.[^\W\d_]{2,}$", _m, re.UNICODE):
            ents.add(_m)
    for _m in re.findall(r"\b\w*\d[\w.]*\b", text):                   # digit-bearing
        ents.add(_m)
    for _w in re.findall(r"[^\W\d_][\w'’-]*", text, re.UNICODE):      # word tokens
        if _w[:1].isupper() or _w.isupper():                         # proper-noun-ish
            ents.add(_w)
    return ents

def _ground_sections(ans, corpus, min_entities, ground_min):
    _nc = _norm(corpus)
    if not _nc.strip():
        return ans, False                       # no ground truth -> cannot verify
    _sections = re.split(r"(?m)\n\s*\n|^(?=[ \t]*#{1,6}\s)", ans)
    _kept, _stripped = [], False
    for _sec in _sections:
        if not _sec or not _sec.strip():
            continue
        _ents = _entity_tokens(_sec)
        if len(_ents) < min_entities:
            _kept.append(_sec.strip())          # too little signal -> keep
            continue
        _grounded = 0
        for _e in _ents:
            _ne = _norm(_e).strip()
            if _ne and _ne in _nc:
                _grounded += 1
        if (_grounded / len(_ents)) < ground_min:
            _stripped = True                    # mostly-ungrounded -> fabricated
            continue
        _kept.append(_sec.strip())
    if not _stripped:
        return ans, False
    return "\n\n".join(_kept).strip(), True

def _guard_entity_grounding(ans, corpus, *, gate, enable, min_entities, ground_min,
                            note):
    """FAB-02 guard body (extracted). Degrade-OPEN: disabled / ungated / empty
    corpus / nothing stripped / error -> return `ans` unchanged. When it strips a
    fabricated section it keeps the grounded sections and appends `note` (a
    user-facing honest line -- output prose, NOT a decision gate)."""
    if not (ans and enable and gate):
        return ans
    try:
        _out, _stripped = _ground_sections(ans, corpus, min_entities, ground_min)
        if _stripped and _out.strip():
            log.warning("native-loop: stripped ungrounded section(s) from web/news "
                        "answer (anti-fab per-section grounding)")
            return _out.rstrip() + "\n\n" + note
        return ans
    except Exception:  # noqa: BLE001 -- degrade-open
        return ans
