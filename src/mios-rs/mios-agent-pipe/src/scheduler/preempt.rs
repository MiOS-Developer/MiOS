// AI-hint: Round-robin preemption: the time slice, the yield decision, the bounded set of suspended generations, and the priority check at turn boundaries.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/preempt.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use crate::{
    app::{App, Part},
    kernel::config,
    scheduler::sched::PriorityGate,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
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

    fn held(&self) -> MutexGuard<'_, Suspended> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn can_admit(&self) -> bool {
        !self.held().free.is_empty()
    }

    /// The lowest free slot, or None when as many tasks as allowed are suspended.
    pub fn acquire_slot(&self) -> Option<usize> {
        self.held().free.pop_first()
    }

    /// Record a task in a slot from `acquire_slot`; false when the task is already suspended.
    pub fn suspend(&self, task_id: &str, slot: usize) -> bool {
        let mut held = self.held();
        let new = held.tasks.iter().all(|(id, _)| id != task_id);
        if new {
            held.tasks.push_back((task_id.to_owned(), slot));
        }
        new
    }

    /// Forget a suspended task and free its slot; an unknown task is ignored.
    pub fn discharge(&self, task_id: &str) {
        let mut held = self.held();
        if let Some(at) = held.tasks.iter().position(|(id, _)| id == task_id) {
            if let Some((_, slot)) = held.tasks.remove(at) {
                self.free(&mut held, slot);
            }
        }
    }

    fn free(&self, held: &mut Suspended, slot: usize) {
        if slot < self.cap {
            held.free.insert(slot);
        }
    }

    pub fn is_suspended(&self, task_id: &str) -> bool {
        self.held().tasks.iter().any(|(id, _)| id == task_id)
    }

    /// `max_suspended`, `suspended`, `free_slots` and `queued_ids`.
    pub fn stats(&self) -> Value {
        let held = self.held();
        json!({
            "max_suspended": self.cap,
            "suspended": held.tasks.len(),
            "free_slots": held.free.len(),
            "queued_ids": held.tasks.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        })
    }
}

/// A suspended task that is discharged however its owner ends, cancellation included.
struct Suspension<'a> {
    scheduler: &'a PreemptScheduler,
    task_id: &'a str,
}

