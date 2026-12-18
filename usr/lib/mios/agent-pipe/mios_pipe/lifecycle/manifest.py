# AI-hint: WS-A1 anti-drift manifest projection -- the PURE core that projects the live verb catalog (mios.toml [verbs.*]) into a deterministic ai...
# AI-doc: usr/share/doc/mios/manual/lifecycle.md

from __future__ import annotations

import json
from typing import Any, Dict, List, Optional

def load_verbs_from_toml(toml_path: str) -> Dict[str, Dict[str, Any]]:
    """Parse mios.toml [verbs.*] into {name: spec}, section-gated exactly like
    the agent-pipe _load_verb_catalog (entries lacking `section` are the
    configurator's UI buttons, not agent verbs -- skipped)."""
    try:
        import tomllib as _toml
    except ImportError:  # pragma: no cover
        import tomli as _toml  # type: ignore
    with open(toml_path, "rb") as fh:
        data = _toml.load(fh)
    out: Dict[str, Dict[str, Any]] = {}
    verbs = data.get("verbs") or {}
    if isinstance(verbs, dict):
        for name, cfg in verbs.items():
            if isinstance(cfg, dict) and "section" in cfg:
                out[str(name)] = cfg
    return out

def project_verb_catalog(catalog: Dict[str, Dict[str, Any]], *, version: str = "v1") -> Dict[str, Any]:
    """Render the verb catalog into a deterministic manifest object. Stable:
    verbs sorted by name, a fixed field subset, so re-running yields identical
    bytes unless the SSOT actually changed (the property the drift gate needs).
    Hidden verbs are still projected (they remain dispatchable) but flagged."""
    data: List[Dict[str, Any]] = []
    for name in sorted(catalog or {}):
        spec = catalog.get(name) or {}
        if not isinstance(spec, dict):
            continue
        entry = {
            "name": str(name),
            "model_name": str(spec.get("model_name") or "").strip(),
            "section": str(spec.get("section", "Misc")),
            "sig": str(spec.get("sig", "")),
            "description": str(spec.get("desc", "")),
            "tier": str(spec.get("tier", "common")),
            "permission": str(spec.get("permission", "read")),
            "hidden": bool(spec.get("hidden", False)),
        }
        cg = str(spec.get("conflict_group") or "").strip()
        if cg:
            entry["conflict_group"] = cg
        try:
            pl = int(spec.get("parallel_limit") or 0)
        except (TypeError, ValueError):
            pl = 0
        if pl >= 1:
            entry["parallel_limit"] = pl
        data.append(entry)
    return {
        "object": "mios.verb.catalog",
        "version": version,
        "registry_kind": "verb-catalog",   # NOT the hermes-build-tools registry
        "generated": True,                  # machine-projected from mios.toml [verbs.*]
        "source": "/usr/share/mios/mios.toml#[verbs.*]",
        "count": len(data),
        "data": data,
    }

def diff_manifest(generated: Dict[str, Any], committed: Dict[str, Any]) -> List[str]:
    """Return a list of human-readable differences between a freshly-generated
    manifest and the committed one (empty == in sync). Compares the `data`
    entries by name + the count; ignores volatile top-level fields. Used by the
    --check drift gate."""
    diffs: List[str] = []
    if not isinstance(committed, dict):
        return ["committed manifest missing or unparseable"]
    g = {e["name"]: e for e in (generated.get("data") or []) if isinstance(e, dict) and e.get("name")}
    c = {e["name"]: e for e in (committed.get("data") or []) if isinstance(e, dict) and e.get("name")}
    for name in sorted(set(g) - set(c)):
        diffs.append(f"+ verb '{name}' in SSOT but not in committed manifest")
    for name in sorted(set(c) - set(g)):
        diffs.append(f"- verb '{name}' in committed manifest but not in SSOT")
    for name in sorted(set(g) & set(c)):
        if g[name] != c[name]:
            diffs.append(f"~ verb '{name}' changed (regenerate the manifest)")
    if committed.get("registry_kind") != "verb-catalog":
        diffs.append("committed manifest registry_kind != 'verb-catalog'")
    return diffs

# ---------------------------------------------------------------------------
# AGNTCY OASF manifest model (task 1766). The served document is a projection
# of SSOT: identity keys from mios.toml [agntcy], name/version/skills from the
# agent card, tools from [verbs.*]. A missing [agntcy] section degrades open to
# the defaults below (the pre-model literals), so the served bytes are unchanged.
# ---------------------------------------------------------------------------
import os
from mios_pipe.kernel.config import env_str

from pydantic import BaseModel, ConfigDict, Field

_OASF_DEFAULT = "0.7.0"


