# AI-hint: BM25/RRF/MMR tool reranker + tool-priority ranking helpers extracted verbatim from server.py (refactor R4 worker-tools wave).
# AI-doc: usr/share/doc/mios/manual/memory.md

from __future__ import annotations

import asyncio
import collections
import math
import re
from collections.abc import Callable, Sequence
from typing import Any, Optional, TypedDict

Tool = dict[str, Any]
VerbCatalog = dict[str, dict[str, Any]]
Cosine = Callable[[Sequence[float], Sequence[float]], float]


class VerbLexicon(TypedDict):
    tok2df: dict[str, int]
    key2tf: dict[str, collections.Counter[str]]
    dl: dict[str, int]
    avgdl: float
    N: int
    fp: str


_VERB_CATALOG: Optional[VerbCatalog] = None
_resolve_verb_key: Optional[Callable[[str], str]] = None
_cosine: Optional[Cosine] = None
_verb_embed_fingerprint: Optional[Callable[[], str]] = None
_verb_embed_text: Optional[Callable[[str, dict[str, Any]], str]] = None

TOOL_RERANK = True
RERANK_FANOUT = 3
RERANK_MIN_K = 24
RERANK_RRF_K = 60
RERANK_MMR_LAMBDA = 0.8
RERANK_SKIP_MARGIN = 0.08
BM25_K1 = 1.2
BM25_B = 0.75
PRIORITY_FALLBACK_SCORES: list[float] = [0.55, 0.45, 0.30, 0.25, 0.15]
TOOL_PRIORITY_CORE_FIRST = True

def configure(*, verb_catalog: Optional[VerbCatalog] = None,
              resolve_verb_key: Optional[Callable[[str], str]] = None,
              cosine: Optional[Cosine] = None,
              verb_embed_fingerprint: Optional[Callable[[], str]] = None,
              verb_embed_text: Optional[Callable[[str, dict[str, Any]], str]] = None,
              tool_rerank: Optional[bool] = None,
              rerank_fanout: Optional[int] = None,
              rerank_min_k: Optional[int] = None,
              rerank_rrf_k: Optional[int] = None,
              rerank_mmr_lambda: Optional[float] = None,
              rerank_skip_margin: Optional[float] = None,
              bm25_k1: Optional[float] = None,
              bm25_b: Optional[float] = None,
              priority_fallback_scores: Optional[Sequence[float]] = None,
              tool_priority_core_first: Optional[bool] = None) -> None:
    """Inject server.py's verb catalog + ranking helpers and the rerank/priority knobs."""
    global _VERB_CATALOG, _resolve_verb_key, _cosine
    global _verb_embed_fingerprint, _verb_embed_text
    global TOOL_RERANK, RERANK_FANOUT, RERANK_MIN_K, RERANK_RRF_K
    global RERANK_MMR_LAMBDA, RERANK_SKIP_MARGIN
    global BM25_K1, BM25_B, PRIORITY_FALLBACK_SCORES, TOOL_PRIORITY_CORE_FIRST
    if verb_catalog is not None:
        _VERB_CATALOG = verb_catalog
    if resolve_verb_key is not None:
        _resolve_verb_key = resolve_verb_key
    if cosine is not None:
        _cosine = cosine
    if verb_embed_fingerprint is not None:
        _verb_embed_fingerprint = verb_embed_fingerprint
    if verb_embed_text is not None:
        _verb_embed_text = verb_embed_text
    if tool_rerank is not None:
        TOOL_RERANK = tool_rerank
    if rerank_fanout is not None:
        RERANK_FANOUT = rerank_fanout
    if rerank_min_k is not None:
        RERANK_MIN_K = rerank_min_k
    if rerank_rrf_k is not None:
        RERANK_RRF_K = rerank_rrf_k
    if rerank_mmr_lambda is not None:
        RERANK_MMR_LAMBDA = rerank_mmr_lambda
    if rerank_skip_margin is not None:
        RERANK_SKIP_MARGIN = rerank_skip_margin
    if bm25_k1 is not None:
        BM25_K1 = bm25_k1
    if bm25_b is not None:
        BM25_B = bm25_b
    if priority_fallback_scores is not None:
        PRIORITY_FALLBACK_SCORES = list(priority_fallback_scores)
    if tool_priority_core_first is not None:
        TOOL_PRIORITY_CORE_FIRST = tool_priority_core_first

_VERB_LEXICON: Optional[VerbLexicon] = None
_VERB_LEXICON_LOCK = asyncio.Lock()

