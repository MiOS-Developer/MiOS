# AI-hint: Headings for models that think at the same time: one speaks live, the others follow in whole blocks. sse.disconnect_aware_response puts it around every chat stream.
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import collections
import json
import time

HOLD_S = 2.0  # the longest time that a model's text waits for the model that speaks
MAX_FRAME = 8 * 1024 * 1024
clock = time.monotonic
PROCESSORS = {"cpu": "CPU", "gpu": "GPU", "igpu": "GPU", "tpu": "TPU", "npu": "NPU",
              "verb": "CPU"}  # a MiOS tool, not a model

in_full = False  # [observability].debug_headings
_registry, _this, _others = {}, {}, {}  # the agents and lanes, this machine, the other machines


def configure(registry, this, others, role, *, debug_headings):
    global _registry, _this, _others, in_full
    _registry, _this, _others = registry, this, others
    in_full = role == "dev" if debug_headings == "auto" else debug_headings in ("on", True)


def hardware(endpoint, lane=""):
    """The processor and the machine behind a model's address, as far as mios.toml knows them."""
    def host(value):
        return str(value or "").split("://")[-1].split("/")[0].replace("127.0.0.1", "localhost")

    address, row = host(endpoint), {}
    for name, cfg in _registry.items():
        # A [nodes.*] lane says what it runs on. An agent can share its address.
        if address and host(cfg.get("endpoint")) == address and (not row or name.startswith("node:")):
            row = cfg
    blade = row.get("blade")
    here = not address or address.startswith("localhost")
    machine = _this if here else _others.get(blade, {"machine": blade})
    facts = {"processor": PROCESSORS.get(row.get("lane") or lane), **machine}
    return {key: value for key, value in facts.items() if value}


def label(who):
    """The heading of one participant: its kind of processor, or everything in debug mode."""
    processor = who.get("processor") or "unknown processor"
    parts = [processor] if not in_full else [processor, *(who.get(key) for key in (
        "arch", "type", "machine", "lane", "stage", "model", "agent", "kind"))]
    return " · ".join(" ".join(str(part).split())[:120] for part in parts if part)


def _frame(chunk):
    """(payload, choice, delta) of one complete chat frame, or None for anything else."""
    raw = chunk.encode("utf-8") if isinstance(chunk, str) else chunk
    if (not isinstance(raw, bytes) or len(raw) > MAX_FRAME
            or not raw.startswith(b"data: ") or not raw.endswith(b"\n\n")):
        return None
    try:
        payload = json.loads(raw[6:])
        choice, = payload["choices"]
        delta = choice["delta"]
    except (ValueError, TypeError, KeyError, RecursionError):
        return None
    return (payload, choice, delta) if isinstance(delta, dict) else None


class ParticipantDisplay:
    """The chat stream with a heading wherever another model speaks.

    Many models can think at the same time, word by word. One of them speaks live; the text
    of the others waits and follows in whole blocks, with one heading each. Every piece is
    sent, and the pieces of one model keep their order. The answer itself never waits."""

    def __init__(self, source):
        self.source = source
        self.chunks = aiter(source)
        self.ready = collections.deque()  # to send now
        self.waiting = {}  # model -> the pieces that wait for the model that speaks
        self.since = 0.0  # when the first of them came
        self.live = None  # the model that speaks
        self.heading = None  # the last heading that was sent

    def __aiter__(self):
        return self

    async def __anext__(self):
        while not self.ready:
            try:
                chunk = await anext(self.chunks)
            except StopAsyncIteration:
                self._release()
                if not self.ready:
                    raise
            else:
                self._take(chunk)
        return self.ready.popleft()

    async def aclose(self):
        close = getattr(self.source, "aclose", None)
        if close is not None:
            await close()

    def _take(self, chunk):
        payload, choice, delta = frame = _frame(chunk) or ({}, {}, {})
        text = delta.get("reasoning_content") or delta.get("reasoning")
        who = payload.get("mios_participant")
        answer = delta.get("content") or delta.get("tool_calls") or choice.get("finish_reason")
        if isinstance(who, dict) and isinstance(who.get("id"), str) and not answer:
            self._speak(who, chunk, frame, text if isinstance(text, str) else "")
        elif payload and not (answer or text):
            self.ready.append(chunk)  # only a status
        else:
            self._release()
            self.ready.append(chunk)
            if chunk[:1] not in (b"", "", b":", ":"):  # a heartbeat is not text
                self.live = self.heading = None

    def _speak(self, who, chunk, frame, text):
        name, piece = who["id"], (who, chunk, frame, text)
        if text and self.live is None:
            self.live = name
        if name in self.waiting or (text and name != self.live):
            if not self.waiting:
                self.since = clock()
            self.waiting.setdefault(name, []).append(piece)
        else:
            self._send(*piece)
        if self.waiting and (self.live is None or clock() - self.since >= HOLD_S):
            self._release()

    def _release(self):
        waiting, self.waiting = self.waiting, {}
        for name, pieces in waiting.items():
            self.live = name
            for piece in pieces:
                self._send(*piece)

    def _send(self, who, chunk, frame, text):
        if who.get("kind") in ("done", "error") and who["id"] == self.live:
            self.live = None
        heading = who["id"], label(who)
        if text and heading != self.heading:
            self.heading = heading
            payload, _, delta = frame
            for field in ("reasoning_content", "reasoning"):
                if field in delta:
                    delta[field] = f"\n[{heading[1]}] {text}"
            chunk = ("data: " + json.dumps(payload) + "\n\n").encode("utf-8")
        self.ready.append(chunk)
