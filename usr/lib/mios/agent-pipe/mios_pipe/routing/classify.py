# AI-hint: Layer-1 micro-LLM CLASSIFIER cluster, extracted verbatim from server.py
# AI-related: server.py, mios_config.py, mios_jsonsalvage.py, mios_chat.py, mios_refine.py
# AI-functions: classify_intent, _route_domain, configure
"""Layer-1 micro-LLM classifiers (classify_intent + _route_domain), from server.py."""

from __future__ import annotations

from mios_lanes_resolver import _leading_card, _pick_inference_backend, _inference_headers

import asyncio
import json
import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import re
import logging
from typing import Optional

import httpx

from mios_config import (
    ROUTER_ENABLED,
    ROUTER_MODEL,
    ROUTER_ENDPOINT,
    ROUTER_TIMEOUT_S,
    PREFILTER_CLASSIFY_TIMEOUT_S,
    PREFILTER_CLASSIFY_INPUT_CHARS,
    PREFILTER_CONVERSATIONAL_BYPASS_MODE,
    ROUTER_MAX_TOKENS,
    _ROUTER_SYSTEM,
    PLANNER_ENDPOINT,
    PLANNER_TIMEOUT_S,
)
from mios_jsonsalvage import loads_lenient as _loads_lenient
from mios_pipe.routing.router import BYPASS_OFF, BYPASS_REASON

log = logging.getLogger("mios-agent-pipe")

_VERB_CATALOG: dict = {}
_ROUTING_DOMAINS: dict = {}
_ROUTING_ENABLE: bool = False
_db_create = None
_db_post = None
_db_fire = None

def configure(*, verb_catalog=None, routing_domains=None, routing_enable=None,
              db_create=None, db_post=None, db_fire=None) -> None:
    """Inject the server-owned hot globals + event-DB helpers. One-way boundary:
    mios_classify never imports server. routing_enable may legitimately be False, so
    each field is gated on ``is not None`` (not truthiness)."""
    global _VERB_CATALOG, _ROUTING_DOMAINS, _ROUTING_ENABLE
    global _db_create, _db_post, _db_fire
    if verb_catalog is not None:
        _VERB_CATALOG = verb_catalog
    if routing_domains is not None:
        _ROUTING_DOMAINS = routing_domains
    if routing_enable is not None:
        _ROUTING_ENABLE = routing_enable
    if db_create is not None:
        _db_create = db_create
    if db_post is not None:
        _db_post = db_post
    if db_fire is not None:
        _db_fire = db_fire

async def classify_intent(user_text: str) -> Optional[dict]:
    """NOT on the live request path (the refine pass + mios_pipe.routing.router
    decide chat-vs-agent; see router.Router.route). Kept for the legacy server
    import. Call the micro-LLM router. Returns the parsed verdict dict
    or None to fall through to backend proxy. Best-effort: any error
    falls through cleanly."""
    if not ROUTER_ENABLED or not user_text or not user_text.strip():
        return None
    payload = {
        "model": ROUTER_MODEL,
        "messages": [
            {"role": "system", "content": _ROUTER_SYSTEM},
            {"role": "user",
             "content": user_text[:PREFILTER_CLASSIFY_INPUT_CHARS]},
        ],
        "temperature": 0.0,
        "max_tokens": ROUTER_MAX_TOKENS,
        "response_format": {"type": "json_object"},
        "stream": False,
    }
    if env_str("MIOS_ROUTER_STRUCTURED", "true").strip().lower() not in {
            "0", "false", "no", "off"}:
        payload["response_format"] = {"type": "json_schema", "json_schema": {
            "name": "mios_route", "strict": True, "schema": {
                "type": "object", "additionalProperties": False,
                "properties": {
                    "action": {"type": "string",
                               "enum": ["dispatch", "chat", "agent"]},
                    "tool": {"type": ["string", "null"],
                             "enum": sorted(_VERB_CATALOG.keys()) + [None]},
                    "args": {"type": ["object", "null"], "additionalProperties": True},
                    "reason": {"type": ["string", "null"]},
                    "reply": {"type": ["string", "null"]}},
                "required": ["action", "tool", "args", "reason", "reply"]}}}
        payload["chat_template_kwargs"] = {"enable_thinking": False}
    endpoint, selected_model = await _pick_inference_backend(
        ROUTER_ENDPOINT, ROUTER_MODEL,
        endpoint_env=("MIOS_AGENT_PIPE_ROUTER_ENDPOINT", "MIOS_MICRO_ENDPOINT"),
        model_env=("MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"))
    payload["model"] = selected_model
    url = f"{endpoint}/chat/completions"
    try:
        async with httpx.AsyncClient(
                timeout=PREFILTER_CLASSIFY_TIMEOUT_S or ROUTER_TIMEOUT_S) as s:
            r = await s.post(url, json=payload,
                             headers=_inference_headers(endpoint))
            if r.status_code != 200:
                return None
            body = r.json()
    except (httpx.HTTPError, asyncio.TimeoutError):
        return None
    except Exception as e:
        log.warning("router unexpected error: %s", e)
        return None
    choices = body.get("choices") or []
    msg = (choices[0].get("message") if choices else {}) or {}
    content = (msg.get("content") or "").strip()
    if not content:
        return None
    content = re.sub(r"^\s*```(?:json)?\s*\n?", "", content)
    content = re.sub(r"\n?```\s*$", "", content)
    try:
        parsed = _loads_lenient(content)
    except json.JSONDecodeError:
        return None
    if not isinstance(parsed, dict) or "action" not in parsed:
        return None
    if (PREFILTER_CONVERSATIONAL_BYPASS_MODE == BYPASS_OFF
            and str(parsed.get("action") or "") == "chat"):
        # Same rule the live Router applies to a refined "chat" intent.
        parsed["action"] = "agent"
        parsed.pop("reply", None)
        parsed["reason"] = BYPASS_REASON
    _db_fire(_db_post(_db_create("event", {
        "source": "mios-agent-pipe",
        "kind": "classify",
        "severity": "info",
        "summary": str(parsed.get("action", "?"))[:120],
        "payload": parsed,
    }, now_fields=("ts",))))
    return parsed

