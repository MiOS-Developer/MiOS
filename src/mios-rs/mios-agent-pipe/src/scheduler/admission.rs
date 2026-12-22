// AI-hint: The process-wide dispatch gate a model call holds while it runs, and the parser for per-lane tool limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/admission.py, src/mios-rs/mios-agent-pipe/src/scheduler/sched.rs
use crate::{
    access::authn::DispatchPrio,
    app::{App, Part},
    ctx,
    kernel::config::Config,
    py,
    scheduler::sched::{setting_word, Permit, PriorityGate},
    server::enrich,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

/// `lane:cap,lane:cap` with lower-case lane names; entries that do not parse are skipped.
pub fn parse_lane_caps(spec: &str) -> HashMap<String, i64> {
    spec.split(',')
        .filter_map(|part| {
            let (lane, cap) = part.split_once(':')?;
            Some((lane.trim().to_lowercase(), py::int(&Value::from(cap))?))
        })
        .collect()
}

/// `[dispatch].priority_queue_enable`
struct QueueSwitch(bool);

impl Part for QueueSwitch {
    fn build(app: &App) -> Self {
        let dispatch = &app.part::<Config>().dispatch;
        let word = setting_word(
            app,
            dispatch,
            "MIOS_PRIORITY_QUEUE",
            "priority_queue_enable",
            "true",
        );
        QueueSwitch(matches!(word.as_str(), "1" | "true" | "yes"))
    }
}

/// Held for the length of a dispatch (the body of `async with _priority_gate(...)`). Dropping it returns the
/// permit and restores the dispatch priority variable, so drop it in the task that took it.
pub struct GateGuard {
    /// None when the priority queue is switched off.
    permit: Option<Permit>,
    /// What `ctx::set(DispatchPrio(..))` returned, for `ctx::reset`.
    previous: Option<DispatchPrio>,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.permit.take();
        ctx::reset(self.previous.take());
    }
}

/// Waits for a permit in priority order, and sets the dispatch priority variable that outgoing requests carry.
pub fn priority_gate<'a>(app: &'a Arc<App>, priority: f64) -> BoxFuture<'a, GateGuard> {
    Box::pin(async move {
        // Made before the wait, so that giving up while queued restores the variable too.
        let mut guard = GateGuard {
            permit: None,
            previous: ctx::set(DispatchPrio(priority)),
        };
        if app.part::<QueueSwitch>().0 {
            let gate = app.part::<PriorityGate>();
            let tenant = gate.limits_tenants().then(enrich::turn_tenant).flatten();
            guard.permit = Some(gate.acquire(priority, tenant).await);
        }
        guard
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[test]
    fn lane_caps_skip_what_does_not_parse() {
        let caps = parse_lane_caps(" iGPU: 15 ,mobile:x,cpu,gpu:-1,:3,a:1:2,igpu:9");
        let want = [("igpu", 9), ("gpu", -1), ("", 3)];
        assert_eq!(caps, want.map(|(k, v)| (k.to_owned(), v)).into());
    }

    /// The most dispatches three at once reach under this switch.
    async fn peak(switch: &str) -> usize {
        let app = App::for_test(
            "[dispatch]\nglobal_concurrency = 1",
            &[("MIOS_PRIORITY_QUEUE", switch)],
        );
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let run = || async {
            let _held = priority_gate(&app, 5.0).await;
            most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            now.fetch_sub(1, SeqCst);
        };
        futures_util::future::join_all([run(), run(), run()]).await;
        assert_eq!(app.part::<PriorityGate>().stats()["in_flight"], 0);
        most.into_inner()
    }

    #[tokio::test]
    async fn the_gate_limits_only_when_the_queue_is_on() {
        assert_eq!(peak("yes").await, 1);
        // Python takes 1, true and yes here, not on.
        assert_eq!(peak("on").await, 3);
    }

    #[tokio::test]
    async fn the_priority_variable_lasts_as_long_as_the_guard() {
        ctx::scope(async {
            let app = App::for_test("[dispatch]\nglobal_concurrency = 1", &[]);
            let outer = priority_gate(&app, 8.0).await;
            assert_eq!(ctx::get(), Some(DispatchPrio(8.0)));
            // A wait that is given up leaves the outer value and no waiter.
            let wait = std::time::Duration::from_millis(20);
            assert!(tokio::time::timeout(wait, priority_gate(&app, 2.0))
                .await
                .is_err());
            assert_eq!(ctx::get(), Some(DispatchPrio(8.0)));
            assert_eq!(app.part::<PriorityGate>().stats()["queued"], 0);
            drop(outer);
            assert_eq!(ctx::get::<DispatchPrio>(), None);
            assert_eq!(app.part::<PriorityGate>().stats()["available"], 1);
        })
        .await;
    }
}
