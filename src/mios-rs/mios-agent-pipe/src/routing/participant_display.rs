// AI-hint: Headings for models that think at the same time: one speaks live, the others follow in whole blocks. sse::disconnect_aware_response puts it around every chat stream.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/participant_display.py, src/mios-rs/mios-agent-pipe/src/routing/sse.rs, src/mios-rs/mios-agent-pipe/src/scheduler/blades.rs
use crate::{
    app::{App, Part},
    kernel::config,
    py,
    routing::{
        agentreg::{AgentRegistry, Registry},
        sse::data_frame,
    },
    scheduler::blades::{self, Machines},
};
use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The longest time that a model's text waits for the model that speaks.
const HOLD: Duration = Duration::from_secs(2);
const MAX_FRAME: usize = 8 * 1024 * 1024;

fn processor(lane: &str) -> Option<&'static str> {
    Some(match lane {
        // A verb is a MiOS tool, not a model.
        "cpu" | "verb" => "CPU",
        "gpu" | "igpu" => "GPU",
        "tpu" => "TPU",
        "npu" => "NPU",
        _ => return None,
    })
}

// ---- what the configuration knows --------------------------------------------------------------

struct Facts {
    machines: Machines,
    /// `[observability].debug_headings`; "auto" shows everything on a development machine.
    in_full: bool,
}

/// The facts and the configuration they come from: a reload makes them stale.
#[derive(Default)]
struct Headings(Mutex<Option<(Arc<Value>, Arc<Facts>)>>);

