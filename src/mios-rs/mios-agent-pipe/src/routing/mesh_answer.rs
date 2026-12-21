// AI-hint: One question, all machines: the fastest lane writes the answer at once, every other lane thinks along and adds what is missing.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/mesh_answer.py, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs
use crate::app::App;
use axum::response::Response;
use futures_util::{future::BoxFuture, stream::BoxStream};
use serde_json::Value;
use std::sync::Arc;

/// (endpoint, model) of one inference lane.
pub type Lane = (String, String);

/// Server-sent chat frames. An Err item is the failure the Python generator raises, and ends the stream.
pub type Frames = BoxStream<'static, Result<String, String>>;

/// Gives the answer again, written by another lane.
pub type Relead = Box<dyn Fn(Lane) -> Frames + Send + Sync>;

/// The optional arguments of `with_mesh`.
#[derive(Default)]
pub struct MeshOptions {
    /// The caller's `chat_template_kwargs`.
    pub template: Option<Value>,
    pub followup: bool,
    /// None: the answer never moves to another lane.
    pub relead: Option<Relead>,
    /// The lane that writes the answer, so that it is not also asked to think along.
    pub answer_lane: Option<Lane>,
}

/// The request as this lane can answer it: a processor gets a short history and a limit.
pub fn for_lane(app: &Arc<App>, payload: Value, endpoint: &str) -> Value {
    todo!("port")
}

/// The answer, word by word, from `first` or the fastest lane; the next lane goes on when one stops.
/// Items: `{"kind": "content" | "reasoning", "text", "participant"}`, None as a sign of life, and last
/// `{"kind": "done", "choices", "usage", ...}`. Err: no lane is left. `turn` is 0 for a first answer.
pub fn words(
    app: &Arc<App>,
    payload: Value,
    chat_id: String,
    first: Option<Lane>,
    alone: bool,
    turn: u32,
) -> BoxStream<'static, Result<Option<Value>, String>> {
    todo!("port")
}

/// What the other lanes know and the answer does not say: mostly "". `others` is a JSON array, sent as it is.
pub fn addition<'a>(
    app: &'a Arc<App>,
    messages: &'a Value,
    said: &'a str,
    others: &'a Value,
    evidence: &'a str,
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// Pass the answer on at once, while every other lane of every machine thinks along.
pub fn with_mesh(
    app: &Arc<App>,
    answer: Frames,
    messages: Value,
    chat_id: String,
    model: String,
    options: MeshOptions,
) -> Frames {
    todo!("port")
}

/// A question without tools, as a chat response (streamed when the payload says `stream`).
pub fn respond<'a>(
    app: &'a Arc<App>,
    payload: Value,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}
