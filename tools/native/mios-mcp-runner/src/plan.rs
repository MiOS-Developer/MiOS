// AI-hint: Pure launch planner for mcp-server-runner: env + argv in, explicit exec argv out.
// AI-related: usr/libexec/mios/mcp-server-runner (the bash contract this mirrors)
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

pub const SANDBOX_IMAGE: &str = "localhost/mios-coderun-sandbox:latest";
pub const SERVER_SCRIPT: &str = "/usr/libexec/mios/mios-mcp-server";

#[derive(Debug, PartialEq)]
pub struct Exec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub set_env: Vec<(String, String)>,
    pub logs: Vec<String>,
}

impl Exec {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.argv[0]);
        command.args(&self.argv[1..]);
        if let Some(dir) = &self.cwd {
            command.current_dir(dir);
        }
        command.envs(self.set_env.iter().map(|(name, value)| (name, value)));
        command
    }
}

#[derive(Debug, PartialEq)]
pub enum Plan {
    Exec(Exec),
    /// Refuse to launch: logs, stderr line, exit code.
    Fail {
        logs: Vec<String>,
        stderr: String,
        code: i32,
    },
}

fn clip(s: &str) -> String {
    s.chars().take(120).collect()
}

/// Mirrors `_block_traversal`: Some(log line) when the argument is refused.
pub fn block_traversal(args: &[String]) -> Option<String> {
    for a in args {
        if a.contains("..") {
            return Some(format!(
                "SECURITY BLOCK: directory traversal attempt detected in argument: {}",
                clip(a)
            ));
        }
        if a.contains("/etc/passwd")
            || a.contains("/etc/shadow")
            || a.contains("/etc/sudoers")
            || a.contains("/proc/")
        {
            return Some(format!(
                "SECURITY BLOCK: sensitive path access attempt: {}",
                clip(a)
            ));
        }
    }
    None
}

