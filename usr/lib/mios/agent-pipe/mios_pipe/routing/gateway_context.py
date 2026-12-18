# AI-hint: Typed injected context for the gateway queue seam (replaces server.py-set module globals).
# AI-related: ./gateway_queue.py, ../../server.py, ../../test_mios_gateway_queue.py
"""Typed context for gateway_queue: capability catalogs, trace hook, and the
smolagents tool manifest / LiteLLMModel config as pydantic models.

No smolagents import here, so the seam is testable in isolation."""

from __future__ import annotations

from typing import Any, Callable, Dict, List, Optional

from pydantic import BaseModel, ConfigDict, Field


class GatewayContext(BaseModel):
    """Everything server.py used to monkey-set on gateway_queue."""
    model_config = ConfigDict(arbitrary_types_allowed=True, extra="forbid")

    verb_catalog: Dict[str, Any] = Field(default_factory=dict)
    recipes: Dict[str, Any] = Field(default_factory=dict)
    skills: Dict[str, Any] = Field(default_factory=dict)
    trace_span: Optional[Callable[..., Any]] = None


class ToolInput(BaseModel):
    type: str = "string"
    description: str = ""
    nullable: bool = False


class ToolManifestEntry(BaseModel):
    """One smolagents tool: name, description, kind (verb/recipe/skill), inputs."""
    name: str
    description: str = ""
    kind: str
    inputs: Dict[str, ToolInput] = Field(default_factory=dict)


class LiteLLMConfig(BaseModel):
    """Constructor kwargs for smolagents LiteLLMModel."""
    model_name: str
    api_base: str
    api_key: str = "none"

    def model_kwargs(self) -> Dict[str, str]:
        return {"model_id": "openai/" + self.model_name,
                "api_base": self.api_base, "api_key": self.api_key}


def tool_manifest(tools: List[Any]) -> List[ToolManifestEntry]:
    """Validate built tools against the manifest schema."""
    return [ToolManifestEntry(name=t.name, description=t.description, kind=t.kind,
                              inputs=t.inputs) for t in tools]
