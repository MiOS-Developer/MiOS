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
    const PORTS: &str = "[ports]\nllm_igpu = 42001\nllm_heavy = 42002\ncpu_node = 42003\n\
                         llm_light = 42004\nk3s_api = 8450\n";
    const TOOL: &str = "MIOS_NO_TOOL_CHOICE_HINTS";
    const PAGE: &str = "MIOS_KV_PAGING_HINTS";

    #[test]
    fn hints_come_from_the_environment_then_dispatch_then_the_ports() {
        let igpu = "no_tool_choice_hints = 'llm_igpu'\nkv_paging_hints = 'llm_igpu'";
        let heavy = "no_tool_choice_hints = 'llm_heavy'\nkv_paging_hints = 'llm_heavy'";
        let unset = [
            (TOOL, "${MIOS_PORTS_IGPU:-11436}"),
            (
                PAGE,
                "${MIOS_PORTS_IGPU:-11436},${MIOS_PORTS_WIN_LLM_LIGHT}",
            ),
            ("MIOS_CPU_LANE_HINTS", "${MIOS_CPU_LANE_HINTS}"),
            ("MIOS_BATCH_NATIVE_HINTS", "${MIOS_BATCH_NATIVE_HINTS}"),
        ];
        // Each row: `[dispatch]`, more of `[ports]`, the environment, then the hints for tool choice, parallel
        // tools and saved slots, and for the lanes on a processor and those that batch.
        for (label, dispatch, ports, env, [tool, parallel, page, cpu, batch]) in [
            (
                "nothing is set",
                "",
                "",
                &[][..],
                ["42001", "42002", "42001", "42003 42001", "42002 42004"],
            ),
            (
                "dispatch names ports",
                igpu,
                "",
                &[],
                ["42001", "42002", "42001", "42003 42001", "42002 42004"],
            ),
            (
                "the environment names ports",
                heavy,
                "",
                &[(TOOL, "llm_igpu"), (PAGE, "llm_igpu")],
                ["42001", "42002", "42001", "42003 42001", "42002 42004"],
            ),
            (
                "the environment has a number",
                igpu,
                "",
                &[(TOOL, "43001"), (PAGE, "43001")],
                ["43001", "42002", "43001", "42003 42001", "42002 42004"],
            ),
            (
                "a part of a host name",
                igpu,
                "",
                &[(TOOL, "custom-host"), (PAGE, "custom-host")],
                ["custom-host", "42002", "custom-host", "42003 42001", "42002 42004"],
            ),
            (
                "unexpanded placeholders count as unset",
                "no_tool_choice_hints = 'llm_igpu'\nkv_paging_hints = 'llm_igpu'\nparallel_tools_hints = 'llm_heavy'",
                "",
                &unset,
                ["42001", "42002", "42001", "42003 42001", "42002 42004"],
            ),
            (
                "stack_id moves named ports only",
                "kv_paging_hints = 'llm_heavy, 11441,'",
                "stack_id = 1",
                &[(TOOL, "custom-host,llm_light"), unset[1]],
                ["custom-host 52004", "52002", "52002 11441", "52003 52001", "52002 52004"],
            ),
            (
                "a list, and a name that is no port",
                "",
                "",
                &[(TOOL, "no_such_lane"), ("MIOS_PARALLEL_TOOLS_HINTS", "llm_heavy, 11441,")],
                ["no_such_lane", "42002 11441", "42001", "42003 42001", "42002 42004"],
            ),
            (
                "as the unit is rendered",
                igpu,
                "",
                &[(TOOL, "18436"), (PAGE, "18436,18450")],
                ["18436", "42002", "18436 18450", "42003 42001", "42002 42004"],
            ),
        ] {
            let app = App::for_test(&format!("[dispatch]\n{dispatch}\n{PORTS}{ports}"), env);
            let none = json!({});
            let forced = |ep: &str| endpoint_supports_tool_choice(&app, ep, &none, None);
            let paged = |ep: &str| endpoint_is_llamacpp(&app, ep, &none, None);
            let at = |hint: &str| match hint.parse::<u32>() {
                Ok(port) => format!("http://h:{port}/v1"),
                Err(_) => format!("http://{hint}/v1"),
            };
            let hints = app.part::<EndpointHints>();
            for (name, have, want) in [
                ("tool choice", &hints.no_tool_choice, tool),
                ("parallel tools", &hints.parallel_tools, parallel),
                ("paging", &hints.kv_paging, page),
                ("processor", &hints.cpu_lane, cpu),
                ("batching", &hints.batch_native, batch),
            ] {
                assert_eq!(have.join(" "), want, "{label}: {name}");
            }
            for hint in tool.split(' ') {
                assert!(!forced(&at(hint)), "{label}: {hint} refuses a forced call");
            }
            for hint in page.split(' ') {
                assert!(paged(&at(hint)), "{label}: {hint} saves its slots");
            }
            for hint in parallel.split(' ') {
                let many = endpoint_supports_parallel_tools(&app, &at(hint));
                assert!(many, "{label}: {hint} calls in parallel");
            }
            let stale = ["8450", "8458", "8540", "11436", "42002", "llm_igpu"];
            for other in stale.into_iter().chain(["${MIOS_PORTS_IGPU:-11436}"]) {
                let ep = format!("http://h:{other}/v1");
                assert!(forced(&ep) && !paged(&ep), "{label}: {other} is not hinted");
            }
            let declared = json!({"api": "llamacpp"});
            let named = endpoint_is_llamacpp(&app, GENERIC, &declared, None);
            assert!(named, "{label}: a declared api needs no hint");
        }
    }

    #[test]
    fn the_configuration_decides_before_the_address() {
        let app = App::for_test(PORTS, &[]);
        let engines = json!({"api": "llamacpp", "engines": {"cpu": {"api": "OpenAI"}, "bare": {}}});
        let slow = json!({"engines": {"ig": {"tool_choice": false}}});
        // Each row: the declared api, whether a tool call can be forced, whether slots can be saved.
        for (ep, cfg, engine, api, forced, paged) in [
            (GENERIC, json!({}), None, "", true, false),
            (
                GENERIC,
                json!({"api": "Llamacpp"}),
                None,
                "llamacpp",
                false,
                true,
            ),
            (
                GENERIC,
                json!({"api": "llama.cpp"}),
                None,
                "llama.cpp",
                false,
                true,
            ),
            (
                GENERIC,
                json!({"api": "llama-server"}),
                None,
                "llama-server",
                false,
                true,
            ),
            (
                GENERIC,
                json!({"api": "vulkan"}),
                None,
                "vulkan",
                false,
                true,
            ),
            (
                GENERIC,
                json!({"tool_choice": false}),
                None,
                "",
                false,
                false,
            ),
            (GENERIC, slow.clone(), Some("ig"), "", false, false),
            (GENERIC, slow, None, "", true, false),
            ("http://h:42001/v1", json!({}), None, "", false, true),
            ("http://h:42002/v1", json!({}), None, "", true, false),
            (GENERIC, engines.clone(), Some("CPU"), "openai", true, false),
            (
                GENERIC,
                engines.clone(),
                Some("bare"),
                "llamacpp",
                false,
                true,
            ),
            (GENERIC, engines, None, "llamacpp", false, true),
            (
                GENERIC,
                json!({"api": "openai", "engines": {"cpu": {"api": "vllm"}}}),
                Some("cpu"),
                "vllm",
                true,
                false,
            ),
            (
                GENERIC,
                json!({"api": "v1", "engines": {"cpu": {}}}),
                Some("cpu"),
                "v1",
                true,
                false,
            ),
        ] {
            let found = (
                binding_api(&cfg, engine),
                endpoint_supports_tool_choice(&app, ep, &cfg, engine),
                endpoint_is_llamacpp(&app, ep, &cfg, engine),
            );
            assert_eq!(found, (api.into(), forced, paged), "{ep} {cfg} {engine:?}");
        }
        for (ep, parallel) in [
            ("http://h:42002/v1", true),
            ("http://h:42004/v1", false),
            (GENERIC, false),
        ] {
            assert_eq!(endpoint_supports_parallel_tools(&app, ep), parallel, "{ep}");
        }
    }
}