def _tool_fn(t: Tool) -> dict[str, Any]:
    fn = t.get("function")
    return fn if isinstance(fn, dict) else {}

def _tool_priority(t: Tool) -> int:
    fn = _tool_fn(t)
    name = str(fn.get("name") or "")
    if name.startswith(("mios_recipe__", "mios_skill__")):
        return 3
    if name.startswith(("mcp.", "a2a")):
        return 4                               # external/federated tools last
    resolve = _resolve_verb_key
    catalog = _VERB_CATALOG
    if resolve is None or catalog is None:
        return 2
    base = resolve(name.split("__", 1)[-1])    # strip prefix + resolve P1 alias
    cat = catalog.get(base) or {}
    perm = str(cat.get("permission", "")).lower()
    tier = str(cat.get("tier", "")).lower()
    is_read = perm == "read"
    if is_read and TOOL_PRIORITY_CORE_FIRST and tier == "core":
        return 0
    if is_read:
        return 1
    return 2                                   # write/action verbs last

def _priority_fallback_score(t: Tool) -> float:
    """Fallback relevance score for an UNEMBEDDED verb (AIOS gap5 verdict fix):
    map _tool_priority rank to a positive score so a rare/unembedded read verb is
    NOT demoted below an irrelevant embedded one. rank-0 read/discovery highest.
    Scores are the SSOT-injected PRIORITY_FALLBACK_SCORES (no baked-in code map);
    a rank past the list clamps to the last entry."""
    s = PRIORITY_FALLBACK_SCORES
    if not s:
        return 0.0
    r = _tool_priority(t)
    return s[r] if 0 <= r < len(s) else s[-1]

def _is_core_tool(t: Tool) -> bool:
    fn = _tool_fn(t)
    name = str(fn.get("name") or "")
    if name.startswith(("mios_recipe__", "mios_skill__", "mcp.", "a2a")):
        return False
    resolve = _resolve_verb_key
    catalog = _VERB_CATALOG
    if resolve is None or catalog is None:
        return False
    base = resolve(name.split("__", 1)[-1])    # P1: resolve model_name alias
    tier = str((catalog.get(base) or {}).get("tier", "common")).lower()
    return tier == "core"

def _stable_name(t: Tool) -> str:
    """The model-facing tool name -- the deterministic tie-break key for the rerank so the
    variable tail order stays stable turn-to-turn (no RadixAttention tail jitter)."""
    return str(_tool_fn(t).get("name") or "")

def _tok(s: str) -> list[str]:
    """Tokenize for the BM25 lexical arm: lowercase, split on non-alphanumerics (also
    splits snake_case verb names + prose into terms). No hardcoded keyword list."""
    return [w for w in re.split(r"[^A-Za-z0-9]+", (s or "").lower()) if w]

async def _ensure_verb_lexicon() -> None:
    """P2: lazy in-process BM25 index over the SAME _verb_embed_text corpus the embeddings
    use (model_name + desc + examples), keyed by _verb_embed_fingerprint so it rebuilds on
    the exact trigger the embeddings do. One-time/lock-guarded -- off the per-turn path."""
    global _VERB_LEXICON
    fingerprint = _verb_embed_fingerprint
    catalog = _VERB_CATALOG
    embed_text = _verb_embed_text
    if fingerprint is None or catalog is None or embed_text is None:
        return
    fp = fingerprint()
    if _VERB_LEXICON is not None and _VERB_LEXICON.get("fp") == fp:
        return
    async with _VERB_LEXICON_LOCK:
        if _VERB_LEXICON is not None and _VERB_LEXICON.get("fp") == fp:
            return
        tok2df: dict[str, int] = {}
        key2tf: dict[str, collections.Counter[str]] = {}
        dl: dict[str, int] = {}
        for k, cfg in catalog.items():
            if cfg.get("tier") == "rare":
                continue
            c = collections.Counter(_tok(embed_text(k, cfg)))
            key2tf[k] = c
            dl[k] = sum(c.values())
            for tk in c:
                tok2df[tk] = tok2df.get(tk, 0) + 1
        nn = max(1, len(dl))
        avgdl = (sum(dl.values()) / nn) if dl else 1.0
        _VERB_LEXICON = VerbLexicon(tok2df=tok2df, key2tf=key2tf, dl=dl,
                                    avgdl=avgdl, N=nn, fp=fp)

