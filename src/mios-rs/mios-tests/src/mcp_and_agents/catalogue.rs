// AI-hint: Tests of the tool catalogue, federation, skills and rendered agent roles: one file per topic, and the MCP server session they share.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, tools/native/mios-agent-relay/src/front/entry.rs
use crate::support::*;
use serde_json::{json, Value};
use std::path::Path;

mod federation;
mod hermes;
mod roles_and_skills;
mod tools;

/// A list of names written as one text.
fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

type Got<T> = Result<T, Box<dyn std::error::Error>>;

/// Only these settings files count: the shipped one, then HOST and USER in DIR (absent is fine).
fn only_settings(mut run: Run, dir: &Path) -> Run {
    let vendor = repo().join("usr/share/mios/mios.toml");
    for (tier, file) in [
        ("VENDOR", vendor),
        ("HOST", dir.join("host.toml")),
        ("USER", dir.join("user.toml")),
    ] {
        run = run
            .env(&format!("MIOS_{tier}_TOML"), file)
            .env(&format!("MIOS_{tier}_TOML_D"), dir.join("no.d"));
    }
    run
}

/// The MCP server, its state in DIR, with no agent-pipe behind it. `driver` is a bash script that starts it as "$@".
fn server(dir: &Path, driver: &str, args: &[&str]) -> Run {
    let native = repo().join("tools/lib/native.sh");
    let run = run("bash")
        .args(["-c", driver, "driver", "bash"])
        .args([native])
        .args(["mios-agent-relay", "run", "mios-mcp-server"])
        .args(args);
    only_settings(run, dir)
        .env("MIOS_AGENT_PIPE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", dir.join("state"))
}

/// Starts "$@" and sends it stdin line by line; a request waits for its answer, which is printed.
const TALK: &str = r#"coproc SERVER { exec "$@"; }
while IFS= read -r ask; do
  printf '%s\n' "$ask" >&"${SERVER[1]}" || exit 1
  [[ $ask == *'"id":'* ]] || continue
  while IFS= read -r got <&"${SERVER[0]}"; do
    [[ $got == *'"result":'* || $got == *'"error":'* ]] && { printf '%s\n' "$got"; break; }
  done
done"#;

/// The results of these requests to one server session over stdio.
fn session(run: Run, asks: &[(&str, Value)]) -> Got<Vec<Value>> {
    let hello = json!({"protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}});
    let mut input = format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": hello}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    );
    for (id, (method, params)) in (1..).zip(asks) {
        let ask = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        input += &format!("{ask}\n");
    }
    let done = run.input(&input).done()?;
    let rows = done.out.lines().skip(1);
    let mut results = Vec::new();
    for row in rows {
        let row: Value = serde_json::from_str(row)?;
        results.push(row.get("result").ok_or(format!("refused: {row}"))?.clone());
    }
    if results.len() != asks.len() {
        return Err(format!("{} answers\n{}{}", results.len(), done.out, done.err).into());
    }
    Ok(results)
}
fn call(tool: &str, arguments: Value) -> (&'static str, Value) {
    ("tools/call", json!({"name": tool, "arguments": arguments}))
}
fn list() -> (&'static str, Value) {
    ("tools/list", json!({}))
}
/// The names in a tools/list result.
fn names(listing: &Value) -> Vec<&str> {
    let tools = listing["tools"].as_array().unwrap().iter();
    tools.map(|tool| tool["name"].as_str().unwrap()).collect()
}
