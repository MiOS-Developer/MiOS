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
    use crate::scheduler::sched::tests::rows;
    use futures_util::FutureExt;
    use std::{cell::Cell, collections::HashSet, time::Duration};
    use Action::{Complete, Continue, Preempt};

    #[test]
    fn slices_slots_turns_and_settings_match_python() {
        for (finished, expired, waiting, can_suspend, want) in [
            (true, true, true, true, Complete),
            (true, false, false, false, Complete),
            (false, true, true, true, Preempt),
            (false, false, true, true, Continue),
            (false, true, false, true, Continue),
            (false, true, true, false, Continue),
        ] {
            let label = format!("{finished} {expired} {waiting} {can_suspend}");
            let action = decide(finished, expired, waiting, can_suspend);
            assert_eq!(action, want, "{label}");
        }
        for (age_s, limit_s, expired) in [
            (4, 5.0, false),
            (5, 5.0, true),
            (10, 5.0, true),
            (10, 0.0, false),
            (10, -1.0, false),
        ] {
            let mut quantum = Quantum::new(limit_s);
            quantum.t0 -= Duration::from_secs(age_s);
            assert_eq!(quantum.expired(), expired, "{age_s} of {limit_s} s");
        }

        let s = App::for_test("[dispatch]\nrr_max_suspended = 2", &[]).part::<PreemptScheduler>();
        assert!(s.can_admit());
        assert_eq!((s.acquire_slot(), s.acquire_slot()), (Some(0), Some(1)));
        assert_eq!((s.acquire_slot(), s.can_admit()), (None, false));
        assert!(s.suspend("b", 1) && s.suspend("a", 0));
        assert!(!s.suspend("a", 1), "already suspended");
        assert_eq!(
            s.stats().to_string(),
            r#"{"max_suspended":2,"suspended":2,"free_slots":0,"queued_ids":["b","a"]}"#
        );
        for id in ["a", "a", "unknown"] {
            s.discharge(id);
            assert_eq!(
                (s.stats()["free_slots"].as_u64(), s.can_admit()),
                (Some(1), true),
                "{id}"
            );
        }
        assert!(s.is_suspended("b") && !s.is_suspended("a"));
        assert_eq!((s.acquire_slot(), s.can_admit()), (Some(0), false));
        assert_eq!(
            PreemptScheduler::new(-3).stats()["max_suspended"],
            1,
            "at least one"
        );

        // Label, most turns, turns with their priority, order of dispatch.
        let cases = "
            highest first                    | 0 | a 1, a 2, b 9, c 5 | b c a
            a refresh sets the priority      | 0 | a 1, b 5, a 9      | a b
            oldest among equals              | 3 | x 5, y 5, z 5, x 5 | x y z
            full: the oldest goes            | 2 | a 5, b 5, c 5      | b c
            full: a refresh counts as use    | 2 | a 5, b 5, a 5, c 5 | a c";
        for [label, most, turns, order] in rows(cases) {
            let q = TokenSliceQueue::new(most.parse().unwrap());
            let mut known = HashSet::new();
            for (id, priority) in turns.split(", ").filter_map(|turn| turn.split_once(' ')) {
                let new = q.enqueue(id, priority.parse().unwrap());
                assert_eq!(new, known.insert(id), "{label}: {id}");
            }
            let served: Vec<_> = std::iter::from_fn(|| q.dispatch()).collect();
            assert_eq!(served.join(" "), order, "{label}");
            assert_eq!(q.head_priority(None), None, "{label}");
        }

        let q = TokenSliceQueue::new(0);
        assert!(q.enqueue("low", 1.0) && q.enqueue("high", 5.0));
        assert_eq!(q.head_priority(Some("high")), Some(1.0));

        let q = TokenSliceQueue::new(2);
        q.enqueue("run", 1.0);
        assert_eq!(q.dispatch().as_deref(), Some("run"));
        assert_eq!(q.head_priority(None), None);
        q.enqueue("wait", 9.0);
        for (exclude, head) in [
            (None, Some(9.0)),
            (Some("run"), Some(9.0)),
            (Some("wait"), None),
        ] {
            assert_eq!(q.head_priority(exclude), head, "without {exclude:?}");
        }
        // Full: a running turn stays, although it is the oldest.
        assert!(
            q.enqueue("next", 5.0) && !q.enqueue("run", 1.0),
            "running turn stays"
        );
        assert_eq!(q.head_priority(None), Some(5.0));
        assert_eq!(q.dispatch().as_deref(), Some("next"));
        // All running: the least recently used goes all the same.
        assert!(
            q.enqueue("w", 1.0) && !q.enqueue("run", 1.0) && q.enqueue("next", 1.0),
            "all running"
        );

        let settings = |toml: &str, env: &[(&str, &str)]| {
            let t = App::for_test(toml, env).part::<TurnScheduler>();
            (
                (t.preempt_enable, t.queue_enable),
                (t.quantum_s, t.max_preempt_depth),
                (t.scheduler.cap, t.queue.max_turns),
            )
        };
        let off = (false, false);
        for (toml, want) in [
            ("", (off, (8.0, 1), (4, 64))),
            // The switches in the table are not read; the numbers are.
            (
                "preempt_enable = true\nqueue_enable = 'yes'\nquantum_s = 0\nmax_suspended = 0",
                (off, (0.0, 1), (4, 64)),
            ),
            (
                "quantum_s = 2.5\nmax_preempt_depth = 2.9\nqueue_max_turns = -3\nmax_suspended = '7'",
                (off, (2.5, 2), (7, 0)),
            ),
        ] {
            assert_eq!(settings(&format!("[scheduler]\n{toml}"), &[]), want, "{toml}");
        }
        let env = [
            ("MIOS_SCHEDULER_QUANTUM_S", "-1"),
            ("MIOS_SCHEDULER_MAX_SUSPENDED", "0"),
            ("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "0"),
            ("MIOS_SCHEDULER_QUEUE_MAX_TURNS", "x"),
        ];
        assert_eq!(settings("", &env), (off, (-1.0, 1), (4, 64)));
        for (words, on) in [
            (&["false", "0", "no", " Off ", "", "FALSE"][..], false),
            (&["true", "1", "on", "maybe"], true),
        ] {
            for word in words {
                let of = |name| settings("", &[(name, word)]).0;
                assert_eq!(of("MIOS_SCHEDULER_PREEMPT_ENABLE"), (on, false), "{word}");
                assert_eq!(of("MIOS_SCHEDULER_QUEUE_ENABLE"), (false, on), "{word}");
            }
        }
    }

    #[tokio::test]
    async fn a_turn_yields_to_a_higher_waiter_and_frees_its_slot() {
        const ON: (&str, &str) = ("MIOS_SCHEDULER_PREEMPT_ENABLE", "1");
        const QUEUE: (&str, &str) = ("MIOS_SCHEDULER_QUEUE_ENABLE", "on");
        const DEEP: (&str, &str) = ("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "5");
        const ENDLESS: (&str, &str) = ("MIOS_SCHEDULER_MAX_PREEMPT_DEPTH", "1000000000");
        let turns = |env: &[(&str, &str)]| App::for_test("", env).part::<TurnScheduler>();
        let high = Some(9.0);

        // Label, switches, queue, what the gate answers each time (then the last again), whether turn "t" of
        // priority 5 yields, how often the gate is asked.
        let cases = "
            switched off            |          |              | 9     | false | 0
            higher                  | on       |              | 9     | true  | 3
            higher, deeper          | on deep  |              | 9     | true  | 7
            higher until served     | on deep  |              | 9 9 - | true  | 3
            higher, then a low one  | on deep  |              | 9 0   | true  | 2
            equal                   | on       |              | 5     | false | 1
            lower                   | on       |              | 1     | false | 1
            nobody                  | on       |              | -     | false | 1
            queue is off            | on       | other 9      | -     | false | 1
            only itself in queue    | on queue | t 9          | -     | false | 1
            lower in the queue      | on queue | other 1      | -     | false | 1
            equal in the queue      | on queue | other 5      | -     | false | 1
            higher in the queue     | on queue | t 9, other 9 | -     | true  | 0";
        for [label, switches, queue, heads, yields, asked] in rows(cases) {
            let named = [("on", ON), ("deep", DEEP), ("queue", QUEUE)];
            let env = named
                .iter()
                .filter(|(name, _)| switches.split(' ').any(|on| on == *name));
            let t = turns(&env.map(|(_, set)| *set).collect::<Vec<_>>());
            for (id, priority) in queue.split(", ").filter_map(|turn| turn.split_once(' ')) {
                t.queue.enqueue(id, priority.parse().unwrap());
            }
            let heads: Vec<Option<f64>> = heads.split(' ').map(|head| head.parse().ok()).collect();
            let asks = Cell::new(0);
            let gate = || {
                let ask = asks.replace(asks.get() + 1);
                assert_eq!(t.scheduler.is_suspended("t"), ask > 0, "{label}: {ask}");
                heads[ask.min(heads.len() - 1)]
            };
            let yielded = t.turn_boundary("t", 5.0, gate).await;
            assert_eq!(yielded.to_string(), yields, "{label}");
            assert_eq!(asks.get().to_string(), asked, "{label}");
            assert_eq!(
                t.scheduler.stats(),
                PreemptScheduler::new(4).stats(),
                "{label}"
            );
        }

        // Without a slot, or already suspended, a turn keeps running.
        let t = turns(&[ON, ("MIOS_SCHEDULER_MAX_SUSPENDED", "2")]);
        for (held, turn, free) in [("t", "t", 1), ("u", "v", 0)] {
            assert!(t
                .scheduler
                .suspend(held, t.scheduler.acquire_slot().unwrap()));
            assert!(!t.turn_boundary(turn, 5.0, || high).await, "{turn}");
            assert!(t.scheduler.is_suspended(held), "{held}");
            assert_eq!(t.scheduler.stats()["free_slots"], free, "{turn}");
        }

        // The wait ends with the slice.
        let t = turns(&[ON, ENDLESS, ("MIOS_SCHEDULER_QUANTUM_S", "0.05")]);
        let wait =
            tokio::time::timeout(Duration::from_secs(20), t.turn_boundary("t", 5.0, || high));
        assert_eq!(wait.await, Ok(true), "the slice ends the wait");
        assert_eq!(t.scheduler.stats()["suspended"], 0);

        // A cancelled turn frees its slot.
        let t = turns(&[ON, ENDLESS]);
        let mut wait = Box::pin(t.turn_boundary("t", 5.0, || high));
        assert!(wait.as_mut().now_or_never().is_none());
        assert!(t.scheduler.is_suspended("t"));
        drop(wait);
        assert_eq!(t.scheduler.stats()["free_slots"], 4);

        // The waiters are those of the process-wide gate.
        let app = App::for_test("[dispatch]\nglobal_concurrency = 1", &[ON]);
        let gate = app.part::<PriorityGate>();
        let _held = gate.acquire(5.0, None).await;
        assert!(!turn_boundary(&app, "t", 5.0).await, "nobody waits");
        let mut waiter = gate.acquire(9.0, None);
        assert!(futures_util::poll!(&mut waiter).is_pending());
        for (priority, yields) in [(5.0, true), (9.0, false)] {
            assert_eq!(
                turn_boundary(&app, "t", priority).await,
                yields,
                "{priority}"
            );
        }
    }
}
