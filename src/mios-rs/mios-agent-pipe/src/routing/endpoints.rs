// AI-hint: What an inference endpoint can do (forced and parallel tool calls, saved slots), from its configuration or its host:port.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/endpoints.py, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    kernel::config,
    py,
};
use serde_json::Value;
use std::sync::Arc;

/// Substrings of an endpoint's host:port, each list from its environment variable, `[dispatch]` or `[ports]`.
pub struct EndpointHints {
    pub no_tool_choice: Vec<String>,
    pub parallel_tools: Vec<String>,
    pub kv_paging: Vec<String>,
    pub cpu_lane: Vec<String>,
    pub batch_native: Vec<String>,
}

impl Part for EndpointHints {
    fn build(app: &App) -> Self {
        let dispatch = &app.part::<config::Config>().dispatch;
        let hints = |env: &str, key: &str, ports: &str| {
            let set = port_hints(app, &config::env_str(app, env, ""));
            if !set.is_empty() {
                return set;
            }
            let own = py::str_or_empty(&dispatch[key]);
            port_hints(app, if own.is_empty() { ports } else { &own })
        };
        EndpointHints {
            no_tool_choice: hints(
                "MIOS_NO_TOOL_CHOICE_HINTS",
                "no_tool_choice_hints",
                "llm_igpu",
            ),
            parallel_tools: hints(
                "MIOS_PARALLEL_TOOLS_HINTS",
                "parallel_tools_hints",
                "llm_heavy",
            ),
            kv_paging: hints("MIOS_KV_PAGING_HINTS", "kv_paging_hints", "llm_igpu"),
            cpu_lane: hints("MIOS_CPU_LANE_HINTS", "cpu_lane_hints", "cpu_node,llm_igpu"),
            batch_native: hints(
                "MIOS_BATCH_NATIVE_HINTS",
                "batch_native_hints",
                "llm_heavy,llm_light",
            ),
        }
    }
}

/// Comma-separated host:port substrings. A `[ports]` key stands for its port, moved by stack_id; an unexpanded
/// `${...}` placeholder is dropped.
fn port_hints(app: &App, raw: &str) -> Vec<String> {
    let unexpanded = |hint: &str| {
        hint.strip_prefix("${")
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|name| !name.is_empty() && !name.contains('}'))
    };
    let ports = config::toml_section(app, "ports");
    let stack = ports["stack_id"].as_i64().unwrap_or(0).max(0);
    raw.split(',')
        .map(str::trim)
        .filter(|hint| !hint.is_empty() && !unexpanded(hint))
        .map(|hint| match ports[hint].as_i64() {
            Some(port) => port.saturating_add(stack.saturating_mul(10000)).to_string(),
            None => hint.to_owned(),
        })
        .collect()
}

/// The feature family the configuration declares: the engine's `api`, else the agent's, else "".
fn binding_api(cfg: &Value, engine: Option<&str>) -> String {
    let own = engine.map_or(&Value::Null, |name| {
        &cfg["engines"][name.trim().to_lowercase().as_str()]["api"]
    });
    let api = if py::truthy(own) { own } else { &cfg["api"] };
    py::str_or_empty(api).trim().to_lowercase()
}

fn declares_llamacpp(cfg: &Value, engine: Option<&str>) -> bool {
    matches!(
        binding_api(cfg, engine).as_str(),
        "llamacpp" | "llama.cpp" | "llama-server" | "vulkan"
    )
}

fn hinted(hints: &[String], ep: &str) -> bool {
    hints.iter().any(|hint| ep.contains(hint.as_str()))
}

/// False when the endpoint rejects `tool_choice: "required"`. `cfg` is the agent's configuration.
pub fn endpoint_supports_tool_choice(
    app: &Arc<App>,
    ep: &str,
    cfg: &Value,
    engine: Option<&str>,
) -> bool {
    !(declares_llamacpp(cfg, engine)
        || cfg["tool_choice"] == false
        || engine.is_some_and(|name| cfg["engines"][name]["tool_choice"] == false)
        || hinted(&app.part::<EndpointHints>().no_tool_choice, ep))
}

