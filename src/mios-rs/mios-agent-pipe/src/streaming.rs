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
