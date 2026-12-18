# AI-hint: OpenAI-compatible wire models: chat-completions, embeddings, /v1/dispatch envelope, /v1/agents directory, LoRA load.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
from __future__ import annotations

from typing import Any, Dict, List, Optional, Union

from pydantic import BaseModel, ConfigDict, Field


class _Wire(BaseModel):
    """Base: unmodeled fields pass through (degrade-open)."""
    model_config = ConfigDict(extra="allow")


class ChatMessage(_Wire):
    role: str
    content: Optional[Union[str, List[Any]]] = None


class ChatCompletionRequest(_Wire):
    model: Optional[str] = None
    messages: List[ChatMessage]
    stream: bool = False
    temperature: Optional[float] = None
    max_tokens: Optional[int] = None
    tools: Optional[List[Dict[str, Any]]] = None


class ChatCompletionResponse(_Wire):
    id: Optional[str] = None
    object: str = "chat.completion"
    model: Optional[str] = None
    choices: List[Dict[str, Any]] = Field(default_factory=list)
    usage: Optional[Dict[str, Any]] = None


class EmbeddingsRequest(_Wire):
    model: Optional[str] = None
    input: Union[str, List[Any]]


class EmbeddingsResponse(_Wire):
    object: str = "list"
    data: List[Dict[str, Any]] = Field(default_factory=list)
    model: Optional[str] = None


class DispatchEnvelope(_Wire):
    """``/v1/dispatch`` envelope: a task for a named or routed agent."""
    agent: Optional[str] = None
    task: Optional[str] = None
    messages: Optional[List[ChatMessage]] = None


class LoraLoadRequest(_Wire):
    """``POST /v1/inference/lora/load``. Empty strings are rejected by the handler (400)."""
    lora_name: str
    lora_path: str


class AgentDirectoryEntry(_Wire):
    author: str
    name: str
    version: str
    role: str = "general"
    kind: str = ""
    capabilities: List[str] = Field(default_factory=list)
    card: str
    a2a: str


class AgentDirectoryResponse(_Wire):
    object: str = "list"
    provider: Dict[str, Any]
    version: str
    count: int
    card: str
    data: List[AgentDirectoryEntry]
