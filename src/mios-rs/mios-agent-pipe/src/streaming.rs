// AI-hint: Runs one agent call that streams its progress, inside the admission, endpoint and lane limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/streaming.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use crate::{
    app::App,
    routing::agent_call,
    scheduler::{admission, sched, vram},
    server::registries,
    vram_scheduler,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Python's first tuple item: "SS", "SF", "SP" and "SE".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamTag {
    Start,
    Fragment,
    Progress,
    End,
}

/// One `(tag, agent, data)` item of the fragment queue; `data` is an object.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamEvent {
    pub tag: StreamTag,
    pub agent: String,
    pub data: Value,
}

/// The `q` a streaming call reports to.
pub trait StreamSink: Send + Sync {
    /// Waits until there is room.
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()>;
    /// For optional progress: an event that does not fit is dropped.
    fn put_nowait(&self, event: StreamEvent);
}

/// `(name, text)`; the text is empty when the call failed or was shed. `priority` None uses the agent's own.
#[allow(clippy::too_many_arguments)]
pub fn call_agent_stream<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    q: Arc<dyn StreamSink>,
    prefer_cpu: bool,
    priority: Option<f64>,
) -> BoxFuture<'a, (String, String)> {
    Box::pin(async move {
        let engine = prefer_cpu
            .then(|| sched::agent_offload_engine(app, cfg))
            .flatten();
        let (ep, model) = registries::agent_binding(app, cfg, engine.as_deref());
        let priority = priority.unwrap_or_else(|| vram::dispatch_priority(app, cfg));
        let est_mb = registries::opt_int_mb(&cfg["vram_mb"]);
        if vram_scheduler::admit(app, &ep, &model, priority, est_mb, false)
            .await
            .is_err()
        {
            crate::info!("SLO shed: best_effort fan-out {name} dropped under contention");
            return (name.to_owned(), String::new());
        }
        // Given back in the reverse order.
        let _turn = admission::priority_gate(app, priority).await;
        let _endpoint = vram_scheduler::endpoint_sem(app, &ep).acquire().await;
        let lane = engine.unwrap_or_else(|| sched::lane_sem_key(app, cfg));
        let _lane = vram_scheduler::lane_sem(app, &lane).acquire().await;
        let _active = vram::model_active(app, &ep, &model, est_mb).await;
        let mut cfg = cfg.clone();
        if let Some(cfg) = cfg.as_object_mut() {
            cfg.insert("_stream_lane".into(), lane.into());
        }
        let (name, text) =
            agent_call::call_agent_stream_inner(app, name, &cfg, body, headers, q, prefer_cpu)
                .await;
        (name, registries::strip_agent_chrome(&text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        psi::PsiSampler,
        routing::agent_call::tests::{request, until, Script, Seen},
        scheduler::sched::PriorityGate,
        vram_scheduler::{endpoint_sem, lane_sem, lane_sems},
    };
    use serde_json::json;
    use std::time::Duration;
    use tokio::time::timeout;

    const ONE_EACH: &str =
        "[dispatch]\nglobal_concurrency = 1\nendpoint_concurrency = 1\nlane_concurrency = 1\noffload_cpu = true\n";

    #[tokio::test]
    async fn a_streamed_call_queues_gate_by_gate_and_gives_every_place_back() {
        let said = "> build \u{b7} coder\nanswer";
        let said = json!({"choices": [{"delta": {"content": said}, "finish_reason": "stop"}]});
        let said = format!("data: {said}\n\ndata: [DONE]\n\n");
        let good = (200, said.as_str());
        let far = "a server of another lane is not asked";
        for (label, reply, prefer_cpu, given, text, (lane, model, priority)) in [
            (
                "on its light engine",
                good,
                true,
                None,
                "answer",
                ("cpu", "small", -8.0),
            ),
            (
                "on its own lane",
                good,
                false,
                None,
                "answer",
                ("lane-key", "big", -8.0),
            ),
            (
                "with a given priority",
                good,
                true,
                Some(9.0),
                "answer",
                ("cpu", "small", -9.0),
            ),
            (
                "when it fails",
                (500, ""),
                true,
                None,
                "",
                ("cpu", "small", -8.0),
            ),
        ] {
            let (big, big_at) = Script::new(&[reply]).serve().await;
            let (small, small_at) = Script::new(&[reply]).serve().await;
            let (server, at, other) = match model {
                "big" => (big, big_at.clone(), small),
                _ => (small, small_at.clone(), big),
            };
            let app = App::for_test(ONE_EACH, &[]);
            let cfg = json!({"endpoint": big_at, "model": "big", "lane": "lane-key", "vram_mb": "512",
                "engines": {"cpu": {"endpoint": small_at, "model": "small"}}});
            let gate = app.part::<PriorityGate>();
            let (endpoint, own) = (endpoint_sem(&app, &at), lane_sem(&app, lane));
            let first = gate.acquire(100.0, None).await;
            let second = endpoint.acquire().await;
            let third = own.acquire().await;
            let seen = Arc::new(Seen::default());
            let call = {
                let (app, q) = (app.clone(), seen.clone());
                crate::ctx::spawn(async move {
                    call_agent_stream(&app, "peer", &cfg, &request(), &[], q, prefer_cpu, given)
                        .await
                })
            };
            // How many wait at the priority gate, the endpoint and the lane.
            let queued = || {
                let turns = gate.stats()["queued"].as_u64().unwrap();
                (turns as usize, endpoint.queued(), own.queued())
            };
            until(label, || queued() == (1, 0, 0)).await;
            drop(first);
            until(label, || queued() == (0, 1, 0)).await;
            drop(second);
            until(label, || queued() == (0, 0, 1)).await;
            assert!(
                server.lines().is_empty() && seen.events().is_empty(),
                "{label}"
            );
            drop(third);
            let answer = timeout(Duration::from_secs(5), call).await.expect(label);
            assert_eq!(answer.unwrap(), ("peer".into(), text.into()), "{label}");
            assert_eq!(gate.stats()["available"], 1, "{label}");
            assert_eq!((endpoint.available(), own.available()), (1, 1), "{label}");
            assert!(other.lines().is_empty(), "{label}: {far}");
            let sent = server.bodies();
            assert_eq!(sent.len(), 1, "{label}");
            assert_eq!(sent[0]["model"], model, "{label}");
            assert_eq!(sent[0]["priority"], priority, "{label}");
            let events = seen.events();
            let lanes = events.iter().all(|(_, _, data)| data["lane"] == lane);
            assert!(events.len() >= 2 && lanes, "{label}: {events:?}");
        }

        // A host under pressure drops it before it joins a queue.
        let app = App::for_test(
            &format!("{ONE_EACH}slo_shed_enable = 'on'\n[psi]\nenable = true\nsample_interval_ms = 1000\nwarning_threshold = -2.0\ncritical_threshold = -1.0\ncpu_busy_threshold_pct = 100.0\nclear_margin_pct = 0.0\n"),
            &[],
        );
        app.part::<PsiSampler>().latest_metrics();
        let (server, at) = Script::new(&[good]).serve().await;
        let _busy = app.part::<PriorityGate>().acquire(100.0, None).await;
        let cfg = json!({"endpoint": at, "model": "m"});
        let seen = Arc::new(Seen::default());
        let body = json!({});
        let call = call_agent_stream(&app, "p", &cfg, &body, &[], seen.clone(), true, None);
        let answer = timeout(Duration::from_secs(5), call).await.expect("shed");
        assert_eq!(answer, ("p".into(), String::new()));
        assert!(server.lines().is_empty() && seen.events().is_empty());
        assert!(lane_sems(&app).is_empty(), "a shed call enters no gate");
    }
}
