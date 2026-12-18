# AI-hint: Principal/cert revocation-list (CRL) helpers, extracted from federation/a2a.py.
# AI-related: mios_pipe/federation/a2a.py, mios_crl.py
"""CRL load/persist/lookup. The path and mtime cache are passed in (a2a.py owns
``_CRL_PATH`` / ``_CRL_CACHE``) so overriding them there keeps working."""

from __future__ import annotations

import hashlib
import json
import os

import mios_crl

def load_crl(path: str, cache: dict) -> "mios_crl.CRL":
    """WS-A10 principal/cert revocation list, loaded from MIOSpath (a JSON
    list or {"revoked":[...]}) + cached by mtime. INERT BY DEFAULT: no CRL file
    -> an empty CRL (nothing revoked), so the revocation check is a no-op until an
    operator publishes a CRL. Degrade-open."""
    try:
        st = os.stat(path)
        if cache["crl"] is None or st.st_mtime != cache["mtime"]:
            with open(path, encoding="utf-8") as fh:
                cache["crl"] = mios_crl.CRL.load(json.load(fh))
            cache["mtime"] = st.st_mtime
        return cache["crl"]
    except Exception:  # noqa: BLE001 -- missing/unreadable -> empty CRL (inert)
        return cache["crl"] if cache["crl"] is not None else mios_crl.CRL()

def crl_fingerprint(token: str) -> str:
    """Stable, NON-SECRET id for a caller key: sha256 of the bearer token. The CRL
    stores this fingerprint rather than the raw token, and the inbound gate hashes a
    presented token the same way to test membership -- so a key is revocable without
    persisting the credential itself."""
    return "sha256:" + hashlib.sha256(str(token or "").encode("utf-8")).hexdigest()

def crl_reload(path: str, cache: dict) -> "mios_crl.CRL":
    """Force a re-read of the CRL from disk, BYPASSING the mtime cache. Used right
    after a write so a freshly-revoked id is live on the very next check even when the
    filesystem's mtime resolution is too coarse to register the change."""
    cache["mtime"] = -1.0
    return load_crl(path, cache)

def crl_persist_revoke(path: str, cache: dict, ids) -> int:
    """Append revocation ids to the CRL file (path) in the {"revoked":[...]} shape
    mios_crl.CRL.load reads, atomically, then HOT-RELOAD. Idempotent (set union);
    returns how many ids were newly added. Creates the parent dir if absent. Raises
    OSError when the store is unwritable (the caller maps that to an error response)."""
    want = [str(x).strip() for x in (ids or []) if str(x).strip()]
    if not want:
        return 0
    existing: list = []
    try:
        with open(path, encoding="utf-8") as fh:
            cur = json.load(fh)
        if isinstance(cur, dict):
            existing = list(cur.get("revoked") or [])
        elif isinstance(cur, (list, tuple)):
            existing = list(cur)
    except (OSError, ValueError):
        existing = []                     # missing/empty/corrupt -> start a fresh set
    existing = [str(x) for x in existing]
    merged = list(dict.fromkeys(existing + want))      # order-stable union
    added = len(merged) - len(dict.fromkeys(existing))
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump({"revoked": merged}, fh)
    os.replace(tmp, path)            # atomic publish
    crl_reload(path, cache)                         # cache-bust so the next check sees it
    return added

def caller_key_revoked(path: str, cache: dict, token, entry=None) -> bool:
    try:
        crl = load_crl(path, cache)
        if len(crl) == 0:                 # inert default -> nothing revoked, fast path
            return False
        cands = []
        t = str(token or "").strip()
        if t:
            cands.append(crl_fingerprint(t))
        if isinstance(entry, dict):
            for k in ("id", "kid", "fingerprint", "principal"):
                v = entry.get(k)
                if v:
                    cands.append(str(v))
        return any(crl.is_revoked(c) for c in cands)
    except Exception:  # noqa: BLE001 -- degrade-open
        return False

def revoke_ids_from_body(body) -> list:
    """The CRL id(s) a revoke request names. A raw `token` is converted to its
    (non-secret) fingerprint; an explicit id/fingerprint/kid/principal is taken
    verbatim. These map onto how _load_caller_keys keys a caller (token->fingerprint)
    and how the CRL already matches a principal/agent id."""
    if not isinstance(body, dict):
        return []
    ids: list = []
    tok = str(body.get("token") or "").strip()
    if tok:
        ids.append(crl_fingerprint(tok))
    for k in ("id", "fingerprint", "kid", "principal"):
        v = body.get(k)
        if v and str(v).strip():
            ids.append(str(v).strip())
    return list(dict.fromkeys(ids))       # de-dup, order-stable

