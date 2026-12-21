// AI-hint: Round-robin preemption: the time slice, the yield decision, the bounded set of suspended generations, and the priority check at turn boundaries.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/preempt.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use crate::{
    app::{App, Part},
    kernel::config,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};

/// What a generation does after a slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Continue,
    Preempt,
    Complete,
}

pub fn decide(
    finished: bool,
    quantum_expired: bool,
    higher_priority_waiting: bool,
    can_suspend: bool,
) -> Action {
    match finished {
        true => Action::Complete,
        false if quantum_expired && higher_priority_waiting && can_suspend => Action::Preempt,
        false => Action::Continue,
    }
}

/// A time slice that starts when it is made; a limit of 0 or less never expires.
#[derive(Clone, Copy, Debug)]
pub struct Quantum {
    t0: Instant,
    limit_s: f64,
}

impl Quantum {
    pub fn new(limit_s: f64) -> Quantum {
        Quantum {
            t0: Instant::now(),
            limit_s,
        }
    }

    pub fn expired(&self) -> bool {
        self.limit_s > 0.0 && self.t0.elapsed().as_secs_f64() >= self.limit_s
    }
}

struct Suspended {
    free: BTreeSet<usize>,
    /// Task and the slot it holds, oldest first.
    tasks: VecDeque<(String, usize)>,
}

/// Bounded bookkeeping of suspended generations. `app.part::<PreemptScheduler>()` is the one for
/// round-robin decoding (server.py's `_PREEMPT`); turn boundaries use `TurnScheduler::scheduler`.
pub struct PreemptScheduler {
    cap: usize,
    state: Mutex<Suspended>,
}

impl Part for PreemptScheduler {
    fn build(app: &App) -> Self {
        PreemptScheduler::new(config::dispatch_num(
            app,
            "MIOS_RR_MAX_SUSPENDED",
            "rr_max_suspended",
            4,
        ))
    }
}

impl PreemptScheduler {
    pub fn new(max_suspended: i64) -> PreemptScheduler {
        let cap = usize::try_from(max_suspended).unwrap_or(0).max(1);
        PreemptScheduler {
            cap,
            state: Mutex::new(Suspended {
                free: (0..cap).collect(),
                tasks: VecDeque::new(),
            }),
        }
    }

    pub fn can_admit(&self) -> bool {
        todo!("port")
    }

    /// The lowest free slot, or None when as many tasks as allowed are suspended.
    pub fn acquire_slot(&self) -> Option<usize> {
        todo!("port")
    }

    /// Record a task in a slot from `acquire_slot`; false when the task is already suspended.
    pub fn suspend(&self, task_id: &str, slot: usize) -> bool {
        todo!("port")
    }

    /// Forget a suspended task and free its slot; an unknown task is ignored.
    pub fn discharge(&self, task_id: &str) {
        todo!("port")
    }

    pub fn is_suspended(&self, task_id: &str) -> bool {
        todo!("port")
    }

    /// `max_suspended`, `suspended`, `free_slots` and `queued_ids`.
    pub fn stats(&self) -> Value {
        todo!("port")
    }
}

struct Turn {
    task_id: String,
    priority: f64,
    seq: u64,
    running: bool,
}

/// The turns known to the scheduler, least recently used first, at most `max_turns` (0: no limit).
pub struct TokenSliceQueue {
    max_turns: usize,
    state: Mutex<(u64, VecDeque<Turn>)>,
}

impl TokenSliceQueue {
    pub fn new(max_turns: i64) -> TokenSliceQueue {
        TokenSliceQueue {
            max_turns: usize::try_from(max_turns).unwrap_or(0),
            state: Mutex::default(),
        }
    }

    /// Add a ready turn, or refresh the priority of a known one; true when it is new.
    pub fn enqueue(&self, task_id: &str, priority: f64) -> bool {
        todo!("port")
    }

    /// Mark the ready turn of highest priority (the earliest among equals) as running and name it.
    pub fn dispatch(&self) -> Option<String> {
        todo!("port")
    }

    /// The highest priority among ready turns other than `exclude`.
    pub fn head_priority(&self, exclude: Option<&str>) -> Option<f64> {
        todo!("port")
    }
}

/// `[scheduler]` with its MIOS_SCHEDULER_* overrides, and the state of the turn boundaries.
pub struct TurnScheduler {
    pub preempt_enable: bool,
    /// Callers enqueue and dispatch turns only when this is on.
    pub queue_enable: bool,
    pub quantum_s: f64,
    pub max_preempt_depth: i64,
    pub scheduler: PreemptScheduler,
    pub queue: TokenSliceQueue,
}

impl Part for TurnScheduler {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// Let a waiting turn of higher priority go first; true when this one yielded. It never fails.
pub fn turn_boundary<'a>(
    app: &'a Arc<App>,
    task_id: &'a str,
    priority: f64,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}
