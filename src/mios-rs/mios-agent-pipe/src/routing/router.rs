// AI-hint: Decides from a refined plan which kind of handler runs the turn: chat, one verb, several tasks, a DAG or the agent loop.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/router.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
use std::{path::Path, sync::Arc};

use serde_json::{json, Map, Value};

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
    let bypass = app.part::<Config>().prefilter_conversational_bypass_mode != "off";
    decide(bypass, refined)
}

/// `bypass`: a chat is answered without the agent.
fn decide(bypass: bool, refined: Option<&Value>) -> RouteDecision {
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
        "chat" if !bypass => to(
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

const CORPUS: &str = "usr/lib/mios/agent-pipe/tests/router_corpus.json";
const PARITY_USAGE: &str = "usage: mios-router-parity [--root ROOT]";

/// `mios-router-parity`: whether every plan of the tree's corpus goes where its row says.
pub fn parity_main(args: &[String]) -> i32 {
    let root = match args {
        [] => "/",
        [flag, root] if flag == "--root" => root,
        _ => {
            eprintln!("{PARITY_USAGE}");
            return 2;
        }
    };
    let rows = std::fs::read(Path::new(root).join(CORPUS)).map_err(|why| why.to_string());
    match rows.and_then(|rows| misrouted(&rows)) {
        Ok(wrong) if wrong.is_empty() => {
            println!("every plan of {CORPUS} is routed as its row says");
            return 0;
        }
        Ok(wrong) => wrong.iter().for_each(|line| println!("{CORPUS}: {line}")),
        Err(why) => println!("{CORPUS}: {why}"),
    }
    1
}

/// The rows whose plan goes elsewhere.
fn misrouted(rows: &[u8]) -> Result<Vec<String>, String> {
    let rows: Vec<Map<String, Value>> =
        serde_json::from_slice(rows).map_err(|why| why.to_string())?;
    if rows.is_empty() {
        return Err("no rows".into());
    }
    let wrong = rows.iter().enumerate().filter_map(|(at, row)| {
        let (want, got) = (
            row.get("expected_mode"),
            decide(true, row.get("input")).mode,
        );
        let want = want.and_then(Value::as_str).unwrap_or("nothing");
        let what = row.get("description").and_then(Value::as_str);
        (want != got.as_str()).then(|| {
            let what = what.unwrap_or("no description");
            format!(
                "row {at} ({what}) expects {want}, and the router says {}",
                got.as_str()
            )
        })
    });
    Ok(wrong.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corpus_row_the_router_contradicts_is_named() {
        let shipped =
            include_bytes!("../../../../../usr/lib/mios/agent-pipe/tests/router_corpus.json");
        assert_eq!(misrouted(shipped), Ok(vec![]));
        let rows =
            br#"[{"input": {"intent": "chat"}, "expected_mode": "agent", "description": "talk"},
            {"input": {"intent": "dag"}}, {"input": "text", "expected_mode": "agent"}]"#;
        let wrong = [
            "row 0 (talk) expects agent, and the router says chat",
            "row 1 (no description) expects nothing, and the router says dag",
        ];
        assert_eq!(misrouted(rows), Ok(wrong.map(String::from).to_vec()));
        for unread in ["[]", "{}", "[1]", "nothing"] {
            assert!(misrouted(unread.as_bytes()).is_err(), "{unread}");
        }
        let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(parity_main(&args(&["--root"])), 2);
        assert_eq!(parity_main(&args(&["--root", "/nonexistent"])), 1);
    }

    #[test]
    fn plans_route_as_the_python_routed_them() {
        let off = "[routing]\nprefilter_conversational_bypass_mode = \"off\"";
        let bypass = "conversational bypass disabled by prefilter_conversational_bypass_mode";
        let (chat, verb) = ("conversational reply", "single verb dispatch");
        let (swarm, dag) = ("broad swarm fan-out", "structured DAG plan");
        let (agent, deep) = ("agent tool-loop", "agent tool-loop (deep)");
        let other = "default: unclassified -> full agent pipeline";
        // The last column is broad, deterministic and fanout.
        #[rustfmt::skip]
        let cases = [
            ("", json!({"intent": " Chat ", "deep": true}), "chat", "chat", "", chat, [false; 3]),
            ("", json!({"intent": "chat", "refined_text": "Hello world"}), "chat", "chat", "", chat, [false; 3]),
            ("", json!({"intent": "dispatch", "tool": "", "verb": " pc_type ", "_deterministic": 1}), "dispatch", "dispatch", "pc_type", verb, [false, true, false]),
            ("", json!({"intent": "dispatch", "tool": "open_app", "_deterministic": true}), "dispatch", "dispatch", "open_app", verb, [false, true, false]),
            ("", json!({"intent": "dispatch", "verb": "pc_type"}), "dispatch", "dispatch", "pc_type", verb, [false; 3]),
            ("", json!({"intent": "multi_task"}), "multi_task", "multi_task", "", swarm, [true, false, true]),
            ("", json!({"intent": "multi_task", "refined_text": "Task A and Task B"}), "multi_task", "multi_task", "", swarm, [true, false, true]),
            ("", json!({"intent": "\u{1c}DAG\u{1f}"}), "dag", "dag", "", dag, [true, false, true]),
            ("", json!({"intent": "dag", "nodes": []}), "dag", "dag", "", dag, [true, false, true]),
            ("", json!({"intent": "agent", "tool": "x"}), "agent", "agent", "", agent, [false; 3]),
            ("", json!({"intent": "agent", "deep": false}), "agent", "agent", "", agent, [false; 3]),
            ("", json!({"intent": "agent", "deep": true}), "agent", "agent", "", deep, [true, false, true]),
            ("", json!({"intent": "Weird"}), "agent", "weird", "", other, [false; 3]),
            ("", json!({"intent": "unrecognized_intent"}), "agent", "unrecognized_intent", "", other, [false; 3]),
            ("", json!({"intent": ""}), "agent", "(none)", "", other, [false; 3]),
            ("", json!({}), "agent", "(none)", "", other, [false; 3]),
            ("", json!("notadict"), "agent", "(none)", "", other, [false; 3]),
            (off, json!({"intent": "chat", "deep": true}), "agent", "agent", "", bypass, [true, false, true]),
            (off, json!({"intent": "dag"}), "dag", "dag", "", dag, [true, false, true]),
        ];
        for (toml, plan, mode, intent, tool, reason, [broad, deterministic, fanout]) in cases {
            assert_eq!(
                route(&App::for_test(toml, &[]), Some(&plan)).to_dict(),
                json!({"mode": mode, "intent": intent, "tool": tool, "broad": broad,
                    "deterministic": deterministic, "fanout": fanout, "reason": reason}),
                "{toml} {plan}"
            );
        }
        let nothing = route(&App::for_test("", &[]), None);
        assert_eq!((nothing.mode, &*nothing.intent), (Mode::Agent, "(none)"));
    }
}