def _bm25(qterms: Sequence[str], key: str) -> float:
    """Okapi BM25 of the intent terms against one verb's lexicon doc. The saturation
    (k1) + length-norm (b) come from the SSOT-injected BM25_K1/BM25_B knobs.
    0.0 for an unindexed/rare verb (keeps it on its cosine/priority signal)."""
    lx = _VERB_LEXICON
    if not lx or key not in lx["key2tf"]:
        return 0.0
    tf = lx["key2tf"][key]
    dl = lx["dl"][key]
    avgdl = lx["avgdl"]
    n = lx["N"]
    k1, b, s = BM25_K1, BM25_B, 0.0
    for tk in set(qterms):
        f = tf.get(tk, 0)
        if not f:
            continue
        df = lx["tok2df"].get(tk, 0)
        idf = math.log((n - df + 0.5) / (df + 0.5) + 1.0)
        s += idf * (f * (k1 + 1)) / (f + k1 * (1 - b + b * dl / avgdl))
    return s

def _rank_positions(scores: Sequence[float], ts: Sequence[Tool]) -> list[int]:
    """1-based rank of each item by score desc; ties broken by stable tool-name."""
    order = sorted(range(len(scores)), key=lambda i: (-scores[i], _stable_name(ts[i])))
    rk = [0] * len(scores)
    for r, i in enumerate(order):
        rk[i] = r + 1
    return rk

def _fuse_then_diversify(
    scored: Sequence[tuple[float, Tool, Optional[Sequence[float]]]],
    qterms: Sequence[str],
    n: int,
    keyfn: Callable[[Tool], str],
) -> list[Tool]:
    """P2 stage-2 over the cosine-sorted `scored` [(rel, tool, vec)]: over-fetch a top-K
    window, RRF-fuse the cosine rank with the BM25 lexical rank, then greedy-MMR diversify
    -> the top-n tools. DEGRADE-OPEN: rerank off / window already fits / confident cosine
    cut / any error -> the plain cosine top-n (never fewer than n)."""
    if n <= 0:
        return []
    cos_top = [t for _r, t, _v in scored[:n]]
    if not TOOL_RERANK or len(scored) <= n:
        return cos_top
    try:
        k = min(len(scored), max(RERANK_FANOUT * n, RERANK_MIN_K))
        w = scored[:k]
        rels = [r for r, _t, _v in w]
        ts = [t for _r, t, _v in w]
        vecs = [v for _r, _t, v in w]
        if len(w) > n and (rels[n - 1] - rels[min(n, len(w) - 1)]) > RERANK_SKIP_MARGIN:
            return cos_top
        bm = [_bm25(qterms, keyfn(t)) for t in ts]
        rk_cos = _rank_positions(rels, ts)
        rk_bm = _rank_positions(bm, ts)
        fused = [1.0 / (RERANK_RRF_K + rk_cos[i]) + 1.0 / (RERANK_RRF_K + rk_bm[i])
                 for i in range(len(ts))]
        order = sorted(range(len(ts)), key=lambda i: (-fused[i], _stable_name(ts[i])))
        sel: list[int] = []
        pool = list(order)
        maxsim = [0.0] * len(ts)               # running max cosine of each cand to ANY
        while pool and len(sel) < n:           # already-selected tool (incremental: O(N*K))
            best: Optional[int] = None
            best_s: Optional[float] = None
            for i in pool:
                s = (RERANK_MMR_LAMBDA * rels[i]
                     - (1.0 - RERANK_MMR_LAMBDA) * maxsim[i])
                if best is None or best_s is None:
                    best, best_s = i, s
                elif (s > best_s or
                      (s == best_s and (rels[i], _stable_name(ts[i]))
                       > (rels[best], _stable_name(ts[best])))):
                    best, best_s = i, s
            if best is None:
                break
            sel.append(best)
            pool.remove(best)
            bv = vecs[best]                     # fold ONLY the new pick into each maxsim
            cosine = _cosine
            if bv and cosine is not None:
                for i in pool:
                    candidate_vec = vecs[i]
                    if candidate_vec:
                        c = cosine(candidate_vec, bv)
                        if c > maxsim[i]:
                            maxsim[i] = c
        out = [ts[i] for i in sel]
        if len(out) < n:                       # never return fewer than n
            for t in cos_top:
                if t not in out:
                    out.append(t)
                if len(out) >= n:
                    break
        return out[:n]
    except Exception:  # noqa: BLE001 -- degrade-open to plain cosine
        return cos_top
