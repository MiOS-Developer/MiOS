// AI-hint: Evidence for desktop actions: reads launch receipts and destination sessions, compares window snapshots, matches windows to a target, and lists the registered desktop executors.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol_evidence.py, src/mios-rs/mios-agent-pipe/src/routing/oscontrol.rs, src/mios-rs/mios-runtime/src/shared/mios_oscontrol_client.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// A registered desktop executor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub label: String,
    /// Without a trailing slash.
    pub url: String,
    /// The configuration key it comes from, such as `os_control.executor_endpoint`.
    pub registration_id: String,
}

/// Windows that appeared and disappeared between two snapshots.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowDiff {
    pub opened: Vec<Value>,
    pub closed: Vec<Value>,
}

/// Read from the configuration on every call; an entry with an unsafe URL is left out.
pub fn load_oscontrol_endpoints(app: &Arc<App>) -> BoxFuture<'_, Vec<Endpoint>> {
    Box::pin(async move { todo!("port") })
}

/// Whether this executor is reached by starting a Windows program instead of over HTTP.
pub fn should_use_windows_interop<'a>(
    app: &'a Arc<App>,
    endpoint: &'a Endpoint,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// Unicode dashes become "-" and soft hyphens go; a URL or URI stays as it is.
pub fn normalize_target_text(text: &str) -> String {
    todo!("port")
}

/// The `execution_target` of a receipt or probe (`id`, `platform`, `session_id`, `backend`), None unless all four are given.
pub fn execution_target(data: &Value) -> Option<Value> {
    todo!("port")
}

/// The `execution_target` in the launch receipt a command printed.
pub fn receipt_target(result: &Value) -> Option<Value> {
    todo!("port")
}

/// Exit code 69 with a receipt that names its destination and does not contradict the dispatch.
pub fn is_dispatched_unconfirmed(result: &Value) -> bool {
    todo!("port")
}

/// Success, exit code 0 and no contradicting receipt.
pub fn command_succeeded(result: &Value) -> bool {
    todo!("port")
}

/// The snapshot limited to one destination session; not `ok` when the snapshot does not hold exactly that session.
pub fn target_snapshot(snapshot: &Value, target: Option<&Value>) -> Value {
    todo!("port")
}

/// One executor's window list as a snapshot, each window marked with `_source` and `_execution_target_id`.
pub fn probe_windows(data: &Value, source: &str) -> Result<Value, String> {
    todo!("port")
}

pub fn window_diff(before: &Value, after: &Value) -> WindowDiff {
    todo!("port")
}

/// The titles of the first 12 windows, separated by commas.
pub fn win_titles(windows: &[Value]) -> String {
    todo!("port")
}

pub fn window_delta_text(diff: &WindowDiff) -> String {
    todo!("port")
}

/// The app, title, name or URL an action is about, normalized and in lower case.
pub fn os_target(args: &Value) -> String {
    todo!("port")
}

/// The text of a window that a target is searched in, normalized and in lower case.
pub fn win_hay(window: &Value) -> String {
    todo!("port")
}
