# AI-hint: Pure A2A payload negotiation -- reasoning-profile AgentCard metadata and the compact semantic-frame delegation payload, with text fallback for legacy peers.
# AI-related: mios_pipe/federation/a2a.py, mios_pipe/federation/a2a_client.py, usr/share/mios/ai/v1/agent-card.schema.json, test_mios_a2a_payload.py
# AI-doc: usr/share/doc/mios/manual/federation.md
"""Identity-aware delegation and progressive payload negotiation for A2A.

Two AgentCard extensions (``capabilities.extensions[]``, the A2A v1.0 extension
point) carry everything a delegator needs before it sends the first byte:

* the **reasoning profile** -- how the published agent reasons (effort, answer
  style, output/context budgets), so a delegator can shape a request to the
  identity it is talking to;
* the **semantic frame** -- a compact, short-keyed JSON delegation payload that
  replaces prose framing between two peers that both declare it.

Negotiation is progressive: a peer that does not declare the semantic-frame
extension (a legacy or third-party endpoint) is addressed in plain ``text/plain``
exactly as before, and a peer that declared it but rejects a frame is downgraded
to text for the rest of its probe lifetime. This module is pure (no I/O, no
server state) so both halves of the federation surface share one definition.
"""

from __future__ import annotations

import math
from typing import Any, Optional

FORMAT_TEXT = "text"
FORMAT_SEMANTIC_FRAME = "semantic-frame"

TEXT_MEDIA_TYPE = "text/plain"
SEMANTIC_FRAME_MEDIA_TYPE = "application/vnd.mios.semantic-frame+json"
SEMANTIC_FRAME_VERSION = 1
SEMANTIC_FRAME_EXTENSION_URI = "urn:mios:a2a:ext:semantic-frame:v1"
REASONING_PROFILE_EXTENSION_URI = "urn:mios:a2a:ext:reasoning-profile:v1"

FRAME_KIND_REQUEST = "req"
FRAME_KIND_RESULT = "res"
FRAME_STATUS_OK = "ok"
FRAME_STATUS_ERROR = "err"

REASONING_EFFORTS = ("minimal", "low", "medium", "high")
REASONING_STYLES = ("concise", "balanced", "detailed")
_DEFAULT_EFFORT = "medium"
_DEFAULT_STYLE = "balanced"

# A frame is delegation framing, not a bulk-transfer channel: anything larger
# than this is refused on decode so a hostile peer cannot smuggle an unbounded
# structure past the text-size expectations of the chat path.
_FRAME_MAX_LIST = 64
_FRAME_MAX_CONTEXT_KEYS = 64

# JSON-RPC / HTTP outcomes that mean "the peer could not take this payload
# shape" (as opposed to an auth, principal or backend failure, where resending
# the same request as text would fail identically).
FALLBACK_RPC_CODES = frozenset({-32602})
FALLBACK_HTTP_STATUS = frozenset({400, 415, 422})


def _as_bool(val: Any, default: bool = False) -> bool:
    if isinstance(val, bool):
        return val
    if val is None:
        return default
    s = str(val).strip().lower()
    if s in {"1", "true", "yes", "on"}:
        return True
    if s in {"0", "false", "no", "off", ""}:
        return False
    return default


def _as_nonneg_int(val: Any) -> int:
    if isinstance(val, bool):
        return 0
    try:
        n = int(str(val).strip())
    except (TypeError, ValueError):
        return 0
    return n if n > 0 else 0


def _as_nonneg_float(val: Any) -> float:
    if isinstance(val, bool):
        return 0.0
    try:
        n = float(val)
    except (TypeError, ValueError):
        return 0.0
    return n if math.isfinite(n) and n > 0 else 0.0


def _profile_capabilities(val: Any) -> list[str]:
    if not isinstance(val, (list, tuple)):
        return []
    out = []
    for item in val[:64]:
        if not isinstance(item, str):
            continue
        token = item.strip().lower()
        if (token and len(token) <= 64
                and all(c.isalnum() or c in "._:-" for c in token)
                and token not in out):
            out.append(token)
    return out


