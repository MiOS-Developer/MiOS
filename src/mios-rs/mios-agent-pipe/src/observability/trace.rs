// AI-hint: Per-request trace spans: the current trace and span ids, and a bounded in-memory buffer of finished spans.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/trace.py, src/mios-rs/mios-agent-pipe/src/server/enrich.rs
use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use serde_json::{json, Map, Value};

use super::events::{round, TraceSpan};
use crate::{
    app::{App, Part},
    kernel::config::env_str,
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
        if self.ended.is_none() {
            self.ended = Some(Instant::now());
            self.status = status.to_owned();
            self.error = error.to_owned();
        }
    }

    /// The stored form; an open span's duration runs until now.
    fn stored(&self) -> TraceSpan {
        let took = self.ended.unwrap_or_else(Instant::now) - self.started;
        TraceSpan {
            trace_id: self.trace_id.clone(),
            span_id: self.span_id.clone(),
            parent_id: self.parent_id.clone(),
            name: self.name.clone(),
            status: self.status.clone(),
            error: self.error.clone(),
            ts: round(self.ts, 3),
            duration_ms: round(took.as_secs_f64() * 1000.0, 3),
            attrs: self.attrs.clone(),
        }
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
        let enabled = env_str(app, "MIOS_TRACE_ENABLE", "1").trim().to_lowercase();
        let limit = |key: &str, default: usize| {
            py::int(&Value::from(env_str(app, key, "")))
                .map_or(default, |n| usize::try_from(n).unwrap_or(1).max(1))
        };
        Self {
            enabled: !matches!(enabled.as_str(), "0" | "false" | "no" | "off" | ""),
            max_traces: limit("MIOS_TRACE_MAX_TRACES", 256),
            max_spans_per_trace: limit("MIOS_TRACE_MAX_SPANS_PER_TRACE", 128),
            traces: Mutex::default(),
        }
    }
}

impl Tracer {
    fn held(&self) -> MutexGuard<'_, VecDeque<Trace>> {
        self.traces.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Open a span; the caller finishes it, then records it.
    pub fn start_span(
        &self,
        name: &str,
        trace_id: &str,
        parent_id: &str,
        attrs: Map<String, Value>,
    ) -> Span {
        Span {
            trace_id: trace_id.to_owned(),
            span_id: py::head(&py::uuid_hex(), 8).to_owned(),
            parent_id: parent_id.to_owned(),
            name: name.to_owned(),
            attrs,
            status: "open".into(),
            error: String::new(),
            ts: py::now(),
            started: Instant::now(),
            ended: None,
        }
    }

    /// Add a finished span to its trace; does nothing when disabled.
    pub fn record(&self, span: &Span) {
        if !self.enabled || span.trace_id.is_empty() {
            return;
        }
        let mut traces = self.held();
        let known = traces.iter().rposition(|trace| trace.id == span.trace_id);
        let mut trace = known
            .and_then(|at| traces.remove(at))
            .unwrap_or_else(|| Trace {
                id: span.trace_id.clone(),
                spans: Vec::new(),
                seen: 0,
            });
        trace.seen += 1;
        if trace.spans.len() < self.max_spans_per_trace {
            trace.spans.push(span.stored());
        }
        traces.push_back(trace);
        while traces.len() > self.max_traces {
            traces.pop_front();
        }
    }

    /// The spans of a trace in finish order; empty when unknown.
    pub fn get_trace(&self, trace_id: &str) -> Vec<TraceSpan> {
        self.held()
            .iter()
            .find(|trace| trace.id == trace_id)
            .map_or_else(Vec::new, |trace| trace.spans.clone())
    }

    /// Up to `n` traces, newest first, as `{trace_id, spans, seen, root}`.
    pub fn recent(&self, n: usize) -> Vec<Value> {
        self.held()
            .iter()
            .rev()
            .take(n.max(1))
            .map(|trace| {
                let root = trace.spans.iter().find(|span| span.parent_id.is_empty());
                json!({"trace_id": trace.id, "spans": trace.spans.len(), "seen": trace.seen,
                       "root": root.map_or("", |span| &span.name)})
            })
            .collect()
    }

    /// `{enabled, traces, spans, max_traces, max_spans_per_trace}`
    pub fn stats(&self) -> Value {
        let traces = self.held();
        let spans: usize = traces.iter().map(|trace| trace.spans.len()).sum();
        json!({"enabled": self.enabled, "traces": traces.len(), "spans": spans,
               "max_traces": self.max_traces, "max_spans_per_trace": self.max_spans_per_trace})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracer(env: &[(&str, &str)]) -> std::sync::Arc<Tracer> {
        App::for_test("", env).part()
    }

    fn record(tracer: &Tracer, trace: &str, name: &str, parent: &str) {
        let mut span = tracer.start_span(name, trace, parent, Map::new());
        span.finish("ok", "");
        tracer.record(&span);
    }

    #[test]
    fn the_first_finish_counts() {
        let tracer = tracer(&[]);
        let attrs = Map::from_iter([("k".to_owned(), json!("v"))]);
        let mut span = tracer.start_span("route", "t1", "p", attrs);
        assert_eq!(
            (span.status.as_str(), span.stored().span_id.len()),
            ("open", 8)
        );
        span.finish("error", "Timeout");
        let first = span.stored();
        std::thread::sleep(std::time::Duration::from_millis(3));
        span.finish("ok", "");
        assert_eq!(span.stored(), first);
        assert_eq!(
            (
                first.status.as_str(),
                first.error.as_str(),
                &first.attrs["k"]
            ),
            ("error", "Timeout", &json!("v"))
        );
        assert_eq!(new_trace_id().len(), 16);
    }

    #[test]
    fn the_buffer_keeps_the_latest_traces_and_their_first_spans() {
        let tracer = tracer(&[
            ("MIOS_TRACE_MAX_TRACES", "2"),
            ("MIOS_TRACE_MAX_SPANS_PER_TRACE", "2"),
        ]);
        record(&tracer, "A", "dispatch", "r");
        record(&tracer, "B", "request", "");
        record(&tracer, "A", "request", "");
        record(&tracer, "A", "late", "r");
        record(&tracer, "C", "dispatch", "r");
        record(&tracer, "", "untraced", "");
        assert!(tracer.get_trace("B").is_empty());
        let names: Vec<String> = tracer.get_trace("A").into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["dispatch", "request"]);
        assert_eq!(
            tracer.recent(5),
            [
                json!({"trace_id": "C", "spans": 1, "seen": 1, "root": ""}),
                json!({"trace_id": "A", "spans": 2, "seen": 3, "root": "request"}),
            ]
        );
        assert_eq!(tracer.recent(0).len(), 1);
        assert_eq!(
            tracer.stats(),
            json!({"enabled": true, "traces": 2, "spans": 3, "max_traces": 2, "max_spans_per_trace": 2})
        );
    }

    #[test]
    fn limits_and_the_switch_come_from_the_environment() {
        let off = tracer(&[
            ("MIOS_TRACE_ENABLE", " Off "),
            ("MIOS_TRACE_MAX_TRACES", "-4"),
        ]);
        record(&off, "A", "request", "");
        assert_eq!(
            off.stats(),
            json!({"enabled": false, "traces": 0, "spans": 0, "max_traces": 1, "max_spans_per_trace": 128})
        );
    }
}