impl Drop for Suspension<'_> {
    fn drop(&mut self) {
        self.scheduler.discharge(self.task_id);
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

    fn held(&self) -> MutexGuard<'_, (u64, VecDeque<Turn>)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add a ready turn, or refresh the priority of a known one; true when it is new.
    pub fn enqueue(&self, task_id: &str, priority: f64) -> bool {
        let mut held = self.held();
        let (last, turns) = &mut *held;
        if let Some(at) = turns.iter().position(|turn| turn.task_id == task_id) {
            if let Some(mut turn) = turns.remove(at) {
                turn.priority = priority;
                turns.push_back(turn);
            }
            return false;
        }
        if self.max_turns > 0 && turns.len() >= self.max_turns {
            // Running turns go only when there is nothing else to drop.
            let oldest = turns.iter().position(|turn| !turn.running).unwrap_or(0);
            turns.remove(oldest);
        }
        *last += 1;
        turns.push_back(Turn {
            task_id: task_id.to_owned(),
            priority,
            seq: *last,
            running: false,
        });
        true
    }

    /// Mark the ready turn of highest priority (the earliest among equals) as running and name it.
    pub fn dispatch(&self) -> Option<String> {
        let mut held = self.held();
        let next = held
            .1
            .iter_mut()
            .filter(|turn| !turn.running)
            .max_by(|a, b| {
                a.priority
                    .total_cmp(&b.priority)
                    .then_with(|| b.seq.cmp(&a.seq))
            })?;
        next.running = true;
        Some(next.task_id.clone())
    }

    /// The highest priority among ready turns other than `exclude`.
    pub fn head_priority(&self, exclude: Option<&str>) -> Option<f64> {
        self.held()
            .1
            .iter()
            .filter(|turn| !turn.running && Some(turn.task_id.as_str()) != exclude)
            .map(|turn| turn.priority)
            .max_by(f64::total_cmp)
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
        let table = config::toml_section(app, "scheduler");
        // The switches come from the environment alone, which mios.toml is projected into.
        let on = |key| {
            let text = config::env_str(app, key, "").trim().to_lowercase();
            !matches!(text.as_str(), "" | "false" | "0" | "no" | "off")
        };
        let whole = |env, key, default: i64| config::cfg_num(app, &table, env, key, default);
        // 0 means the default for these two.
        let or = |value: i64, default| if value == 0 { default } else { value };
        TurnScheduler {
            preempt_enable: on("MIOS_SCHEDULER_PREEMPT_ENABLE"),
            queue_enable: on("MIOS_SCHEDULER_QUEUE_ENABLE"),
            quantum_s: config::cfg_num(app, &table, "MIOS_SCHEDULER_QUANTUM_S", "quantum_s", 8.0),
            max_preempt_depth: or(
                whole("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "max_preempt_depth", 1),
                1,
            ),
            scheduler: PreemptScheduler::new(or(
                whole("MIOS_SCHEDULER_MAX_SUSPENDED", "max_suspended", 4),
                4,
            )),
            queue: TokenSliceQueue::new(whole(
                "MIOS_SCHEDULER_QUEUE_MAX_TURNS",
                "queue_max_turns",
                64,
            )),
        }
    }
}

impl TurnScheduler {
    /// `gate_head` is the priority of the next waiter at the process-wide gate.
    async fn turn_boundary(
        &self,
        task_id: &str,
        priority: f64,
        gate_head: impl Fn() -> Option<f64>,
    ) -> bool {
        if !self.preempt_enable {
            return false;
        }
        let waiting = || {
            let queued = self.queue_enable && {
                let head = self.queue.head_priority(Some(task_id));
                head.is_some_and(|head| head > priority)
            };
            queued || gate_head().is_some_and(|head| head > priority)
        };
        if !waiting() {
            return false;
        }
        let Some(slot) = self.scheduler.acquire_slot() else {
            return false;
        };
        if !self.scheduler.suspend(task_id, slot) {
            self.scheduler.free(&mut self.scheduler.held(), slot);
            return false;
        }
        let _suspension = Suspension {
            scheduler: &self.scheduler,
            task_id,
        };
        let quantum = Quantum::new(self.quantum_s);
        let mut ticks = 0;
        while waiting() && ticks < self.max_preempt_depth.max(1) && !quantum.expired() {
            tokio::task::yield_now().await;
            ticks += 1;
        }
        true
    }
}

/// Let a waiting turn of higher priority go first; true when this one yielded. It never fails.
pub fn turn_boundary<'a>(
    app: &'a Arc<App>,
    task_id: &'a str,
    priority: f64,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let turns = app.part::<TurnScheduler>();
        turns
            .turn_boundary(task_id, priority, || {
                app.part::<PriorityGate>().head_priority()
            })
            .await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[test]
    fn a_generation_yields_only_after_its_slice_to_a_waiter_with_a_free_slot() {
        assert_eq!(decide(true, true, true, true), Action::Complete);
        assert_eq!(decide(false, true, true, true), Action::Preempt);
        assert_eq!(decide(false, false, true, true), Action::Continue);
        assert_eq!(decide(false, true, false, true), Action::Continue);
        assert_eq!(decide(false, true, true, false), Action::Continue);
        assert!(!Quantum::new(0.0).expired());
        assert!(!Quantum::new(60.0).expired());
        assert!(Quantum::new(1e-9).expired());
    }

    #[test]
    fn suspended_tasks_are_bounded_by_the_slots() {
        let s = App::for_test("[dispatch]\nrr_max_suspended = 2", &[]).part::<PreemptScheduler>();
        assert_eq!((s.acquire_slot(), s.acquire_slot()), (Some(0), Some(1)));
        assert_eq!((s.acquire_slot(), s.can_admit()), (None, false));
        assert!(s.suspend("b", 1) && s.suspend("a", 0));
        assert!(!s.suspend("a", 1));
        assert_eq!(
            s.stats().to_string(),
            r#"{"max_suspended":2,"suspended":2,"free_slots":0,"queued_ids":["b","a"]}"#
        );
        s.discharge("a");
        s.discharge("a");
        s.discharge("unknown");
        assert!(s.is_suspended("b") && !s.is_suspended("a"));
        assert_eq!((s.acquire_slot(), s.can_admit()), (Some(0), false));
        assert_eq!(PreemptScheduler::new(-3).stats()["max_suspended"], 1);
    }

    #[test]
    fn the_queue_serves_priority_then_age_and_evicts_the_least_recently_used() {
        let q = TokenSliceQueue::new(3);
        assert!(q.enqueue("low", 1.0) && q.enqueue("x", 5.0) && q.enqueue("y", 5.0));
        assert!(!q.enqueue("x", 5.0), "a refresh keeps its age");
        assert_eq!(q.dispatch().as_deref(), Some("x"));
        assert_eq!(q.head_priority(None), Some(5.0));
        assert_eq!(q.head_priority(Some("y")), Some(1.0));
        // Full: "low" is the oldest that is not running.
        assert!(q.enqueue("z", 0.5));
        assert_eq!(q.dispatch().as_deref(), Some("y"));
        assert_eq!(q.dispatch().as_deref(), Some("z"));
        assert_eq!((q.dispatch(), q.head_priority(None)), (None, None));
        // All running: the least recently used goes all the same.
        assert!(q.enqueue("w", 1.0) && q.enqueue("y", 1.0));
    }

    fn settings(toml: &str, env: &[(&str, &str)]) -> (bool, bool, f64, i64, usize, usize) {
        let t = App::for_test(toml, env).part::<TurnScheduler>();
        (
            t.preempt_enable,
            t.queue_enable,
            t.quantum_s,
            t.max_preempt_depth,
            t.scheduler.cap,
            t.queue.max_turns,
        )
    }

    #[test]
    fn settings_resolve_as_in_python() {
        assert_eq!(settings("", &[]), (false, false, 8.0, 1, 4, 64));
        // The switches in the table are not read; the numbers are.
        assert_eq!(
            settings(
                "[scheduler]\npreempt_enable = true\nqueue_enable = 'yes'\nquantum_s = 0\nmax_suspended = 0",
                &[]
            ),
            (false, false, 0.0, 1, 4, 64)
        );
        assert_eq!(
            settings(
                "[scheduler]\nquantum_s = 2.5\nmax_preempt_depth = 2.9\nqueue_max_turns = -3\nmax_suspended = '7'",
                &[]
            ),
            (false, false, 2.5, 2, 7, 0)
        );
        let env = [
            ("MIOS_SCHEDULER_PREEMPT_ENABLE", "maybe"),
            ("MIOS_SCHEDULER_QUEUE_ENABLE", " Off "),
            ("MIOS_SCHEDULER_QUANTUM_S", "-1"),
            ("MIOS_SCHEDULER_MAX_SUSPENDED", "0"),
            ("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "0"),
            ("MIOS_SCHEDULER_QUEUE_MAX_TURNS", "x"),
        ];
        assert_eq!(settings("", &env), (true, false, -1.0, 1, 4, 64));
    }

    fn turns(queue: &str, more: &[(&str, &str)]) -> Arc<TurnScheduler> {
        let mut env = vec![
            ("MIOS_SCHEDULER_PREEMPT_ENABLE", "1"),
            ("MIOS_SCHEDULER_QUEUE_ENABLE", queue),
        ];
        env.extend(more);
        App::for_test("", &env).part()
    }

    #[tokio::test]
    async fn a_turn_yields_to_a_higher_waiter_and_frees_its_slot() {
        let off = App::for_test("", &[]).part::<TurnScheduler>();
        assert!(!off.turn_boundary("t", 5.0, || Some(9.0)).await);
        let t = turns("0", &[]);
        assert!(t.turn_boundary("t", 5.0, || Some(9.0)).await);
        assert!(!t.turn_boundary("t", 5.0, || Some(5.0)).await);
        assert!(!t.turn_boundary("t", 5.0, || None).await);
        t.queue.enqueue("other", 9.0);
        assert!(!t.turn_boundary("t", 5.0, || None).await, "queue is off");
        assert_eq!(t.scheduler.stats()["free_slots"], 4);

        let t = turns("on", &[]);
        t.queue.enqueue("t", 9.0);
        assert!(!t.turn_boundary("t", 5.0, || None).await, "only itself");
        t.queue.enqueue("other", 9.0);
        assert!(t.turn_boundary("t", 5.0, || None).await);
        assert_eq!(t.scheduler.stats()["free_slots"], 4);
    }

    #[tokio::test]
    async fn a_turn_without_a_slot_or_already_suspended_keeps_running() {
        let t = turns("0", &[("MIOS_SCHEDULER_MAX_SUSPENDED", "2")]);
        t.scheduler
            .suspend("t", t.scheduler.acquire_slot().unwrap());
        assert!(!t.turn_boundary("t", 5.0, || Some(9.0)).await);
        assert!(t.scheduler.is_suspended("t"));
        assert_eq!(t.scheduler.stats()["free_slots"], 1);
        t.scheduler
            .suspend("u", t.scheduler.acquire_slot().unwrap());
        assert!(!t.turn_boundary("v", 5.0, || Some(9.0)).await);
    }

    #[tokio::test]
    async fn the_wait_ends_with_the_slice_and_a_cancelled_turn_frees_its_slot() {
        let deep = ("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "1000000000");
        let t = turns("0", &[deep, ("MIOS_SCHEDULER_QUANTUM_S", "0.05")]);
        let wait = t.turn_boundary("t", 5.0, || Some(9.0));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(20), wait)
                .await
                .unwrap()
        );

        let t = turns("0", &[deep]);
        let mut wait = Box::pin(t.turn_boundary("t", 5.0, || Some(9.0)));
        assert!(wait.as_mut().now_or_never().is_none());
        assert!(t.scheduler.is_suspended("t"));
        drop(wait);
        assert_eq!(t.scheduler.stats()["free_slots"], 4);
    }
}
