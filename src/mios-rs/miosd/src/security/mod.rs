// AI-hint: `miosd security`: the security features that act on a running host -- container isolation (nftables, per service cgroup), the settings watch (kernel audit), the GPU memory wipe (amdgpu) -- and one report of what is really in force. Every result is measured; nothing reports success for work it did not do.
// AI-related: usr/share/mios/mios.toml [network.firewall.container_matrix] [security.config_watch] [security.gpu_wipe], usr/lib/systemd/system/mios-firewall.service, usr/lib/systemd/system/mios-config-watch.service, usr/lib/systemd/system/mios-security-report.service

mod config_watch;
mod gpu_wipe;
mod isolation;
pub mod program_list;
mod status;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(clap::Subcommand, Debug)]
pub enum SecurityAction {
    /// What is really in force on this host, feature by feature
    Status {
        #[arg(long)]
        json: bool,
        /// Also write the report (JSON) to this file
        #[arg(long)]
        write: Option<PathBuf>,
        /// Also check the booted image's signature against the registry
        #[arg(long)]
        online: bool,
    },
    /// Which container services may reach which MiOS ports ([network.firewall.container_matrix])
    Isolation {
        #[command(subcommand)]
        action: isolation::Action,
    },
    /// Record who changes the MiOS settings files ([security.config_watch])
    ConfigWatch {
        #[command(subcommand)]
        action: config_watch::Action,
    },
    /// Clear free GPU memory and read it back ([security.gpu_wipe])
    GpuWipe {
        /// Run even when [security.gpu_wipe].enable is false
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
}

/// Exit status of the process, or why it could not do its work.
pub fn run(action: &SecurityAction) -> Result<i32, String> {
    match action {
        SecurityAction::Status {
            json,
            write,
            online,
        } => status::run(&ssot()?, *json, write.as_deref(), *online),
        SecurityAction::Isolation { action } => isolation::run(&ssot()?, *action),
        SecurityAction::ConfigWatch { action } => config_watch::run(&ssot()?, action),
        SecurityAction::GpuWipe { force, json } => gpu_wipe::run(&ssot()?, *force, *json),
    }
}

fn ssot() -> Result<toml::Value, String> {
    let root = std::env::var_os("MIOS_ROOT").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let mut doc = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
    // The numbers the services are really given: [ports].stack_id moves them.
    let env = mios_resolver::resolve_env(Some(&root)).map_err(|e| e.to_string())?;
    for (key, port) in doc
        .get_mut("ports")
        .and_then(toml::Value::as_table_mut)
        .into_iter()
        .flatten()
    {
        let given = env.get(&format!("MIOS_PORTS_{}", key.to_uppercase()));
        if let (true, Some(n)) = (port.is_integer(), given.and_then(|v| v.parse::<i64>().ok())) {
            *port = toml::Value::Integer(n);
        }
    }
    Ok(doc)
}

/// The table at a dotted path.
fn table<'a>(doc: &'a toml::Value, path: &str) -> Result<&'a toml::Table, String> {
    path.split('.')
        .try_fold(doc, |v, key| v.get(key))
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("mios.toml has no [{path}]"))
}

/// A list of strings; a missing key, another type or a non-string item is an
/// error, so a typo never reads as an empty list.
fn strings(t: &toml::Table, at: &str, key: &str) -> Result<Vec<String>, String> {
    t.get(key)
        .and_then(toml::Value::as_array)
        .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_string)).collect())
        .ok_or_else(|| format!("[{at}].{key} is not a list of strings"))
}

fn flag(t: &toml::Table, at: &str, key: &str) -> Result<bool, String> {
    t.get(key)
        .and_then(toml::Value::as_bool)
        .ok_or_else(|| format!("[{at}].{key} is not true or false"))
}

/// Run a program with `input` on its standard input; Err carries its message.
fn tool(name: &str, args: &[&str], input: &str) -> Result<String, String> {
    let mut child = Command::new(name)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name} could not start: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A program that stops reading early reports why in its own message.
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "{name} {} ({}): {}",
        args.join(" "),
        out.status,
        why.trim()
    ))
}
