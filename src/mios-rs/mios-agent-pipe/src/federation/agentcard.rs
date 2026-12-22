// AI-hint: Builds the unsigned agent card that tells other agents what this node offers.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/agentcard_sign.rs, usr/share/mios/ai/v1/agent-card.schema.json
use crate::{
    app::App,
    federation::payload_negotiation::{card_extensions, SEMANTIC_FRAME_MEDIA_TYPE},
    py,
    routing::agentreg::agent_lane,
    server::registries::agent_skill_tags,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct AgentCardInput<'a> {
    pub base: &'a str,
    pub protocol_version: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub version: &'a str,
    pub provider_url: &'a str,
    /// The agent registry: name to agent configuration.
    pub registry: &'a Value,
    pub verb_catalog_size: usize,
    /// Scheme name to scheme object.
    pub security_schemes: &'a Value,
    pub require_auth: bool,
    pub reasoning_profile: Option<&'a Value>,
    pub semantic_frame: bool,
}

/// The card in its served key order, which its signature covers. For the signed card use `a2a::build_agent_card`.
pub fn build_agent_card(app: &Arc<App>, input: &AgentCardInput) -> Value {
    let AgentCardInput {
        base,
        protocol_version,
        semantic_frame,
        ..
    } = *input;
    let skills: Vec<Value> = input
        .registry
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, cfg)| skill(app, name, cfg))
        .collect();
    let mut capabilities = json!({"streaming": true, "pushNotifications": true});
    if input.reasoning_profile.is_some() || semantic_frame {
        capabilities["extensions"] = card_extensions(input.reasoning_profile, semantic_frame);
    }
    let mut input_modes = vec!["text/plain", "application/json", "image/png"];
    let mut output_modes = vec!["text/plain"];
    if semantic_frame {
        input_modes.push(SEMANTIC_FRAME_MEDIA_TYPE);
        output_modes.push(SEMANTIC_FRAME_MEDIA_TYPE);
    }
    let interface = |path: &str, binding: &str| {
        json!({"url": format!("{base}/{path}"), "protocolBinding": binding,
            "protocolVersion": protocol_version})
    };
    let mut card = json!({
        "name": input.name,
        "description": input.description,
        "version": input.version,
        "supportedInterfaces": [interface("a2a", "JSONRPC"), interface("v1", "OpenAI")],
        "provider": {"organization": "MiOS", "url": input.provider_url},
        "capabilities": capabilities,
        "defaultInputModes": input_modes,
        "defaultOutputModes": output_modes,
        "skills": skills,
        "x-mios": {
            "openai_chat_completions": format!("{base}/v1/chat/completions"),
            "mcp_server": "mios-mcp-server (stdio JSON-RPC 2.0, spec 2025-06-18; tool catalog via this server's /v1/verbs)",
            "verb_catalog_size": input.verb_catalog_size,
            "stateTransitionHistory": true,
            "contextSharing": true,
            "discovery": {
                "tools": format!("{base}/v1/verbs"),
                "tool_search": format!("{base}/v1/tool-search"),
                "a2a_skill_directory": format!("{base}/a2a/skills"),
                "capabilities": format!("{base}/v1/capabilities"),
                "capability_dag": format!("{base}/v1/capabilities/dag"),
                "context": format!("{base}/a2a/contexts/{{contextId}}"),
                "health": format!("{base}/health"),
            },
        },
        "securitySchemes": input.security_schemes,
    });
    if input.require_auth {
        let schemes = input.security_schemes.as_object().into_iter().flatten();
        card["security"] = schemes
            .map(|(name, _)| Value::from_iter([(name.clone(), json!([]))]))
            .collect();
    }
    card
}

