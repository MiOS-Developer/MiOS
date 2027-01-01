# AI-hint: A2A v1.0 AgentCard schema (pydantic) and pure builder, extracted from federation/a2a.py.
# AI-related: mios_pipe/federation/a2a.py, mios_pipe/federation/agentcard_sign.py, mios_pipe/federation/payload_negotiation.py
"""Unsigned A2A AgentCard: pydantic model plus a pure builder.

No FastAPI or server state is imported here; ``a2a.py`` injects the registry,
lane helpers and SSOT values, then signs the result (agentcard_sign.py)."""

from __future__ import annotations

from typing import Any, Callable, Optional

from pydantic import BaseModel, ConfigDict, Field

from mios_pipe.federation import payload_negotiation as _pn


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", populate_by_name=True)


class AgentSkill(_Strict):
    id: str
    name: str
    description: str
    tags: list
    inputModes: list[str]
    outputModes: list[str]


class AgentInterface(_Strict):
    url: str
    protocolBinding: str
    protocolVersion: str


class AgentProvider(_Strict):
    organization: str
    url: str


class AgentExtension(_Strict):
    uri: str
    description: str
    required: bool
    params: dict[str, Any]


class AgentCapabilities(_Strict):
    streaming: bool
    pushNotifications: bool
    extensions: Optional[list[AgentExtension]] = None


class AgentCard(_Strict):
    """Field order is the served key order (byte-parity with the signed card)."""
    name: str
    description: str
    version: str
    supportedInterfaces: list[AgentInterface]
    provider: AgentProvider
    capabilities: AgentCapabilities
    defaultInputModes: list[str]
    defaultOutputModes: list[str]
    skills: list[AgentSkill]
    x_mios: dict[str, Any] = Field(alias="x-mios")
    securitySchemes: dict[str, Any]
    security: Optional[list[dict[str, list]]] = None
    signatures: Optional[list[dict[str, Any]]] = None

    def to_dict(self) -> dict:
        return self.model_dump(by_alias=True, exclude_none=True, mode="json")


def build_agent_card(*, base: str, protocol_version: str, name: str,
                     description: str, version: str, provider_url: str,
                     registry: dict, agent_lane: Callable,
                     agent_skill_tags: Callable, verb_catalog_size: int,
                     security_schemes: dict, require_auth: bool,
                     reasoning_profile: Optional[dict] = None,
                     semantic_frame: bool = False,
                     identity_profile: Optional[dict] = None) -> dict:
    """Render the unsigned card dict; one A2A skill per registry entry.

    `reasoning_profile` / `semantic_frame` publish the payload-negotiation
    extensions (capabilities.extensions[]) and, with frames on, the frame media
    type in the default modes. Neither given = the card carries no extensions."""
    skills = []
    for sname, cfg in registry.items():
        role = str(cfg.get("role", "general"))
        bits = [f"{role} agent on the {agent_lane(cfg)} inference lane"]
        if cfg.get("default"):
            bits.append("primary/default orchestrator")
        if cfg.get("strengths"):
            bits.append("strengths: " + ", ".join(str(s) for s in cfg["strengths"]))
        skills.append({
            "id": sname, "name": f"{sname} ({role})",
            "description": "; ".join(bits), "tags": agent_skill_tags(cfg),
            "inputModes": ["text/plain", "application/json"],
            "outputModes": ["text/plain"],
        })
    frame_modes = [_pn.SEMANTIC_FRAME_MEDIA_TYPE] if semantic_frame else []
    capabilities: dict = {"streaming": True, "pushNotifications": True}
    if reasoning_profile is not None or semantic_frame:
        capabilities["extensions"] = _pn.card_extensions(
            reasoning_profile, semantic_frame=semantic_frame)
    card = {
        "name": name, "description": description, "version": version,
        "supportedInterfaces": [
            {"url": f"{base}/a2a", "protocolBinding": "JSONRPC",
             "protocolVersion": protocol_version},
            {"url": f"{base}/v1", "protocolBinding": "OpenAI",
             "protocolVersion": protocol_version},
        ],
        "provider": {"organization": "MiOS", "url": provider_url},
        "capabilities": capabilities,
        "defaultInputModes": ["text/plain", "application/json", "image/png"]
                             + frame_modes,
        "defaultOutputModes": ["text/plain"] + frame_modes,
        "skills": skills,
        "x-mios": {
            "openai_chat_completions": f"{base}/v1/chat/completions",
            "mcp_server": "mios-mcp-server (stdio JSON-RPC 2.0, spec "
                          "2025-06-18; tool catalog via this server's "
                          "/v1/verbs)",
            "verb_catalog_size": verb_catalog_size,
            "stateTransitionHistory": True,
            "contextSharing": True,
            "identity": dict(identity_profile or {}),
            "discovery": {
                "tools": f"{base}/v1/verbs",
                "tool_search": f"{base}/v1/tool-search",
                "a2a_skill_directory": f"{base}/a2a/skills",
                "capabilities": f"{base}/v1/capabilities",
                "capability_dag": f"{base}/v1/capabilities/dag",
                "context": f"{base}/a2a/contexts/{{contextId}}",
                "health": f"{base}/health",
            },
        },
        "securitySchemes": security_schemes,
    }
    if require_auth:
        card["security"] = [{k: []} for k in security_schemes]
    return AgentCard(**card).to_dict()
