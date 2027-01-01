# AI-hint: WS-A15 MemoryProvider seam plus the STD26-04 MemoryBlock abstraction for typed pgvector-backed memory.
# AI-doc: usr/share/doc/mios/manual/memory.md

from __future__ import annotations

import json
from abc import ABC, abstractmethod
from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from typing import Any, Optional


@dataclass(frozen=True)
class MemoryBlock(Mapping[str, Any]):
    """Typed memory unit independent of its pgvector table row representation."""

    value: str
    label: str = "fact"
    scope: str = "global"
    key: Optional[str] = None
    source: str = "agent"
    owner_user: Optional[str] = None
    metadata: Mapping[str, Any] = field(default_factory=dict)
    embedding: Optional[tuple[float, ...]] = None
    score: Optional[float] = None
    block_id: Optional[str] = None
    timestamp: Any = None
    _row: Mapping[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    def from_row(cls, row: Mapping[str, Any], *, table: str = "agent_memory") -> "MemoryBlock":
        raw = dict(row)
        table_name = str(table or "agent_memory")
        metadata = raw.get("metadata") or {}
        if isinstance(metadata, str):
            try:
                metadata = json.loads(metadata)
            except (TypeError, ValueError):
                metadata = {}
        if not isinstance(metadata, Mapping):
            metadata = {}
        if table_name == "knowledge":
            value = str(raw.get("answer") or "")
            metadata = {**dict(metadata), "question": raw.get("q"),
                        "sources": raw.get("sources") or []}
            label = "knowledge"
        else:
            value = str(raw.get("fact") or raw.get("content") or "")
            label = str(dict(metadata).get("label") or raw.get("source") or "fact")
        emb = raw.get("emb")
        return cls(
            value=value,
            label=label,
            scope=str(raw.get("scope") or "global"),
            key=(str(raw.get("mem_key")) if raw.get("mem_key") is not None else None),
            source=str(raw.get("source") or "agent"),
            owner_user=(str(raw.get("owner_user")) if raw.get("owner_user") is not None else None),
            metadata=dict(metadata),
            embedding=tuple(float(x) for x in emb) if isinstance(emb, (list, tuple)) else None,
            score=(float(raw["score"]) if raw.get("score") is not None else None),
            block_id=(str(raw.get("id")) if raw.get("id") is not None else None),
            timestamp=raw.get("ts"),
            _row=raw,
        )

    def to_fields(self, table: str = "agent_memory") -> dict[str, Any]:
        """Project the logical block into a supported pgvector row shape."""
        table_name = str(table or "agent_memory")
        if table_name == "knowledge":
            question = self.metadata.get("question", self.metadata.get("q"))
            if not isinstance(question, str) or not question.strip():
                raise ValueError("knowledge blocks require metadata.question")
            fields = {"q": question, "answer": self.value,
                      "sources": self.metadata.get("sources") or []}
            if self.owner_user:
                fields["owner_user"] = self.owner_user
            if self.embedding is not None:
                fields["emb"] = list(self.embedding)
            return fields

        if table_name != "agent_memory":
            raise ValueError(f"unsupported memory block table: {table_name!r}")
        metadata = dict(self.metadata)
        if self.label and self.label != "fact":
            metadata.setdefault("label", self.label)
        fields = {"fact": self.value, "scope": self.scope,
                  "source": self.source, "metadata": metadata}
        if self.key:
            fields["mem_key"] = self.key
        if self.owner_user:
            fields["owner_user"] = self.owner_user
        if self.embedding is not None:
            fields["emb"] = list(self.embedding)
        return fields

    def __getitem__(self, key: str) -> Any:
        if key in self._row:
            return self._row[key]
        compat = {
            "id": self.block_id, "fact": self.value, "answer": self.value,
            "content": self.value, "scope": self.scope, "mem_key": self.key,
            "source": self.source, "owner_user": self.owner_user,
            "metadata": self.metadata, "emb": self.embedding,
            "score": self.score, "ts": self.timestamp,
        }
        if key not in compat:
            raise KeyError(key)
        return compat[key]

    def __iter__(self) -> Iterator[str]:
        keys = dict.fromkeys(self._row)
        for key in ("id", "fact", "answer", "content", "scope", "mem_key",
                    "source", "owner_user", "metadata", "emb", "score", "ts"):
            keys.setdefault(key, None)
        return iter(keys)

    def __len__(self) -> int:
        return len(set(self._row) | {"id", "fact", "answer", "content", "scope",
                                     "mem_key", "source", "owner_user", "metadata",
                                     "emb", "score", "ts"})

class MemoryProvider(ABC):
    """The long-term memory backend contract: semantic retrieve + add."""

    @abstractmethod
    async def retrieve(self, qvec, **kw) -> Any:
        """Semantic recall for an embedded query. Keyword args (table/k/owner/...)
        are passed through to the backend unchanged."""
        raise NotImplementedError

    @abstractmethod
    async def add(self, table: str, fields: dict, **kw) -> Any:
        """Persist one memory row to `table`."""
        raise NotImplementedError

    async def retrieve_blocks(self, qvec, **kw) -> list[MemoryBlock]:
        """Recall typed blocks while retaining mapping compatibility with row consumers."""
        table = str(kw.get("table") or "agent_memory")
        rows = await self.retrieve(qvec, **kw)
        return [MemoryBlock.from_row(row, table=table)
                for row in (rows or []) if isinstance(row, Mapping)]

    async def store_block(self, block: MemoryBlock, *, table: str = "agent_memory",
                          **kw) -> Any:
        """Persist a logical block through the provider's existing table writer."""
        if not isinstance(block, MemoryBlock):
            raise TypeError("store_block requires a MemoryBlock")
        return await self.add(table, block.to_fields(table), **kw)

class PgVectorMemoryProvider(MemoryProvider):
    """The default provider: a verbatim pass-through to the injected mios_pg-like
    backend (recall/insert). Holds NO logic of its own, so it is byte-identical
    to the pre-WS-A15 direct calls."""

    name = "pgvector"

    def __init__(self, backend) -> None:
        self._pg = backend

    async def retrieve(self, qvec, **kw) -> Any:
        return await self._pg.recall(qvec, **kw)

    async def add(self, table: str, fields: dict, **kw) -> Any:
        return await self._pg.insert(table, fields, **kw)

_PROVIDERS = {"pgvector": PgVectorMemoryProvider}

def register_provider(name: str, factory) -> None:
    """Register an additional provider factory under `name` (lowercased)."""
    _PROVIDERS[str(name).strip().lower()] = factory

def get_memory_provider(name: str, backend) -> MemoryProvider:
    """Resolve a MemoryProvider by name, constructing it over `backend`.
    FAIL-CLOSED: an unknown name raises ValueError (a typo must not silently
    fall through to an unintended backend). server.py catches this at startup
    and degrades to the default with a loud log."""
    key = str(name or "pgvector").strip().lower() or "pgvector"
    cls = _PROVIDERS.get(key)
    if cls is None:
        raise ValueError(
            f"unknown memory provider {name!r}; known: {sorted(_PROVIDERS)} "
            f"(fail-closed)")
    return cls(backend)

import os
from mios_pipe.kernel.config import env_str   # noqa: E402
import httpx
import logging

log = logging.getLogger("letta-memory")

LETTA_MEMORY_BACKEND = False
_LETTA_CLIENT = None
_conv_key_var = None
_db_create = None
_db_post = None
_db_fire = None

class LettaMemoryClient:
    def __init__(self, endpoint: str):
        self.endpoint = endpoint.rstrip("/")
        self.client = httpx.AsyncClient(base_url=self.endpoint, timeout=15.0)

    async def get_or_create_agent(self, session_id: str) -> str:
        name = session_id or "default"
        try:
            r = await self.client.get("/v1/agents")
            if r.status_code == 200:
                for agent in r.json():
                    if agent.get("name") == name:
                        return agent.get("id")
        except Exception as e:
            log.warning("Letta client get_agents error: %s", e)

        try:
            payload = {
                "name": name,
                "memory": {
                    "blocks": [
                        {"label": "persona", "value": ""},
                        {"label": "human", "value": ""}
                    ]
                }
            }
            r = await self.client.post("/v1/agents", json=payload)
            if r.status_code in (200, 201):
                return r.json().get("id")
        except Exception as e:
            log.warning("Letta client create_agent error: %s", e)
        return name

    async def append_memory(self, session_id: str, label: str, value: str) -> dict:
        agent_id = await self.get_or_create_agent(session_id)
        try:
            r = await self.client.post(
                f"/v1/agents/{agent_id}/memory/blocks",
                json={"label": label, "value": value}
            )
            return {"ok": r.status_code in (200, 201), "status_code": r.status_code}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    async def search_memory(self, session_id: str, query: str) -> dict:
        agent_id = await self.get_or_create_agent(session_id)
        try:
            r = await self.client.get(
                f"/v1/agents/{agent_id}/archival-memory/search",
                params={"query": query}
            )
            if r.status_code == 200:
                results = r.json()
                memories = []
                for item in results:
                    memories.append({
                        "key": item.get("id") or item.get("key") or "letta",
                        "scope": item.get("scope") or "global",
                        "fact": item.get("text") or item.get("fact") or str(item),
                        "source": "letta"
                    })
                return {"ok": True, "count": len(memories), "memories": memories}
            return {"ok": False, "status_code": r.status_code}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    async def trigger_compaction(self, session_id: str):
        agent_id = await self.get_or_create_agent(session_id)
        try:
            await self.client.post(
                f"/v1/agents/{agent_id}/messages",
                json={"role": "system", "text": "Compaction hint: summarize the conversation."}
            )
        except Exception as e:
            log.warning("Letta client compaction error: %s", e)

    async def flush_oldest(self, session_id: str):
        agent_id = await self.get_or_create_agent(session_id)
        try:
            await self.client.delete(f"/v1/agents/{agent_id}/in-context-messages/oldest")
        except Exception as e:
            log.warning("Letta client flush oldest error: %s", e)

    async def sync_to_pg(self, session_id: str, db_create_func):
        agent_id = await self.get_or_create_agent(session_id)
        try:
            r = await self.client.get(f"/v1/agents/{agent_id}/memory")
            if r.status_code == 200:
                blocks = r.json().get("blocks") or []
                for b in blocks:
                    val = b.get("value") or ""
                    if val.strip():
                        label = str(b.get("label") or "core")
                        block = MemoryBlock(
                            value=f"[{label}] {val}", label=label,
                            scope=f"conversation:{session_id}",
                            key=f"letta-{label}", source="letta",
                            metadata={"label": label},
                        )
                        db_create_func("agent_memory", block.to_fields())
        except Exception as e:
            log.warning("Letta client sync_to_pg error: %s", e)

def configure_letta(*, toml_section_func, conv_key_var, db_create, db_post, db_fire):
    global LETTA_MEMORY_BACKEND, _LETTA_CLIENT, _conv_key_var, _db_create, _db_post, _db_fire
    _conv_key_var = conv_key_var
    _db_create = db_create
    _db_post = db_post
    _db_fire = db_fire

    letta_cfg = (toml_section_func("agents") or {}).get("letta", {})
    LETTA_MEMORY_BACKEND = str(
        env_str("MIOS_LETTA_MEMORY_BACKEND")
        or letta_cfg.get("memory_backend", "false")
    ).strip().lower() in {"1", "true", "yes"}
    letta_endpoint = str(
        env_str("MIOS_LETTA_ENDPOINT")
        or letta_cfg.get("endpoint", "http://localhost:8283")
    )
    if LETTA_MEMORY_BACKEND:
        _LETTA_CLIENT = LettaMemoryClient(letta_endpoint)

async def letta_dispatch_handler(tool: str, args: dict, session_id: Optional[str]) -> Optional[dict]:
    if not LETTA_MEMORY_BACKEND or not _LETTA_CLIENT:
        return None

    sid = session_id or (_conv_key_var.get() if _conv_key_var else None) or "default"

    if tool in ("remember", "memory_append"):
        fact = args.get("fact") or args.get("text") or args.get("memory") or args.get("content") or ""
        scope = args.get("scope") or "global"
        key = args.get("key") or args.get("id") or args.get("name") or args.get("label") or f"m{abs(hash(fact)) % (10**10)}"
        res = await _LETTA_CLIENT.append_memory(sid, key, fact)
        if res.get("ok"):
            if _LETTA_CLIENT and _db_fire and _db_post and _db_create:
                await _LETTA_CLIENT.sync_to_pg(sid, lambda table, fields: _db_fire(_db_post(_db_create(table, fields, now_fields=("ts",)))))
            return {"success": True, "tool": tool, "args": args, "output": json.dumps({"ok": True, "op": "add", "key": key, "scope": scope, "stored": True}), "stderr": "", "exit_code": 0}
        else:
            return {"success": False, "tool": tool, "args": args, "output": "", "stderr": res.get("error", "letta error"), "exit_code": 1}

    if tool in ("memory_update", "memory_replace"):
        fact = args.get("fact") or args.get("text") or args.get("memory") or args.get("content") or ""
        key = args.get("key") or args.get("id") or args.get("name") or args.get("label") or ""
        res = await _LETTA_CLIENT.append_memory(sid, key, fact)
        if res.get("ok"):
            if _LETTA_CLIENT and _db_fire and _db_post and _db_create:
                await _LETTA_CLIENT.sync_to_pg(sid, lambda table, fields: _db_fire(_db_post(_db_create(table, fields, now_fields=("ts",)))))
            return {"success": True, "tool": tool, "args": args, "output": json.dumps({"ok": True, "op": "update", "key": key, "updated": 1, "matched": True}), "stderr": "", "exit_code": 0}
        else:
            return {"success": False, "tool": tool, "args": args, "output": "", "stderr": res.get("error", "letta error"), "exit_code": 1}

    if tool in ("recall", "memory_search"):
        query = args.get("query") or args.get("fact") or args.get("scope") or ""
        res = await _LETTA_CLIENT.search_memory(sid, query)
        if res.get("ok"):
            return {"success": True, "tool": tool, "args": args, "output": json.dumps(res), "stderr": "", "exit_code": 0}
        else:
            return {"success": False, "tool": tool, "args": args, "output": "", "stderr": res.get("error", "letta error"), "exit_code": 1}

    if tool == "memory_forget":
        key = args.get("key") or args.get("id") or args.get("name") or ""
        res = await _LETTA_CLIENT.append_memory(sid, key, "")
        if res.get("ok"):
            if _LETTA_CLIENT and _db_fire and _db_post and _db_create:
                await _LETTA_CLIENT.sync_to_pg(sid, lambda table, fields: _db_fire(_db_post(_db_create(table, fields, now_fields=("ts",)))))
            return {"success": True, "tool": tool, "args": args, "output": json.dumps({"ok": True, "op": "forget", "key": key}), "stderr": "", "exit_code": 0}
        else:
            return {"success": False, "tool": tool, "args": args, "output": "", "stderr": res.get("error", "letta error"), "exit_code": 1}

    return None
