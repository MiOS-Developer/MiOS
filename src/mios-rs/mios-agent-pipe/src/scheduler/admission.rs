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
    use crate::{
        scheduler::vram::norm_model_tag,
        vram_scheduler::{endpoint_key, lane_sem},
    };
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };

    #[test]
    fn limits_are_kept_under_one_name_each() {
        let caps = parse_lane_caps(" iGPU: 15 ,mobile:x,cpu,gpu:-1,:3,a:1:2,igpu:9");
        let want = [("igpu", 9), ("gpu", -1), ("", 3)];
        assert_eq!(
            caps,
            want.map(|(k, v)| (k.to_owned(), v)).into(),
            "lane caps"
        );

        for (url, key) in [
            ("http://localhost:11434/v1", "localhost:11434"),
            ("https://127.0.0.1:8000/api/chat", "127.0.0.1:8000"),
        ] {
            assert_eq!(endpoint_key(url), key, "{url}");
        }
        for (model, tagged) in [
            ("mios-hermes", "mios-hermes:latest"),
            ("qwen3.5:4b", "qwen3.5:4b"),
            ("llama3:latest", "llama3:latest"),
        ] {
            assert_eq!(norm_model_tag(model), tagged, "{model}");
        }
        let app = App::for_test("", &[]);
        let lane = lane_sem(&app, "gpu_test");
        assert!(Arc::ptr_eq(&lane, &lane_sem(&app, "gpu_test")));
        assert!(!Arc::ptr_eq(&lane, &lane_sem(&app, "other")));
    }

    #[tokio::test]
    async fn a_guard_holds_a_permit_and_the_priority_variable() {
        // Python takes 1, true and yes here, not on.
        for (switch, most) in [("yes", 1), ("on", 3)] {
            let app = App::for_test(
                "[dispatch]\nglobal_concurrency = 1",
                &[("MIOS_PRIORITY_QUEUE", switch)],
            );
            let (now, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let run = || async {
                let _held = priority_gate(&app, 5.0).await;
                peak.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                now.fetch_sub(1, SeqCst);
            };
            let all = futures_util::future::join_all([run(), run(), run()]);
            let all = tokio::time::timeout(Duration::from_secs(10), all).await;
            assert!(all.is_ok(), "queue {switch}: a permit was lost");
            assert_eq!(peak.into_inner(), most, "queue {switch}");
            assert_eq!(app.part::<PriorityGate>().stats()["in_flight"], 0);
        }

        ctx::scope(async {
            let app = App::for_test("[dispatch]\nglobal_concurrency = 1", &[]);
            let outer = priority_gate(&app, 8.0).await;
            assert_eq!(ctx::get(), Some(DispatchPrio(8.0)));
            // A wait that is given up leaves the outer value and no waiter.
            let wait = Duration::from_millis(20);
            let inner = tokio::time::timeout(wait, priority_gate(&app, 2.0)).await;
            assert!(inner.is_err());
            assert_eq!(ctx::get(), Some(DispatchPrio(8.0)));
            assert_eq!(app.part::<PriorityGate>().stats()["queued"], 0);
            drop(outer);
            assert_eq!(ctx::get::<DispatchPrio>(), None);
            assert_eq!(app.part::<PriorityGate>().stats()["available"], 1);
        })
        .await;
    }
}