impl Part for Headings {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

fn facts(app: &Arc<App>) -> Arc<Facts> {
    let config = config::merged(app);
    let part = app.part::<Headings>();
    let held = || part.0.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((of, facts)) = held().as_ref() {
        if Arc::ptr_eq(of, &config) {
            return facts.clone();
        }
    }
    // The lock is free meanwhile: other requests must not wait for it on the async threads.
    let machines = off_the_async_threads(|| blades::machines(app));
    let setting = config::toml_section(app, "observability")
        .get("debug_headings")
        .cloned()
        .unwrap_or_else(|| json!("auto"));
    let in_full = shows_all(&setting, &machines.role);
    let facts = Arc::new(Facts { machines, in_full });
    *held() = Some((config, facts.clone()));
    facts
}

fn shows_all(setting: &Value, role: &str) -> bool {
    match setting.as_str() {
        Some("auto") => role == "dev",
        _ => *setting == json!("on") || *setting == json!(true),
    }
}

/// The first look at the machine runs a command: other requests go on meanwhile.
fn off_the_async_threads<T>(work: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|on| on.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// The host and port of an address, the same for both spellings of this machine.
fn host(endpoint: &str) -> String {
    config::hostport(endpoint).replace("127.0.0.1", "localhost")
}

/// The processor and the machine behind a model's address, as far as mios.toml knows them.
/// Keys, each only when known: processor, arch, type, machine.
pub fn hardware(app: &Arc<App>, endpoint: &str, lane: &str) -> Map<String, Value> {
    let agents = if endpoint.is_empty() {
        Arc::default()
    } else {
        app.part::<AgentRegistry>().all()
    };
    hardware_in(&agents, &facts(app).machines, endpoint, lane)
}

fn hardware_in(
    agents: &Registry,
    machines: &Machines,
    endpoint: &str,
    lane: &str,
) -> Map<String, Value> {
    let address = host(endpoint);
    let mut row = &Value::Null;
    for (name, cfg) in agents {
        // A [nodes.*] lane says what it runs on. An agent can share its address.
        if !address.is_empty()
            && host(&py::str_or_empty(&cfg["endpoint"])) == address
            && (row.is_null() || name.starts_with("node:"))
        {
            row = cfg;
        }
    }
    let machine = if address.is_empty() || address.starts_with("localhost") {
        machines.this.clone()
    } else {
        let blade = &row["blade"];
        blade
            .as_str()
            .and_then(|name| machines.others.get(name).cloned())
            .unwrap_or_else(|| json!({ "machine": blade }))
    };
    let lane = Some(&row["lane"])
        .filter(|own| py::truthy(own))
        .map_or(Some(lane), Value::as_str);
    let mut found = Map::new();
    found.insert("processor".into(), json!(lane.and_then(processor)));
    if let Value::Object(machine) = machine {
        found.extend(machine);
    }
    found.retain(|_, value| py::truthy(value));
    found
}

/// The heading of one participant event (or serialized `sse::ParticipantStream`): its kind of processor,
/// or everything in debug mode.
pub fn label(app: &Arc<App>, who: &Value) -> String {
    let more: &[&str] = if facts(app).in_full {
        &[
            "arch", "type", "machine", "lane", "stage", "model", "agent", "kind",
        ]
    } else {
        &[]
    };
    let processor = Some(&who["processor"])
        .filter(|known| py::truthy(known))
        .map_or_else(|| "unknown processor".to_owned(), py::str);
    std::iter::once(processor)
        .chain(more.iter().map(|key| py::str_or_empty(&who[*key])))
        .filter(|part| !part.is_empty())
        .map(|part| py::head(&py::squeeze(&part), 120).to_owned())
        .collect::<Vec<_>>()
        .join(" · ")
}

// ---- the stream --------------------------------------------------------------------------------

/// One complete chat frame. `frame` guarantees exactly one choice with an object as its delta.
pub struct Frame {
    pub payload: Value,
}

impl Frame {
    pub fn choice(&self) -> &Value {
        &self.payload["choices"][0]
    }
    pub fn delta(&self) -> &Value {
        &self.payload["choices"][0]["delta"]
    }
}

/// The parsed chat frame, or None for anything else (a heartbeat, `[DONE]`, usage, an oversized frame).
pub fn frame(chunk: &str) -> Option<Frame> {
    if chunk.len() > MAX_FRAME || !chunk.ends_with("\n\n") {
        return None;
    }
    let payload: Value = serde_json::from_str(chunk.strip_prefix("data: ")?).ok()?;
    let [choice] = payload.get("choices")?.as_array()?.as_slice() else {
        return None;
    };
    choice.get("delta")?.as_object()?;
    Some(Frame { payload })
}

/// The chat stream with a heading wherever another model speaks (`ParticipantDisplay`). Every piece is sent,
/// the pieces of one model keep their order, and the answer itself never waits. An error of `source` is passed on.
pub fn participant_display(app: &Arc<App>, source: Body) -> Body {
    let state = (Display::new(app), Some(source.into_data_stream()));
    Body::from_stream(futures_util::stream::unfold(
        state,
        |(mut display, mut source)| async move {
            loop {
                if let Some(chunk) = display.ready.pop_front() {
                    return Some((Ok(chunk), (display, source)));
                }
                match source.as_mut()?.next().await {
                    Some(Ok(chunk)) => display.take(chunk, Instant::now()),
                    Some(Err(why)) => return Some((Err(why), (display, None))),
                    None => {
                        display.release();
                        source = None;
                    }
                }
            }
        },
    ))
}

/// A frame of one model, and the text in it.
struct Piece {
    who: String,
    chunk: Bytes,
    frame: Frame,
    text: String,
}

struct Display {
    app: Arc<App>,
    /// To send now.
    ready: VecDeque<Bytes>,
    /// The pieces that wait for the model that speaks, by model.
    waiting: Vec<(String, Vec<Piece>)>,
    /// When the first of them came.
    since: Instant,
    /// The longest time that they wait.
    hold: Duration,
    /// The model that speaks.
    live: Option<String>,
    /// The last heading that was sent, and whose it was.
    heading: Option<(String, String)>,
}

impl Display {
    fn new(app: &Arc<App>) -> Display {
        Display {
            app: app.clone(),
            ready: VecDeque::new(),
            waiting: Vec::new(),
            since: Instant::now(),
            hold: HOLD,
            live: None,
            heading: None,
        }
    }

    fn take(&mut self, chunk: Bytes, now: Instant) {
        let parsed = std::str::from_utf8(&chunk).ok().and_then(frame);
        if let Some(frame) = parsed {
            let (choice, delta) = (frame.choice(), frame.delta());
            let answer = [
                &delta["content"],
                &delta["tool_calls"],
                &choice["finish_reason"],
            ]
            .into_iter()
            .any(py::truthy);
            let text = [&delta["reasoning_content"], &delta["reasoning"]]
                .into_iter()
                .find(|text| py::truthy(text));
            if !answer {
                if let Some(who) = frame.payload["mios_participant"]["id"].as_str() {
                    let piece = Piece {
                        who: who.to_owned(),
                        text: text.and_then(Value::as_str).unwrap_or_default().to_owned(),
                        chunk,
                        frame,
                    };
                    return self.speak(piece, now);
                }
                if text.is_none() {
                    // Only a status.
                    return self.ready.push_back(chunk);
                }
            }
        }
        self.release();
        // A heartbeat is not text.
        if !chunk.is_empty() && !chunk.starts_with(b":") {
            self.live = None;
            self.heading = None;
        }
        self.ready.push_back(chunk);
    }

    fn speak(&mut self, piece: Piece, now: Instant) {
        let speaks = !piece.text.is_empty();
        if speaks && self.live.is_none() {
            self.live = Some(piece.who.clone());
        }
        let queue = self.waiting.iter().position(|(who, _)| *who == piece.who);
        if let Some(at) = queue {
            self.waiting[at].1.push(piece);
        } else if speaks && self.live.as_ref() != Some(&piece.who) {
            if self.waiting.is_empty() {
                self.since = now;
            }
            self.waiting.push((piece.who.clone(), vec![piece]));
        } else {
            self.send(piece);
        }
        if self.live.is_none() || now.saturating_duration_since(self.since) >= self.hold {
            self.release();
        }
    }

    fn release(&mut self) {
        for (who, pieces) in std::mem::take(&mut self.waiting) {
            self.live = Some(who);
            for piece in pieces {
                self.send(piece);
            }
        }
    }

    fn send(&mut self, piece: Piece) {
        let Piece {
            who,
            mut chunk,
            mut frame,
            text,
        } = piece;
        let participant = &frame.payload["mios_participant"];
        let ended = matches!(participant["kind"].as_str(), Some("done" | "error"));
        if ended && self.live.as_ref() == Some(&who) {
            self.live = None;
        }
        if !text.is_empty() {
            let heading = (who, label(&self.app, participant));
            if self.heading.as_ref() != Some(&heading) {
                let text = format!("\n[{}] {text}", heading.1);
                for field in ["reasoning_content", "reasoning"] {
                    let delta = &mut frame.payload["choices"][0]["delta"];
                    if let Some(shown) = delta.get_mut(field) {
                        *shown = json!(text);
                    }
                }
                chunk = data_frame(&frame.payload).into();
                self.heading = Some(heading);
            }
        }
        self.ready.push_back(chunk);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::routing::sse::{sse_chunk, sse_participant, Chunk, EventParts, ParticipantStream};

    /// An App that knows its machines without looking at the one the test runs on.
    fn app_with(machines: Machines, setting: &Value) -> Arc<App> {
        let app = App::for_test("", &[]);
        let in_full = shows_all(setting, &machines.role);
        let held = Some((config::merged(&app), Arc::new(Facts { machines, in_full })));
        assert!(app.preset(Headings(Mutex::new(held))));
        app
    }

    pub(crate) fn app_on(role: &str) -> Arc<App> {
        app_with(machines(role), &json!("auto"))
    }

    fn machines(role: &str) -> Machines {
        Machines {
            this: json!({"arch": "x86_64", "type": "MiOS-DEV", "machine": "here"}),
            others: json!({
                "far": {"arch": "ARM", "type": "MiOS Blade", "machine": "far"},
                "bare": {"arch": "ARM", "type": null, "machine": "bare"}}),
            role: role.into(),
        }
    }

    fn event(who: &mut ParticipantStream, app: &Arc<App>, kind: &str, text: &str) -> Value {
        let parts = EventParts {
            text: Some(text),
            ..EventParts::default()
        };
        who.event(app, kind, parts)
    }

    fn framed(event: &Value) -> String {
        sse_participant(event, "c", "mios-ai")
    }

    fn payload(chunk: &[u8]) -> Value {
        frame(std::str::from_utf8(chunk).unwrap()).unwrap().payload
    }

    fn reasoning(chunk: &[u8]) -> Option<String> {
        let delta = payload(chunk)["choices"][0]["delta"].clone();
        assert_eq!(delta["reasoning"], delta["reasoning_content"]);
        delta["reasoning"].as_str().map(str::to_owned)
    }

    /// What these frames look like when no text waits for another model.
    fn at_once(app: &Arc<App>, frames: impl IntoIterator<Item = String>) -> Vec<Bytes> {
        let mut display = Display::new(app);
        display.hold = Duration::ZERO;
        for frame in frames {
            display.take(frame.into(), Instant::now());
        }
        display.release();
        display.ready.into()
    }

    #[test]
    fn a_heading_names_the_processor_and_on_request_everything() {
        // ---- the hardware behind an address
        let agents = json!({
            "mios-daemon-agent": {"lane": "cpu", "endpoint": "http://localhost:8520/v1"},
            "node:local-heavy": {"lane": "gpu", "endpoint": "http://localhost:8520/v1"},
            "node:far-cpu": {"lane": "cpu", "endpoint": "http://far:8510/v1", "blade": "far"},
            "node:bare": {"lane": "cpu", "endpoint": "http://bare:8510/v1", "blade": "bare"},
            "node:npu": {"lane": "npu", "endpoint": "http://far:1/v1"},
            "node:tpu": {"lane": "tpu", "endpoint": "http://far:2/v1"},
            "node:lost": {"lane": "npu", "endpoint": "http://lost:1/v1", "blade": "lost"},
        });
        let agents = agents.as_object().unwrap();
        let here = r#""arch":"x86_64","type":"MiOS-DEV","machine":"here"}"#;
        for (endpoint, lane, wanted) in [
            (
                "http://127.0.0.1:8520",
                "backend",
                &*format!(r#"{{"processor":"GPU",{here}"#),
            ),
            ("", "verb", &format!(r#"{{"processor":"CPU",{here}"#)),
            (
                "http://far:8510",
                "",
                r#"{"processor":"CPU","arch":"ARM","type":"MiOS Blade","machine":"far"}"#,
            ),
            (
                "http://bare:8510",
                "",
                r#"{"processor":"CPU","arch":"ARM","machine":"bare"}"#,
            ),
            ("http://far:1/v1", "backend", r#"{"processor":"NPU"}"#),
            ("http://far:2/v1", "backend", r#"{"processor":"TPU"}"#),
            (
                "http://lost:1/v1",
                "",
                r#"{"processor":"NPU","machine":"lost"}"#,
            ),
            ("http://unknown:9/v1", "backend", "{}"),
        ] {
            let found = hardware_in(agents, &machines("dev"), endpoint, lane);
            assert_eq!(
                Value::Object(found).to_string(),
                wanted,
                "{endpoint:?} on {lane:?}"
            );
        }

        // ---- who sees everything, and how the speakers of one stream are then headed
        let who = json!({"processor": "GPU", "arch": "x86_64", "machine": "here", "lane": "backend",
            "stage": "council", "model": " a \n b", "agent": "node:x", "kind": "content"});
        let short = ["GPU", "", "CPU", "NPU", "TPU", "CPU"];
        let far = "CPU · ARM · MiOS Blade · far · backend";
        let full = [
            "GPU · x86_64 · MiOS-DEV · here · backend · primary · m · primary · reasoning",
            "GPU · x86_64 · MiOS-DEV · here · backend · primary · m · primary · content",
            &format!("{far} · council · m · node:far-cpu · content"),
            "NPU · backend · council · m · node:npu · content",
            "TPU · backend · council · m · node:tpu · content",
            &format!("{far} · primary · m · primary · content"),
        ];
        for (role, setting, in_full) in [
            ("dev", json!("auto"), true),
            ("blade", json!("auto"), false),
            ("dev", json!("off"), false),
            ("dev", json!(false), false),
            ("blade", json!("on"), true),
            ("blade", json!(true), true),
        ] {
            let label_of = format!("{setting} on {role}");
            let app = app_with(machines(role), &setting);
            assert_eq!(label(&app, &json!({})), "unknown processor", "{label_of}");
            let wanted = if in_full {
                "GPU · x86_64 · here · backend · council · a b · node:x · content"
            } else {
                "GPU"
            };
            assert_eq!(label(&app, &who), wanted, "{label_of}");

            for (name, cfg) in agents {
                app.part::<AgentRegistry>().insert(name, cfg.clone());
            }
            let mut people = [
                ("primary", "primary", "http://127.0.0.1:8520/v1"),
                ("node:far-cpu", "council", "http://far:8510"),
                ("node:npu", "council", "http://far:1/v1"),
                ("node:tpu", "council", "http://far:2/v1"),
            ]
            .map(|(name, stage, at)| {
                ParticipantStream::new(&app, "t", name, "m", "backend", stage, at)
            });
            let moved = EventParts {
                text: Some("d"),
                endpoint: Some("http://far:8510/v1"),
                ..EventParts::default()
            };
            let frames = [
                event(&mut people[0], &app, "reasoning", "a"),
                event(&mut people[0], &app, "content", "b"),
                event(&mut people[1], &app, "content", "c"),
                event(&mut people[2], &app, "content", "c"),
                event(&mut people[3], &app, "content", "c"),
                people[0].event(&app, "content", moved),
            ];
            let got = at_once(&app, frames.iter().map(framed));
            let got: Vec<_> = got.iter().map(|chunk| reasoning(chunk).unwrap()).collect();
            let headings = if in_full { full } else { short };
            let wanted: Vec<_> = headings
                .iter()
                .zip(["a", "b", "c", "c", "c", "d"])
                .map(|(heading, text)| match *heading {
                    "" => text.to_owned(),
                    heading => format!("\n[{heading}] {text}"),
                })
                .collect();
            assert_eq!(got, wanted, "{label_of}");
        }

        // ---- the shipped setting, and its place on the settings page
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped: toml::Table = std::fs::read_to_string(shipped).unwrap().parse().unwrap();
        assert_eq!(
            shipped["observability"]["debug_headings"].as_str(),
            Some("auto")
        );
        let control = shipped["settings_page"]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["key"].as_str() == Some("observability.debug_headings"));
        let options: Vec<_> = control.unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .collect();
        assert_eq!(json!(options), json!(["auto", "on", "off"]));
    }

    async fn shown(app: &Arc<App>, chunks: &[Result<String, &'static str>]) -> Vec<Option<String>> {
        let source = futures_util::stream::iter(chunks.to_vec());
        participant_display(app, Body::from_stream(source))
            .into_data_stream()
            .map(|chunk| Some(String::from_utf8(chunk.ok()?.into()).unwrap()))
            .collect()
            .await
    }

    #[tokio::test]
    async fn models_that_think_at_once_are_told_apart_and_none_waits_long() {
        // ---- many models speak in turns
        let app = app_on("blade");
        let mut people: Vec<_> = (0..8)
            .map(|n| ParticipantStream::new(&app, "turn", &format!("{n}"), "m", "cpu", "c", ""))
            .collect();
        let mut display = Display::new(&app);
        let begin = Instant::now();
        let mut now = begin;
        let (mut sent, mut got) = (Vec::new(), Vec::new());
        let mut pass = |display: &mut Display, chunk: String, now: Instant| {
            display.take(chunk.into(), now);
            got.extend(display.ready.drain(..).map(|chunk| (now, chunk)));
        };
        for who in &mut people {
            let event = who.event(&app, "start", EventParts::default());
            pass(&mut display, framed(&event), now);
        }
        for word in 0..40 {
            for who in &mut people {
                now += Duration::from_millis(50);
                sent.push(now);
                let event = event(who, &app, "content", &format!("w{word} "));
                pass(&mut display, framed(&event), now);
            }
        }
        for who in &mut people {
            let event = who.event(&app, "done", EventParts::default());
            pass(&mut display, framed(&event), now);
        }
        let answer = |text| {
            let chunk = Chunk {
                content: Some(text),
                ..Chunk::default()
            };
            sse_chunk(chunk, "c", "mios-ai")
        };
        let done = "data: [DONE]\n\n";
        let the_answer = answer("The answer.");
        for last in [the_answer.clone(), done.to_owned()] {
            pass(&mut display, last, now);
        }
        assert_eq!(got.pop().unwrap().1, done);
        assert_eq!(got.pop().unwrap().1, the_answer);
        let mut order = vec![Vec::new(); 8];
        let mut headings = 0;
        for (at, chunk) in &got {
            let who = &payload(chunk)["mios_participant"];
            let agent: usize = who["agent"].as_str().unwrap().parse().unwrap();
            let sequence = who["sequence"].as_u64().unwrap() as usize;
            order[agent].push((sequence, py::str(&who["kind"])));
            if let Some(text) = reasoning(chunk) {
                let word = format!("w{} ", sequence - 1);
                let heading = text.strip_suffix(&word).expect("each word once");
                assert!(matches!(heading, "" | "\n[CPU] "), "{text}");
                headings += usize::from(!heading.is_empty());
                let waited = *at - sent[(sequence - 1) * 8 + agent];
                assert!(waited <= HOLD + Duration::from_millis(100), "{waited:?}");
            }
        }
        let whole: Vec<_> = (0..42)
            .map(|n| {
                (
                    n,
                    ["start", "content", "done"][usize::from(n > 0) + n / 41].to_owned(),
                )
            })
            .collect();
        assert!(order.iter().all(|one| *one == whole), "{order:?}");
        // 320 words in 16 seconds: one heading for each block, not for each word.
        assert!((8..=80).contains(&headings), "{headings}");

        // ---- two turns of one chat at the same time, each with its own headings
        let nowhere = Machines {
            this: json!({}),
            others: json!({}),
            role: String::new(),
        };
        let app = app_with(nowhere, &json!("on"));
        let turn = || {
            let new = |agent, model, lane, stage| {
                ParticipantStream::new(&app, "same", agent, model, lane, stage, "")
            };
            let mut a = new("a", "model-a", "cpu", "council");
            let mut b = new("b", "model-b", "gpu", "dag");
            let mut events = vec![
                a.event(&app, "start", EventParts::default()),
                event(&mut a, &app, "reasoning", ""),
                event(&mut a, &app, "reasoning", "first"),
                event(&mut a, &app, "reasoning", " second"),
                event(&mut b, &app, "reasoning", "other"),
                event(&mut a, &app, "reasoning", "return"),
                event(&mut a, &app, "content", "channel"),
            ];
            a.stage = "refine".into();
            events.push(event(&mut a, &app, "content", "stage"));
            a.model = "model-new".into();
            events.push(event(&mut a, &app, "content", "model"));
            a.lane = "gpu".into();
            events.push(event(&mut a, &app, "content", "lane"));
            events
        };
        let status = json!({"label": "metadata only", "done": false});
        let status = Chunk {
            mios_status: Some(&status),
            ..Chunk::default()
        };
        let stop = Chunk {
            content: Some(""),
            finish_reason: Some("stop"),
            ..Chunk::default()
        };
        let rest = [
            answer("Clean final."),
            sse_chunk(stop, "c", "mios-ai"),
            done.to_owned(),
        ];
        let turns = [turn(), turn()];
        let mut displays = turns.each_ref().map(|_| Display::new(&app));
        let mut frames = turns.each_ref().map(|events| {
            let mut frames: Vec<_> = events.iter().map(framed).collect();
            frames.insert(3, sse_chunk(status, "c", "mios-ai"));
            frames.extend(rest.clone());
            frames.into_iter()
        });
        while let [Some(one), Some(two)] = [frames[0].next(), frames[1].next()] {
            for (display, frame) in displays.iter_mut().zip([one, two]) {
                display.hold = Duration::ZERO;
                display.take(frame.into(), Instant::now());
            }
        }
        for (turn, (display, events)) in displays.iter_mut().zip(&turns).enumerate() {
            let mut got = Vec::from(std::mem::take(&mut display.ready));
            assert_eq!(got.split_off(11), rest, "turn {turn}");
            let passed = payload(&got.remove(3));
            assert_eq!(passed["mios_status"]["label"], "metadata only", "{turn}");
            let texts: Vec<_> = got.iter().map(|chunk| reasoning(chunk)).collect();
            let texts: Vec<_> = texts.iter().map(Option::as_deref).collect();
            assert_eq!(
                texts,
                [
                    None,
                    Some(""),
                    Some("\n[CPU · cpu · council · model-a · a · reasoning] first"),
                    Some(" second"),
                    Some("\n[GPU · gpu · dag · model-b · b · reasoning] other"),
                    Some("\n[CPU · cpu · council · model-a · a · reasoning] return"),
                    Some("\n[CPU · cpu · council · model-a · a · content] channel"),
                    Some("\n[CPU · cpu · refine · model-a · a · content] stage"),
                    Some("\n[CPU · cpu · refine · model-new · a · content] model"),
                    Some("\n[CPU · gpu · refine · model-new · a · content] lane"),
                ],
                "turn {turn}"
            );
            for (chunk, event) in got.iter().zip(events) {
                let mut event = event.clone();
                event.as_object_mut().unwrap().remove("text");
                assert_eq!(payload(chunk)["mios_participant"], event, "turn {turn}");
            }
        }

        // ---- what is no frame of a model passes as it is, and ends a heading
        let app = app_on("blade");
        let unknown = [
            ": keepalive\n\n",
            "data: {\"not\":\"a managed frame\"}\n\n",
            "data: not-json\n\n",
            "data: {\"choices\":{\"0\":{}}}\n\n",
            "event: response.created\ndata: {\"type\":\"response.created\"}\n\n",
            "data: {\"choices\":[]}",
            "data: {}\n\ndata: {}\n\n",
        ];
        let mut who = ParticipantStream::new(&app, "t", "a", "m", "cpu", "council", "");
        let mut say = |text| framed(&event(&mut who, &app, "content", text));
        let aggregate = Chunk {
            reasoning: Some("aggregate"),
            ..Chunk::default()
        };
        let mut sent: Vec<_> = unknown.map(|text| (text.to_owned(), None)).into();
        sent.extend([
            (say("one"), Some("\n[CPU] one")),
            (unknown[0].into(), None),
            (say("two"), None),
            (sse_chunk(aggregate, "c", "mios-ai"), None),
            (say("three"), Some("\n[CPU] three")),
            (unknown[1].into(), None),
            (say("four"), Some("\n[CPU] four")),
            (unknown[6].into(), None),
            (say("five"), Some("\n[CPU] five")),
        ]);
        let chunks: Vec<_> = sent.iter().map(|(chunk, _)| Ok(chunk.clone())).collect();
        let got = shown(&app, &chunks).await;
        assert_eq!(got.len(), sent.len());
        for (got, (sent, headed)) in got.iter().zip(&sent) {
            let got = got.as_ref().unwrap();
            match headed {
                Some(text) => assert_eq!(reasoning(got.as_bytes()).as_deref(), Some(*text)),
                None => assert_eq!(got, sent),
            }
        }

        // ---- the end of the source
        let mut b = ParticipantStream::new(&app, "t", "b", "m", "gpu", "council", "");
        let two = framed(&event(&mut b, &app, "content", "two"));
        let one = say("one");
        for (label, last, wanted) in [
            ("a finished source empties the queue", None, None),
            (
                "the answer goes after what waits",
                Some(Ok(the_answer.clone())),
                Some(Some(the_answer)),
            ),
            (
                "a failing source breaks the stream",
                Some(Err("lost")),
                Some(None),
            ),
        ] {
            let failed = wanted == Some(None);
            let sent: Vec<_> = [Ok(one.clone()), Ok(two.clone())]
                .into_iter()
                .chain(last)
                .collect();
            let mut got = shown(&app, &sent).await;
            if wanted.is_some() {
                assert_eq!(got.pop(), wanted, "{label}");
            }
            let texts: Vec<_> = got
                .iter()
                .map(|chunk| reasoning(chunk.as_ref().unwrap().as_bytes()).unwrap())
                .collect();
            let waited = ["\n[CPU] one", "\n[GPU] two"];
            assert_eq!(texts, waited[..2 - usize::from(failed)], "{label}");
        }
    }
}
