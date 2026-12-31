// AI-hint: Which tools a single-agent turn offers the model: all that fit, only reading ones for a chat, and a short list with short texts on a small lane.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs, src/mios-rs/mios-agent-pipe/src/routing/toolcatalogue.rs
use super::{pattern, prompt};
use crate::server::settings::Settings;
use crate::{
    app::App,
    py,
    routing::{
        toolcatalogue::merge_catalogue_tools,
        toolsurface::worker_tools_surface_async,
        verbcatalog::{resolve_verb_key, RecipeCatalog, VerbCatalog},
    },
};
use regex::Regex;
use serde_json::Value;
use std::sync::{Arc, LazyLock};

const RECIPE: &str = "mios_recipe__";

/// What a small lane may still be offered when neither the plan nor the question names a tool.
const USUAL: [&str; 19] = [
    "web_search",
    "fetch_page",
    "system",
    "system_status",
    "service_status",
    "list_windows",
    "window_op",
    "app_search",
    "launch_windows_app",
    "list_installed_apps",
    "apps",
    "find_local_file",
    "list_directory",
    "read_file",
    "run_named_os_recipe",
    "run_code",
    "memory",
    "recall",
    "remember",
];

fn name(tool: &Value) -> &str {
    tool["function"]["name"].as_str().unwrap_or_default()
}

fn verb(tool: &Value) -> &str {
    tool["x-mios-verb"].as_str().unwrap_or_default()
}

/// The tools of a turn. `allow_write` false keeps only those that read.
pub(super) async fn offered(
    app: &Arc<App>,
    question: &str,
    actions: &[String],
    compact: bool,
    allow_write: bool,
) -> Vec<Value> {
    let set = app.part::<Settings>();
    // A fixed list keeps the prompt's beginning the same, so its cache can be used again.
    let cap = if set.stable_prefix {
        set.stable_prefix_tail
    } else {
        set.native_loop_tool_cap
    };
    let mut tools = worker_tools_surface_async(app, cap, question).await;
    if !actions.is_empty() {
        tools = merge_catalogue_tools(app, tools, actions, &app.part::<VerbCatalog>().verbs);
    }
    if !compact {
        let fan_out = prompt::dispatch_to_nodes();
        if set.stable_prefix && !tools.is_empty() {
            tools.insert(0, fan_out);
        } else {
            tools.push(fan_out);
        }
    }
    if !allow_write {
        tools.retain(|tool| reads_only(app, name(tool)));
    }
    tools
}

fn reads_only(app: &Arc<App>, name: &str) -> bool {
    let permission = match name.strip_prefix(RECIPE) {
        Some(recipe) => {
            let recipe = recipe.replace('_', "-");
            py::str_or_empty(&app.part::<RecipeCatalog>().recipes[&recipe]["permission"])
        }
        None => {
            let verb = resolve_verb_key(app, name);
            py::str_or_empty(&app.part::<VerbCatalog>().verbs[&verb]["permission"])
        }
    };
    permission.to_lowercase() == "read"
}

/// The `cap` tools of a small lane, with short descriptions. First come the verbs of the matched categories
/// (`ranked`), then a recipe the question names, then what the plan prefers (`hints`).
pub(super) fn short_list(
    tools: &[Value],
    verbs: &Value,
    ranked: &[String],
    hints: &[String],
    question: &str,
    cap: usize,
) -> Vec<Value> {
    static DASH: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\u{2010}-\u{2015}]"));
    static GAP: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\p{L}\p{N}_-]+"));
    let question = question.to_lowercase();
    let question = DASH.replace_all(&question, "-");
    let dashed = GAP.replace_all(&question, "-");
    let shown: Vec<String> = hints
        .iter()
        .filter_map(|hint| prompt::model_name(verbs, hint))
        .collect();
    let at = |list: &[String], wanted: &str| list.iter().position(|have| have == wanted);
    let rank = |tool: &Value| -> (usize, usize) {
        let (name, verb) = (name(tool), verb(tool));
        if let Some(recipe) = name.strip_prefix(RECIPE) {
            let recipe = recipe.to_lowercase().replace('_', "-");
            if !recipe.is_empty()
                && (dashed.contains(&recipe) || question.contains(&recipe.replace('-', " ")))
            {
                return (0, 0);
            }
        }
        if let Some(place) = at(hints, name).or_else(|| at(hints, verb)) {
            return (1, place);
        }
        let usual = USUAL.contains(&name)
            || USUAL.contains(&verb)
            || at(&shown, name).is_some()
            || at(&shown, verb).is_some();
        (if usual { 2 } else { 3 }, 0)
    };
    let mut order: Vec<&Value> = tools.iter().collect();
    order.sort_by_key(|tool| {
        let category = at(ranked, verb(tool));
        (category.is_none(), category, rank(tool))
    });
    order.into_iter().take(cap).map(shortened).collect()
}

fn shorten(text: &mut Value, limit: usize) {
    if let Value::String(text) = text {
        if py::len(text) > limit {
            *text = format!("{}...", py::head(text, limit - 3));
        }
    }
}

fn shortened(tool: &Value) -> Value {
    let mut tool = tool.clone();
    if let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) {
        if let Some(text) = function.get_mut("description") {
            shorten(text, 120);
        }
        let properties = function
            .get_mut("parameters")
            .and_then(|parameters| parameters.get_mut("properties"))
            .and_then(Value::as_object_mut);
        for property in properties.into_iter().flat_map(|all| all.values_mut()) {
            if let Some(text) = property.get_mut("description") {
                shorten(text, 48);
            }
        }
    }
    tool
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str, verb: &str) -> Value {
        let mut tool = json!({"type": "function", "function": {
            "name": name, "description": "é".repeat(200),
            "parameters": {"type": "object", "properties": {"a": {"type": "string", "description": "p".repeat(100)}}},
        }});
        if !verb.is_empty() {
            tool["x-mios-verb"] = verb.into();
        }
        tool
    }

    fn names(tools: &[Value]) -> Vec<&str> {
        tools.iter().map(name).collect()
    }

    #[test]
    fn a_small_lane_gets_the_tools_the_question_needs() {
        let verbs = json!({"os_recipe": {"model_name": "run_named_os_recipe"}, "find_file": {"model_name": "find_local_file"}});
        let tools = [
            tool("unrelated_a", ""),
            tool("unrelated_b", ""),
            tool("run_named_os_recipe", "os_recipe"),
            tool("mios_recipe__disk_usage", ""),
            tool("find_local_file", "find_file"),
            tool("list_windows", ""),
        ];
        let hints = ["os_recipe".to_owned()];
        let question = "run the disk\u{2011}usage os recipe";
        let list = short_list(&tools, &verbs, &[], &hints, question, 3);
        assert_eq!(
            names(&list),
            [
                "mios_recipe__disk_usage",
                "run_named_os_recipe",
                "find_local_file"
            ]
        );
        let function = &list[1]["function"];
        assert_eq!(
            function["description"],
            format!("{}...", "é".repeat(117)).as_str()
        );
        assert_eq!(
            function["parameters"]["properties"]["a"]["description"],
            format!("{}...", "p".repeat(45)).as_str()
        );
        let ranked = ["find_file".to_owned(), "os_recipe".to_owned()];
        let list = short_list(&tools, &verbs, &ranked, &[], "no match", 6);
        assert_eq!(
            names(&list),
            [
                "find_local_file",
                "run_named_os_recipe",
                "list_windows",
                "unrelated_a",
                "unrelated_b",
                "mios_recipe__disk_usage"
            ]
        );
    }
}
