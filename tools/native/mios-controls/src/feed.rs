// AI-hint: Collects the agents, system, build and flash rows the workspace monitor draws, in the same process.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, usr/lib/mios/mios_build_activity.py, tools/native/mios-controls/src/workspace.rs
#![allow(dead_code)]
use serde_json::Value;
use std::{path::PathBuf, sync::mpsc::Receiver};

/// Collectors behind one monitor view. Dropping it stops them and reaps the observation process.
pub struct Feed {
    pub frames: Receiver<Value>,
    pub journal: Option<PathBuf>,
}
/// REQUEST is the --monitor-request document of mios-mcp-server. Fails when it names no observation command.
pub fn start(_request: &Value, _system: bool) -> std::io::Result<Feed> {
    Err(std::io::Error::other("not ported yet"))
}
