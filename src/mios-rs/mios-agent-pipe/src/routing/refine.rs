// AI-hint: Asks the refine model what a request wants (intent, rewritten text, web and local-state flags, tool), then corrects the answer with deterministic guards; settles plain OS actions and located weather without a model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/refine.py, src/mios-rs/mios-agent-pipe/src/routing/routing.rs, src/mios-rs/mios-agent-pipe/src/context/time_window.rs, src/mios-rs/mios-agent-pipe/src/context/promptver.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Receives one stream event: `kind` (`start`, `done`, `error` or a delta kind), `lane` "refine", `attempt`, and
/// `model`, `endpoint`, `text`, `finish_reason` or `error` where they apply. The refine pass waits for it.
pub type EventSink = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// `_REFINE_SYSTEM`: the full refine prompt with the `[refine]` length limits in it, listed in the prompt registry.
/// The model itself is sent a shorter one.
pub fn refine_system(app: &Arc<App>) -> String {
    todo!("port")
}

/// The plan for a request, or None when refinement is off, fails or passes its total deadline.
/// `history` is the chat's messages (empty for none). With `on_event` the answer is streamed to it, and
/// `chat_template_kwargs` (the caller's) decides whether the model's thinking is shown; without it they are ignored.
pub fn refine_intent<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    history: &'a [Value],
    on_event: Option<EventSink>,
    chat_template_kwargs: Option<&'a Value>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}

/// The finished web-search plan for a short weather question that names its place, else None.
pub fn deterministic_located_weather_route(user_text: &str) -> Option<Value> {
    todo!("port")
}

/// Set `local_state` and `domain_type` on an agent or dispatch plan that names a read-only verb of the system domain.
pub fn ground_system_read_plan(app: &Arc<App>, plan: &mut Value) {
    todo!("port")
}
