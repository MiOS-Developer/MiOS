# AI-hint: WS-LIFECYCLE-VER prompt-version registry (the PURE half). The ~12 agent-pipe hop prompts (router/refine/synthesis/polish/swarm/native-lo...
# AI-doc: usr/share/doc/mios/manual/context.md
from __future__ import annotations

import hashlib
from typing import Any, Dict, List, Optional

def content_hash(text: object) -> str:
    """Stable short content fingerprint (sha256, first 12 hex). Deterministic."""
    return hashlib.sha256(str(text if text is not None else "").encode(
        "utf-8", "replace")).hexdigest()[:12]

class PromptRegistry:
    """Versioned, rollback-capable registry of named prompts. Single event loop;
    no lock (registration is at import + the rare self-improve edit)."""

    def __init__(self, history: int = 8) -> None:
        self._cur: "Dict[str, dict[str, Any]]" = {}        # name -> {version,hash,len,content}
        self._hist: "Dict[str, List[dict[str, Any]]]" = {}  # name -> [prior recs, oldest..newest]
        self._h = max(1, int(history))

    def register(self, name: str, content: str) -> dict[str, Any]:
        """Stamp `content` for `name`. Returns the current record. The version
        bumps ONLY when the content differs from the last registered (so calling
        it every import with an unchanged prompt keeps version stable -- the hash
        is the drift signal). The replaced record is pushed to bounded history."""
        name = str(name)
        h = content_hash(content)
        cur = self._cur.get(name)
        if cur and cur["hash"] == h:
            return cur                            # unchanged -> stable version
        version = (cur["version"] + 1) if cur else 1
        rec = {"name": name, "version": version, "hash": h,
               "len": len(str(content if content is not None else "")),
               "content": str(content if content is not None else "")}
        if cur:
            self._hist.setdefault(name, []).append(
                {k: cur[k] for k in ("version", "hash", "content")})
            self._hist[name] = self._hist[name][-self._h:]
        self._cur[name] = rec
        return rec

    def current(self, name: str) -> "Optional[dict[str, Any]]":
        return self._cur.get(str(name))

    def history(self, name: str) -> "List[dict[str, Any]]":
        return list(self._hist.get(str(name), []))

    def rollback(self, name: str) -> "Optional[dict[str, Any]]":
        """Restore the PREVIOUS version's content as the new current (a forward
        version bump whose content equals the prior). None if no history. This is
        the safety net for an auto-edited prompt that regressed."""
        hist = self._hist.get(str(name))
        if not hist:
            return None
        prev = hist[-1]
        return self.register(name, prev["content"])

    def snapshot(self) -> dict[str, Any]:
        """Content-FREE registry view (version/hash/len + history depth per name)
        for /v1/prompts + drift detection. Never leaks the prompt text."""
        return {n: {"version": r["version"], "hash": r["hash"], "len": r["len"],
                    "history": len(self._hist.get(n, []))}
                for n, r in sorted(self._cur.items())}
