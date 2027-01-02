// AI-hint: mios-mcp-runner entry: runs the plan and execve()s the server from an explicit argv.
// AI-related: plan.rs, usr/libexec/mios/mcp-server-runner
mod plan;

use plan::Plan;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

fn log(line: &str) {
    let _ = Command::new("logger")
        .args(["-t", "mios-mcp", line])
        .status();
    eprintln!("[mcp] {line}");
}

fn is_exec(p: &Path) -> bool {
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| is_exec(&d.join(name))))
        .unwrap_or(false)
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env: HashMap<String, String> = std::env::vars().collect();
    let mcp_dir = env
        .get("MIOS_MCP_DIR")
        .map(String::as_str)
        .unwrap_or("/srv/ai/mcp")
        .to_string();
    let p = plan::plan(
        &args,
        &env,
        Path::new(&mcp_dir),
        on_path("podman"),
        &is_exec,
    );
    match p {
        Plan::Fail { logs, stderr, code } => {
            logs.iter().for_each(|l| log(l));
            if !stderr.is_empty() {
                eprintln!("{stderr}");
            }
            std::process::exit(code);
        }
        Plan::Exec(e) => {
            if let Some(d) = env
                .get("MIOS_MCP_LOG_DIR")
                .filter(|d| !d.is_empty())
                .map(String::as_str)
                .or(Some("/var/log/mios/mcp"))
            {
                let _ = std::fs::create_dir_all(d);
            }
            e.logs.iter().for_each(|l| log(l));
            let err = e.command().exec();
            eprintln!("mcp-server-runner: exec {}: {err}", e.argv[0]);
            std::process::exit(127);
        }
    }
}