fn skill(app: &Arc<App>, name: &str, cfg: &Value) -> Value {
    let role = cfg
        .get("role")
        .map_or_else(|| "general".to_owned(), py::str);
    let lane = agent_lane(app, cfg);
    let mut about = format!("{role} agent on the {lane} inference lane");
    if py::truthy(&cfg["default"]) {
        about.push_str("; primary/default orchestrator");
    }
    if let Some(strengths) = cfg["strengths"].as_array().filter(|s| !s.is_empty()) {
        let strengths: Vec<String> = strengths.iter().map(py::str).collect();
        about.push_str(&format!("; strengths: {}", strengths.join(", ")));
    }
    json!({
        "id": name,
        "name": format!("{name} ({role})"),
        "description": about,
        "tags": agent_skill_tags(app, cfg),
        "inputModes": ["text/plain", "application/json"],
        "outputModes": ["text/plain"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(registry: Value, require_auth: bool, profile: Option<&Value>, frames: bool) -> Value {
        let input = AgentCardInput {
            base: "http://localhost:8700",
            protocol_version: "1.0",
            name: "MiOS AI",
            description: "d",
            version: "0.2.0",
            provider_url: "u",
            registry: &registry,
            verb_catalog_size: 2,
            security_schemes: &json!({"bearer": {"a": 1}}),
            require_auth,
            reasoning_profile: profile,
            semantic_frame: frames,
        };
        build_agent_card(&App::for_test("", &[]), &input)
    }

    #[test]
    fn a_plain_card_is_byte_for_byte_the_served_one() {
        assert_eq!(
            card(json!({}), false, None, false).to_string(),
            r#"{"name":"MiOS AI","description":"d","version":"0.2.0","supportedInterfaces":[{"url":"http://localhost:8700/a2a","protocolBinding":"JSONRPC","protocolVersion":"1.0"},{"url":"http://localhost:8700/v1","protocolBinding":"OpenAI","protocolVersion":"1.0"}],"provider":{"organization":"MiOS","url":"u"},"capabilities":{"streaming":true,"pushNotifications":true},"defaultInputModes":["text/plain","application/json","image/png"],"defaultOutputModes":["text/plain"],"skills":[],"x-mios":{"openai_chat_completions":"http://localhost:8700/v1/chat/completions","mcp_server":"mios-mcp-server (stdio JSON-RPC 2.0, spec 2025-06-18; tool catalog via this server's /v1/verbs)","verb_catalog_size":2,"stateTransitionHistory":true,"contextSharing":true,"discovery":{"tools":"http://localhost:8700/v1/verbs","tool_search":"http://localhost:8700/v1/tool-search","a2a_skill_directory":"http://localhost:8700/a2a/skills","capabilities":"http://localhost:8700/v1/capabilities","capability_dag":"http://localhost:8700/v1/capabilities/dag","context":"http://localhost:8700/a2a/contexts/{contextId}","health":"http://localhost:8700/health"}},"securitySchemes":{"bearer":{"a":1}}}"#
        );
    }

    #[test]
    fn switches_add_extensions_modes_and_security() {
        let card = card(json!({}), true, Some(&json!({"effort": "high"})), true);
        assert_eq!(
            card["capabilities"].to_string(),
            r#"{"streaming":true,"pushNotifications":true,"extensions":[{"uri":"urn:mios:a2a:ext:reasoning-profile:v1","description":"How this agent reasons (effort, answer style, token budgets), for identity-aware delegation.","required":false,"params":{"effort":"high","style":"balanced"}},{"uri":"urn:mios:a2a:ext:semantic-frame:v1","description":"Compact semantic-frame JSON delegation payload; text/plain remains accepted.","required":false,"params":{"mediaType":"application/vnd.mios.semantic-frame+json","version":1}}]}"#
        );
        assert_eq!(
            card["defaultOutputModes"],
            json!(["text/plain", SEMANTIC_FRAME_MEDIA_TYPE])
        );
        assert_eq!(card["security"], json!([{"bearer": []}]));
    }

    #[test]
    fn every_agent_is_one_skill() {
        let registry = json!({"hermes": {"role": "general", "default": true, "lane": "gpu",
            "strengths": ["reasoning", "tools"]}, "n": {"role": null, "lane": "gpu"}});
        let skills = &card(registry, false, None, false)["skills"];
        assert_eq!(
            skills[0],
            json!({"id": "hermes", "name": "hermes (general)", "description": "general agent on the gpu inference lane; primary/default orchestrator; strengths: reasoning, tools",
                "tags": ["general", "gpu", "reasoning", "tools"],
                "inputModes": ["text/plain", "application/json"], "outputModes": ["text/plain"]})
        );
        assert_eq!(skills[1]["name"], "n (None)");
        assert_eq!(
            skills[1]["description"],
            "None agent on the gpu inference lane"
        );
    }
}