class AiManifest(BaseModel):
    """OASF agent manifest. Field order is the served key order."""

    model_config = ConfigDict(populate_by_name=True)

    schema_url: str = Field(alias="$schema")
    oasf_version: str
    id: str
    name: Optional[str]
    description: Optional[str]
    version: Optional[str]
    vendor: str
    homepage: Optional[str]
    license: str
    protocols: List[Dict[str, Any]]
    capabilities: Dict[str, bool]
    features: List[Dict[str, Any]]
    resources: List[Dict[str, Any]]
    x_mios: Dict[str, Any] = Field(alias="x-mios")

    def served(self) -> Dict[str, Any]:
        """The JSON object served: aliased keys, declared order."""
        return self.model_dump(by_alias=True)


def build_ai_manifest(
    card: Dict[str, Any],
    verb_catalog: Optional[Dict[str, Dict[str, Any]]],
    agent_count: int,
    cfg: Optional[Dict[str, Any]],
    *,
    base: str,
    mcp_port: int,
    a2a_version: str,
) -> AiManifest:
    """Project the agent card, verb catalog and mios.toml [agntcy] into AiManifest."""
    c: Dict[str, Any] = cfg if isinstance(cfg, dict) else {}
    oasf = str(c.get("oasf_version") or _OASF_DEFAULT)
    mcp_ver = str(c.get("mcp_protocol_version") or "2025-06-18")
    caps = card.get("capabilities") or {}
    features: List[Dict[str, Any]] = []
    for sk in card.get("skills") or []:
        tags = list(sk.get("tags") or [])
        features.append({
            "name": sk.get("id"),
            "display_name": sk.get("name"),
            "description": sk.get("description"),
            "category": tags[0] if tags else "general",
            "tags": tags,
            "input_modes": sk.get("inputModes") or [],
            "output_modes": sk.get("outputModes") or [],
        })
    resources: List[Dict[str, Any]] = []
    for vname, vcfg in (verb_catalog or {}).items():
        if not isinstance(vcfg, dict) or str(vcfg.get("tier", "")).lower() == "rare":
            continue
        resources.append({
            "name": vname,
            "kind": "tool",
            "section": vcfg.get("section"),
            "description": vcfg.get("desc"),
            "permission": vcfg.get("permission", "read"),
        })
    protocols: List[Dict[str, Any]] = [
        {"name": "A2A", "version": a2a_version, "endpoints": {
            "agent_card": f"{base}/.well-known/agent-card.json",
            "task_rpc": f"{base}/a2a",
            "context": f"{base}/a2a/contexts/{{contextId}}",
            "peers": f"{base}/v1/a2a/peers",
            "skills": f"{base}/v1/a2a/skills",
            "dispatch": f"{base}/v1/a2a/dispatch"}},
        {"name": "MCP", "version": mcp_ver, "transport": "streamable-http",
         "endpoints": {
            "server": f"http://127.0.0.1:{mcp_port}/",
            "clients": f"{base}/v1/mcp/clients",
            "tools": f"{base}/v1/mcp/tools",
            "dispatch": f"{base}/v1/mcp/dispatch"}},
        {"name": "OpenAI", "version": "v1", "endpoints": {
            "chat_completions": f"{base}/v1/chat/completions",
            "verbs": f"{base}/v1/verbs",
            "tool_search": f"{base}/v1/tool-search"}},
    ]
    return AiManifest.model_validate({
        "$schema": f"https://github.com/agntcy/oasf/blob/main/schema/v{oasf}/agent.json",
        "oasf_version": oasf,
        "id": env_str("MIOS_AGNTCY_AGENT_ID", str(c.get("agent_id") or "agent.mios.local-mios")),
        "name": card.get("name"),
        "description": card.get("description"),
        "version": card.get("version"),
        "vendor": str(c.get("vendor") or "MiOS"),
        "homepage": (card.get("provider") or {}).get("url"),
        "license": env_str("MIOS_AGNTCY_LICENSE", str(c.get("license") or "MIT")),
        "protocols": protocols,
        "capabilities": {
            "streaming": caps.get("streaming", False),
            "tool_use": True,
            "shared_context": (card.get("x-mios") or {}).get("contextSharing", False),
            "federated_discovery": True,
            "agent_to_agent_delegation": True,
            "push_notifications": caps.get("pushNotifications", False),
        },
        "features": features,
        "resources": resources,
        "x-mios": {
            "source": "agent-pipe SSOT (mios.toml [agents.*] + [verbs.*])",
            "verb_catalog_size": len(verb_catalog or {}),
            "agents_in_registry": agent_count,
        },
    })
