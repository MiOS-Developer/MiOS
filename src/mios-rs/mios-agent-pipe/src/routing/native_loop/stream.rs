// AI-hint: Turns a single-agent turn into an event stream: progress, each model's part and the words of the answer, or the report on this machine's state.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/sse.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use super::{respond_native_loop_direct, run, seconds, Live, NativeTurn};
use crate::server::settings::Settings;
use crate::{
    app::App,
    ctx::{self, TextStream, Yield},
    error, py,
    routing::sse::{
        drain_stream_task, iter_answer_chunks, sse_chunk, sse_done, sse_participant, sse_reasoning,
        sse_status, sse_status_phase, Chunk, Drained,
    },
};
use axum::{body::to_bytes, http::StatusCode, response::Response};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::mpsc;

/// The frames of one reply.
struct Frames {
    app: Arc<App>,
    out: Yield,
    chat_id: String,
    model: String,
}

impl Frames {
    fn new(app: Arc<App>, out: Yield, turn: &NativeTurn) -> Frames {
        Frames {
            app,
            out,
            chat_id: turn.chat_id.clone(),
            model: turn.model.clone(),
        }
    }

    async fn chunk(&self, chunk: Chunk<'_>) {
        let frame = sse_chunk(chunk, &self.chat_id, &self.model);
        self.out.send(frame).await;
    }

    async fn start(&self) {
        self.chunk(Chunk {
            content: Some(""),
            role: Some("assistant"),
            ..Default::default()
        })
        .await;
    }

    async fn text(&self, text: &str, participant: Option<&Value>) {
        self.chunk(Chunk {
            content: Some(text),
            participant,
            ..Default::default()
        })
        .await;
    }

    async fn stop(&self) {
        self.chunk(Chunk {
            content: Some(""),
            finish_reason: Some("stop"),
            ..Default::default()
        })
        .await;
        self.out.send(sse_done()).await;
    }

    async fn phase(&self, phase: &str, done: bool) {
        let frame = sse_status_phase(&self.app, &self.chat_id, &self.model, phase, done, None);
        self.out.send(frame).await;
    }

    async fn participant(&self, event: &Value) {
        let frame = sse_participant(event, &self.chat_id, &self.model);
        self.out.send(frame).await;
    }

    async fn step(&self, value: &Value) {
        if let Some(frame) = step_frame(&self.app, value, &self.chat_id, &self.model) {
            self.out.send(frame).await;
        }
    }

    async fn keepalive(&self) {
        self.out.send(": keepalive\n\n").await;
    }

    async fn failed(&self, error: Value) {
        let frame = format!("data: {}\n\n", py::dumps(&json!({"error": error})));
        self.out.send(frame).await;
        self.out.send(sse_done()).await;
    }
}

/// A piece of thinking or a status line, and None for anything else.
fn step_frame(app: &Arc<App>, value: &Value, chat_id: &str, model: &str) -> Option<String> {
    if py::truthy(&value["reasoning"]) {
        let text = py::str(&value["reasoning"]);
        return Some(sse_reasoning(app, &text, chat_id, model, false));
    }
    if !py::truthy(&value["label"]) {
        return None;
    }
    let emoji = value["emoji"].as_str().unwrap_or("·");
    let (label, detail) = (py::str(&value["label"]), py::str_or_empty(&value["detail"]));
    Some(sse_status(
        app,
        chat_id,
        model,
        emoji,
        &label,
        false,
        Some(&detail),
    ))
}

fn failure(message: &str) -> Value {
    json!({"message": message, "type": "server_error", "code": "inference_unavailable"})
}

/// An answer that is there already.
pub(super) fn whole_answer(app: &Arc<App>, turn: NativeTurn, answer: String) -> TextStream {
    let app = app.clone();
    ctx::stream(move |out| async move {
        let frames = Frames::new(app, out, &turn);
        frames.start().await;
        frames.text(&answer, None).await;
        frames.stop().await;
    })
}

