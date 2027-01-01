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
    /// `passport::build_agent_identity_profile`, which only a signed card makes credible.
    pub identity_profile: &'a Value,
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
            "identity": input.identity_profile,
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
    use crate::{
        federation::{a2a, payload_negotiation as pn},
        kernel::config::Config,
        routing::agentreg::{load_agent_registry, load_node_pool, AgentRegistry},
    };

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
            identity_profile: &json!({}),
        };
        build_agent_card(&App::for_test("", &[]), &input)
    }

    #[test]
    fn a_card_says_what_the_node_offers() {
        let plain = card(json!({}), false, None, false);
        assert_eq!(
            plain.to_string(),
            r#"{"name":"MiOS AI","description":"d","version":"0.2.0","supportedInterfaces":[{"url":"http://localhost:8700/a2a","protocolBinding":"JSONRPC","protocolVersion":"1.0"},{"url":"http://localhost:8700/v1","protocolBinding":"OpenAI","protocolVersion":"1.0"}],"provider":{"organization":"MiOS","url":"u"},"capabilities":{"streaming":true,"pushNotifications":true},"defaultInputModes":["text/plain","application/json","image/png"],"defaultOutputModes":["text/plain"],"skills":[],"x-mios":{"openai_chat_completions":"http://localhost:8700/v1/chat/completions","mcp_server":"mios-mcp-server (stdio JSON-RPC 2.0, spec 2025-06-18; tool catalog via this server's /v1/verbs)","verb_catalog_size":2,"stateTransitionHistory":true,"contextSharing":true,"identity":{},"discovery":{"tools":"http://localhost:8700/v1/verbs","tool_search":"http://localhost:8700/v1/tool-search","a2a_skill_directory":"http://localhost:8700/a2a/skills","capabilities":"http://localhost:8700/v1/capabilities","capability_dag":"http://localhost:8700/v1/capabilities/dag","context":"http://localhost:8700/a2a/contexts/{contextId}","health":"http://localhost:8700/health"}},"securitySchemes":{"bearer":{"a":1}}}"#,
            "the bytes of a plain card"
        );
        let registry = json!({"hermes": {"role": "general", "default": true, "lane": "gpu",
            "strengths": ["reasoning", "tools"]}, "n": {"role": null, "lane": "gpu"}});
        let agents = card(registry, false, None, false);
        let full = card(json!({}), true, Some(&json!({"effort": "high"})), true);
        assert_eq!(
            full["capabilities"].to_string(),
            r#"{"streaming":true,"pushNotifications":true,"extensions":[{"uri":"urn:mios:a2a:ext:reasoning-profile:v1","description":"Attested reasoning, model-tier, cost and capability metadata for identity-aware delegation.","required":false,"params":{"effort":"high","style":"balanced"}},{"uri":"urn:mios:a2a:ext:semantic-frame:v1","description":"Compact semantic-frame JSON delegation payload; text/plain remains accepted.","required":false,"params":{"mediaType":"application/vnd.mios.semantic-frame+json","version":1}}]}"#,
            "the bytes of the capabilities"
        );
        let rows = json!([
            ["no login needed", plain["security"], null],
            ["login needed", full["security"], [{"bearer": []}]],
            ["the first agent", agents["skills"][0], {"id": "hermes", "name": "hermes (general)",
                "description": "general agent on the gpu inference lane; primary/default orchestrator; strengths: reasoning, tools",
                "tags": ["general", "gpu", "reasoning", "tools"],
                "inputModes": ["text/plain", "application/json"], "outputModes": ["text/plain"]}],
            ["an agent without a role", agents["skills"][1]["name"], "n (None)"],
            ["its description", agents["skills"][1]["description"], "None agent on the gpu inference lane"],
        ]);
        for row in rows.as_array().unwrap() {
            assert_eq!(row[1], row[2], "{}", row[0]);
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let schema = root.join("usr/share/mios/ai/v1/agent-card.schema.json");
        let mut schema: Value = serde_json::from_slice(&std::fs::read(schema).unwrap()).unwrap();
        // The schema of an older tree has none of these.
        let profile = &mut schema["$defs"]["ReasoningProfile"]["properties"];
        for (name, rule) in [
            (
                "modelTier",
                json!({"enum": ["light", "standard", "heavy", "adaptive"]}),
            ),
            ("costHint", json!({"type": "number", "exclusiveMinimum": 0})),
            (
                "capabilities",
                json!({"type": "array", "items": {"type": "string"}}),
            ),
        ] {
            let known = profile.as_object_mut().unwrap();
            known.entry(name).or_insert(rule);
        }
        jsonschema::meta::validate(&schema).unwrap();
        let of_card = jsonschema::validator_for(&schema).unwrap();
        let on_frame = json!({"$ref": "#/$defs/SemanticFrame", "$defs": schema["$defs"]});
        let of_frame = jsonschema::validator_for(&on_frame).unwrap();
        let frames = SEMANTIC_FRAME_MEDIA_TYPE;
        // The settings, the profile and formats of the card this node then serves, and what a peer negotiates from it.
        let rows = json!([
            [{"MIOS_A2A_REASONING_EFFORT": "high", "MIOS_A2A_REASONING_STYLE": "concise",
                "MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS": "2048"},
                [{"effort": "high", "style": "concise", "maxOutputTokens": 2048, "modelTier": "adaptive", "costHint": 1.0,
                    "capabilities": ["chat"]}, {"mediaType": frames, "version": 1}],
                ["text/plain", "application/json", "image/png", frames], ["text/plain", frames], "semantic-frame"],
            [{"MIOS_A2A_REASONING_EFFORT": "low", "MIOS_A2A_REASONING_STYLE": "detailed",
                "MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS": "900", "MIOS_A2A_REASONING_CONTEXT_WINDOW": "bogus",
                "MIOS_A2A_PAYLOAD_SEMANTIC_FRAME": "false",
                "MIOS_A2A_REASONING_MODEL_TIER": "Heavy", "MIOS_A2A_REASONING_COST_HINT": "0.5",
                "MIOS_A2A_REASONING_CAPABILITIES": "text is no list"},
                [{"effort": "low", "style": "detailed", "maxOutputTokens": 900, "modelTier": "heavy", "costHint": 0.5}],
                ["text/plain", "application/json", "image/png"], ["text/plain"], "text"],
        ]);
        for row in rows.as_array().unwrap() {
            let env = row[0].as_object().unwrap().iter();
            let mut env: Vec<_> = env
                .map(|(key, value)| (key.as_str(), value.as_str().unwrap()))
                .collect();
            env.push(("MIOS_PASSPORT_ENABLE", "false"));
            let toml = "[agents.hermes]\ndefault = true\nstrengths = ['reasoning', 'tools']\n\
                [a2a]\nreasoning_capabilities = ['chat']\n[agent_passport]\ntrust_domain = 'home'\n";
            let served = a2a::build_agent_card(&App::for_test(toml, &env));
            let extensions = served["capabilities"]["extensions"].as_array().unwrap();
            let params: Vec<_> = extensions
                .iter()
                .map(|extension| &extension["params"])
                .collect();
            let got = json!([
                row[0],
                params,
                served["defaultInputModes"],
                served["defaultOutputModes"],
                pn::negotiate(&served, true)
            ]);
            assert_eq!(got, *row, "{}", row[0]);
            let optional = extensions.iter().all(|e| e["required"] == false);
            assert!(optional, "{}", row[0]);
            assert_eq!(served["skills"][0]["id"], "hermes", "{}", row[0]);
            // The environment does not reach the profile of the identity.
            let identity = served["x-mios"]["identity"].to_string();
            assert_eq!(
                identity,
                r#"{"trust_domain":"home","max_permission":"interactive","capability_scopes":["assist.local","tools.invoke","web.search"],"reasoning_profile":{"effort":"medium","style":"balanced","capabilities":["chat"]},"data_handling":{"classification":"local-only","regions":["US"],"subprocessors":[],"human_review_log":true}}"#
            );
            let broken: Vec<_> = of_card
                .iter_errors(&served)
                .map(|e| e.to_string())
                .collect();
            assert_eq!(broken, [""; 0], "{}", row[0]);
        }
        let wrong = json!([
            ["/capabilities/extensions/0/params/effort", "ludicrous"],
            ["/capabilities/extensions/1/params/version", 2],
        ]);
        assert!(
            of_card.is_valid(&full),
            "the card the wrong ones are made from"
        );
        for row in wrong.as_array().unwrap() {
            let mut bad = full.clone();
            *bad.pointer_mut(row[0].as_str().unwrap()).unwrap() = row[1].clone();
            assert!(!of_card.is_valid(&bad), "{row}");
        }
        let rows = json!([
            [true, pn::request_frame("g", None, None)],
            [true, pn::result_frame("r", true)],
            [true, {"v": 1, "k": "req", "g": "g", "i": "i", "c": ["c"], "x": {"k": 1}, "o": {"max_tokens": 5, "effort": "low"}}],
            [false, {"v": 1, "k": "req"}],
            [false, {"v": 2, "k": "req", "g": "g"}],
            [false, {"v": 1, "k": "res"}],
            [false, {"v": 1, "k": "x", "g": "g"}],
        ]);
        for row in rows.as_array().unwrap() {
            assert_eq!(of_frame.is_valid(&row[1]), row[0], "schema: {}", row[1]);
            assert_eq!(
                pn::validate_frame(&row[1]).is_ok(),
                row[0],
                "code: {}",
                row[1]
            );
        }
    }

    /// The registry a card lists, loaded from a configuration with every kind of agent and node setting.
    #[test]
    fn the_listed_agents_are_loaded_whole_or_not_at_all() {
        let toml = r#"
[agents._defaults]
role = "general"
strengths = ["x"]
[agents.hermes]
endpoint = "http://localhost:8643/v1/"
model = "lm"
default = true
lane = "GPU "
denied_verbs = ["rm"]
max_permission = " Read "
cpu_endpoint = "http://localhost:8510/v1/"
cpu_model = "cm"
engines = { "IGPU " = { endpoint = "http://localhost:8500/v1/", model = "im" } }
timeout_s = "30"
[agents.remote]
endpoint = "http://10.1.2.3:9000/v1"
kind = "Remote-HTTP"
failover_agents = ["hermes", " "]
auth = { header_template = "Authorization: Bearer ${TOKEN}" }
trust = { tier = "low" }
[agents.cli1]
kind = "cli"
endpoint = ""
enabled = false
fanout = false
research_only = true
[nodes.potato]
endpoint = "http://10.0.0.9:11435/v1/"
lane = "CPU"
model = "mios-agent-cpu"
vram_mb = "0"
blade = " potato "
kind = " GPU "
model_kind = "embed"
chat_template_kwargs = { enable_thinking = false, x = 1 }
nodes = { Alt = { endpoint = "http://10.0.0.8:1/v1/" } }
[nodes.inert]
endpoint = ""
lane = "gpu"
[nodes.loc]
endpoint = "http://127.0.0.1:9/v1"
api = " OpenAI "
tool_capable = false
ram_mb = 512
strengths = ["a"]
kind = "  "
"#;
        let app = App::for_test(toml, &[("TOKEN", "tok9")]);
        let mut agents = load_agent_registry(&app).unwrap();
        load_node_pool(&app, &mut agents).unwrap();
        let want = json!({
            "hermes": {"endpoint": "http://localhost:8643/v1", "model": "lm", "role": "general", "default": true, "strengths": ["x"], "lane": "gpu", "denied_verbs": ["rm"], "allowed_verbs": [], "max_permission": "read", "fanout": true, "cpu_endpoint": "http://localhost:8510/v1", "cpu_model": "cm", "health_gate": false, "failover_agents": [], "research_only": false, "kind": "local-http", "enabled": true, "transport": "http", "timeout_s": 30, "auth": {}, "trust": {}, "engines": {"gpu": {"endpoint": "http://localhost:8643/v1", "model": "lm"}, "cpu": {"endpoint": "http://localhost:8510/v1", "model": "cm"}, "igpu": {"endpoint": "http://localhost:8500/v1", "model": "im"}}},
            "remote": {"endpoint": "http://10.1.2.3:9000/v1", "model": "remote", "role": "general", "default": false, "strengths": ["x"], "lane": "", "denied_verbs": [], "allowed_verbs": [], "max_permission": "", "fanout": true, "cpu_endpoint": "", "cpu_model": "", "health_gate": true, "failover_agents": ["hermes"], "research_only": false, "kind": "remote-http", "enabled": true, "transport": "http", "timeout_s": 0, "auth": {"header_template": "Authorization: Bearer tok9"}, "trust": {"tier": "low"}, "engines": {"gpu": {"endpoint": "http://10.1.2.3:9000/v1", "model": "remote"}}},
            "cli1": {"endpoint": "", "model": "cli1", "role": "general", "default": false, "strengths": ["x"], "lane": "", "denied_verbs": [], "allowed_verbs": [], "max_permission": "", "fanout": false, "cpu_endpoint": "", "cpu_model": "", "health_gate": true, "failover_agents": [], "research_only": true, "kind": "cli", "enabled": false, "transport": "cli", "timeout_s": 0, "auth": {}, "trust": {}, "engines": {}},
            "node:potato": {"endpoint": "http://10.0.0.9:11435/v1", "model": "mios-agent-cpu", "role": "research", "job": "Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.", "default": false, "strengths": ["research", "web_search", "summarize"], "lane": "cpu", "blade": "potato", "sub_lane": "", "vram_mb": 0, "ram_mb": 0, "tool_capable": true, "fanout": true, "cpu_endpoint": "", "cpu_model": "", "api": "", "health_gate": true, "failover_agents": [], "research_only": false, "kind": "gpu", "model_kind": "embed", "chat_template_kwargs": {"enable_thinking": false}, "engines": {"cpu": {"endpoint": "http://10.0.0.9:11435/v1", "model": "mios-agent-cpu"}, "alt": {"endpoint": "http://10.0.0.8:1/v1", "model": "mios-agent-cpu"}}},
            "node:loc": {"endpoint": "http://127.0.0.1:9/v1", "model": "mios-agent", "role": "research", "job": "Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.", "default": false, "strengths": ["a"], "lane": "gpu", "blade": "", "sub_lane": "", "vram_mb": 0, "ram_mb": 512, "tool_capable": false, "fanout": true, "cpu_endpoint": "", "cpu_model": "", "api": "openai", "health_gate": false, "failover_agents": [], "research_only": false, "engines": {"gpu": {"endpoint": "http://127.0.0.1:9/v1", "model": "mios-agent"}}}
        });
        assert_eq!(
            Value::Object(agents).to_string(),
            want.to_string(),
            "the whole registry"
        );
        let auth = app
            .part::<Config>()
            .agent_auth_by_hostport
            .lock()
            .unwrap()
            .clone();
        let known = [(
            "10.1.2.3:9000".to_owned(),
            "Authorization: Bearer tok9".to_owned(),
        )];
        assert_eq!(auth, known.into(), "the header for the remote agent");

        // The names that load, and why a node that insists on its catalogue will not start.
        let agent = "[agents.a]\nendpoint = 'http://localhost:1/v1'\n";
        let nodes = "[nodes.bad]\nendpoint = 'http://h:1/v1'\nlane = 'g p'\n[nodes.ok]\nendpoint = 'http://h:2/v1'\nlane = 'gpu'\n";
        for (toml, names, why) in [
            (
                format!("{agent}timeout_s = -5\n"),
                &["hermes"][..],
                Err("agent 'a': timeout_s is not a whole number of seconds"),
            ),
            (
                format!("{agent}lane = 'gp u'\n"),
                &["hermes"],
                Err("agent 'a': malformed lane 'gp u'"),
            ),
            (nodes.to_owned(), &["hermes", "node:ok"], Ok(())),
            (agent.to_owned(), &["a"], Ok(())),
        ] {
            let loaded = App::for_test(&toml, &[]).part::<AgentRegistry>().all();
            assert_eq!(loaded.keys().collect::<Vec<_>>(), names, "{toml}");
            let strict = App::for_test(&toml, &[("MIOS_CATALOG_FAIL_MODE", "fail")]);
            let checked = strict.part::<AgentRegistry>().check();
            assert_eq!(checked, why.map_err(str::to_owned), "{toml}");
        }
    }
}
