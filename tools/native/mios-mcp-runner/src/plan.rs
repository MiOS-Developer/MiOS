// AI-hint: Pure launch planner for mcp-server-runner: env + argv in, explicit exec argv out.
// AI-related: usr/libexec/mios/mcp-server-runner (the bash contract this mirrors)
use std::collections::HashMap;
use std::path::Path;

pub const SANDBOX_IMAGE: &str = "localhost/mios-coderun-sandbox:latest";
pub const DEFAULT_PYTHON: &str = "/usr/lib/mios/mcp/.venv/bin/python3";
pub const SERVER_SCRIPT: &str = "/usr/libexec/mios/mios-mcp-server";

#[derive(Debug, PartialEq)]
pub struct Exec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub set_env: Vec<(String, String)>,
    pub logs: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Plan {
    Exec(Exec),
    /// Refuse to launch: logs, stderr line, exit code.
    Fail { logs: Vec<String>, stderr: String, code: i32 },
}

fn clip(s: &str) -> String {
    s.chars().take(120).collect()
}

/// Mirrors `_block_traversal`: Some(log line) when the argument is refused.
pub fn block_traversal(args: &[String]) -> Option<String> {
    for a in args {
        if a.contains("..") {
            return Some(format!("SECURITY BLOCK: directory traversal attempt detected in argument: {}", clip(a)));
        }
        if a.contains("/etc/passwd") || a.contains("/etc/shadow") || a.contains("/etc/sudoers") || a.contains("/proc/") {
            return Some(format!("SECURITY BLOCK: sensitive path access attempt: {}", clip(a)));
        }
    }
    None
}

pub fn sandbox_argv(cmd: &str, rest: &[String]) -> Vec<String> {
    let mut v: Vec<String> = [
        "podman", "run", "--rm", "--network=none", "--read-only", "--cap-drop=ALL",
        "--security-opt=no-new-privileges", "--tmpfs", "/tmp:rw,size=1g", "--tmpfs", "/work:rw,size=2g",
        "--userns=keep-id", "--cpus=2", "--memory=4g", "--pids-limit=512",
        "-e", "MIOS_AI_ENDPOINT", "-e", "MIOS_PORTS_MCP", "-e", "MIOS_MCP_LOG_DIR",
        "-e", "HOME=/var/lib/mios/ai", "-e", "PATH=/usr/sbin:/usr/bin:/bin",
        "-v", "/usr/lib/mios:/usr/lib/mios:ro", "-v", "/usr/share/mios:/usr/share/mios:ro",
        "-v", "/var/lib/mios/ai:/var/lib/mios/ai:rw", SANDBOX_IMAGE,
    ].iter().map(|s| s.to_string()).collect();
    v.push(cmd.to_string());
    v.extend(rest.iter().cloned());
    v
}

fn named_missing(name: &str) -> Plan {
    Plan::Fail {
        logs: vec![],
        stderr: format!("mcp-server-runner: {name} is unset -- /etc/mios/install.env is missing or stale"),
        code: 1,
    }
}

/// `mcp_dir` and `has_podman` are injected so the plan is testable off-host.
pub fn plan(args: &[String], env: &HashMap<String, String>, mcp_dir: &Path, has_podman: bool, is_exec: &dyn Fn(&Path) -> bool) -> Plan {
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let Some(endpoint) = get("MIOS_AI_ENDPOINT") else { return named_missing("MIOS_AI_ENDPOINT") };
    let Some(port) = get("MIOS_PORTS_MCP") else { return named_missing("MIOS_PORTS_MCP") };
    let logdir = get("MIOS_MCP_LOG_DIR").unwrap_or_else(|| "/var/log/mios/mcp".into());
    let sandbox = get("MIOS_MCP_SANDBOX").unwrap_or_else(|| "false".into()) == "true";
    let _ = (endpoint, logdir);

    if let Some(cmd) = args.first() {
        let mut logs = vec![format!("gatekeeper: validating command: {} {}", cmd, args[1..].join(" "))];
        if let Some(l) = block_traversal(args) {
            logs.push(l);
            return Plan::Fail {
                logs,
                stderr: r#"{"error": "security: directory traversal blocked by MCP gatekeeper"}"#.into(),
                code: 1,
            };
        }
        if sandbox {
            logs.push("gatekeeper: sandbox mode ENABLED -- routing through sandbox".into());
            if has_podman {
                logs.push(format!("sandbox: executing {cmd} inside rootless podman container"));
                return Plan::Exec(Exec { argv: sandbox_argv(cmd, &args[1..]), cwd: None, set_env: vec![], logs });
            }
            logs.push("sandbox: podman unavailable or sandbox disabled -- executing on host".into());
        } else {
            logs.push("gatekeeper: sandbox mode DISABLED -- executing on host (degrade-open)".into());
        }
        return Plan::Exec(Exec { argv: args.to_vec(), cwd: None, set_env: vec![], logs });
    }

    let d = mcp_dir.display();
    let py = mcp_dir.join("server.py");
    let sh = mcp_dir.join("server.sh");
    let bin = mcp_dir.join("server");
    if py.is_file() {
        return Plan::Exec(Exec {
            argv: vec!["python3".into(), "server.py".into()],
            cwd: Some(d.to_string()),
            set_env: vec![],
            logs: vec![format!("starting Python MCP server: {d}/server.py (port {port})")],
        });
    }
    if is_exec(&sh) {
        return Plan::Exec(Exec { argv: vec![sh.display().to_string()], cwd: None, set_env: vec![], logs: vec![format!("starting shell MCP server: {d}/server.sh")] });
    }
    if is_exec(&bin) {
        return Plan::Exec(Exec { argv: vec![bin.display().to_string()], cwd: None, set_env: vec![], logs: vec![format!("starting MCP server binary: {d}/server")] });
    }
    let mut logs = vec![format!("no custom MCP entrypoint -- serving built-in verb relay over Streamable-HTTP on 127.0.0.1:{port}")];
    let python = get("MIOS_MCP_PYTHON").unwrap_or_else(|| DEFAULT_PYTHON.into());
    if !is_exec(Path::new(&python)) {
        logs.push(format!("MCP SDK interpreter missing: {python}"));
        return Plan::Fail { logs, stderr: String::new(), code: 1 };
    }
    Plan::Exec(Exec {
        argv: vec![python, SERVER_SCRIPT.into(), "--http".into()],
        cwd: None,
        set_env: vec![("MIOS_MCP_HTTP".into(), "1".into())],
        logs,
    })
}
