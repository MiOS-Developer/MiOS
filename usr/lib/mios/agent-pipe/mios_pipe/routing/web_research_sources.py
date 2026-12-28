# AI-hint: Source collection, citation formatting, and link ranking helpers extracted from web_research.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py
from __future__ import annotations
from urllib.parse import urlsplit
import re
from . import web_research as _p

def _link_rank_cfg() -> dict:
    """Resolve the article-link scorer's mode + weights/thresholds from SSOT
    (mios.toml [web_research]) layered over the degrade-open defaults. Each key
    falls back INDEPENDENTLY, so a partial or malformed [web_research] table still
    yields the byte-identical structural ranking for every key it omits. Never
    raises (degrade-open): any read/parse error returns the full defaults."""
    cfg = dict(_p._LINK_RANK_DEFAULTS)
    try:
        sect = _p._toml_section("web_research")
        if isinstance(sect, dict):
            for k, default in _p._LINK_RANK_DEFAULTS.items():
                v = sect.get(k)
                if v is None:
                    continue
                try:
                    if isinstance(default, str):
                        if isinstance(v, str) and v:
                            cfg[k] = v
                    elif isinstance(v, bool):
                        continue              # a stray bool never poisons an int weight
                    else:
                        cfg[k] = int(v)
                except (TypeError, ValueError):
                    continue                  # one bad key keeps its default, never raises
    except Exception:  # noqa: BLE001 -- degrade-open: any error -> full structural defaults
        return dict(_p._LINK_RANK_DEFAULTS)
    return cfg

def _rank_links_by_structure(cands: list, src_url: str, anchor: set,
                             cfg: _p.Optional[dict] = None) -> list:
    if cfg is None:
        cfg = _link_rank_cfg()
    scored: list = []
    _seen_l: set = set()
    for atext, u in cands:
        if not u.startswith(("http://", "https://")) or u == src_url:
            continue
        if u in _seen_l or not _p._url_has_path(u):
            continue
        if atext.startswith("!") or "](" in atext:
            continue
        if len(anchor) >= 2 and not _p._shares_anchor(u + " " + atext, anchor):
            continue
        _tail = u.split("://", 1)[-1]
        _path = _tail[_tail.find("/"):] if "/" in _tail else ""
        _path = _path.split("?", 1)[0].split("#", 1)[0]
        _segs = [s for s in _path.split("/") if s]
        _last = (_segs[-1] if _segs else "").replace("_", "-")
        _score = cfg["seg_base"] * len(_segs)
        if "-" in _last and len(_last) >= cfg["slug_min_len"]:
            _score += cfg["slug_weight"]            # long hyphenated headline slug
        if any(c.isdigit() for c in _path):         # str.isdigit() is unicode-aware
            _score += cfg["digit_weight"]           # date / article id
        if len(atext) >= cfg["anchor_min_len"]:
            _score += cfg["anchor_weight"]          # long anchor = real headline
        if _score < cfg["min_score"]:               # shallow generic / utility link
            continue
        _seen_l.add(u)
        scored.append((_score, u))
    scored.sort(key=lambda x: _p.x[0], reverse=True)
    return [u for _s, u in scored[:cfg["top_n"]]]

def _rank_links_embed(cands: list, src_url: str, anchor: set, cfg: dict):
    return None

def _rank_links(cands: list, src_url: str, anchor: set,
                cfg: _p.Optional[dict] = None) -> list:
    """Rank candidate article links per the SSOT link_rank_mode. Default 'heuristic'
    = the structural ranker. A non-default mode is tried first and DEGRADES OPEN to
    the structural ranker on a None result or ANY error (operator binding: a mode flip
    never breaks the drill)."""
    if cfg is None:
        cfg = _link_rank_cfg()
    mode = cfg.get("link_rank_mode") or "heuristic"
    if mode != "heuristic":
        try:
            ranked = _rank_links_embed(cands, src_url, anchor, cfg)
            if ranked is not None:
                return ranked
        except Exception:  # noqa: BLE001 -- degrade-open: non-default mode error -> structural
            _p.log.debug("link-rank %r mode failed; degrading to structural", mode,
                      exc_info=True)
    return _rank_links_by_structure(cands, src_url, anchor, cfg)
