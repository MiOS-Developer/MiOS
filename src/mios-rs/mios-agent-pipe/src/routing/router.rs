// AI-hint: Decides from a refined plan which kind of handler runs the turn: chat, one verb, several tasks, a DAG or the agent loop.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/router.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
use std::sync::Arc;

use serde_json::{json, Value};

use crate::{
    app::App,
    kernel::config::Config,
    py::{self, strip},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Agent,
    Chat,
    Dag,
    Dispatch,
    MultiTask,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Agent => "agent",
            Mode::Chat => "chat",
            Mode::Dag => "dag",
            Mode::Dispatch => "dispatch",
            Mode::MultiTask => "multi_task",
        }
    }
}

/// How a turn will run. A handler that hands the turn on changes `mode` and dispatches again.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteDecision {
    pub mode: Mode,
    pub intent: String,
    pub tool: String,
    pub broad: bool,
    pub deterministic: bool,
    pub reason: String,
}

impl RouteDecision {
    pub fn to_dict(&self) -> Value {
        let fanout = matches!(self.mode, Mode::MultiTask | Mode::Dag)
            || (self.mode == Mode::Agent && self.broad);
        json!({
            "mode": self.mode.as_str(), "intent": self.intent, "tool": self.tool,
            "broad": self.broad, "deterministic": self.deterministic,
            "fanout": fanout, "reason": self.reason,
        })
    }
}

/// `_KERNEL.router.route`: anything but an object routes as an empty plan. Reads the conversational bypass mode.
pub fn route(app: &Arc<App>, refined: Option<&Value>) -> RouteDecision {
    let get = |key: &str| refined.and_then(|plan| plan.get(key));
    let on = |key: &str| get(key).is_some_and(py::truthy);
    let intent = get("intent").map_or_else(String::new, py::str_or_empty);
    let intent = strip(&intent).to_lowercase();
    let deep = on("deep");
    let to = |mode: Mode, broad: bool, reason: &str| RouteDecision {
        mode,
        intent: mode.as_str().to_owned(),
        tool: String::new(),
        broad,
        deterministic: false,
        reason: reason.to_owned(),
    };
    match intent.as_str() {
        "chat" if app.part::<Config>().prefilter_conversational_bypass_mode == "off" => to(
            Mode::Agent,
            deep,
            "conversational bypass disabled by prefilter_conversational_bypass_mode",
        ),
        "chat" => to(Mode::Chat, false, "conversational reply"),
        "dispatch" => {
            let tool = ["tool", "verb"].into_iter().find(|key| on(key));
            RouteDecision {
                tool: tool
                    .and_then(get)
                    .map_or_else(String::new, |tool| strip(&py::str(tool)).to_owned()),
                deterministic: on("_deterministic"),
                ..to(Mode::Dispatch, false, "single verb dispatch")
            }
        }
        "multi_task" => to(Mode::MultiTask, true, "broad swarm fan-out"),
        "dag" => to(Mode::Dag, true, "structured DAG plan"),
        "agent" if deep => to(Mode::Agent, true, "agent tool-loop (deep)"),
        "agent" => to(Mode::Agent, false, "agent tool-loop"),
        other => RouteDecision {
            intent: if other.is_empty() { "(none)" } else { other }.to_owned(),
            ..to(
                Mode::Agent,
                deep,
                "default: unclassified -> full agent pipeline",
            )
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routed(toml: &str, plan: Value) -> Value {
        route(&App::for_test(toml, &[]), Some(&plan)).to_dict()
    }

    #[test]
    fn plans_route_as_the_python_routed_them() {
        let cases = [
            (
                json!({"intent": " Chat ", "deep": true}),
                "chat",
                "chat",
                "",
                false,
                false,
                false,
                "conversational reply",
            ),
            (
                json!({"intent": "dispatch", "tool": "", "verb": " pc_type ", "_deterministic": 1}),
                "dispatch",
                "dispatch",
                "pc_type",
                false,
                true,
                false,
                "single verb dispatch",
            ),
            (
                json!({"intent": "multi_task"}),
                "multi_task",
                "multi_task",
                "",
                true,
                false,
                true,
                "broad swarm fan-out",
            ),
            (
                json!({"intent": "\u{1c}DAG\u{1f}"}),
                "dag",
                "dag",
                "",
                true,
                false,
                true,
                "structured DAG plan",
            ),
            (
                json!({"intent": "agent", "tool": "x"}),
                "agent",
                "agent",
                "",
                false,
                false,
                false,
                "agent tool-loop",
            ),
            (
                json!({"intent": "agent", "deep": true}),
                "agent",
                "agent",
                "",
                true,
                false,
                true,
                "agent tool-loop (deep)",
            ),
            (
                json!({"intent": "Weird"}),
                "agent",
                "weird",
                "",
                false,
                false,
                false,
                "default: unclassified -> full agent pipeline",
            ),
            (
                json!("notadict"),
                "agent",
                "(none)",
                "",
                false,
                false,
                false,
                "default: unclassified -> full agent pipeline",
            ),
        ];
        for (plan, mode, intent, tool, broad, deterministic, fanout, reason) in cases {
            assert_eq!(
                routed("", plan.clone()),
                json!({"mode": mode, "intent": intent, "tool": tool, "broad": broad,
                    "deterministic": deterministic, "fanout": fanout, "reason": reason}),
                "{plan}"
            );
        }
        assert_eq!(route(&App::for_test("", &[]), None).intent, "(none)");
    }

    #[test]
    fn a_chat_verdict_runs_the_agent_when_the_bypass_is_off() {
        let off = "[routing]\nprefilter_conversational_bypass_mode = \"off\"";
        let got = routed(off, json!({"intent": "chat", "deep": true}));
        assert_eq!(
            (&got["mode"], &got["intent"], &got["fanout"]),
            (&json!("agent"), &json!("agent"), &json!(true))
        );
        assert_eq!(routed(off, json!({"intent": "dag"}))["mode"], "dag");
    }
}
