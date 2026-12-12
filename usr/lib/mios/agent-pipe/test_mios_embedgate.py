#!/usr/bin/env python3
# AI-hint: Stdlib unit test for mios_pipe.routing.embedgate -- embedding concurrency cap and chat-first yielding.
# AI-doc: usr/share/doc/mios/manual/routing.md
"""Unit tests for the embedding gate (no model, no network)."""

import asyncio
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from mios_pipe.routing import embedgate as eg


def _run(coro):
    return asyncio.run(coro)


def test_concurrency_cap():
    eg.configure(embed_concurrency=1, embed_yield_max_s=5.0, embed_slow_log_s=999.0)
    peak = 0
    live = 0

    async def one():
        nonlocal peak, live
        async with eg.embed_slot("t", background=False):
            live += 1
            peak = max(peak, live)
            await asyncio.sleep(0.02)
            live -= 1

    async def main():
        await asyncio.gather(*(one() for _ in range(5)))

    _run(main())
    assert peak == 1, peak


def test_cap_of_two_allows_two():
    eg.configure(embed_concurrency=2, embed_yield_max_s=5.0, embed_slow_log_s=999.0)
    peak = 0
    live = 0

    async def one():
        nonlocal peak, live
        async with eg.embed_slot("t", background=False):
            live += 1
            peak = max(peak, live)
            await asyncio.sleep(0.02)
            live -= 1

    async def main():
        await asyncio.gather(*(one() for _ in range(6)))

    _run(main())
    assert peak == 2, peak


def test_background_waits_for_chat_turn():
    eg.configure(embed_concurrency=1, embed_yield_max_s=5.0, embed_slow_log_s=999.0)
    order = []

    async def chat():
        async with eg.chat_turn():
            order.append("chat-start")
            await asyncio.sleep(0.6)
            order.append("chat-end")

    async def bg():
        await asyncio.sleep(0.05)
        async with eg.embed_slot("bg", background=True):
            order.append("bg-embed")

    async def main():
        await asyncio.gather(chat(), bg())

    _run(main())
    assert order == ["chat-start", "chat-end", "bg-embed"], order
    assert eg.chat_active() == 0


def test_foreground_does_not_wait_for_chat():
    eg.configure(embed_concurrency=1, embed_yield_max_s=5.0, embed_slow_log_s=999.0)
    order = []

    async def chat():
        async with eg.chat_turn():
            order.append("chat-start")
            await asyncio.sleep(0.6)
            order.append("chat-end")

    async def fg():
        await asyncio.sleep(0.05)
        async with eg.embed_slot("fg", background=False):
            order.append("fg-embed")

    async def main():
        await asyncio.gather(chat(), fg())

    _run(main())
    assert order == ["chat-start", "fg-embed", "chat-end"], order


def test_background_never_starves():
    eg.configure(embed_concurrency=1, embed_yield_max_s=0.3, embed_slow_log_s=999.0)
    order = []

    async def chat():
        async with eg.chat_turn():
            await asyncio.sleep(1.5)
            order.append("chat-end")

    async def bg():
        await asyncio.sleep(0.05)
        async with eg.embed_slot("bg", background=True):
            order.append("bg-embed")

    async def main():
        await asyncio.gather(chat(), bg())

    _run(main())
    assert order == ["bg-embed", "chat-end"], order


def test_chat_counter_released_on_error():
    async def main():
        try:
            async with eg.chat_turn():
                raise RuntimeError("boom")
        except RuntimeError:
            pass

    _run(main())
    assert eg.chat_active() == 0


if __name__ == "__main__":
    fns = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
    for fn in fns:
        fn()
        print("ok", fn.__name__)
    print(f"all {len(fns)} tests passed")