def _src_turn_key() -> str:
    """Stable per-turn key shared by the primary + every council/DAG secondary.
    Prefers the explicit turn-id (propagated to sub-requests) over the per-request
    conv key, so a re-entrant secondary records into the parent turn's bucket."""
    try:
        _t = _p._src_turn_var.get()
        if _t:
            return str(_t)
    except Exception:  # noqa: BLE001
        pass
    try:
        return str(_p._conv_key_var.get() or "")
    except Exception:  # noqa: BLE001
        return ""

def _src_turn_init() -> None:
    """Open a fresh registry bucket for THIS turn (call once at chat_completions
    entry, after _conv_key_var is set). Trims the registry to its cap."""
    _k = _src_turn_key()
    if not _k:
        return
    _p._SOURCES_REGISTRY[_k] = []
    if len(_p._SOURCES_REGISTRY) > _p._SOURCES_REGISTRY_CAP:
        try:  # drop oldest insertion-ordered entries (dict preserves order)
            for _old in list(_p._SOURCES_REGISTRY.keys())[:-_p._SOURCES_REGISTRY_CAP]:
                _p._SOURCES_REGISTRY.pop(_old, None)
        except Exception:  # noqa: BLE001
            pass

def _src_record(items) -> None:
    """Record real (title,url) pairs from a web_search/extract result list into BOTH
    the turn-scoped contextvar bucket AND the module-level registry (keyed by the
    turn key) so the parent finalize sees sources collected by child agents too.
    Degrade-open: odd shape / no turn key -> safe no-op."""
    if not items:
        return
    _bucket = _p._sources_var.get()
    _reg = _p._SOURCES_REGISTRY.get(_src_turn_key()) if _src_turn_key() else None
    if _bucket is None and _reg is None:
        return
    try:
        _added = 0
        for _it in items:
            if not isinstance(_it, dict):
                continue
            _u = str(_it.get("url") or _it.get("link") or "").strip()
            _u = _u.rstrip("\\").rstrip(".,;:)]}>\"'").rstrip("\\")
            _t = str(_it.get("title") or _it.get("name") or "").strip()
            if not _p._is_valid_http_url(_u):
                continue
            if _bucket is not None:
                _bucket.append((_t, _u))
            if _reg is not None:
                _reg.append((_t, _u))
            _added += 1
        if _added:
            _p.log.debug("src: recorded %d into turn %s", _added, _src_turn_key()[:40])
    except Exception:  # noqa: BLE001 -- never break tool execution
        pass

def _src_collected() -> list:
    """Deduped (by url, order-preserved) sources from the contextvar bucket AND the
    turn registry (cross-agent), capped to MAX_SOURCES."""
    _merged: list = []
    _b = _p._sources_var.get()
    if _b:
        _merged.extend(_b)
    _r = _p._SOURCES_REGISTRY.get(_src_turn_key()) if _src_turn_key() else None
    if _r:
        _merged.extend(_r)
    if not _merged:
        return []
    _pathful = [(_t, _u) for (_t, _u) in _merged if _p._url_has_path(_u)]
    _use = _pathful if _pathful else _merged
    _seen: set = set()
    _out: list = []
    for _t, _u in _use:
        if _u in _seen:
            continue
        _seen.add(_u)
        _out.append((_t, _u))
        if len(_out) >= _p.MAX_SOURCES:
            break
    return _out

def _sources_markdown(refs: list) -> str:
    """A deterministic '**Sources:**' markdown list of the REAL urls (numbered)."""
    if not refs:
        return ""
    return "\n\n**Sources:**\n" + "\n".join(
        f"{i + 1}. {(_t or _u)[:90]} — {_u}" for i, (_t, _u) in enumerate(refs))