_RECIPE_NAMES_CACHE: Optional[tuple[str, ...]] = None
_VERB_DOMAIN_INDEX_KEY: Optional[tuple[int, int]] = None
_VERB_DOMAIN_INDEX: dict = {}

_ROUTING_STOPWORDS = frozenset({
    "the", "and", "for", "that", "this", "with", "from", "into", "your", "you",
    "are", "was", "were", "have", "has", "had", "not", "but", "what", "which",
    "who", "whom", "whose", "when", "where", "why", "how", "can", "could",
    "would", "should", "will", "shall", "may", "might", "does", "did", "done",
    "its", "our", "their", "they", "them", "she", "her", "his", "him", "all",
    "any", "some", "one", "two", "just", "only", "more", "most", "last", "next",
    "about", "over", "under", "right", "now", "here", "there", "then", "also",
    "use", "used", "using", "need", "needs", "want", "please", "tell", "say",
    "show", "give", "get", "set", "make", "take", "already", "yet", "still",
})


def _norm_routing_str(text: str) -> str:
    s = re.sub(r"[\u2010-\u2015]", "-", str(text or "")).lower()
    s = re.sub(r"[^\w.\-/]+", " ", s)
    return " ".join(s.split())


def _content_tokens(norm_text: str) -> list[str]:
    out: list[str] = []
    for raw in norm_text.split():
        for part in (raw.split("-") if "-" in raw else (raw,)):
            t = part.strip("._-/")
            if len(t) >= 3 and t not in _ROUTING_STOPWORDS:
                out.append(t)
    return out


def _recipe_names() -> tuple[str, ...]:
    global _RECIPE_NAMES_CACHE
    if _RECIPE_NAMES_CACHE is None:
        names: list[str] = []
        try:
            import mios_toml
            merged = mios_toml.load_merged()
            rec = mios_toml.section(merged, "recipes") or {}
            if isinstance(rec, dict):
                names = [str(k).strip().lower() for k in rec.keys()
                         if str(k).strip() and not str(k).startswith("_")]
        except Exception:
            names = []
        _RECIPE_NAMES_CACHE = tuple(names)
    return _RECIPE_NAMES_CACHE


