// AI-hint: Embedding gate: caps in-flight embedding requests on the shared light lane and lets live chat turns go first.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/embedgate.py, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    kernel::config::toml_section,
    py,
};
use futures_util::future::BoxFuture;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct EmbedGate {
    chat_active: AtomicUsize,
    slots: Arc<Semaphore>,
    yield_max_s: f64,
    slow_log_s: f64,
}

impl Part for EmbedGate {
    fn build(app: &App) -> Self {
        let table = toml_section(app, "agent_pipe");
        let seconds = |key: &str, default: f64| {
            let set = table.get(key).and_then(py::float);
            set.filter(|s| *s > 0.0).unwrap_or(default)
        };
        let slots = table
            .get("embed_concurrency")
            .and_then(py::int)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(1);
        EmbedGate {
            chat_active: AtomicUsize::new(0),
            slots: Arc::new(Semaphore::new(slots.min(Semaphore::MAX_PERMITS))),
            yield_max_s: seconds("embed_yield_max_s", 30.0),
            slow_log_s: seconds("embed_slow_log_s", 10.0),
        }
    }
}

/// A chat turn in flight; it ends when this is dropped.
#[must_use = "the turn ends when this is dropped"]
pub struct ChatTurn(Arc<EmbedGate>);

impl Drop for ChatTurn {
    fn drop(&mut self) {
        self.0.chat_active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `async with chat_turn()`: hold the result for as long as the turn runs.
pub fn chat_turn(app: &Arc<App>) -> ChatTurn {
    let gate = app.part::<EmbedGate>();
    gate.chat_active.fetch_add(1, Ordering::SeqCst);
    ChatTurn(gate)
}

/// One held embedding slot; dropping it frees the slot and logs the caller when it was slow.
#[must_use = "the slot is freed when this is dropped"]
pub struct EmbedSlot {
    gate: Arc<EmbedGate>,
    permit: OwnedSemaphorePermit,
    caller: String,
    inputs: usize,
    started: Instant,
    ran: Instant,
}

impl Drop for EmbedSlot {
    fn drop(&mut self) {
        todo!("port")
    }
}

/// `async with embed_slot(...)`: a background caller first yields to live chat, for a bounded time.
pub fn embed_slot<'a>(
    app: &'a Arc<App>,
    caller: &'a str,
    background: bool,
    inputs: usize,
) -> BoxFuture<'a, EmbedSlot> {
    Box::pin(async move { todo!("port") })
}