def build_reasoning_profile(cfg: Any) -> dict:
    """Normalise a reasoning profile to its published shape. Unknown effort /
    style tokens fall back to the defaults, budgets that are unset or invalid
    are OMITTED (never published as 0), and unknown keys are dropped -- the same
    function sanitises the local SSOT values on publish and a peer's card on
    read, so neither side can inject an out-of-vocabulary profile."""
    c = cfg if isinstance(cfg, dict) else {}
    effort = str(c.get("effort") or "").strip().lower()
    style = str(c.get("style") or "").strip().lower()
    out: dict = {
        "effort": effort if effort in REASONING_EFFORTS else _DEFAULT_EFFORT,
        "style": style if style in REASONING_STYLES else _DEFAULT_STYLE,
    }
    for src, dst in (("maxOutputTokens", "maxOutputTokens"),
                     ("max_output_tokens", "maxOutputTokens"),
                     ("contextWindow", "contextWindow"),
                     ("context_window", "contextWindow")):
        n = _as_nonneg_int(c.get(src))
        if n and dst not in out:
            out[dst] = n
    tier = str(c.get("modelTier") or c.get("model_tier") or "").strip().lower()
    if tier in {"light", "standard", "heavy", "adaptive"}:
        out["modelTier"] = tier
    cost = _as_nonneg_float(c.get("costHint", c.get("cost_hint")))
    if cost:
        out["costHint"] = cost
    capabilities = _profile_capabilities(c.get("capabilities"))
    if capabilities:
        out["capabilities"] = capabilities
    return out


def card_extensions(profile: Any, *, semantic_frame: bool) -> list:
    """The ``capabilities.extensions[]`` entries this node publishes. The
    reasoning profile is always declared; the semantic-frame extension only when
    the operator has it enabled, so its absence IS the legacy/text signal."""
    exts = [{
        "uri": REASONING_PROFILE_EXTENSION_URI,
        "description": "Attested reasoning, model-tier, cost and capability "
                       "metadata for identity-aware delegation.",
        "required": False,
        "params": build_reasoning_profile(profile),
    }]
    if semantic_frame:
        exts.append({
            "uri": SEMANTIC_FRAME_EXTENSION_URI,
            "description": "Compact semantic-frame JSON delegation payload; "
                           "text/plain remains accepted.",
            "required": False,
            "params": {"mediaType": SEMANTIC_FRAME_MEDIA_TYPE,
                       "version": SEMANTIC_FRAME_VERSION},
        })
    return exts


def _card_extension(card: Any, uri: str) -> Optional[dict]:
    if not isinstance(card, dict):
        return None
    caps = card.get("capabilities")
    if not isinstance(caps, dict):
        return None
    exts = caps.get("extensions")
    if not isinstance(exts, list):
        return None
    for e in exts:
        if isinstance(e, dict) and str(e.get("uri") or "") == uri:
            return e
    return None


def peer_reasoning_profile(card: Any) -> Optional[dict]:
    """A peer's declared reasoning profile (sanitised), or None when its card
    does not declare one -- a legacy peer has no profile, not a default one."""
    ext = _card_extension(card, REASONING_PROFILE_EXTENSION_URI)
    if ext is None or not isinstance(ext.get("params"), dict):
        return None
    return build_reasoning_profile(ext["params"])


def peer_identity_profile(card: Any, *, attested: bool) -> Optional[dict]:
    """Return trust metadata only when the whole AgentCard signature verified.
    An unsigned card may still negotiate text, but cannot set routing policy."""
    if not attested or not isinstance(card, dict):
        return None
    x_mios = card.get("x-mios")
    identity = x_mios.get("identity") if isinstance(x_mios, dict) else None
    if not isinstance(identity, dict):
        return None
    trust_domain = identity.get("trust_domain")
    if not isinstance(trust_domain, str) or not trust_domain.strip():
        return None
    max_permission = identity.get("max_permission")
    if not isinstance(max_permission, str) or not max_permission.strip():
        return None
    data = identity.get("data_handling")
    data = data if isinstance(data, dict) else {}
    classification = data.get("classification")
    scopes = _profile_capabilities(identity.get("capability_scopes"))
    return {
        "trust_domain": trust_domain.strip()[:253],
        "max_permission": max_permission.strip()[:32],
        "capability_scopes": scopes,
        "data_handling": {
            "classification": (classification.strip()[:64]
                               if isinstance(classification, str) else ""),
            "regions": _profile_capabilities(data.get("regions")),
            "subprocessors": _profile_capabilities(data.get("subprocessors")),
        },
    }


