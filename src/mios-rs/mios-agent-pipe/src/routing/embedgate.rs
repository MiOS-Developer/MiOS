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
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const POLL: Duration = Duration::from_millis(250);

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
    _permit: Option<OwnedSemaphorePermit>,
    caller: String,
    inputs: usize,
    started: Instant,
    ran: Instant,
}

impl Drop for EmbedSlot {
    fn drop(&mut self) {
        if self.started.elapsed().as_secs_f64() >= self.gate.slow_log_s {
            crate::warning!(
                "slow embed: caller={} inputs={} waited={:.1}s ran={:.1}s",
                self.caller,
                self.inputs,
                (self.ran - self.started).as_secs_f64(),
                self.ran.elapsed().as_secs_f64()
            );
        }
    }
}

/// `async with embed_slot(...)`: a background caller first yields to live chat, for a bounded time.
pub fn embed_slot<'a>(
    app: &'a Arc<App>,
    caller: &'a str,
    background: bool,
    inputs: usize,
) -> BoxFuture<'a, EmbedSlot> {
    Box::pin(async move {
        let gate = app.part::<EmbedGate>();
        let started = Instant::now();
        while background
            && gate.chat_active.load(Ordering::SeqCst) > 0
            && started.elapsed().as_secs_f64() < gate.yield_max_s
        {
            tokio::time::sleep(POLL).await;
        }
        // The semaphore is never closed, so this always holds a permit.
        let permit = gate.slots.clone().acquire_owned().await.ok();
        EmbedSlot {
            gate,
            _permit: permit,
            caller: caller.to_owned(),
            inputs,
            started,
            ran: Instant::now(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::join_all;
    use tokio::time::sleep;

    #[tokio::test]
    async fn no_more_requests_run_at_once_than_configured() {
        for (config, most) in [
            ("embed_concurrency = 1", 1),
            ("embed_concurrency = 2", 2),
            ("embed_concurrency = \"2\"", 2),
            // An unusable value leaves the default of one.
            ("embed_concurrency = -3", 1),
            ("", 1),
        ] {
            let app = App::for_test(&format!("[agent_pipe]\n{config}"), &[]);
            let (live, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
            join_all((0..6).map(|_| async {
                let _slot = embed_slot(&app, "t", false, 1).await;
                peak.fetch_max(live.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                sleep(Duration::from_millis(20)).await;
                live.fetch_sub(1, Ordering::SeqCst);
            }))
            .await;
            assert_eq!(peak.into_inner(), most, "{config:?}");
        }
    }

    #[tokio::test]
    async fn only_background_work_yields_to_chat_and_never_for_ever() {
        // (case, configuration, background, length of the chat turn, when the slot is given), times in ms
        let rows = [
            ("foreground does not wait", "", false, 600, 0..300),
            ("background waits for the turn", "", true, 600, 600..2600),
            (
                "background never starves",
                "embed_yield_max_s = 0.6",
                true,
                3000,
                600..2900,
            ),
            ("no turn, no wait", "", true, 0, 0..200),
        ];
        join_all(
            rows.map(|(case, config, background, turn_ms, given)| async move {
                let app = App::for_test(&format!("[agent_pipe]\n{config}"), &[]);
                let started = Instant::now();
                let turn = (turn_ms > 0).then(|| chat_turn(&app));
                let chat = async {
                    sleep(Duration::from_millis(turn_ms)).await;
                    drop(turn);
                };
                let ((), slot) = tokio::join!(chat, embed_slot(&app, "t", background, 1));
                let waited = (slot.ran - started).as_millis();
                assert!(given.contains(&waited), "{case}: {waited} ms");
                let failed = async {
                    let _turn = chat_turn(&app);
                    Err::<(), _>("boom")
                };
                assert!(failed.await.is_err());
                let active = &app.part::<EmbedGate>().chat_active;
                assert_eq!(active.load(Ordering::SeqCst), 0, "{case}");
            }),
        )
        .await;
    }
}