def _ssot_verb_domain_map() -> tuple[dict[str, str], dict[str, set[str]], dict[str, set[str]], dict[str, set[str]], dict[str, list[str]]]:
    global _VERB_DOMAIN_INDEX_KEY, _VERB_DOMAIN_INDEX
    key = (len(_VERB_CATALOG), len(_ROUTING_DOMAINS))
    if _VERB_DOMAIN_INDEX_KEY == key and _VERB_DOMAIN_INDEX:
        return (
            _VERB_DOMAIN_INDEX["v2d"],
            _VERB_DOMAIN_INDEX["d2words"],
            _VERB_DOMAIN_INDEX["d2exwords"],
            _VERB_DOMAIN_INDEX["d2leads"],
            _VERB_DOMAIN_INDEX["d2examples"],
        )
    v2d: dict[str, str] = {}
    d2words: dict[str, set[str]] = {}
    d2exwords: dict[str, set[str]] = {}
    d2leads: dict[str, set[str]] = {}
    d2examples: dict[str, list[str]] = {}
    for dom, dcfg in (_ROUTING_DOMAINS or {}).items():
        if not isinstance(dcfg, dict):
            continue
        words: set[str] = set()
        exwords: set[str] = set()
        leads: set[str] = set()
        ex_list: list[str] = []
        words.update(_content_tokens(_norm_routing_str(dcfg.get("desc", ""))))
        for v in (dcfg.get("verbs") or []):
            v2d[v] = dom
            vcfg = (_VERB_CATALOG or {}).get(v) or {}
            for alias in [v, vcfg.get("model_name", "")] + list(vcfg.get("hidden_aliases") or []):
                anorm = _norm_routing_str(str(alias).replace("_", " ").replace("-", " "))
                if anorm:
                    ex_list.append(anorm)
                    words.update(_content_tokens(anorm))
                    atop = anorm.split()[0]
                    if len(atop) >= 3 and atop not in _ROUTING_STOPWORDS:
                        leads.add(atop)
            for ex in (vcfg.get("examples") or []):
                enorm = _norm_routing_str(ex)
                if enorm:
                    ex_list.append(enorm)
                    exwords.update(_content_tokens(enorm))
                    first_tok = enorm.split()[0]
                    if len(first_tok) >= 3 and first_tok not in _ROUTING_STOPWORDS:
                        leads.add(first_tok)
        d2words[dom] = words
        d2exwords[dom] = exwords
        d2leads[dom] = leads
        d2examples[dom] = ex_list
    _VERB_DOMAIN_INDEX_KEY = key
    _VERB_DOMAIN_INDEX = {
        "v2d": v2d, "d2words": d2words, "d2exwords": d2exwords,
        "d2leads": d2leads, "d2examples": d2examples,
    }
    return v2d, d2words, d2exwords, d2leads, d2examples


def _ssot_domain_override(user_text: str, model_dom: Optional[str]) -> Optional[str]:
    """Use the SSOT verb/example/recipe catalogs to guard against tiny-router domain drift."""
    if not _ROUTING_DOMAINS or not _VERB_CATALOG:
        return model_dom
    norm = _norm_routing_str(user_text)
    if not norm:
        return model_dom
    v2d, d2words, d2exwords, d2leads, d2examples = _ssot_verb_domain_map()
    toks = _content_tokens(norm)
    if not toks:
        return model_dom

    # 1. Explicit OS recipe slug or "os recipe" -> domain owning os_recipe
    recipe_dom = v2d.get("os_recipe")
    if recipe_dom and recipe_dom in _ROUTING_DOMAINS:
        if "os recipe" in norm or "os-recipe" in norm:
            return recipe_dom
        norm_dash = norm.replace(" ", "-")
        for rname in _recipe_names():
            rspace = rname.replace("-", " ")
            if (rname in norm_dash or rspace in norm) and ("recipe" in norm or norm.startswith("run ")):
                return recipe_dom

    # 2. Exact / substring SSOT verb example or verb-phrase match
    tok_set = set(toks)
    scores: dict[str, float] = {d: 0.0 for d in _ROUTING_DOMAINS}
    for dom, ex_list in d2examples.items():
        # One word is a request only if it names an action of the domain ("screenshot"). "hello" is just
        # conversation, also when an example types it into a window.
        if len(tok_set) == 1 and not tok_set & d2words.get(dom, set()):
            continue
        for ex in ex_list:
            if not ex:
                continue
            if norm == ex:
                scores[dom] += 10.0
            elif len(ex) >= 8 and (ex in norm or norm in ex):
                scores[dom] += 5.0
            else:
                ex_toks = set(_content_tokens(ex))
                if len(ex_toks) >= 2:
                    overlap = len(ex_toks & tok_set)
                    if overlap >= 2:
                        scores[dom] += (overlap / len(ex_toks)) * 4.0

    # 3. Domain-specific token weighting (desc + verb names > incidental example nouns)
    for t in tok_set:
        holders = [d for d, wset in d2words.items() if t in wset]
        if 1 <= len(holders) <= 3:
            w = 2.0 / len(holders)
            for d in holders:
                scores[d] += w
        ex_holders = [d for d, eset in d2exwords.items() if t in eset]
        if 1 <= len(ex_holders) <= 3:
            w = 0.75 / len(ex_holders)
            for d in ex_holders:
                scores[d] += w

    # 4. Leading imperative verb match from SSOT verb names/examples
    lead_tok = norm.split()[0]
    lead_holders = [d for d, lset in d2leads.items() if lead_tok in lset]
    if 1 <= len(lead_holders) <= 3:
        w = 2.0 / len(lead_holders)
        for d in lead_holders:
            scores[d] += w

    # 5. File-extension / systemd-unit structural cues
    if re.search(r"\b[\w-]+\.service\b", user_text or "", re.I) and "system" in scores:
        scores["system"] += 8.0
    if re.search(r"\b[\w-]+\.(?:toml|ya?ml|json|py|rs|txt|md|log|cfg|conf|ini)\b", user_text or "", re.I):
        if "files" in scores and any(k in tok_set for k in ("file", "find", "locate", "read", "view", "edit", "open", "search")):
            scores["files"] += 6.0

    best_dom, best_score = max(scores.items(), key=lambda kv: kv[1])
    if best_score <= 0.0:
        return model_dom
    if model_dom is None:
        # Preserve tiny-router conversational null unless SSOT has an unmistakable match
        runner_up = max((v for k, v in scores.items() if k != best_dom), default=0.0)
        lead_matched = lead_tok in d2leads.get(best_dom, ())
        dom_vocab = d2words.get(best_dom, set()) | d2exwords.get(best_dom, set())
        matched_tokens = len(tok_set & dom_vocab)
        if best_score >= 8.0 or (
            lead_matched
            and matched_tokens >= 2
            and best_score >= 3.25
            and best_score - runner_up >= 1.75
        ):
            return best_dom
        return None
    cur_score = scores.get(model_dom, 0.0) if model_dom in scores else 0.0
    if best_score >= 2.5 and best_score >= cur_score + 1.5:
        return best_dom
    if model_dom in scores and cur_score == 0.0 and best_score >= 1.5:
        return best_dom
    return model_dom


