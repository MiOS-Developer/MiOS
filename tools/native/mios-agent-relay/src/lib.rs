// AI-hint: The agent front door as a library: MCP server, worker launcher, agent CLI launcher and the mios command, linked into mios-agent-relay.
// AI-related: tools/native/mios-agent-relay/src/main.rs, tools/native/mios-agent-relay/src/front/mod.rs
#[cfg(target_os = "linux")]
pub mod front;
#[cfg(not(target_os = "linux"))]
pub mod front {
    /// The front door runs on Linux only.
    pub fn dispatch(_args: &[String]) -> Option<i32> {
        None
    }
}
