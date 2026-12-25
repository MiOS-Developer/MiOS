// AI-hint: Gets the words of a single-agent answer: streamed from the fastest lane, written from the tool results, or from another lane when the first gave none.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/mesh_answer.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use super::{bare, failed, json_headers, model_post, seconds, Lane, Live, NativeTurn, Voice};
use crate::server::settings::Settings;
use crate::{
    app::App,
    http, info,
    kernel::config::Config,
    py,
    routing::{
        agent_call::call_agent_complete,
        agentreg::{agent_lane, AgentRegistry},
        lanes_resolver::{
            cpu_node_base, inference_headers, pick_inference_backend, should_bypass_light_cpu_proxy,
        },
        mesh_answer,
        sse::{collect_chat_stream, EventParts, EventSink},
        toolexec::{tool_text_in_reasoning, unfinished_tool_text},
        turn::live_agent_names,
    },
    vram_scheduler::endpoint_key,
    warning,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

/// The text of an unstreamed reply the model finished, else "", with the reply's message.
async fn finished(
    reply: Result<http::Response, http::Error>,
) -> Result<(String, Value), http::Error> {
    let body = reply?.json().await?;
    let choice = &body["choices"][0];
    let text = if choice["finish_reason"] == "stop" {
        py::str_or_empty(&choice["message"]["content"])
    } else {
        String::new()
    };
    Ok((text, choice["message"].clone()))
}

fn answer_piece(text: &str, participant: Option<Value>) -> Value {
    json!({"content": text, "answer": true, "final_participant": participant})
}

/// Stream the words of the answer as they come, from this lane first: "" when no lane could say anything.
pub(super) async fn speak(
    app: &Arc<App>,
    turn: &NativeTurn,
    lane: &Lane,
    payload: Value,
    live: &Live,
) -> String {
    let first = Some((lane.endpoint.clone(), lane.model.clone()));
    let chat_id = turn.chat_id.clone();
    let mut words = mesh_answer::words(app, payload, chat_id, first, !lane.replaceable, 0);
    let mut said = String::new();
    while let Some(value) = words.next().await {
        let mut value = match value {
            Ok(value) => value.unwrap_or_default(),
            Err(why) => {
                // What was said stays; without a word the other lanes answer.
                warning!("native-loop answer stopped: {why}");
                break;
            }
        };
        let participant = value["participant"].take();
        if value["kind"] == "content" {
            let text = py::str(&value["text"]);
            said.push_str(&text);
            (live.send)(answer_piece(&text, Some(participant))).await;
        } else if value["kind"] == "reasoning" {
            (live.send)(json!({"participant": participant})).await;
        }
    }
    said
}

/// The words of a final completion as they come in.
#[derive(Default)]
struct Written {
    text: String,
    thought: String,
    /// The text begins like a tool call, so it is held back until it is whole. None before its first letter.
    held: Option<bool>,
    /// Some of it was shown.
    shown: bool,
}

impl Written {
    /// Take in one more piece of the answer; true when it can be shown at once.
    fn add(&mut self, piece: &str) -> bool {
        self.text.push_str(piece);
        if self.held.is_none() {
            let begin = self.text.trim_start().chars().next();
            self.held = begin.map(|c| "<{[".contains(c));
        }
        self.shown |= self.held == Some(false);
        self.held == Some(false)
    }
}

/// A request in the same JSON style as the rounds of the tool loop before it.
fn spaced(url: String, payload: &Value) -> http::Request {
    http::post(url, payload).body(py::dumps(payload))
}

/// The answer written from everything gathered, when the tool loop left none, and whether some of it was shown.
/// `retry`: another lane or a draft answers when this fails.
pub(super) async fn write(
    app: &Arc<App>,
    turn: &NativeTurn,
    lane: &Lane,
    payload: Value,
    tools: &[Value],
    live: Option<&Live>,
    retry: bool,
) -> (String, bool) {
    if let Some(live) = live {
        return write_live(app, turn, lane, payload, tools, live, retry).await;
    }
    let request = spaced(lane.chat_url(), &payload);
    let reply = model_post(app, request, &lane.headers, lane.timeout_s).await;
    let text = match finished(reply).await {
        Ok((text, message)) if text.trim().is_empty() => {
            let thought = &message["reasoning_content"];
            let thought = if py::truthy(thought) {
                thought
            } else {
                &message["reasoning"]
            };
            tool_text_in_reasoning(app, &py::str_or_empty(thought), tools)
        }
        Ok((text, _)) => text,
        Err(why) => {
            warning!("native-loop final completion failed: {why}");
            String::new()
        }
    };
    (text, false)
}

async fn write_live(
    app: &Arc<App>,
    turn: &NativeTurn,
    lane: &Lane,
    payload: Value,
    tools: &[Value],
    live: &Live,
    retry: bool,
) -> (String, bool) {
    let send = live.send.clone();
    let voice = Arc::new(Voice::of(
        app,
        send.clone(),
        turn,
        "combined",
        lane,
        "final",
    ));
    voice.say("start", EventParts::default()).await;
    let written = Arc::new(Mutex::new(Written::default()));
    let on_delta: EventSink = {
        let (voice, written, send) = (voice.clone(), written.clone(), send.clone());
        Arc::new(move |value| {
            let (voice, written, send) = (voice.clone(), written.clone(), send.clone());
            Box::pin(async move {
                let text = value["text"].as_str().unwrap_or_default();
                let answer = value["kind"] == "content";
                let show = {
                    let mut written = written.lock().unwrap_or_else(PoisonError::into_inner);
                    if answer {
                        written.add(text)
                    } else {
                        written.thought.push_str(text);
                        true
                    }
                };
                if answer && show {
                    send(answer_piece(text, voice.event_of(&value))).await;
                } else if show {
                    voice.relay(&value).await;
                }
            })
        })
    };
    let reply = collect_chat_stream(
        app,
        &lane.chat_url(),
        &payload,
        lane.headers.clone(),
        lane.timeout_s.into(),
        on_delta,
        &["stop", "tool_calls"],
    )
    .await;
    let written = std::mem::take(&mut *written.lock().unwrap_or_else(PoisonError::into_inner));
    let failure = match reply {
        Ok(reply) if reply["choices"][0]["finish_reason"] == "stop" => None,
        Ok(_) => Some("it ended without a stop".to_owned()),
        Err(why) => Some(why.to_string()),
    };
    if let Some(why) = failure {
        warning!("native-loop final completion failed: {why}");
        let mut event = voice.event("error", failed("inference_unavailable"));
        if let Some(event) = event.as_mut().filter(|_| retry && !written.shown) {
            event["retryable"] = true.into();
        }
        send(json!({"participant": event})).await;
        return (String::new(), written.shown);
    }
    let Written {
        mut text,
        thought,
        held,
        mut shown,
    } = written;
    if text.trim().is_empty() {
        // A lane that wrote its tool call into its thinking left no answer: that call goes to the recovery.
        text = tool_text_in_reasoning(app, &thought, tools);
    }
    if held == Some(true) && !unfinished_tool_text(app, &text, tools) {
        shown = true;
        let parts = EventParts {
            text: Some(&text),
            ..Default::default()
        };
        send(answer_piece(&text, voice.event("content", parts))).await;
    }
    let parts = EventParts {
        finish_reason: Some("stop"),
        ..Default::default()
    };
    voice.say("done", parts).await;
    (text, shown)
}

fn plain_request(model: &str, messages: &[Value], max_tokens: Option<&Value>) -> Value {
    let mut body = json!({
        "model": model, "messages": messages, "stream": false,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    if let Some(limit) = max_tokens {
        body["max_tokens"] = limit.clone();
    }
    body
}

/// Another lane's answer when this one gave none: the light lane's, else that of a ready processor.
pub(super) async fn other_lane(
    app: &Arc<App>,
    lane: &Lane,
    messages: &[Value],
    max_tokens: Option<&Value>,
) -> String {
    let mut attempted = HashSet::from([endpoint_key(&lane.endpoint)]);
    match light_lane(app, lane, messages, max_tokens, &mut attempted).await {
        Ok(answer) if answer.trim().is_empty() => {}
        Ok(answer) => {
            info!("native-loop: heavy lane empty -> light-lane fallback answered");
            return answer;
        }
        Err(why) => warning!("native-loop light-lane fallback failed: {why}"),
    }
    let limit = seconds(app.part::<Settings>().native_loop_timeout_s as f64);
    let work = processor(app, messages, max_tokens, &mut attempted);
    tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
        warning!("native-loop registered CPU fallback ran out of time");
        String::new()
    })
}

async fn light_lane(
    app: &Arc<App>,
    lane: &Lane,
    messages: &[Value],
    max_tokens: Option<&Value>,
    attempted: &mut HashSet<String>,
) -> Result<String, String> {
    let config = app.part::<Config>();
    let configured = endpoint_key(&config.refine_endpoint);
    if config.refine_endpoint.is_empty() || attempted.contains(&configured) {
        return Ok(String::new());
    }
    let (endpoint, model) = pick_inference_backend(
        app,
        &config.refine_endpoint,
        &config.refine_model,
        &["MIOS_REFINE_ENDPOINT"],
        &["MIOS_REFINE_MODEL"],
        false,
    )
    .await?;
    let picked = endpoint_key(&endpoint);
    if attempted.contains(&picked) {
        return Ok(String::new());
    }
    attempted.extend([configured, picked]);
    let url = format!("{}/v1/chat/completions", bare(&endpoint));
    let request = spaced(url, &plain_request(&model, messages, max_tokens));
    let headers = inference_headers(app, &endpoint);
    let reply = model_post(app, request, &headers, lane.timeout_s).await;
    let (text, _) = finished(reply).await.map_err(|why| why.to_string())?;
    Ok(text)
}

/// The answer of the first processor agent that is ready and not among `attempted`.
async fn processor(
    app: &Arc<App>,
    messages: &[Value],
    max_tokens: Option<&Value>,
    attempted: &mut HashSet<String>,
) -> String {
    let live = live_agent_names(app).await;
    let registry = app.part::<AgentRegistry>().all();
    for (name, cfg) in registry.iter() {
        if !live.contains(name)
            || cfg["enabled"] == false
            || py::truthy(&cfg["research_only"])
            || agent_lane(app, cfg) != "cpu"
        {
            continue;
        }
        let said = |key: &str| py::str_or_empty(&cfg[key]).trim().to_owned();
        let (endpoint, model) = (said("endpoint"), said("model"));
        let key = endpoint_key(&endpoint);
        if key.is_empty() || model.is_empty() || attempted.contains(&key) {
            continue;
        }
        // The light proxy may only pass this model on to a processor that was asked already.
        if should_bypass_light_cpu_proxy(app, &endpoint, &model).await
            && attempted.contains(&endpoint_key(&cpu_node_base(app)))
        {
            continue;
        }
        attempted.insert(key);
        let body = plain_request(&model, messages, max_tokens);
        match call_agent_complete(app, name, cfg, &body, &json_headers(), false).await {
            Ok((_, answer)) if answer.trim().is_empty() => {}
            Ok((_, answer)) => {
                info!("native-loop: registered CPU fallback {name} answered");
                return answer;
            }
            Err(why) => warning!("native-loop CPU fallback {name} failed: {why}"),
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_finished_reply_has_a_text() {
        let reply = |status, body: Value| finished(Ok(http::Response::local(status, &body)));
        let said = |reason| json!({"choices": [{"message": {"content": "Yes."}, "finish_reason": reason}]});
        assert_eq!(reply(200, said("stop")).await.unwrap().0, "Yes.");
        assert_eq!(reply(200, said("length")).await.unwrap().0, "");
        let down = reply(500, json!({"error": {"message": "down"}})).await;
        assert_eq!(down.unwrap(), (String::new(), Value::Null));
    }

    #[test]
    fn a_final_request_is_worded_like_the_rounds_before_it() {
        let request = spaced("http://lane".into(), &json!({"model": "m", "text": "é"}));
        assert_eq!(request.body, r#"{"model": "m", "text": "\u00e9"}"#);
    }

    #[test]
    fn a_tool_call_written_as_text_is_held_back() {
        let mut answer = Written::default();
        assert!(!answer.add(" \n"));
        assert!(answer.add("The sky") && answer.add("{"));
        assert!(answer.shown);
        let mut call = Written::default();
        assert!(!call.add(" {\"name\"") && !call.add(": 1}"));
        assert!(!call.shown);
        assert_eq!(call.text, " {\"name\": 1}");
    }
}
