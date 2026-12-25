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
    use std::{collections::HashSet, time::Duration};

    #[test]
    fn a_span_is_timed_until_its_first_finish() {
        let tracer: std::sync::Arc<Tracer> = App::for_test("", &[]).part();
        let span = || tracer.start_span("root", "t1", "", Map::from_iter([("k".into(), json!(1))]));
        let traces: HashSet<String> = (0..200).map(|_| new_trace_id()).collect();
        let spans: HashSet<String> = (0..200).map(|_| span().span_id).collect();
        for (ids, len) in [(traces, 16), (spans, 8)] {
            assert_eq!(ids.len(), 200);
            assert!(ids.iter().all(|id| id.len() == len), "{len}");
        }
        for (status, error) in [("ok", ""), ("error", "Timeout")] {
            let mut span = span();
            assert_eq!((&*span.status, &*span.error), ("open", ""));
            std::thread::sleep(Duration::from_millis(3));
            span.finish(status, error);
            let first = span.stored();
            assert!(first.duration_ms >= 3.0, "{}", first.duration_ms);
            std::thread::sleep(Duration::from_millis(3));
            span.finish("again", "Boom");
            assert_eq!(span.stored(), first, "{status}");

            span.span_id = "s1".into();
            span.ts = 1000.12345;
            span.ended = Some(span.started + Duration::from_nanos(12_345_600));
            let stored = format!(
                r#"{{"trace_id":"t1","span_id":"s1","parent_id":"","name":"root","status":"{status}","error":"{error}","ts":1000.123,"duration_ms":12.346,"attrs":{{"k":1}}}}"#
            );
            assert_eq!(json!(span.stored()).to_string(), stored);
        }
    }

    #[test]
    fn the_buffer_keeps_the_latest_traces_and_their_first_spans() {
        let limits = |traces, spans| {
            vec![
                ("MIOS_TRACE_MAX_TRACES", traces),
                ("MIOS_TRACE_MAX_SPANS_PER_TRACE", spans),
            ]
        };
        let off = |word| vec![("MIOS_TRACE_ENABLE", word), ("MIOS_TRACE_MAX_TRACES", "-4")];
        let ten: Vec<String> = (0..10).map(|n| format!("capt n{n}")).collect();
        let ten: Vec<&str> = ten.iter().map(String::as_str).collect();
        type Limits = (bool, usize, usize);
        type Kept<'a> = (&'a str, usize, &'a str, &'a [&'a str]);
        // The spans recorded, as "trace name parent"; then the traces kept, newest first: id,
        // spans seen, name of the root and the spans held, as "name parent".
        #[rustfmt::skip]
        let cases: [(&str, _, Limits, &[&str], &[Kept]); 10] = [
            ("the least recently used goes first", limits("2", "2"), (true, 2, 2),
                &["A dispatch r", "B request", "A request", "A late r", "C dispatch r", " untraced"],
                &[("C", 1, "", &["dispatch r"]), ("A", 3, "request", &["dispatch r", "request"])]),
            ("a trace is used again", limits("2", "8"), (true, 2, 8),
                &["A request", "B request", "A dispatch r", "C request"],
                &[("C", 1, "request", &["request"]), ("A", 2, "request", &["request", "dispatch r"])]),
            ("five traces", limits("3", "8"), (true, 3, 8),
                &["tr0 request", "tr1 request", "tr2 request", "tr3 request", "tr4 request"],
                &[("tr4", 1, "request", &["request"]), ("tr3", 1, "request", &["request"]), ("tr2", 1, "request", &["request"])]),
            ("ten spans", limits("8", "3"), (true, 8, 3), &ten, &[("capt", 10, "n0", &["n0", "n1", "n2"])]),
            ("the defaults", vec![], (true, 256, 128),
                &["z request", "z dispatch r"], &[("z", 2, "request", &["request", "dispatch r"])]),
            ("blank limits", limits("", ""), (true, 256, 128), &[], &[]),
            ("off", off(" Off "), (false, 1, 128), &["A request"], &[]),
            ("0", off("0"), (false, 1, 128), &["A request"], &[]),
            ("blank", off(" "), (false, 1, 128), &["A request"], &[]),
            ("on", off("on"), (true, 1, 128), &["A request"], &[("A", 1, "request", &["request"])]),
        ];
        for (case, env, (enabled, max_traces, max_spans), recorded, kept) in cases {
            let tracer: std::sync::Arc<Tracer> = App::for_test("", &env).part();
            let mut ids = HashSet::from(["nope"]);
            for span in recorded {
                let mut parts = span.split(' ');
                let mut next = || parts.next().unwrap_or("");
                let (trace, name, parent) = (next(), next(), next());
                ids.insert(trace);
                let mut span = tracer.start_span(name, trace, parent, Map::new());
                span.finish("ok", "");
                tracer.record(&span);
            }
            let recent: Vec<Value> = kept
                .iter()
                .map(|(id, seen, root, spans)| {
                    json!({"trace_id": id, "spans": spans.len(), "seen": seen, "root": root})
                })
                .collect();
            for n in [0, 1, 2, 5] {
                let newest = &recent[..n.max(1).min(recent.len())];
                assert_eq!(tracer.recent(n), newest, "{case}: {n}");
            }
            for id in ids {
                let held = kept
                    .iter()
                    .find(|row| row.0 == id)
                    .map_or(&[][..], |row| row.3);
                let spans = tracer.get_trace(id).into_iter();
                let spans: Vec<String> = spans
                    .map(|span| {
                        format!("{} {}", span.name, span.parent_id)
                            .trim_end()
                            .to_owned()
                    })
                    .collect();
                assert_eq!(spans, held, "{case}: {id}");
            }
            let spans: usize = kept.iter().map(|row| row.3.len()).sum();
            assert_eq!(
                tracer.stats(),
                json!({"enabled": enabled, "traces": kept.len(), "spans": spans,
                       "max_traces": max_traces, "max_spans_per_trace": max_spans}),
                "{case}"
            );
        }
    }
}
