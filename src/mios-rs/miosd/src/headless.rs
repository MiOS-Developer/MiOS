// AI-hint: miosd headless: the Linux Blade half of the headless-Blade toggle (systemctl and loginctl under the shared core in mios-service-core), the boot target role-apply asks for (`miosd boot-target`), and the forward to the Windows host's mios-launch --headless from a WSL guest. The global session selector's Options entry runs `miosd headless toggle`.
// AI-related: tools/native/mios-service-core/src/headless.rs, usr/share/mios/mios.toml, usr/libexec/mios/role-apply, tools/native/mios-launch/src/headless.rs, src/mios-rs/miosd/src/sessions.rs
// AI-functions: run, boot_target, SystemdHost, properties, session_ids, platform_for, carries_capability, confirm

use mios_service_core::headless::{self as hl, LinuxHost, LinuxPlan, LinuxState, LoginSession};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const SYSTEMCTL: &str = "systemctl";
const LOGINCTL: &str = "loginctl";

fn output(command: &mut Command) -> Result<String, String> {
    let out = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", command.get_program().to_string_lossy()))?;
    if !out.status.success() {
        return Err(format!(
            "{} {}: {}",
            command.get_program().to_string_lossy(),
            command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `Key=Value` lines (systemctl show, loginctl show-session).
pub fn properties(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

/// The session ids of `loginctl list-sessions --no-legend` (its first column).
pub fn session_ids(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_owned)
        .collect()
}

/// The host: systemd and logind through their own command-line clients.
pub struct SystemdHost;

impl LinuxHost for SystemdHost {
    fn now(&self) -> String {
        hl::utc_stamp(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
        )
    }
    fn default_target(&self) -> Result<String, String> {
        Ok(output(Command::new(SYSTEMCTL).arg("get-default"))?
            .trim()
            .to_owned())
    }
    fn set_default_target(&mut self, target: &str) -> Result<(), String> {
        output(Command::new(SYSTEMCTL).args(["set-default", "--", target])).map(|_| ())
    }
    fn unit_id(&self, unit: &str) -> Result<Option<String>, String> {
        let p = properties(&output(Command::new(SYSTEMCTL).args([
            "show",
            "-p",
            "Id",
            "-p",
            "LoadState",
            "--",
            unit,
        ]))?);
        Ok(match p.get("LoadState").map(String::as_str) {
            Some("loaded") => p.get("Id").filter(|id| !id.is_empty()).cloned(),
            _ => None,
        })
    }
    fn active(&self, unit: &str) -> Result<bool, String> {
        Command::new(SYSTEMCTL)
            .args(["is-active", "--quiet", "--", unit])
            .stdin(Stdio::null())
            .status()
            .map(|s| s.success())
            .map_err(|e| format!("{SYSTEMCTL}: {e}"))
    }
    fn start(&mut self, unit: &str) -> Result<(), String> {
        output(Command::new(SYSTEMCTL).args(["start", "--", unit])).map(|_| ())
    }
    fn stop(&mut self, unit: &str) -> Result<(), String> {
        output(Command::new(SYSTEMCTL).args(["stop", "--", unit])).map(|_| ())
    }
    fn sessions(&self) -> Result<Vec<LoginSession>, String> {
        let ids = session_ids(&output(
            Command::new(LOGINCTL).args(["list-sessions", "--no-legend"]),
        )?);
        let mut out = Vec::new();
        for id in ids {
            let p = properties(&output(Command::new(LOGINCTL).args([
                "show-session",
                &id,
                "-p",
                "Id",
                "-p",
                "Name",
                "-p",
                "Class",
                "-p",
                "Type",
                "-p",
                "State",
                "-p",
                "TTY",
                "-p",
                "Remote",
            ]))?);
            let get = |k: &str| p.get(k).cloned().unwrap_or_default();
            out.push(LoginSession {
                id: get("Id"),
                user: get("Name"),
                class: get("Class"),
                kind: get("Type"),
                state: get("State"),
                tty: get("TTY"),
                remote: get("Remote") == "yes",
            });
        }
        Ok(out)
    }
}

fn in_wsl_guest() -> bool {
    ["WSL_DISTRO_NAME", "WSL_INTEROP"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
        || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

/// The platform a toggle acts on: `auto` is this Linux Blade, or from a WSL guest whatever
/// [blade.headless].wsl_platform says (by default the Windows host running the guest).
pub fn platform_for(requested: &str, wsl_guest: bool, merged: &Value) -> Result<String, String> {
    match requested {
        "auto" if wsl_guest => hl::lookup(merged, "blade.headless.wsl_platform")
            .and_then(Value::as_str)
            .filter(|p| matches!(*p, "windows" | "linux"))
            .map(str::to_owned)
            .ok_or_else(|| "SSOT blade.headless.wsl_platform must be windows or linux".into()),
        "auto" => Ok("linux".into()),
        other => Ok(other.to_owned()),
    }
}

/// An older launcher opens a terminal window for any argument it does not know, so the guest
/// only forwards to a binary that carries the toggle's capability marker.
pub fn carries_capability(binary: &[u8]) -> bool {
    let marker = hl::CAPABILITY.as_bytes();
    binary.windows(marker.len()).any(|w| w == marker)
}

/// Ask on a terminal; without one a toggle needs --yes.
fn confirm(question: &str, yes: bool) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err("toggle asks first; pass --yes when no terminal can answer".into());
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
        Ok(())
    } else {
        Err("left as it is".into())
    }
}

fn question(action: &str, what: &str) -> String {
    if action == "on" {
        format!("Turn {what} headless now (the tmux-os console; nothing reboots, no session ends)?")
    } else {
        format!("Restore the graphical session on {what}?")
    }
}

fn forward_windows(
    merged: &Value,
    action: &str,
    yes: bool,
    no_landing: bool,
) -> Result<i32, String> {
    let plan = hl::WindowsPlan::from_ssot(merged)?;
    let ps_key = hl::lookup(merged, "blade.headless.wsl_powershell_ref")
        .and_then(Value::as_str)
        .ok_or("SSOT blade.headless.wsl_powershell_ref is missing")?;
    let ps = hl::lookup(merged, ps_key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("SSOT {ps_key} is missing"))?;
    let local = output(Command::new(ps).args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "[Environment]::GetFolderPath('LocalApplicationData')",
    ]))?;
    let windows_path = format!("{}\\{}", local.trim().trim_end_matches('\\'), plan.launcher);
    let launcher = output(Command::new("wslpath").args(["-u", &windows_path]))?
        .trim()
        .to_owned();
    let binary = std::fs::read(&launcher).map_err(|e| format!("{windows_path}: {e}"))?;
    if !carries_capability(&binary) {
        return Err(format!(
            "{windows_path} predates --headless (no {} marker); deploy a current mios-launch.exe \
             first. Nothing was changed.",
            hl::CAPABILITY
        ));
    }
    let action = if action == "toggle" {
        let status = output(Command::new(&launcher).args(["--headless", "status"]))?;
        let status: Value = serde_json::from_str(status.trim())
            .map_err(|e| format!("launcher status is not JSON: {e}"))?;
        let next = if status["mode"] == hl::MODE_HEADLESS {
            "off"
        } else {
            "on"
        };
        confirm(&question(next, "the Windows host"), yes)?;
        next
    } else {
        action
    };
    let mut command = Command::new(&launcher);
    command.args(["--headless", action]);
    if no_landing {
        command.arg("--no-landing");
    }
    let status = command
        .status()
        .map_err(|e| format!("{windows_path}: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

fn read_linux_state(plan: &LinuxPlan) -> Result<Option<LinuxState>, String> {
    hl::read_state(Path::new(&plan.state_file))
}

/// `miosd boot-target --role-target T`: the boot default role-apply holds. Always an answer: the
/// headless target while the toggle is on, else the role's own target, and that on any doubt.
pub fn boot_target(root: &Path, role: &str) -> String {
    mios_resolver::resolve_merged(Some(root), false)
        .map_err(|e| e.to_string())
        .and_then(|m| serde_json::to_value(m).map_err(|e| e.to_string()))
        .and_then(|m| {
            let plan = LinuxPlan::from_ssot(&m)?;
            let state = read_linux_state(&plan)?;
            Ok(hl::linux_boot_target(&plan, state.as_ref(), role))
        })
        .unwrap_or_else(|e| {
            eprintln!("[miosd] boot-target: {e}; keeping {role}");
            role.to_owned()
        })
}

/// `miosd headless …`. Returns the process exit code.
pub fn run(
    root: &Path,
    action: &str,
    platform: &str,
    yes: bool,
    no_landing: bool,
) -> Result<i32, String> {
    let merged = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let merged = serde_json::to_value(merged).map_err(|e| e.to_string())?;
    if platform_for(platform, in_wsl_guest(), &merged)? == "windows" {
        return forward_windows(&merged, action, yes, no_landing);
    }
    let plan = LinuxPlan::from_ssot(&merged)?;
    let state = read_linux_state(&plan)?;
    let headless = state.as_ref().is_some_and(|s| s.mode == hl::MODE_HEADLESS);
    let mut host = SystemdHost;
    if action == "status" {
        let dm = host.unit_id(&plan.display_manager).ok().flatten();
        println!(
            "{}",
            json!({
                "capability": hl::CAPABILITY,
                "platform": "linux",
                "mode": if headless { hl::MODE_HEADLESS } else { "graphical" },
                "default_target": host.default_target().ok(),
                "headless_target": plan.headless_target,
                "display_manager": dm,
                "display_manager_active": dm.as_deref().map(|u| host.active(u).unwrap_or(false)),
                "state_file": plan.state_file,
                "state": state,
            })
        );
        return Ok(0);
    }
    let action = match action {
        "toggle" => {
            let next = if headless { "off" } else { "on" };
            confirm(&question(next, "this Blade"), yes)?;
            next
        }
        "on" | "off" => action,
        other => return Err(format!("unknown action {other:?}")),
    };
    if unsafe { libc::geteuid() } != 0 {
        // systemctl set-default/stop/start and the state under /var/lib/mios need root.
        let (program, prefix) = plan.elevate.split_first().ok_or("SSOT elevate is empty")?;
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        let error = Command::new(program)
            .args(prefix)
            .arg(me)
            .args(["headless", action, "--platform", "linux", "--yes", "--root"])
            .arg(root)
            .exec();
        return Err(format!("{program}: {error}"));
    }
    let state_path = Path::new(&plan.state_file);
    match action {
        "on" => {
            let (state, report) = hl::linux_on(&plan, &mut host, state)?;
            hl::write_state(state_path, &state)?;
            report.iter().for_each(|l| println!("{l}"));
            println!("state: {}", plan.state_file);
        }
        _ => {
            let Some(state) = state else {
                println!(
                    "no recorded headless state at {}; nothing to restore",
                    plan.state_file
                );
                return Ok(0);
            };
            let (keep, report) = hl::linux_off(&plan, &mut host, &state)?;
            report.iter().for_each(|l| println!("{l}"));
            match keep {
                Some(keep) => hl::write_state(state_path, &keep)?,
                None => println!("archived: {}", hl::archive_state(state_path, &host.now())?),
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_and_logind_properties_parse() {
        let p = properties("Id=greetd.service\nLoadState=loaded\nDescription=a=b\n");
        assert_eq!(p["Id"], "greetd.service");
        assert_eq!(p["Description"], "a=b");
        let ids = session_ids(
            "     c1  967 greetd seat0 tty1 active no -\n      4 1000 mios  -     pts/0 active no -\n",
        );
        assert_eq!(ids, ["c1", "4"]);
        assert!(session_ids("").is_empty());
    }

    #[test]
    fn a_wsl_guest_toggles_its_windows_host_by_default() {
        let merged = json!({"blade": {"headless": {"wsl_platform": "windows"}}});
        assert_eq!(platform_for("auto", true, &merged).unwrap(), "windows");
        assert_eq!(platform_for("auto", false, &merged).unwrap(), "linux");
        assert_eq!(platform_for("linux", true, &merged).unwrap(), "linux");
        let bad = json!({"blade": {"headless": {"wsl_platform": "mac"}}});
        assert!(platform_for("auto", true, &bad).is_err());
    }

    #[test]
    fn only_a_launcher_with_the_marker_is_forwarded_to() {
        let mut binary = b"MZ\x90\x00 some code ".to_vec();
        assert!(!carries_capability(&binary));
        binary.extend_from_slice(hl::CAPABILITY.as_bytes());
        binary.extend_from_slice(b" tail");
        assert!(carries_capability(&binary));
    }

    #[test]
    fn the_vendor_ssot_selector_entry_runs_this_verb() {
        // The vendor tier of this tree only: a host's own layers never decide this test.
        let vendor: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let vendor = serde_json::to_value(vendor).unwrap();
        let entry = hl::lookup(&vendor, "terminal.tuis")
            .and_then(Value::as_array)
            .and_then(|tuis| tuis.iter().find(|t| t["section"] == "options"))
            .cloned()
            .expect("the selector's Options entry");
        let argv: Vec<String> = serde_json::from_value(entry["argv"].clone()).unwrap();
        assert!(argv[0].ends_with("/miosd"), "{argv:?}");
        // The entry's argv is a command this binary accepts.
        use clap::Parser;
        assert!(crate::Cli::try_parse_from(&argv).is_ok(), "{argv:?}");
        assert!(crate::Cli::try_parse_from(["miosd", "headless", "sideways"]).is_err());
        // role-apply's call.
        assert!(crate::Cli::try_parse_from([
            "miosd",
            "boot-target",
            "--role-target",
            "mios-hybrid.target"
        ])
        .is_ok());
        assert!(LinuxPlan::from_ssot(&vendor).is_ok());
    }
}
