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

/// The built relay, which holds the MCP server: the path that tools/lib/native.sh would start.
fn relay() -> Result<std::path::PathBuf, String> {
    let script = r#"exec() { printf %s "$1"; exit; }; . tools/lib/native.sh mios-agent-relay"#;
    let path = crate::support::run("bash").args(["-c", script]).ok();
    Ok(path.map_err(|e| e.to_string())?.into())
}
