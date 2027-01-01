# AI-hint: task_719 deterministic memory distillation + non-blocking vector reindex contract.
# AI-related: mios_memory.py, mios_embed_backfill.py, mios_pg.py
"""Deterministic distillation / reindex contract (pure, no I/O, fail-closed)."""
import re
import threading

EMBED_DIM = 768
_VENDOR = re.compile(r"\b(claude|anthropic|openai|gpt-\d\S*|gemini|google|codex)\b", re.I)
_SECRET = re.compile(r"(api[_-]?key|secret|passw(or)?d|token|BEGIN [A-Z ]*PRIVATE KEY|sk-[A-Za-z0-9]{8,}|ghp_[A-Za-z0-9]{8,})", re.I)
_PII = re.compile(r"([\w.+-]+@[\w-]+\.[\w.]+|\b\d{3}-\d{2}-\d{4}\b)")
_META = re.compile(r"\b(user-id|session-id|conversation-id)\b\S*", re.I)


class DistillError(ValueError):
    pass


def sanitize(text, dim_check=None):
    """Strip vendor names/chat metadata; refuse (fail closed) on secrets/PII."""
    if _SECRET.search(text) or _PII.search(text):
        raise DistillError("secret_or_pii_leak")
    text = _META.sub("", text)
    return _VENDOR.sub("", text).strip()


def distill(records):
    """Dedupe + sanitize records deterministically (sorted, stable)."""
    seen, out = set(), []
    for r in sorted(records):
        s = sanitize(r)
        if s and s not in seen:
            seen.add(s)
            out.append(s)
    return out


def validate_embeddings(vectors, dim=EMBED_DIM):
    for v in vectors:
        if len(v) != dim:
            raise DistillError("embedding_dim_mismatch")


class Index:
    """Readers see an immutable snapshot; reindex builds aside and swaps atomically."""

    def __init__(self):
        self._snap = ()
        self._swap = threading.Lock()

    def read(self):
        return self._snap  # lock-free

    def reindex(self, records, vectors, dim=EMBED_DIM, write_lock=None, timeout=0.05):
        if len(records) != len(vectors):
            raise DistillError("length_mismatch")
        validate_embeddings(vectors, dim)
        docs = distill(records)
        if write_lock is not None and not write_lock.acquire(timeout=timeout):
            raise DistillError("write_lock_blocked")  # never block readers/writers
        try:
            with self._swap:
                self._snap = tuple(docs)
        finally:
            if write_lock is not None:
                write_lock.release()
        return len(docs)