async def _route_domain(user_text: str) -> Optional[str]:
    if not _ROUTING_ENABLE or not _ROUTING_DOMAINS or not (user_text or "").strip():
        return None
    names = list(_ROUTING_DOMAINS.keys())
    sys = ("Classify the user request into a capability domain only when one is needed (the kind of "
           "capability it needs). Return domain=null for conversation or a reply that needs no listed capability. "
           "Do not force conversation into an action or machine-state domain. Domains:\n"
           + "\n".join(f"{n}: {_ROUTING_DOMAINS[n]['desc']}" for n in names))
    payload = {
        "model": ROUTER_MODEL,
        "messages": [{"role": "system", "content": sys},
                     {"role": "user",
                      "content": user_text[:PREFILTER_CLASSIFY_INPUT_CHARS]}],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "route", "strict": True, "schema": {
                "type": "object",
                "properties": {"domain": {"type": ["string", "null"], "enum": names + [None]}},
                "required": ["domain"], "additionalProperties": False}}},
        "chat_template_kwargs": {"enable_thinking": False},
        "temperature": 0.0, "max_tokens": 30, "stream": False,
    }
    try:
        async with httpx.AsyncClient(
                timeout=PREFILTER_CLASSIFY_TIMEOUT_S or PLANNER_TIMEOUT_S) as s:
            endpoint, payload["model"] = await _pick_inference_backend(
                PLANNER_ENDPOINT, ROUTER_MODEL,
                endpoint_env=("MIOS_AGENT_PIPE_PLANNER_ENDPOINT",),
                model_env=("MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"))
            if not any(env_str(key) for key in (
                    "MIOS_AGENT_PIPE_PLANNER_ENDPOINT", "MIOS_AGENT_PIPE_ROUTER_MODEL")):
                # The small model sends a story or a translation to the web search; a card does not, and is as fast.
                endpoint, payload["model"] = await _leading_card() or (endpoint, payload["model"])
            r = await s.post(f"{endpoint}/chat/completions", json=payload,
                             headers=_inference_headers(endpoint))
        if r.status_code != 200:
            return None
        content = ((r.json().get("choices") or [{}])[0].get("message", {})
                   .get("content") or "")
        raw_dom = (_loads_lenient(content) or {}).get("domain")
        if raw_dom is not None and raw_dom not in _ROUTING_DOMAINS:
            log.info("router: out-of-enum %r -> full surface", raw_dom)
            return None
        dom = _ssot_domain_override(user_text, raw_dom)
        if dom in _ROUTING_DOMAINS:
            log.info("router: domain=%s (raw=%s) <- %s", dom, raw_dom, user_text[:48].replace(chr(10), " "))
            return dom
        log.info("router: domain=null <- %s", user_text[:48].replace(chr(10), " "))
    except Exception as e:
        log.info("router classify failed (-> full surface): %s", e)
    return None