def _sources_metadata(refs: list) -> list:
    """Structured citation metadata (operator 'A2A or metadata'): real {n,title,url}
    objects attached to the response so clients render citations from REAL sources."""
    return [{"n": i + 1, "title": _t, "url": _u} for i, (_t, _u) in enumerate(refs)]

def _sources_annotations(refs: list, text: str) -> list:
    out: list = []
    _txt = text or ""
    for _ref in (refs or []):
        try:
            _t, _u = _ref
        except (ValueError, TypeError):
            continue
        if not _u:
            continue
        _i = _txt.find(_u)
        out.append({
            "type": "url_citation",
            "url": _u,
            "title": (_t or _u),
            "start_index": (_i if _i >= 0 else 0),
            "end_index": (_i + len(_u) if _i >= 0 else 0),
        })
    return out

_GENERIC_DOMAIN_STEMS = frozenset({"www", "docs", "blog", "support", "help", "reddit"})

def _filter_relevant_sources(refs: list, *texts: str) -> list:
    if not refs:
        return refs
    clean_texts = [str(t or "").strip() for t in texts if str(t or "").strip()]
    if not clean_texts:
        return refs
    has_query_arg = len(texts) >= 2 and any(str(t or "").strip() for t in texts[1:])
    if has_query_arg:
        query_blob = " ".join(str(t or "").strip() for t in texts[1:] if str(t or "").strip())
        query_tokens = _p._anchor_tokens(query_blob)
        if not query_tokens:
            return []
    else:
        query_tokens = set()
    topic_tokens = _p._anchor_tokens(" ".join(clean_texts))
    if not topic_tokens:
        return refs
    kept: list = []
    for _ref in refs:
        try:
            _t, _u = _ref
        except (ValueError, TypeError):
            continue
        _u_str = str(_u or "").strip()
        try:
            _parsed = urlsplit(_u_str)
            _dom = (_parsed.hostname or "").lower()
            if _dom.startswith("www."):
                _dom = _dom[4:]
            _path = _parsed.path or ""
        except ValueError:
            _dom = re.sub(r"^https?://(?:www\.)?", "", _u_str).split("/")[0].lower()
            _path = re.sub(r"^https?://[^/]+", "", _u_str).split("?", 1)[0].split("#", 1)[0]
        _stem = _dom.split(".")[0] if _dom else ""
        _stem_part = "" if _stem in _GENERIC_DOMAIN_STEMS else _stem
        src_tokens = _p._anchor_tokens(f"{_t or ''} {_stem_part} {_path}")
        if not src_tokens:
            continue
        if query_tokens:
            if src_tokens & query_tokens:
                kept.append((_t, _u))
        elif src_tokens & topic_tokens:
            kept.append((_t, _u))
    return kept

_SRC_LINE_RE = re.compile(
    r"^\s*\d+\.\s+(.*?)\s+[—\-]+\s+(https?://\S+?)\s*$", re.MULTILINE)
_SRC_URL_RE = re.compile(r"https?://[^\s\)\]\}<>\"']+")

def _src_record_from_text(text: str) -> None:
    """Harvest sources from an answer's appended Sources block; fall back to bare
    URLs only if no numbered block is present. Records into the current turn bucket."""
    if not text or "http" not in text:
        return
    _items = [{"title": _m.group(1).strip(), "url": _m.group(2).strip()}
              for _m in _SRC_LINE_RE.finditer(text)]
    if not _items:
        _items = [{"title": "", "url": _u} for _u in _SRC_URL_RE.findall(text)]
    if _items:
        _src_record(_items)

def _harvest_sub_sources(rj, content: str) -> None:
    """Pull a dispatched sub-agent's REAL sources into the parent turn: prefer the
    structured mios_sources JSON (survives when the leaf passes custom fields
    through), else parse the answer's appended Sources block / bare URLs."""
    try:
        _ms = rj.get("mios_sources") if isinstance(rj, dict) else None
    except Exception:  # noqa: BLE001
        _ms = None
    if _ms:
        _src_record(_ms)
        return
    _src_record_from_text(content or "")
