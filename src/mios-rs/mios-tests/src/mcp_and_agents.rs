// AI-hint: Tests of the MCP server, agent CLIs and their workspace, one file per topic.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
mod catalogue;
mod chat_tools;
mod clis;
mod desktop;
mod dev_tools;
mod gateway;
mod server;
mod workers;

/// The built relay, which holds the MCP server.
fn relay() -> Result<std::path::PathBuf, String> {
    crate::support::native_path("mios-agent-relay")
}
