// AI-hint: Turns the events of a streamed graph run into the frames a chat client shows: node status and each agent's own stream.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/sse.rs
use super::{agent_cfg, agent_of, text, DagEvent};
use crate::{
    app::App,
    observability::session_events::sanitize_tool_text,
    py,
    routing::{
        agentreg::agent_lane,
        sse::{node_context, node_status, sse_participant, EventParts, ParticipantStream},
    },
    streaming::{StreamEvent, StreamTag},
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// What the reader of a streamed run has been shown.
pub(super) struct Shown<'a> {
    pub(super) app: &'a Arc<App>,
    pub(super) chat_id: &'a str,
    model: &'a str,
    /// By node, agent and attempt.
    participants: HashMap<(String, String, i64), ParticipantStream>,
    /// Nodes whose own stream was shown, so that their result is not repeated.
    streamed: HashSet<String>,
}

impl<'a> Shown<'a> {
    pub(super) fn new(app: &'a Arc<App>, chat_id: &'a str, model: &'a str) -> Shown<'a> {
        Shown {
            app,
            chat_id,
            model,
            participants: HashMap::new(),
            streamed: HashSet::new(),
        }
    }

    fn participant(
        &self,
        name: &str,
        key: &str,
        cfg: &Value,
        model: &str,
        lane: &str,
    ) -> ParticipantStream {
        let endpoint = py::str_or_empty(&cfg["endpoint"]);
        let mut stream =
            ParticipantStream::new(self.app, self.chat_id, key, model, lane, "dag", &endpoint);
        stream.agent = name.to_owned();
        stream
    }

    fn frame(&self, event: &Value) -> String {
        sse_participant(event, self.chat_id, self.model)
    }

    /// The server-sent events that show one event of the run.
    pub(super) fn frames(&mut self, event: DagEvent) -> Vec<String> {
        match event {
            DagEvent::Agent(event) => self.agent(&event),
            DagEvent::Engage(node) => vec![self.status(&node, "engage")],
            DagEvent::Done(node, res) => self.done(&node, &res),
        }
    }

    fn status(&self, node: &Value, state: &str) -> String {
        let (_, cfg) = self.runner(node);
        let context = node_context(node);
        node_status(self.app, self.chat_id, self.model, &cfg, state, &context)
    }

    /// The name and settings a node is shown under.
    fn runner(&self, node: &Value) -> (String, Value) {
        if let Some(name) = agent_of(node) {
            let cfg = agent_cfg(self.app, &name);
            return (name, cfg);
        }
        let tool = py::str_or_empty(&node["tool"]);
        let cfg = json!({"lane": "verb", "model": tool});
        (if tool.is_empty() { "node".into() } else { tool }, cfg)
    }

    fn agent(&mut self, event: &StreamEvent) -> Vec<String> {
        let (name, data) = (&event.agent, &event.data);
        if event.tag == StreamTag::Progress {
            return Vec::new(); // Generated tool progress is not upstream reasoning.
        }
        let given = |key: &str| Some(py::str_or_empty(&data[key])).filter(|text| !text.is_empty());
        let node_id = given("node_id").unwrap_or_else(|| name.clone());
        let attempt = data["attempt"].as_i64().unwrap_or(0);
        let kind = text(data, "kind");
        let mut frames = Vec::new();

        let key = (node_id.clone(), name.clone(), attempt);
        let known = self.participants.remove(&key);
        let new = known.is_none();
        let mut stream = known.unwrap_or_else(|| {
            let cfg = agent_cfg(self.app, name);
            let model = given("model").unwrap_or_else(|| py::str_or_empty(&cfg["model"]));
            let lane = given("lane").unwrap_or_else(|| agent_lane(self.app, &cfg));
            self.participant(
                name,
                &format!("{node_id}:{name}:{attempt}"),
                &cfg,
                &model,
                &lane,
            )
        });
        if new && kind != "start" {
            frames.push(self.frame(&stream.event(self.app, "start", EventParts::default())));
        }
        let parts = EventParts {
            text: data["text"].as_str(),
            model: data["model"].as_str(),
            finish_reason: data["finish_reason"].as_str(),
            error: data["error"].as_str(),
            endpoint: None,
        };
        let mut shown = stream.event(self.app, &kind, parts);
        shown["node_id"] = json!(node_id);
        shown["attempt"] = json!(attempt);
        if py::truthy(&data["buffered"]) {
            shown["buffered"] = json!(true);
        }
        frames.push(self.frame(&shown));
        self.participants.insert(key, stream);
        self.streamed.insert(node_id);
        frames
    }

    fn done(&self, node: &Value, res: &Value) -> Vec<String> {
        let ok = py::truthy(&res["success"]);
        let (name, cfg) = self.runner(node);
        let node_id = match py::str_or_empty(&node["id"]) {
            id if id.is_empty() => name.clone(),
            id => id,
        };
        let mut frames = Vec::new();
        if !self.streamed.contains(&node_id) {
            let model = py::str_or_empty(&cfg["model"]);
            let lane = py::str_or_empty(&cfg["lane"]);
            let mut stream =
                self.participant(&name, &format!("{node_id}:{name}"), &cfg, &model, &lane);
            let mut show = |kind: &str, parts: EventParts| {
                let mut event = stream.event(self.app, kind, parts);
                event["node_id"] = json!(node_id);
                event["buffered"] = json!(true);
                frames.push(self.frame(&event));
            };
            let output = py::str_or_empty(&res["output"]);
            if !output.trim().is_empty() {
                let clean = sanitize_tool_text(output.trim());
                let parts = EventParts {
                    text: Some(&clean),
                    ..EventParts::default()
                };
                show("content", parts);
            }
            let error = (!ok).then_some("node_unavailable");
            let parts = EventParts {
                error,
                ..EventParts::default()
            };
            show(if ok { "done" } else { "error" }, parts);
        }
        frames.push(self.status(node, if ok { "ok" } else { "down" }));
        frames
    }
}
