// AI-hint: The read-only status and goals view, GET /portal/status and /portal/status.js, built from producer snapshots, the configuration, /.git, the goal record and the task ledger.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, src/mios-rs/mios-agent-pipe/src/portal_spec.rs, usr/lib/mios/schemas/portal_status.schema.json, usr/share/mios/portal/status.js
use crate::app::App;
use serde_json::Value;
use std::{path::Path, sync::Arc};

/// What `read_bounded` found.
#[derive(Clone, Debug, PartialEq)]
pub struct Bounded {
    /// None unless `state` is "ok".
    pub raw: Option<Vec<u8>>,
    /// "ok", "absent", "refused" or "unavailable".
    pub state: &'static str,
    /// Fixed wording, never a path or an error's own text.
    pub detail: &'static str,
    /// Whole seconds since the epoch.
    pub mtime: Option<i64>,
}

/// The merged configuration with `portal_spec::pins` in place, re-read when a layer file or mios.d
/// directory changes. Reads files, so call it off the async threads.
pub fn ssot(app: &Arc<App>) -> Arc<Value> {
    todo!("port")
}

/// At most `budget` bytes of a regular file, never through a final symlink. With `expect_uid` the file
/// must belong to that user and not be group- or world-writable. Blocking.
pub fn read_bounded(path: &Path, budget: u64, expect_uid: Option<u32>) -> Bounded {
    todo!("port")
}

pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
