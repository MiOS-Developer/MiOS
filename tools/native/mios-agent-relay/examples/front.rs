// AI-hint: Development runner for the agent front door without the relay's other modes.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(mios_agent_relay::front::dispatch(&args).unwrap_or(64));
}