def peer_formats(card: Any) -> list:
    """Payload formats a peer's card declares, best first. ``text`` is always
    present: it is the one format every A2A endpoint accepts."""
    out = []
    ext = _card_extension(card, SEMANTIC_FRAME_EXTENSION_URI)
    if ext is not None:
        params = ext.get("params") if isinstance(ext.get("params"), dict) else {}
        media = str(params.get("mediaType") or SEMANTIC_FRAME_MEDIA_TYPE)
        version = params.get("version", SEMANTIC_FRAME_VERSION)
        if media == SEMANTIC_FRAME_MEDIA_TYPE and version == SEMANTIC_FRAME_VERSION:
            out.append(FORMAT_SEMANTIC_FRAME)
    out.append(FORMAT_TEXT)
    return out


def negotiate(card: Any, *, enabled: bool) -> str:
    """Pick the payload format for one peer: the semantic frame only when THIS
    node has it enabled AND the peer's card declares a compatible version of the
    extension; plain text in every other case (legacy peer, cardless peer,
    version mismatch, malformed card, local opt-out)."""
    if enabled and FORMAT_SEMANTIC_FRAME in peer_formats(card):
        return FORMAT_SEMANTIC_FRAME
    return FORMAT_TEXT


def _clean_str_list(val: Any) -> list:
    if not isinstance(val, (list, tuple)):
        return []
    return [str(v).strip() for v in val if str(v or "").strip()]


def request_frame(goal: str, *, intent: str = "", constraints: Any = None,
                  context: Any = None, max_tokens: Any = None,
                  effort: str = "") -> dict:
    """Build a request frame. Short keys, empties omitted: ``v`` version, ``k``
    kind, ``g`` goal, ``i`` intent, ``c`` constraints, ``x`` context refs, ``o``
    output expectations (``max_tokens`` / ``effort``)."""
    frame: dict = {"v": SEMANTIC_FRAME_VERSION, "k": FRAME_KIND_REQUEST,
                   "g": str(goal or "")}
    if str(intent or "").strip():
        frame["i"] = str(intent).strip()
    cons = _clean_str_list(constraints)
    if cons:
        frame["c"] = cons
    if isinstance(context, dict) and context:
        frame["x"] = {str(k): v for k, v in context.items()}
    out: dict = {}
    n = _as_nonneg_int(max_tokens)
    if n:
        out["max_tokens"] = n
    eff = str(effort or "").strip().lower()
    if eff in REASONING_EFFORTS:
        out["effort"] = eff
    if out:
        frame["o"] = out
    return frame


def result_frame(text: str, *, ok: bool = True) -> dict:
    """Build a result frame: ``r`` the answer, ``s`` ok|err."""
    return {"v": SEMANTIC_FRAME_VERSION, "k": FRAME_KIND_RESULT,
            "s": FRAME_STATUS_OK if ok else FRAME_STATUS_ERROR,
            "r": str(text or "")}


