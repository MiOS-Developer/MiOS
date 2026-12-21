// AI-hint: Per-request trace spans: the current trace and span ids, and a bounded in-memory buffer of finished spans.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/trace.py, src/mios-rs/mios-agent-pipe/src/server/enrich.rs
use std::{collections::VecDeque, sync::Mutex, time::Instant};

use serde_json::{Map, Value};

use super::events::TraceSpan;
use crate::{
    app::{App, Part},
    py,
};

/// The request's trace id (server.py's _trace_id_var); unset or empty means untraced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TraceId(pub String);

/// The enclosing span's id (server.py's _span_id_var), the parent of spans opened below it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpanId(pub String);

/// 16 hex characters.
pub fn new_trace_id() -> String {
    py::head(&py::uuid_hex(), 16).to_string()
}

/// One timed stage within a trace, from `Tracer::start_span`.
pub struct Span {
    pub trace_id: String,
    pub span_id: String,
    pub parent_id: String,
    pub name: String,
    pub attrs: Map<String, Value>,
    pub status: String,
    pub error: String,
    /// Epoch seconds at the start.
    pub ts: f64,
    started: Instant,
    ended: Option<Instant>,
}

impl Span {
    /// Stamp the end time and status; only the first call counts.
    pub fn finish(&mut self, status: &str, error: &str) {
        todo!("port")
    }
}

struct Trace {
    id: String,
    spans: Vec<TraceSpan>,
    /// Spans recorded, including those beyond the per-trace limit.
    seen: usize,
}

/// The span buffer (server.py's _TRACER).
pub struct Tracer {
    pub enabled: bool,
    pub max_traces: usize,
    pub max_spans_per_trace: usize,
    /// Least recently used first.
    traces: Mutex<VecDeque<Trace>>,
}

impl Part for Tracer {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

impl Tracer {
    /// Open a span; the caller finishes it, then records it.
    pub fn start_span(
        &self,
        name: &str,
        trace_id: &str,
        parent_id: &str,
        attrs: Map<String, Value>,
    ) -> Span {
        todo!("port")
    }

    /// Add a finished span to its trace; does nothing when disabled.
    pub fn record(&self, span: &Span) {
        todo!("port")
    }

    /// The spans of a trace in finish order; empty when unknown.
    pub fn get_trace(&self, trace_id: &str) -> Vec<TraceSpan> {
        todo!("port")
    }

    /// Up to `n` traces, newest first, as `{trace_id, spans, seen, root}`.
    pub fn recent(&self, n: usize) -> Vec<Value> {
        todo!("port")
    }

    /// `{enabled, traces, spans, max_traces, max_spans_per_trace}`
    pub fn stats(&self) -> Value {
        todo!("port")
    }
}
