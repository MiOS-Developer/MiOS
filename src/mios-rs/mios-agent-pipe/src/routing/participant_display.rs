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
    let in_full = match setting.as_str() {
        Some("auto") => machines.role == "dev",
        _ => setting == json!("on") || setting == json!(true),
    };
    let facts = Arc::new(Facts { machines, in_full });
    *held() = Some((config, facts.clone()));
    facts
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
        if self.live.is_none() || now.saturating_duration_since(self.since) >= HOLD {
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

    /// An App that knows its machine without looking at the one the test runs on.
    pub(crate) fn app_on(role: &str, debug_headings: Option<&str>) -> Arc<App> {
        let app = App::for_test("", &[]);
        let facts = Facts {
            machines: machines(),
            in_full: debug_headings.map_or(role == "dev", |setting| setting == "on"),
        };
        let held = Some((config::merged(&app), Arc::new(facts)));
        assert!(app.preset(Headings(Mutex::new(held))));
        app
    }

    fn machines() -> Machines {
        Machines {
            this: json!({"arch": "x86_64", "type": "MiOS-DEV", "machine": "here"}),
            others: json!({"far": {"arch": "ARM", "type": null, "machine": "far"}}),
            role: "dev".into(),
        }
    }

    fn text_event(who: &mut ParticipantStream, app: &Arc<App>, text: &str) -> Value {
        let parts = EventParts {
            text: Some(text),
            ..EventParts::default()
        };
        who.event(app, "content", parts)
    }

    fn reasoning(chunk: &[u8]) -> String {
        let frame = frame(std::str::from_utf8(chunk).unwrap()).unwrap();
        py::str_or_empty(&frame.delta()["reasoning_content"])
    }

    #[test]
    fn an_address_tells_its_processor_and_machine() {
        let agents = json!({
            "mios-daemon-agent": {"lane": "cpu", "endpoint": "http://localhost:8520/v1"},
            "node:local-heavy": {"lane": "gpu", "endpoint": "http://localhost:8520/v1"},
            "node:far-cpu": {"lane": "cpu", "endpoint": "http://far:8510/v1", "blade": "far"},
            "node:npu": {"lane": "npu", "endpoint": "http://lost:1/v1", "blade": "lost"},
        });
        let seen = |endpoint: &str, lane: &str| {
            let agents = agents.as_object().unwrap();
            Value::Object(hardware_in(agents, &machines(), endpoint, lane)).to_string()
        };
        let here = r#""arch":"x86_64","type":"MiOS-DEV","machine":"here"}"#;
        assert_eq!(
            seen("http://127.0.0.1:8520", "backend"),
            format!(r#"{{"processor":"GPU",{here}"#)
        );
        assert_eq!(seen("", "verb"), format!(r#"{{"processor":"CPU",{here}"#));
        assert_eq!(
            seen("http://far:8510", ""),
            r#"{"processor":"CPU","arch":"ARM","machine":"far"}"#
        );
        assert_eq!(
            seen("http://lost:1/v1", ""),
            r#"{"processor":"NPU","machine":"lost"}"#
        );
        assert_eq!(seen("http://unknown:9/v1", "backend"), "{}");
    }

    #[test]
    fn a_heading_is_short_unless_the_setting_or_the_machine_says_otherwise() {
        let who = json!({"processor": "GPU", "arch": "x86_64", "machine": "here", "lane": "backend",
            "stage": "council", "model": " a \n b", "agent": "node:x", "kind": "content"});
        assert_eq!(label(&app_on("blade", None), &who), "GPU");
        assert_eq!(label(&app_on("dev", Some("off")), &who), "GPU");
        assert_eq!(
            label(&app_on("dev", None), &who),
            "GPU · x86_64 · here · backend · council · a b · node:x · content"
        );
        assert_eq!(
            label(&app_on("blade", None), &json!({})),
            "unknown processor"
        );
    }

    #[test]
    fn many_models_speak_in_turns() {
        let app = app_on("blade", None);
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
            pass(&mut display, sse_participant(&event, "c", "mios-ai"), now);
        }
        for word in 0..40 {
            for who in &mut people {
                now += Duration::from_millis(50);
                sent.push(now);
                let event = text_event(who, &app, &format!("w{word} "));
                pass(&mut display, sse_participant(&event, "c", "mios-ai"), now);
            }
        }
        for who in &mut people {
            let event = who.event(&app, "done", EventParts::default());
            pass(&mut display, sse_participant(&event, "c", "mios-ai"), now);
        }
        let answer = Chunk {
            content: Some("The answer."),
            ..Chunk::default()
        };
        let answer = sse_chunk(answer, "c", "mios-ai");
        pass(&mut display, answer.clone(), now);
        assert_eq!(got.pop().unwrap().1, answer);

        let mut order = vec![Vec::new(); 8];
        let mut headings = 0;
        for (at, chunk) in &got {
            let frame = frame(std::str::from_utf8(chunk).unwrap()).unwrap();
            let who = &frame.payload["mios_participant"];
            let agent: usize = who["agent"].as_str().unwrap().parse().unwrap();
            let sequence = who["sequence"].as_u64().unwrap() as usize;
            order[agent].push(sequence);
            let text = reasoning(chunk);
            headings += usize::from(text.starts_with("\n[CPU] "));
            if !text.is_empty() {
                assert!(text.ends_with(&format!("w{} ", sequence - 1)), "{text}");
                let waited = *at - sent[(sequence - 1) * 8 + agent];
                assert!(waited <= HOLD + Duration::from_millis(100), "{waited:?}");
            }
        }
        assert!(order.iter().all(|one| *one == Vec::from_iter(0..42)));
        // 320 words in 16 seconds: one heading for each block, not for each word.
        assert!((8..=80).contains(&headings), "{headings}");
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
    async fn other_frames_pass_unchanged_and_end_a_heading() {
        let app = app_on("blade", None);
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
        let mut say = |text| sse_participant(&text_event(&mut who, &app, text), "c", "mios-ai");
        let aggregate = Chunk {
            reasoning: Some("aggregate"),
            ..Chunk::default()
        };
        let sent: Vec<_> = unknown
            .iter()
            .map(|text| text.to_string())
            .chain([
                say("one"),
                unknown[0].to_string(),
                say("two"),
                sse_chunk(aggregate, "c", "mios-ai"),
                say("three"),
                unknown[1].to_string(),
                say("four"),
            ])
            .collect();
        let got = shown(&app, &sent.iter().cloned().map(Ok).collect::<Vec<_>>()).await;
        assert_eq!(got.len(), sent.len());
        for (at, (got, sent)) in got.iter().zip(&sent).enumerate() {
            let got = got.as_ref().unwrap();
            match at {
                7 => assert_eq!(reasoning(got.as_bytes()), "\n[CPU] one"),
                11 => assert_eq!(reasoning(got.as_bytes()), "\n[CPU] three"),
                13 => assert_eq!(reasoning(got.as_bytes()), "\n[CPU] four"),
                _ => assert_eq!(got, sent),
            }
        }
    }

    #[tokio::test]
    async fn a_failing_source_breaks_the_stream_and_a_finished_one_empties_it() {
        let app = app_on("blade", None);
        let mut a = ParticipantStream::new(&app, "t", "a", "m", "cpu", "council", "");
        let mut b = ParticipantStream::new(&app, "t", "b", "m", "gpu", "council", "");
        let one = sse_participant(&text_event(&mut a, &app, "one"), "c", "mios-ai");
        let two = sse_participant(&text_event(&mut b, &app, "two"), "c", "mios-ai");
        let mut sent = vec![Ok(one), Ok(two)];
        let got = shown(&app, &sent).await;
        let texts: Vec<_> = got
            .iter()
            .map(|chunk| reasoning(chunk.as_ref().unwrap().as_bytes()))
            .collect();
        assert_eq!(texts, ["\n[CPU] one", "\n[GPU] two"]);
        sent.push(Err("lost"));
        let got = shown(&app, &sent).await;
        assert_eq!(got.len(), 2);
        assert!(got[0].is_some() && got[1].is_none());
    }
}