pub fn endpoint_supports_parallel_tools(app: &Arc<App>, ep: &str) -> bool {
    hinted(&app.part::<EndpointHints>().parallel_tools, ep)
}

/// True when the endpoint is a llama.cpp server that can save and restore its slots.
pub fn endpoint_is_llamacpp(app: &Arc<App>, ep: &str, cfg: &Value, engine: Option<&str>) -> bool {
    declares_llamacpp(cfg, engine) || hinted(&app.part::<EndpointHints>().kv_paging, ep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GENERIC: &str = "http://core.example/v1";
    const PORTS: &str =
        "[ports]\nllm_igpu = 42001\nllm_heavy = 42002\ncpu_node = 42003\nllm_light = 42004\n";

    #[test]
    fn hints_come_from_the_environment_then_dispatch_then_the_ports() {
        let app = App::for_test(PORTS, &[]);
        let hints = app.part::<EndpointHints>();
        assert_eq!(hints.no_tool_choice, ["42001"]);
        assert_eq!(hints.kv_paging, ["42001"]);
        assert_eq!(hints.cpu_lane, ["42003", "42001"]);
        assert_eq!(hints.batch_native, ["42002", "42004"]);

        let app = App::for_test(
            &format!("[dispatch]\nkv_paging_hints = \"llm_heavy, 11441,\"\n{PORTS}stack_id = 1\n"),
            &[
                ("MIOS_NO_TOOL_CHOICE_HINTS", "custom-host,llm_light"),
                (
                    "MIOS_KV_PAGING_HINTS",
                    "${MIOS_PORTS_IGPU:-11436},${MIOS_PORTS_X}",
                ),
            ],
        );
        let hints = app.part::<EndpointHints>();
        assert_eq!(hints.no_tool_choice, ["custom-host", "52004"]);
        assert_eq!(hints.kv_paging, ["52002", "11441"]);
        assert!(!endpoint_supports_tool_choice(
            &app,
            "http://custom-host/v1",
            &json!({}),
            None
        ));
        assert!(!endpoint_is_llamacpp(
            &app,
            "http://h:${MIOS_PORTS_IGPU:-11436}/v1",
            &json!({}),
            None
        ));
    }

    #[test]
    fn the_configuration_decides_before_the_address() {
        let app = App::for_test(PORTS, &[]);
        let forced =
            |ep: &str, cfg: Value, engine| endpoint_supports_tool_choice(&app, ep, &cfg, engine);
        assert!(forced(GENERIC, json!({}), None));
        assert!(!forced(GENERIC, json!({"api": "LlamaCpp"}), None));
        assert!(!forced(GENERIC, json!({"tool_choice": false}), None));
        assert!(!forced(
            GENERIC,
            json!({"engines": {"ig": {"tool_choice": false}}}),
            Some("ig")
        ));
        assert!(!forced("http://h:42001/v1", json!({}), None));

        let paged = |ep: &str, cfg: Value, engine| endpoint_is_llamacpp(&app, ep, &cfg, engine);
        assert!(paged(GENERIC, json!({"api": "vulkan"}), None));
        assert!(paged("http://h:42001/v1", json!({}), None));
        assert!(!paged(GENERIC, json!({}), None));
        let engines = json!({"api": "llamacpp", "engines": {"cpu": {"api": "OpenAI"}, "bare": {}}});
        assert!(!paged(GENERIC, engines.clone(), Some("CPU")));
        assert!(paged(GENERIC, engines, Some("bare")));

        assert!(endpoint_supports_parallel_tools(&app, "http://h:42002/v1"));
        assert!(!endpoint_supports_parallel_tools(&app, "http://h:42004/v1"));
    }
}
