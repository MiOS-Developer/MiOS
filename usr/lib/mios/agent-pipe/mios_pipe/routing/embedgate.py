# AI-hint: Embedding gate -- caps in-flight /v1/embeddings on the shared light lane and lets live chat turns go first.
# AI-doc: usr/share/doc/mios/manual/routing.md
"""Embedding gate for the agent-pipe.

The light lane (mios-llm-light, llama-swap) serves the everyday chat models
AND the embedding model. Back-to-back background embedding batches (the
/v1/embeddings proxy for other nodes, warm-ups) used to run several at once,
25-60 s each, and starved live chat streams until clients gave up.

Two rules, both read from [agent_pipe] in mios.toml:

* ``embed_concurrency``: at most this many embedding requests in flight from
  this process (default 1).
* ``embed_yield_max_s``: a BACKGROUND embed waits while any chat turn is in
  flight, for at most this many seconds (default 30), then runs anyway so it
  can never starve. Foreground embeds (a chat turn's own tool selection) never
  wait for chat.

Every slot logs its caller when it is slow (``embed_slow_log_s``, default 10),
so the journal names who floods the lane instead of a bare httpx line.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import time
from typing import AsyncIterator, Optional

log = logging.getLogger("mios-agent-pipe")

_DEFAULTS = {"embed_concurrency": 1, "embed_yield_max_s": 30.0, "embed_slow_log_s": 10.0}
_POLL_S = 0.25

_chat_active = 0
_sem: Optional[asyncio.Semaphore] = None
_sem_size = 0
_cfg_cache: Optional[dict] = None


def _config() -> dict:
    global _cfg_cache
    if _cfg_cache is None:
        sec: dict = {}
        try:
            from mios_pipe.kernel.config import _toml_section
            sec = _toml_section("agent_pipe") or {}
        except Exception:  # noqa: BLE001 - config is optional; defaults apply
            sec = {}
        out = dict(_DEFAULTS)
        for key, default in _DEFAULTS.items():
            try:
                val = type(default)(sec.get(key, default))
                if val > 0:
                    out[key] = val
            except (TypeError, ValueError):
                pass
        _cfg_cache = out
    return _cfg_cache


def configure(**values) -> None:
    """Override settings (tests, or a reload); resets the semaphore."""
    global _cfg_cache, _sem, _sem_size
    cfg = dict(_DEFAULTS)
    cfg.update({k: v for k, v in values.items() if k in _DEFAULTS})
    _cfg_cache = cfg
    _sem = None
    _sem_size = 0


def _semaphore() -> asyncio.Semaphore:
    global _sem, _sem_size
    size = int(_config()["embed_concurrency"])
    if _sem is None or _sem_size != size:
        _sem = asyncio.Semaphore(size)
        _sem_size = size
    return _sem


def chat_active() -> int:
    return _chat_active


@contextlib.asynccontextmanager
async def chat_turn() -> AsyncIterator[None]:
    """Mark a chat turn in flight for as long as the block runs."""
    global _chat_active
    _chat_active += 1
    try:
        yield
    finally:
        _chat_active -= 1


@contextlib.asynccontextmanager
async def embed_slot(caller: str, *, background: bool, inputs: int = 1) -> AsyncIterator[None]:
    """Hold one embedding slot. Background callers first yield to live chat."""
    cfg = _config()
    started = time.monotonic()
    if background and _chat_active > 0:
        deadline = started + float(cfg["embed_yield_max_s"])
        while _chat_active > 0 and time.monotonic() < deadline:
            await asyncio.sleep(_POLL_S)
    async with _semaphore():
        ran = time.monotonic()
        try:
            yield
        finally:
            done = time.monotonic()
            if done - started >= float(cfg["embed_slow_log_s"]):
                log.warning(
                    "slow embed: caller=%s inputs=%d waited=%.1fs ran=%.1fs",
                    caller, inputs, ran - started, done - ran)