pub fn sandbox_argv(cmd: &str, rest: &[String]) -> Vec<String> {
    let mut v: Vec<String> = [
        "podman",
        "run",
        "--rm",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--tmpfs",
        "/tmp:rw,size=1g",
        "--tmpfs",
        "/work:rw,size=2g",
        "--userns=keep-id",
        "--cpus=2",
        "--memory=4g",
        "--pids-limit=512",
        "-e",
        "MIOS_AI_ENDPOINT",
        "-e",
        "MIOS_PORTS_MCP",
        "-e",
        "MIOS_MCP_LOG_DIR",
        "-e",
        "HOME=/var/lib/mios/ai",
        "-e",
        "PATH=/usr/sbin:/usr/bin:/bin",
        "-v",
        "/usr/lib/mios:/usr/lib/mios:ro",
        "-v",
        "/usr/share/mios:/usr/share/mios:ro",
        "-v",
        "/var/lib/mios/ai:/var/lib/mios/ai:rw",
        SANDBOX_IMAGE,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    v.push(cmd.to_string());
    v.extend(rest.iter().cloned());
    v
}

fn named_missing(name: &str) -> Plan {
    Plan::Fail {
        logs: vec![],
        stderr: format!(
            "mcp-server-runner: {name} is unset -- /etc/mios/install.env is missing or stale"
        ),
        code: 1,
    }
}

/// `mcp_dir` and `has_podman` are injected so the plan is testable off-host.
pub fn plan(
    args: &[String],
    env: &HashMap<String, String>,
    mcp_dir: &Path,
    has_podman: bool,
    is_exec: &dyn Fn(&Path) -> bool,
) -> Plan {
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let Some(endpoint) = get("MIOS_AI_ENDPOINT") else {
        return named_missing("MIOS_AI_ENDPOINT");
    };
    let Some(port) = get("MIOS_PORTS_MCP") else {
        return named_missing("MIOS_PORTS_MCP");
    };
    let logdir = get("MIOS_MCP_LOG_DIR").unwrap_or_else(|| "/var/log/mios/mcp".into());
    let sandbox = get("MIOS_MCP_SANDBOX").unwrap_or_else(|| "false".into()) == "true";
    let _ = (endpoint, logdir);

    if let Some(cmd) = args.first() {
        let mut logs = vec![format!(
            "gatekeeper: validating command: {} {}",
            cmd,
            args[1..].join(" ")
        )];
        if let Some(l) = block_traversal(args) {
            logs.push(l);
            return Plan::Fail {
                logs,
                stderr: r#"{"error": "security: directory traversal blocked by MCP gatekeeper"}"#
                    .into(),
                code: 1,
            };
        }
        if sandbox {
            logs.push("gatekeeper: sandbox mode ENABLED -- routing through sandbox".into());
            if has_podman {
                logs.push(format!(
                    "sandbox: executing {cmd} inside rootless podman container"
                ));
                return Plan::Exec(Exec {
                    argv: sandbox_argv(cmd, &args[1..]),
                    cwd: None,
                    set_env: vec![],
                    logs,
                });
            }
            logs.push(
                "sandbox: podman unavailable or sandbox disabled -- executing on host".into(),
            );
        } else {
            logs.push(
                "gatekeeper: sandbox mode DISABLED -- executing on host (degrade-open)".into(),
            );
        }
        return Plan::Exec(Exec {
            argv: args.to_vec(),
            cwd: None,
            set_env: vec![],
            logs,
        });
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
            logs: vec![format!(
                "starting Python MCP server: {d}/server.py (port {port})"
            )],
        });
    }
    if is_exec(&sh) {
        return Plan::Exec(Exec {
            argv: vec![sh.display().to_string()],
            cwd: None,
            set_env: vec![],
            logs: vec![format!("starting shell MCP server: {d}/server.sh")],
        });
    }
    if is_exec(&bin) {
        return Plan::Exec(Exec {
            argv: vec![bin.display().to_string()],
            cwd: None,
            set_env: vec![],
            logs: vec![format!("starting MCP server binary: {d}/server")],
        });
    }
    let logs = vec![format!("no custom MCP entrypoint -- serving built-in verb relay over Streamable-HTTP on 127.0.0.1:{port}")];
    Plan::Exec(Exec {
        argv: vec![SERVER_SCRIPT.into(), "--http".into()],
        cwd: None,
        set_env: vec![("MIOS_MCP_HTTP".into(), "1".into())],
        logs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_entrypoint_that_exists_is_started() {
        let dir = std::env::temp_dir().join(format!("mios-mcp-runner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env: HashMap<String, String> = [
            ("MIOS_AI_ENDPOINT", "http://x/v1"),
            ("MIOS_PORTS_MCP", "8765"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        let at = |name: &str| dir.join(name).display().to_string();
        // Each row adds a file that goes before those of the rows above it.
        for (file, argv, cwd, set_env) in [
            (
                "",
                "/usr/libexec/mios/mios-mcp-server --http".to_string(),
                None,
                Some(("MIOS_MCP_HTTP", "1")),
            ),
            ("server", at("server"), None, None),
            ("server.sh", at("server.sh"), None, None),
            ("server.py", "python3 server.py".into(), Some(&*dir), None),
        ] {
            if !file.is_empty() {
                std::fs::write(dir.join(file), "").unwrap();
            }
            let Plan::Exec(found) = plan(&[], &env, &dir, false, &|path| path.is_file()) else {
                panic!("{file}: refused")
            };
            let found = found.command();
            let words = std::iter::once(found.get_program()).chain(found.get_args());
            let words: Vec<_> = words.map(|word| word.to_str().unwrap()).collect();
            let set = found
                .get_envs()
                .map(|(name, value)| (name.to_str().unwrap(), value.unwrap().to_str().unwrap()));
            assert_eq!(
                (words.join(" "), found.get_current_dir(), set.collect()),
                (argv, cwd, Vec::from_iter(set_env)),
                "{file}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
