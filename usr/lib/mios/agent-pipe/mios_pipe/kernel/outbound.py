# AI-hint: One-shot JSON POST that rides the shared pooled client from httpclient._get_client, degrading open to a per-call client only when the pool is unset.
# AI-doc: usr/share/doc/mios/manual/kernel.md
"""Pooled outbound POST for hot paths (planner, compute-need judge)."""

from __future__ import annotations

import httpx

from mios_pipe.kernel import httpclient as _pool


async def post_json(url: str, *, json, headers, timeout: float) -> httpx.Response:
    """POST through the shared pool; per-call client only if the pool is unset.

    The shared client carries no read timeout, so the caller's bound is applied
    per request, keeping behaviour identical to the former per-call client.
    """
    if _pool._client is not None:
        return await _pool._client.post(url, json=json, headers=headers,
                                        timeout=timeout)
    async with httpx.AsyncClient(timeout=timeout) as s:
        return await s.post(url, json=json, headers=headers)
