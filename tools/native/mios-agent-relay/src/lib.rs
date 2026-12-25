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

// The waiter a launch hands over to, so a test can give it the plan the launcher made.
#[cfg(all(test, target_os = "linux"))]
#[allow(dead_code)]
mod hold;
/// Stands in for the relay: keeps the last request.
#[cfg(all(test, target_os = "linux"))]
fn run(
    state: &std::path::Path,
    request: &serde_json::Value,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(state)?;
    std::fs::write(state.join("asked"), request.to_string())?;
    Ok(serde_json::Value::Null)
}