/// The status and JSON body of a reply made here.
async fn read_back(reply: Response) -> (StatusCode, Value) {
    let status = reply.status();
    let body = to_bytes(reply.into_body(), usize::MAX).await;
    let body = body.unwrap_or_default();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

type Late = Arc<Mutex<Vec<Value>>>;

/// A queue with room for one event. Progress that comes while it is full goes to the second list, whose events follow
/// the one that filled it.
fn queue() -> (Live, mpsc::Receiver<Value>, Late) {
    let (queue, events) = mpsc::channel::<Value>(1);
    let late = Late::default();
    let live = Live {
        send: {
            let queue = queue.clone();
            Arc::new(move |value| {
                let queue = queue.clone();
                Box::pin(async move {
                    let _ = queue.send(value).await;
                })
            })
        },
        progress: {
            let late = late.clone();
            Arc::new(move |value| {
                // One step under the lock, and nothing passes what already waits: the reader is on another thread.
                let mut late = late.lock().unwrap_or_else(PoisonError::into_inner);
                if !late.is_empty() {
                    late.push(value);
                } else if let Err(mpsc::error::TrySendError::Full(value)) = queue.try_send(value) {
                    late.push(value);
                }
            })
        },
    };
    (live, events, late)
}

/// Run the turn and show its progress and words as they come.
pub(super) fn turn(app: &Arc<App>, turn: NativeTurn) -> TextStream {
    let app = app.clone();
    ctx::stream(move |out| async move {
        let frames = Frames::new(app.clone(), out, &turn);
        frames.phase("prompt", false).await;
        frames.phase("route", false).await;
        let (live, events, late) = queue();
        let work = {
            let app = app.clone();
            ctx::spawn_owned(async move {
                let reply = run(&app, &turn, Some(&live)).await?;
                Ok::<_, String>(read_back(reply).await)
            })
        };
        frames.start().await;
        let (mut shown, mut open) = (String::new(), Map::new());
        let mut outcome = Err(String::new());
        let mut events = drain_stream_task(work, events);
        while let Some(event) = events.next().await {
            let mut values = match event {
                Drained::Item(value) => vec![value],
                Drained::Idle => {
                    frames.keepalive().await;
                    continue;
                }
                Drained::Done(result) => {
                    outcome = result.unwrap_or_else(|why| Err(why.to_string()));
                    Vec::new()
                }
            };
            values.append(&mut late.lock().unwrap_or_else(PoisonError::into_inner));
            for value in values {
                let event = &value["participant"];
                if py::truthy(event) {
                    let id = py::str(&event["id"]);
                    if event["kind"] == "done" || event["kind"] == "error" {
                        open.shift_remove(&id);
                    } else {
                        open.insert(id, event.clone());
                    }
                    frames.participant(event).await;
                } else if let Some(text) = value["content"].as_str() {
                    if text.is_empty() {
                        continue;
                    }
                    if value["answer"] == true {
                        shown.push_str(text);
                    }
                    let participant = value.get("final_participant");
                    frames
                        .text(text, participant.filter(|event| !event.is_null()))
                        .await;
                } else {
                    frames.step(&value).await;
                }
            }
        }
        for (_, mut event) in open {
            event["sequence"] = (event["sequence"].as_u64().unwrap_or_default() + 1).into();
            event["kind"] = "error".into();
            event["error"] = "stage_incomplete".into();
            frames.participant(&event).await;
        }
        let body = match outcome {
            Ok((status, body)) if status.as_u16() < 400 => body,
            Ok((_, mut body)) if !body["error"].is_null() => {
                return frames.failed(body["error"].take()).await;
            }
            other => {
                if let Err(why) = other {
                    error!("native-loop failed: {why}");
                }
                let error = failure("The configured inference backend is unavailable");
                return frames.failed(error).await;
            }
        };
        let answer = py::str_or_empty(&body["choices"][0]["message"]["content"]);
        let answer = answer.trim();
        if answer.is_empty() {
            let error = failure("Tool progress ended without a final assistant answer");
            return frames.failed(error).await;
        }
        frames.phase("subagent_done", true).await;
        let rest = if answer == shown.trim() {
            ""
        } else {
            answer.strip_prefix(shown.as_str()).unwrap_or(answer)
        };
        let set = app.part::<Settings>();
        if rest.is_empty() {
        } else if set.native_loop_stream_tokens && set.native_loop_stream_chunk > 0 {
            let pause = seconds(set.native_loop_stream_delay_ms as f64 / 1000.0);
            for piece in iter_answer_chunks(rest, set.native_loop_stream_chunk) {
                frames.text(&piece, None).await;
                if !pause.is_zero() {
                    tokio::time::sleep(pause).await;
                }
            }
        } else {
            frames.text(rest, None).await;
        }
        frames.stop().await;
    })
}

/// Show the steps of `local_answer` and its report, or go on with the tool loop when there is none.
pub(super) fn local_state(app: &Arc<App>, turn: NativeTurn) -> TextStream {
    let app = app.clone();
    ctx::stream(move |out| async move {
        let frames = Frames::new(app.clone(), out, &turn);
        frames.phase("prompt", false).await;
        frames.phase("route", false).await;
        // Room for every step `local_answer` reports.
        let (queue, steps) = mpsc::channel::<Value>(4);
        let work = {
            let (app, turn) = (app.clone(), turn.clone());
            ctx::spawn_owned(async move {
                let emit = move |value| {
                    let _ = queue.try_send(value);
                };
                super::local_answer(&app, &turn, &emit).await
            })
        };
        frames.start().await;
        let mut answer = None;
        let mut steps = drain_stream_task(work, steps);
        while let Some(step) = steps.next().await {
            match step {
                Drained::Item(value) => frames.step(&value).await,
                Drained::Idle => frames.keepalive().await,
                Drained::Done(result) => answer = result.ok().flatten(),
            }
        }
        if let Some(answer) = answer {
            frames.text(answer.trim(), None).await;
            frames.phase("subagent_done", true).await;
            return frames.stop().await;
        }
        let mut refined = turn
            .refined
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        refined["local_state"] = false.into();
        let next = NativeTurn {
            refined: Some(refined),
            streaming: true,
            messages: json!([{"role": "user", "content": turn.last_user_text}]),
            chat_id: turn.chat_id,
            model: turn.model,
            session_id: turn.session_id,
            last_user_text: turn.last_user_text,
            persona_system: turn.persona_system,
            persist_response: turn.persist_response,
            ..Default::default()
        };
        let reply = respond_native_loop_direct(&app, next).await;
        let mut pieces = reply.into_body().into_data_stream();
        while let Some(Ok(piece)) = pieces.next().await {
            frames.out.send(String::from_utf8_lossy(&piece)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_line_tells_its_detail() {
        let app = App::for_test("", &[]);
        let shown = |step: Value| {
            let frame = step_frame(&app, &step, "c", "m")?;
            let frame: Value = serde_json::from_str(frame.strip_prefix("data: ")?).ok()?;
            Some((
                frame["choices"][0]["delta"]["reasoning_content"].clone(),
                frame["mios_status"].clone(),
            ))
        };
        assert_eq!(
            shown(json!({"label": "checking dated article evidence", "detail": "3 sources"})),
            Some((
                json!("checking dated article evidence · 3 sources\n"),
                json!({"emoji": "·", "label": "checking dated article evidence · 3 sources", "done": false,
                    "detail": "3 sources"})
            ))
        );
        assert_eq!(
            shown(json!({"emoji": "🔎", "label": "web", "detail": null})),
            Some((
                json!("🔎 web\n"),
                json!({"emoji": "🔎", "label": "web", "done": false})
            ))
        );
        assert_eq!(
            shown(json!({"reasoning": "hm", "label": "x"})),
            Some((json!("hm"), Value::Null))
        );
        assert_eq!(shown(json!({"detail": "x"})), None);
    }

    #[tokio::test]
    async fn progress_keeps_its_order_when_the_reader_empties_the_queue_in_between() {
        let (live, mut events, late) = queue();
        (live.send)(json!("a word")).await;
        (live.progress)(json!("output"));
        assert_eq!(events.recv().await, Some(json!("a word")));
        // The reader has not looked at the second list yet.
        (live.progress)(json!("reflecting"));
        assert!(events.try_recv().is_err());
        assert_eq!(
            *late.lock().unwrap(),
            [json!("output"), json!("reflecting")]
        );
    }
}
