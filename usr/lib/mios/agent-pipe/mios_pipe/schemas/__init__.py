# AI-hint: Pydantic v2 wire-schema models for the agent-pipe HTTP boundary (OpenAI-shaped, degrade-open).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Typed request/response bodies for the agent-pipe FastAPI surface.

Every model uses ``extra='allow'`` so unmodeled OpenAI fields pass through
unchanged. Routes adopt these one at a time; untyped routes stay raw.
"""
from .wire import (  # noqa: F401
    AgentDirectoryEntry,
    AgentDirectoryResponse,
    ChatCompletionRequest,
    ChatCompletionResponse,
    ChatMessage,
    DispatchEnvelope,
    EmbeddingsRequest,
    EmbeddingsResponse,
    LoraLoadRequest,
)