def validate_frame(frame: Any) -> "tuple[bool, str]":
    """(ok, reason) for a decoded frame. Strict on the envelope (version, kind,
    the kind's body key) and bounded on the optional members."""
    if not isinstance(frame, dict):
        return False, "frame is not an object"
    if frame.get("v") != SEMANTIC_FRAME_VERSION or isinstance(frame.get("v"), bool):
        return False, f"unsupported frame version: {frame.get('v')!r}"
    kind = frame.get("k")
    if kind == FRAME_KIND_REQUEST:
        if not isinstance(frame.get("g"), str) or not frame["g"].strip():
            return False, "request frame has no goal"
    elif kind == FRAME_KIND_RESULT:
        if not isinstance(frame.get("r"), str):
            return False, "result frame has no result text"
        if frame.get("s", FRAME_STATUS_OK) not in (FRAME_STATUS_OK, FRAME_STATUS_ERROR):
            return False, "result frame has an unknown status"
    else:
        return False, f"unknown frame kind: {kind!r}"
    if "i" in frame and not isinstance(frame["i"], str):
        return False, "frame intent is not a string"
    if "c" in frame:
        c = frame["c"]
        if (not isinstance(c, list) or len(c) > _FRAME_MAX_LIST
                or not all(isinstance(v, str) for v in c)):
            return False, "frame constraints are not a bounded string list"
    if "x" in frame:
        x = frame["x"]
        if not isinstance(x, dict) or len(x) > _FRAME_MAX_CONTEXT_KEYS:
            return False, "frame context is not a bounded object"
    if "o" in frame and not isinstance(frame["o"], dict):
        return False, "frame output expectations are not an object"
    return True, ""


def frame_part(frame: dict) -> dict:
    """An A2A v1.0 data Part carrying a frame (Parts are discriminated by the
    member present -- ``data`` -- plus the frame media type)."""
    return {"data": frame, "mediaType": SEMANTIC_FRAME_MEDIA_TYPE}


def frame_from_part(part: Any) -> Optional[dict]:
    """The valid frame a Part carries, or None. Only a ``data`` Part tagged with
    the frame media type counts; any other Part (text, file, foreign data, a
    frame that fails validation) is not a frame."""
    if not isinstance(part, dict):
        return None
    if str(part.get("mediaType") or "") != SEMANTIC_FRAME_MEDIA_TYPE:
        return None
    frame = part.get("data")
    ok, _ = validate_frame(frame)
    return frame if ok else None


def render_frame(frame: Any) -> str:
    """Deterministic plain-text rendering of a frame: what the chat backend is
    given and what a delegation principal signs. A goal-only request frame
    renders to exactly its goal, so a frame and its text fallback sign and
    dispatch identically."""
    ok, _ = validate_frame(frame)
    if not ok:
        return ""
    if frame["k"] == FRAME_KIND_RESULT:
        return frame["r"]
    lines = [frame["g"].strip()]
    intent = str(frame.get("i") or "").strip()
    if intent:
        lines.append(f"Intent: {intent}")
    cons = _clean_str_list(frame.get("c"))
    if cons:
        lines.append("Constraints:")
        lines.extend(f"- {c}" for c in cons)
    ctx = frame.get("x")
    if isinstance(ctx, dict) and ctx:
        lines.append("Context:")
        lines.extend(f"- {k}: {ctx[k]}" for k in sorted(ctx, key=str))
    return "\n".join(lines)


def frame_max_tokens(frame: Any, ceiling: Any = 0) -> int:
    """The output-token budget a request frame asks for, clamped to this node's
    own published ceiling (0 = no ceiling). 0 means "no budget requested"."""
    if not isinstance(frame, dict) or not isinstance(frame.get("o"), dict):
        return 0
    n = _as_nonneg_int(frame["o"].get("max_tokens"))
    cap = _as_nonneg_int(ceiling)
    if n and cap:
        return min(n, cap)
    return n


def accepts_frame(configuration: Any) -> bool:
    """True when a SendMessage ``configuration.acceptedOutputModes`` lists the
    frame media type -- the caller's explicit opt-in to a frame reply."""
    if not isinstance(configuration, dict):
        return False
    modes = configuration.get("acceptedOutputModes")
    if not isinstance(modes, list):
        return False
    return SEMANTIC_FRAME_MEDIA_TYPE in [str(m) for m in modes]


def frame_configuration() -> dict:
    """The SendMessage configuration a frame-capable sender attaches: frame
    reply preferred, text still accepted."""
    return {"acceptedOutputModes": [SEMANTIC_FRAME_MEDIA_TYPE, TEXT_MEDIA_TYPE]}


def should_fallback(*, rpc_code: Any = None, http_status: Any = None) -> bool:
    """True when a failed frame send should be retried as plain text."""
    if http_status is not None and http_status in FALLBACK_HTTP_STATUS:
        return True
    return rpc_code is not None and rpc_code in FALLBACK_RPC_CODES
