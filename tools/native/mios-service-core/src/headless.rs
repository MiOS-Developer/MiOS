// AI-hint: Headless-Blade toggle core shared by mios-launch (Windows Blades) and miosd (Linux Blades): resolve [blade.headless] per platform from the merged SSOT, plan `on` against a live snapshot without ever touching a protected name, record exactly what changed (reading the prototype's state files too), and restore it on `off`. Hosts plug in through the WindowsHost and LinuxHost traits, so every rule is tested without touching a machine.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-launch/src/main.rs, src/mios-rs/miosd/src/headless.rs, usr/libexec/mios/role-apply, tools/native/mios-service-core/tests/headless.rs
// AI-functions: lookup, utc_stamp, archived_path, parse_state, WindowsPlan::from_ssot, LinuxPlan::from_ssot, windows_user_on, windows_user_off, windows_admin_on, windows_admin_off, windows_admin_hint, linux_on, linux_off, linux_boot_target

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Carried by every launcher that understands `--headless`. A WSL guest looks for it in the
/// Windows binary before forwarding, because an older launcher opens a terminal window for any
/// argument it does not know.
pub const CAPABILITY: &str = "mios-headless-toggle:1";

/// The state `on` writes; `off` reads it back and archives it.
pub const MODE_HEADLESS: &str = "headless";

/// `shell_prev` when the per-user session shell was not set before `on` (the prototype's spelling).
pub const SHELL_UNSET: &str = "<unset>";

/// Printed by `on` and `--headless help`: the way back when the tmux-os session shell does not start.
pub const RECOVERY: &str =
    "Recovery, if the tmux-os session shell ever fails to start: Ctrl+Alt+Del -> \
     Task Manager -> Run new task: explorer, then mios-launch --headless off (or the elevated part \
     over SSH, then the user part).";

const TABLE: &str = "blade.headless";

// ---------------------------------------------------------------------------
// SSOT access
// ---------------------------------------------------------------------------

/// A dotted SSOT path ("theme.terminal.profile_name") in the merged document.
pub fn lookup<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(doc, |value, key| value.get(key))
}

fn table<'a>(doc: &'a Value, path: &str) -> Result<&'a Value, String> {
    lookup(doc, path)
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("SSOT [{path}] is missing"))
}

fn printable(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

fn text(t: &Value, path: &str, key: &str) -> Result<String, String> {
    t.get(key)
        .and_then(Value::as_str)
        .filter(|s| printable(s))
        .map(str::to_owned)
        .ok_or_else(|| format!("SSOT {path}.{key} must be a non-empty printable string"))
}

fn number(t: &Value, path: &str, key: &str, max: u64) -> Result<u64, String> {
    t.get(key)
        .and_then(Value::as_u64)
        .filter(|n| *n > 0 && *n <= max)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an integer in 1..={max}"))
}

/// A list of process, service or unit names: non-empty, no whitespace or path separator, unique.
fn names(t: &Value, path: &str, key: &str, allow_empty: bool) -> Result<Vec<String>, String> {
    let list = t
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an array of names"))?;
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let name = item
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && !s
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == '\\')
            })
            .ok_or_else(|| format!("SSOT {path}.{key} holds an invalid name: {item}"))?;
        if out.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return Err(format!("SSOT {path}.{key} names {name} twice"));
        }
        out.push(name.to_owned());
    }
    if out.is_empty() && !allow_empty {
        return Err(format!("SSOT {path}.{key} must not be empty"));
    }
    Ok(out)
}

fn argv(t: &Value, path: &str, key: &str) -> Result<Vec<String>, String> {
    let list = t
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an argv array"))?;
    let out: Vec<String> = list
        .iter()
        .map(|v| v.as_str().filter(|s| printable(s)).map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or_else(|| format!("SSOT {path}.{key} must hold non-empty printable strings"))?;
    if out.is_empty() {
        return Err(format!("SSOT {path}.{key} must not be empty"));
    }
    Ok(out)
}

/// The value a `*_ref` key points at, as text (strings and integers).
fn reference(doc: &Value, t: &Value, path: &str, key: &str) -> Result<String, String> {
    let target = text(t, path, key)?;
    match lookup(doc, &target) {
        Some(Value::String(s)) if !s.chars().any(char::is_control) => Ok(s.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(format!(
            "SSOT {path}.{key} = {target:?} does not name a string or integer key"
        )),
    }
}

/// Windows names compare without case and without an `.exe` suffix.
pub fn windows_name_eq(a: &str, b: &str) -> bool {
    fn bare(s: &str) -> &str {
        match s.len().checked_sub(4) {
            Some(cut)
                if cut > 0 && s.is_char_boundary(cut) && s[cut..].eq_ignore_ascii_case(".exe") =>
            {
                &s[..cut]
            }
            _ => s,
        }
    }
    bare(a).eq_ignore_ascii_case(bare(b))
}

fn listed(list: &[String], name: &str) -> bool {
    list.iter().any(|n| windows_name_eq(n, name))
}

fn refuse_overlap(list: &[String], protected: &[String], what: &str) -> Result<(), String> {
    match list.iter().find(|n| listed(protected, n)) {
        Some(name) => Err(format!(
            "SSOT {TABLE}: {what} names {name}, which is protected; a protected name is never touched"
        )),
        None => Ok(()),
    }
}

fn fill(template: &[String], key: &str, value: &str) -> Vec<String> {
    template.iter().map(|a| a.replace(key, value)).collect()
}

// ---------------------------------------------------------------------------
// Time, state files
// ---------------------------------------------------------------------------

/// `YYYY-MM-DDTHH:MM:SSZ` for seconds since the Unix epoch (proleptic Gregorian, UTC).
pub fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

/// Where `off` moves a state file it has restored: `<path>.restored-<digits of the stamp>`.
pub fn archived_path(path: &str, stamp: &str) -> String {
    let digits: String = stamp
        .chars()
        .filter(char::is_ascii_digit)
        .take(14)
        .collect();
    format!("{path}.restored-{digits}")
}

/// A state file's JSON. Windows PowerShell writes a UTF-8 byte-order mark; it is accepted.
pub fn parse_state<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|e| format!("unreadable headless state: {e}"))
}

/// A state or plan file, or None when it does not exist.
pub fn read_state<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(bytes) => parse_state(&bytes)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Write a state or plan file whole: a temporary beside it, then a rename.
pub fn write_state<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, text + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Move a restored state file aside (see archived_path); returns where it went.
pub fn archive_state(path: &Path, stamp: &str) -> Result<String, String> {
    let to = archived_path(&path.to_string_lossy(), stamp);
    fs::rename(path, &to).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(to)
}

// ---------------------------------------------------------------------------
// Windows Blades
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellPolicy {
    pub process: String,
    pub command: Vec<String>,
    pub tray_class: String,
    pub exit_message: u32,
    pub exit_timeout_ms: u64,
    pub winlogon_key: String,
    pub auto_restart_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Elevate {
    pub port: String,
    pub account: String,
}

/// `[blade.headless.windows]` steam_task_*: per-user logon task reconciling Steam (-silent)
/// when the session shell is tmux-os rather than explorer.exe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamTaskPolicy {
    pub task_path: String,
    pub task_name: String,
    pub delay_s: u64,
    pub process: String,
    pub args: Vec<String>,
    pub run_value: String,
}

impl SteamTaskPolicy {
    pub fn full_task_name(&self) -> String {
        format!(
            "{}\\{}",
            self.task_path.trim_end_matches('\\'),
            self.task_name
        )
    }
}

/// `[blade.headless.windows]`, resolved: every list, path and command the toggle uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsPlan {
    pub launcher: String,
    pub user_state: String,
    pub admin_state: String,
    pub plan: String,
    pub close_processes: Vec<String>,
    pub close_apps: Vec<String>,
    pub services: Vec<String>,
    pub protected_processes: Vec<String>,
    pub protected_services: Vec<String>,
    /// Process name -> what `off` opens again (an AUMID for relaunch_command).
    pub relaunch: BTreeMap<String, String>,
    pub relaunch_command: Vec<String>,
    pub landing: Vec<String>,
    /// The per-user session shell value (HKCU, under shell.winlogon_key) `on` points at the
    /// landing terminal, so a sign-in starts in tmux-os.
    pub session_shell_value: String,
    /// The landing terminal's full path for the session shell, under %LOCALAPPDATA%.
    pub session_shell_terminal: String,
    pub shell: ShellPolicy,
    pub service_timeout_ms: u64,
    pub elevate: Elevate,
    /// Sign-in auto-starts `on` turns off (StartupApproved), in HKCU and HKLM.
    #[serde(default)]
    pub startup: StartupPolicy,
    /// Per-user DWORDs `on` sets (Game Mode, Game Bar).
    #[serde(default)]
    pub user_values: Vec<UserValue>,
    /// Scheduled tasks `on` disables: a full task path or a prefix of one.
    #[serde(default)]
    pub task_prefixes: Vec<String>,
    #[serde(default)]
    pub power: PowerPolicy,
    #[serde(default)]
    pub features: FeaturePolicy,
    #[serde(default)]
    pub steam_task: SteamTaskPolicy,
}

/// One Windows command line from an argv (CommandLineToArgvW rules). The program is always
/// quoted, as Winlogon expects of a shell value.
pub fn command_line(argv: &[String]) -> String {
    fn quote(arg: &str, always: bool) -> String {
        if !always && !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.to_owned();
        }
        let mut out = String::from('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(slashes * 2 + 1));
                    out.push('"');
                    slashes = 0;
                    continue;
                }
                _ => {}
            }
            if c != '\\' {
                out.push_str(&"\\".repeat(slashes));
                slashes = 0;
                out.push(c);
            }
        }
        out.push_str(&"\\".repeat(slashes * 2));
        out.push('"');
        out
    }
    argv.iter()
        .enumerate()
        .map(|(i, a)| quote(a, i == 0))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The session shell `on` sets: the landing command, its terminal by full path.
pub fn session_shell_line(plan: &WindowsPlan, local_app_data: &str) -> String {
    let mut argv = plan.landing.clone();
    argv[0] = format!(
        "{}\\{}",
        local_app_data.trim_end_matches('\\'),
        plan.session_shell_terminal
    );
    command_line(&argv)
}

impl WindowsPlan {
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let path = "blade.headless.windows";
        let t = table(doc, path)?;
        let close_processes = names(t, path, "close_processes", true)?;
        let close_apps = names(t, path, "close_apps", true)?;
        let services = names(t, path, "services", true)?;
        let protected_processes = names(t, path, "protected_processes", false)?;
        let protected_services = names(t, path, "protected_services", false)?;
        refuse_overlap(&close_processes, &protected_processes, "close_processes")?;
        refuse_overlap(&close_apps, &protected_processes, "close_apps")?;
        refuse_overlap(&services, &protected_services, "services")?;
        let startup = StartupPolicy {
            approved_key: text(t, path, "startup_approved_key")?,
            run_keys: string_table(t, path, "startup_run_keys")?,
            disable: names(t, path, "startup_disable", true)?,
        };
        refuse_patterns(&startup.disable, &protected_processes, "startup_disable")?;
        let mut user_values = Vec::new();
        for (i, v) in tables(t, path, "user_values")?.iter().enumerate() {
            let at = format!("{path}.user_values[{i}]");
            user_values.push(UserValue {
                key: text(v, &at, "key")?,
                name: text(v, &at, "name")?,
                value: dword(v, &at, "value")?,
            });
        }
        let task_prefixes = task_paths(t, path, "task_prefixes")?;
        let mut power = PowerPolicy {
            prefer_schemes: guids(t, path, "power_prefer_schemes")?,
            ac: Vec::new(),
        };
        for (i, v) in tables(t, path, "power_ac")?.iter().enumerate() {
            let at = format!("{path}.power_ac[{i}]");
            power.ac.push(PowerSetting {
                subgroup: guid_key(v, &at, "subgroup")?,
                setting: guid_key(v, &at, "setting")?,
                ac: dword(v, &at, "value")?,
            });
        }
        let features = FeaturePolicy {
            apply: bool_key(t, path, "features_apply")?,
            disable: names(t, path, "features_disable", true)?,
        };
        let shell = ShellPolicy {
            process: text(t, path, "shell_process")?,
            command: argv(t, path, "shell_command")?,
            tray_class: text(t, path, "shell_tray_class")?,
            exit_message: u32::try_from(number(
                t,
                path,
                "shell_exit_message",
                u64::from(u32::MAX),
            )?)
            .map_err(|e| e.to_string())?,
            exit_timeout_ms: number(t, path, "shell_exit_timeout_ms", 120_000)?,
            winlogon_key: text(t, path, "winlogon_key")?,
            auto_restart_value: text(t, path, "auto_restart_shell")?,
        };
        if listed(&protected_processes, &shell.process) {
            return Err(format!("SSOT {path}.shell_process is protected"));
        }
        let relaunch_command = argv(t, path, "relaunch_command")?;
        if !relaunch_command.iter().any(|a| a.contains("{target}")) {
            return Err(format!(
                "SSOT {path}.relaunch_command must carry {{target}}"
            ));
        }
        let mut relaunch = BTreeMap::new();
        let refs = t
            .get("relaunch_refs")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("SSOT {path}.relaunch_refs must be a table"))?;
        for (name, target) in refs {
            if !listed(&close_processes, name) && !listed(&close_apps, name) {
                return Err(format!(
                    "SSOT {path}.relaunch_refs names {name}, which `on` never closes"
                ));
            }
            let key = target
                .as_str()
                .ok_or_else(|| format!("SSOT {path}.relaunch_refs.{name} must be an SSOT key"))?;
            let value = match lookup(doc, key) {
                Some(Value::String(s)) => s.clone(),
                _ => {
                    return Err(format!(
                        "SSOT {path}.relaunch_refs.{name} = {key:?} is no string key"
                    ))
                }
            };
            // An empty target ("" = no gaming home) means nothing is reopened for it.
            if printable(&value) {
                relaunch.insert(name.clone(), value);
            }
        }
        let landing_template = argv(t, path, "landing_command")?;
        let profile = reference(doc, t, path, "landing_profile_ref")?;
        let landing = fill(&landing_template, "{profile}", &profile);
        let elevate = Elevate {
            port: reference(doc, t, path, "elevate_port_ref")?,
            account: text(t, path, "elevate_account")?,
        };
        let steam_task_path = text(t, path, "steam_task_path")?;
        if !steam_task_path.starts_with('\\') || steam_task_path.len() <= 1 {
            return Err(format!(
                "SSOT {path}.steam_task_path must be a Windows task folder starting with \\"
            ));
        }
        let steam_task_name = text(t, path, "steam_task_name")?;
        if steam_task_name.contains(['/', '\\']) {
            return Err(format!(
                "SSOT {path}.steam_task_name must not contain path separators"
            ));
        }
        let steam_process = text(t, path, "steam_process")?;
        if steam_process
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == '\\')
        {
            return Err(format!(
                "SSOT {path}.steam_process must be a single process name"
            ));
        }
        if !listed(&protected_processes, &steam_process) {
            return Err(format!(
                "SSOT {TABLE}: steam_process {steam_process} must be listed in protected_processes"
            ));
        }
        let steam_task = SteamTaskPolicy {
            task_path: steam_task_path,
            task_name: steam_task_name,
            delay_s: number(t, path, "steam_task_delay_s", 3600)?,
            process: steam_process,
            args: argv(t, path, "steam_args")?,
            run_value: text(t, path, "steam_run_value")?,
        };
        Ok(Self {
            launcher: text(t, path, "launcher")?,
            user_state: text(t, path, "user_state")?,
            admin_state: text(t, path, "admin_state")?,
            plan: text(t, path, "plan")?,
            close_processes,
            close_apps,
            services,
            protected_processes,
            protected_services,
            relaunch,
            relaunch_command,
            landing,
            session_shell_value: text(t, path, "session_shell_value")?,
            session_shell_terminal: text(t, path, "session_shell_terminal")?,
            shell,
            service_timeout_ms: number(t, path, "service_timeout_ms", 300_000)?,
            elevate,
            startup,
            user_values,
            task_prefixes,
            power,
            features,
            steam_task,
        })
    }

    pub fn closes(&self, name: &str) -> bool {
        listed(&self.close_processes, name) || listed(&self.close_apps, name)
    }

    /// A Run entry `on` disables at sign-in: listed, and never one named for a protected process
    /// (Steam: Remote Play needs it at sign-in).
    pub fn disables_startup(&self, name: &str) -> bool {
        !self.process_protected(name)
            && self
                .startup
                .disable
                .iter()
                .any(|p| pattern_matches(p, name))
    }

    /// A scheduled task `on` disables: its full path starts with a listed path.
    pub fn task_listed(&self, path: &str) -> bool {
        self.task_prefixes
            .iter()
            .any(|p| starts_with_ignore_case(path, p))
    }

    pub fn process_protected(&self, name: &str) -> bool {
        listed(&self.protected_processes, name)
    }

    pub fn relaunch_target(&self, name: &str) -> Option<&String> {
        self.relaunch
            .iter()
            .find(|(n, _)| windows_name_eq(n, name))
            .map(|(_, t)| t)
    }
}

/// What the user part hands the elevated part: the resolved plan and the desktop session it
/// acts on. The elevated account (often a different user) cannot resolve the operator's SSOT.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFile {
    pub plan: WindowsPlan,
    pub session: u32,
    pub user_state: String,
    pub admin_state: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinProcess {
    pub pid: u32,
    pub session: u32,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinService {
    /// "Auto", "Manual", "Disabled", "Boot" or "System" (the WMI StartMode spelling).
    pub start_mode: String,
    pub delayed: bool,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopResult {
    Stopped,
    NotRunning,
    DependentsRunning,
    /// TrustedInstaller-protected (GamingServices): not even an elevated administrator may stop it.
    AccessDenied,
    Failed(String),
}

/// Everything the Windows toggle does to a machine. mios-launch implements it with Win32;
/// tests implement it in memory.
pub trait WindowsHost {
    fn now(&self) -> String;
    /// The desktop session this process runs in (0 = the services session, e.g. over SSH).
    fn session(&self) -> u32;
    fn processes(&self) -> Result<Vec<WinProcess>, String>;
    fn terminate(&mut self, pid: u32) -> Result<(), String>;
    /// The shell's tray window exists in this session.
    fn shell_running(&self, policy: &ShellPolicy) -> bool;
    fn request_shell_exit(&mut self, policy: &ShellPolicy) -> Result<(), String>;
    fn wait_ms(&mut self, ms: u64);
    /// Start a detached program in this session.
    fn run(&mut self, argv: &[String]) -> Result<(), String>;
    fn free_memory_mb(&self) -> Option<i64>;
    fn elevated(&self) -> bool;
    fn service(&self, name: &str) -> Result<Option<WinService>, String>;
    fn stop_service(&mut self, name: &str, timeout_ms: u64) -> StopResult;
    fn set_start_mode(&mut self, name: &str, mode: &str) -> Result<(), String>;
    fn start_service(&mut self, name: &str) -> Result<(), String>;
    fn auto_restart_shell(&self, policy: &ShellPolicy) -> Result<Option<u32>, String>;
    /// None deletes the value (the Windows default applies again).
    fn set_auto_restart_shell(
        &mut self,
        policy: &ShellPolicy,
        value: Option<u32>,
    ) -> Result<(), String>;
    /// %LOCALAPPDATA% of the account this process runs as.
    fn local_app_data(&self) -> Result<String, String>;
    /// The per-user session shell (HKCU, plan.shell.winlogon_key, plan.session_shell_value).
    fn session_shell(&self, plan: &WindowsPlan) -> Result<Option<String>, String>;
    /// None deletes the value: the machine shell (explorer) applies again at the next sign-in.
    fn set_session_shell(&mut self, plan: &WindowsPlan, value: Option<&str>) -> Result<(), String>;
    /// The values of every `policy.run_keys` key in HKLM (`machine`) or HKCU, each with its
    /// StartupApproved bytes (None = no value, so enabled).
    fn startup_entries(
        &self,
        machine: bool,
        policy: &StartupPolicy,
    ) -> Result<Vec<StartupEntry>, String>;
    fn startup_approved(
        &self,
        machine: bool,
        policy: &StartupPolicy,
        kind: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, String>;
    /// None deletes the StartupApproved value (Windows treats the entry as enabled).
    fn set_startup_approved(
        &mut self,
        machine: bool,
        policy: &StartupPolicy,
        kind: &str,
        name: &str,
        value: Option<&[u8]>,
    ) -> Result<(), String>;
    /// A DWORD under HKCU; None = absent.
    fn user_dword(&self, key: &str, name: &str) -> Result<Option<u32>, String>;
    /// None deletes the value.
    fn set_user_dword(&mut self, key: &str, name: &str, value: Option<u32>) -> Result<(), String>;
    /// Every scheduled task by full path.
    fn tasks(&self) -> Result<Vec<WinTask>, String>;
    fn set_task_enabled(&mut self, path: &str, enabled: bool) -> Result<(), String>;
    /// The active power scheme (lower-case GUID).
    fn power_active(&self) -> Result<String, String>;
    fn power_scheme_exists(&self, scheme: &str) -> bool;
    fn power_ac(&self, scheme: &str, subgroup: &str, setting: &str) -> Result<u32, String>;
    fn set_power_ac(
        &mut self,
        scheme: &str,
        subgroup: &str,
        setting: &str,
        value: u32,
    ) -> Result<(), String>;
    fn set_power_active(&mut self, scheme: &str) -> Result<(), String>;
    /// An optional feature's state ("Enabled", "Disabled", "Disable Pending", ...); None = not
    /// on this build.
    fn feature_state(&self, name: &str) -> Result<Option<String>, String>;
    /// Enable or disable a feature without ever restarting; Ok(true) = Windows finishes the
    /// change at the next reboot.
    fn set_feature(&mut self, name: &str, enable: bool) -> Result<bool, String>;
    /// Register or replace a per-user scheduled task from its XML definition.
    fn register_logon_task(&mut self, full_name: &str, xml: &str) -> Result<(), String>;
    /// Remove a per-user scheduled task if present (idempotent when absent).
    fn unregister_logon_task(&mut self, full_name: &str) -> Result<(), String>;
    /// Resolve the Steam executable path from HKCU Run (`run_value`) or Valve registry fallback.
    fn steam_executable(&self, run_value: &str) -> Result<Option<String>, String>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedProcess {
    pub name: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub cmd: String,
    /// True when `off` reopens it.
    #[serde(default)]
    pub relaunch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relaunch_target: Option<String>,
}

/// `%LOCALAPPDATA%\…\headless-user.json`. Every field the prototype wrote reads back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserState {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<u32>,
    #[serde(default)]
    pub closed: Vec<ClosedProcess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_skipped: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explorer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing: Option<String>,
    /// The per-user session shell before `on` (SHELL_UNSET = it was not set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_prev: Option<String>,
    /// The session shell `on` set: the tmux-os landing terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_mb_before: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_mb_after: Option<i64>,
    /// HKCU sign-in auto-starts `on` disabled, with their StartupApproved bytes before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub startup: Vec<StartupRecord>,
    /// HKCU values `on` set, with what they were before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<ValueRecord>,
    /// Per-user logon task registered by `on` (e.g. `\MiOS\mios-headless-steam`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_task: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRecord {
    pub name: String,
    /// The start mode before `on` (WMI spelling).
    pub start_mode: String,
    /// "Running" or "Stopped" before `on`.
    pub state: String,
    #[serde(default)]
    pub delayed: bool,
    /// What `on` did: stopped, not-running, cannot-stop, held-by-dependents, failed: …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The start mode `on` set, when it changed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_mode_set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `%ProgramData%\…\headless-admin.json`. Every field the prototype wrote reads back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminState {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<u32>,
    #[serde(default)]
    pub services: Vec<ServiceRecord>,
    /// AutoRestartShell before `on`; None = the value was absent.
    #[serde(default)]
    pub auto_restart_shell: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_skipped: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// HKLM sign-in auto-starts `on` disabled, with their StartupApproved bytes before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub startup: Vec<StartupRecord>,
    /// Scheduled tasks `on` disabled (each was enabled).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<PowerRecord>,
    /// Optional features `on` disabled (each was enabled).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<FeatureRecord>,
}

pub const RUNNING: &str = "Running";
pub const STOPPED: &str = "Stopped";
const AUTO: &str = "Auto";
const MANUAL: &str = "Manual";
const OUTCOME_CANNOT_STOP: &str = "cannot-stop";
const FEATURE_ENABLED: &str = "Enabled";

/// The StartupApproved bytes Task Manager writes for a disabled entry (here with no timestamp).
pub const STARTUP_DISABLED: [u8; 12] = [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// `[blade.headless.windows]` startup_*: the hive-relative keys and the Run value names to disable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupPolicy {
    /// StartupApproved key; each kind ("Run", "Run32") is a subkey of it.
    pub approved_key: String,
    /// Kind -> its Run key, under the same hive.
    pub run_keys: BTreeMap<String, String>,
    /// Run value names; a trailing `*` matches a prefix.
    pub disable: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserValue {
    pub key: String,
    pub name: String,
    pub value: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerSetting {
    pub subgroup: String,
    pub setting: String,
    pub ac: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPolicy {
    /// The first of these present becomes active; else the active scheme is kept.
    pub prefer_schemes: Vec<String>,
    pub ac: Vec<PowerSetting>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeaturePolicy {
    /// Opt-in: a feature change can need a reboot to finish, and the toggle never reboots.
    pub apply: bool,
    /// In disable order (children first); `off` re-enables in reverse.
    pub disable: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupEntry {
    pub kind: String,
    pub name: String,
    pub approved: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinTask {
    pub path: String,
    /// None = a state this host cannot read (the task is left alone).
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecord {
    pub kind: String,
    pub name: String,
    /// The StartupApproved bytes before `on`, as hex; None = there was no value.
    #[serde(default)]
    pub approved: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueRecord {
    pub key: String,
    pub name: String,
    /// None = the value was absent.
    #[serde(default)]
    pub before: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerValueRecord {
    pub subgroup: String,
    pub setting: String,
    pub before: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerRecord {
    pub active_before: String,
    /// The scheme `on` made active and wrote the values to.
    pub scheme: String,
    pub values: Vec<PowerValueRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureRecord {
    pub name: String,
    /// The state before `on` (always Enabled: only enabled features are disabled).
    pub state: String,
    /// Windows finishes the change at the next reboot (never started by the toggle).
    #[serde(default)]
    pub reboot_pending: bool,
}

/// A name pattern: a trailing `*` matches a prefix, otherwise Windows name equality.
pub fn pattern_matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => starts_with_ignore_case(name, prefix),
        None => windows_name_eq(pattern, name),
    }
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn refuse_patterns(list: &[String], protected: &[String], what: &str) -> Result<(), String> {
    for pattern in list {
        if let Some(p) = protected.iter().find(|p| pattern_matches(pattern, p)) {
            return Err(format!(
                "SSOT {TABLE}: {what} names {pattern}, which matches the protected {p}; a protected name is never touched"
            ));
        }
    }
    Ok(())
}

fn bool_key(t: &Value, path: &str, key: &str) -> Result<bool, String> {
    t.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("SSOT {path}.{key} must be true or false"))
}

fn dword(t: &Value, path: &str, key: &str) -> Result<u32, String> {
    t.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| format!("SSOT {path}.{key} must be an integer in 0..=4294967295"))
}

fn tables<'a>(t: &'a Value, path: &str, key: &str) -> Result<&'a Vec<Value>, String> {
    t.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an array of tables"))
}

fn string_table(t: &Value, path: &str, key: &str) -> Result<BTreeMap<String, String>, String> {
    let table = t
        .get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("SSOT {path}.{key} must be a table"))?;
    let mut out = BTreeMap::new();
    for (k, v) in table {
        let value = v
            .as_str()
            .filter(|s| printable(s))
            .ok_or_else(|| format!("SSOT {path}.{key}.{k} must be text"))?;
        out.insert(k.clone(), value.to_owned());
    }
    if out.is_empty() {
        return Err(format!("SSOT {path}.{key} must not be empty"));
    }
    Ok(out)
}

/// A GUID in its 8-4-4-4-12 text form.
pub fn is_guid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn guid_key(t: &Value, path: &str, key: &str) -> Result<String, String> {
    let g = text(t, path, key)?;
    if !is_guid(&g) {
        return Err(format!("SSOT {path}.{key} must be a GUID"));
    }
    Ok(g.to_ascii_lowercase())
}

fn guids(t: &Value, path: &str, key: &str) -> Result<Vec<String>, String> {
    let list = t
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an array of GUIDs"))?;
    list.iter()
        .map(|v| {
            v.as_str()
                .filter(|s| is_guid(s))
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| format!("SSOT {path}.{key} holds a non-GUID: {v}"))
        })
        .collect()
}

fn task_paths(t: &Value, path: &str, key: &str) -> Result<Vec<String>, String> {
    let list = t
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("SSOT {path}.{key} must be an array of task paths"))?;
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let p = item
            .as_str()
            .filter(|s| printable(s) && s.starts_with('\\') && s.len() > 1)
            .ok_or_else(|| format!("SSOT {path}.{key} holds an invalid task path: {item}"))?;
        if out.iter().any(|o| o.eq_ignore_ascii_case(p)) {
            return Err(format!("SSOT {path}.{key} names {p} twice"));
        }
        out.push(p.to_owned());
    }
    Ok(out)
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err(format!("recorded bytes are not hex: {text}"));
    }
    (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| format!("recorded bytes are not hex: {text}"))
        })
        .collect()
}

/// Whether StartupApproved bytes leave the entry enabled (no value, or an even first byte).
pub fn startup_enabled(approved: Option<&[u8]>) -> bool {
    approved.and_then(|b| b.first()).is_none_or(|b| b & 1 == 0)
}

fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.trim_end_matches('\r').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// `schtasks /Query /FO CSV /NH` rows ("\Path\Name","Next Run Time","Status"). Only the English
/// status words are read; any other spelling (a localized build) is None, so the task is left alone.
pub fn parse_schtasks_csv(text: &str) -> Vec<WinTask> {
    text.lines()
        .filter_map(|line| {
            let fields = csv_fields(line);
            let path = fields.first()?;
            if !path.starts_with('\\') {
                return None;
            }
            let enabled = match fields.get(2).map(String::as_str) {
                Some("Ready" | "Running" | "Queued") => Some(true),
                Some("Disabled") => Some(false),
                _ => None,
            };
            Some(WinTask {
                path: path.clone(),
                enabled,
            })
        })
        .collect()
}

/// The `State : ...` line of `dism /English /Online /Get-FeatureInfo`.
pub fn parse_dism_state(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "State").then(|| value.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
}

fn scope_name(machine: bool) -> &'static str {
    if machine {
        "machine"
    } else {
        "user"
    }
}

/// Disable the listed sign-in auto-starts that are enabled now, recording their bytes. One
/// already recorded (a second `on`) keeps its first record.
fn startup_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    machine: bool,
    records: &mut Vec<StartupRecord>,
    report: &mut Vec<String>,
) {
    if plan.startup.disable.is_empty() {
        return;
    }
    let scope = scope_name(machine);
    let entries = match host.startup_entries(machine, &plan.startup) {
        Ok(entries) => entries,
        Err(e) => {
            report.push(format!("startup ({scope}): {e}; left as it is"));
            return;
        }
    };
    for e in entries {
        if !plan.disables_startup(&e.name)
            || records.iter().any(|r| {
                r.kind.eq_ignore_ascii_case(&e.kind) && r.name.eq_ignore_ascii_case(&e.name)
            })
            || !startup_enabled(e.approved.as_deref())
        {
            continue;
        }
        match host.set_startup_approved(
            machine,
            &plan.startup,
            &e.kind,
            &e.name,
            Some(&STARTUP_DISABLED),
        ) {
            Ok(()) => {
                report.push(format!("startup ({scope} {}): {} disabled", e.kind, e.name));
                records.push(StartupRecord {
                    approved: e.approved.as_deref().map(to_hex),
                    kind: e.kind,
                    name: e.name,
                });
            }
            Err(err) => report.push(format!("startup ({scope} {}): {}: {err}", e.kind, e.name)),
        }
    }
}

/// Put every recorded StartupApproved value back byte for byte (or remove it when there was none).
fn startup_off(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    machine: bool,
    records: &[StartupRecord],
    report: &mut Vec<String>,
) {
    let scope = scope_name(machine);
    for r in records {
        let want = match r.approved.as_deref().map(from_hex).transpose() {
            Ok(want) => want,
            Err(e) => {
                report.push(format!("startup ({scope} {}): {}: {e}", r.kind, r.name));
                continue;
            }
        };
        let line = match host.startup_approved(machine, &plan.startup, &r.kind, &r.name) {
            Ok(cur) if cur == want => "already as recorded".to_owned(),
            Ok(_) => match host.set_startup_approved(
                machine,
                &plan.startup,
                &r.kind,
                &r.name,
                want.as_deref(),
            ) {
                Ok(()) => "restored".to_owned(),
                Err(e) => format!("restore failed: {e}"),
            },
            Err(e) => format!("unreadable: {e}"),
        };
        report.push(format!("startup ({scope} {}): {}: {line}", r.kind, r.name));
    }
}

/// Set the listed HKCU values, recording what each was. A value already recorded is set again
/// without a new record, so a second `on` keeps the first.
fn values_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    records: &mut Vec<ValueRecord>,
    report: &mut Vec<String>,
) {
    for v in &plan.user_values {
        let recorded = records
            .iter()
            .any(|r| r.key.eq_ignore_ascii_case(&v.key) && r.name.eq_ignore_ascii_case(&v.name));
        match host.user_dword(&v.key, &v.name) {
            Ok(cur) if cur == Some(v.value) => {}
            Ok(cur) => match host.set_user_dword(&v.key, &v.name, Some(v.value)) {
                Ok(()) => {
                    report.push(format!("{}\\{} = {}", v.key, v.name, v.value));
                    if !recorded {
                        records.push(ValueRecord {
                            key: v.key.clone(),
                            name: v.name.clone(),
                            before: cur,
                        });
                    }
                }
                Err(e) => report.push(format!("{}\\{}: {e}", v.key, v.name)),
            },
            Err(e) => report.push(format!("{}\\{}: {e}; left as it is", v.key, v.name)),
        }
    }
}

fn values_off(host: &mut impl WindowsHost, records: &[ValueRecord], report: &mut Vec<String>) {
    for r in records {
        let line = match host.set_user_dword(&r.key, &r.name, r.before) {
            Ok(()) => r
                .before
                .map(|v| format!("restored to {v}"))
                .unwrap_or_else(|| "removed (was absent)".into()),
            Err(e) => format!("restore failed: {e}"),
        };
        report.push(format!("{}\\{}: {line}", r.key, r.name));
    }
}

/// Disable the listed scheduled tasks that are enabled now. A task whose state cannot be read is
/// left alone and reported.
fn tasks_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    records: &mut Vec<TaskRecord>,
    report: &mut Vec<String>,
) {
    if plan.task_prefixes.is_empty() {
        return;
    }
    let tasks = match host.tasks() {
        Ok(tasks) => tasks,
        Err(e) => {
            report.push(format!("scheduled tasks: {e}; left as they are"));
            return;
        }
    };
    for t in tasks {
        if !plan.task_listed(&t.path)
            || records.iter().any(|r| r.path.eq_ignore_ascii_case(&t.path))
        {
            continue;
        }
        match t.enabled {
            Some(true) => match host.set_task_enabled(&t.path, false) {
                Ok(()) => {
                    report.push(format!("task {}: disabled", t.path));
                    records.push(TaskRecord { path: t.path });
                }
                Err(e) => report.push(format!("task {}: {e}", t.path)),
            },
            Some(false) => {}
            None => report.push(format!("task {}: state unreadable; left as it is", t.path)),
        }
    }
}

fn tasks_off(host: &mut impl WindowsHost, records: &[TaskRecord], report: &mut Vec<String>) {
    for r in records {
        let line = match host.set_task_enabled(&r.path, true) {
            Ok(()) => "enabled again".to_owned(),
            Err(e) => format!("enable failed: {e}"),
        };
        report.push(format!("task {}: {line}", r.path));
    }
}

/// Make the first preferred scheme present active (else keep the active one) and write the AC
/// values to it. The first `on` records the active scheme and every value it changes; a second
/// `on` re-applies to the recorded scheme and keeps that record.
fn power_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    record: &mut Option<PowerRecord>,
    report: &mut Vec<String>,
) {
    if plan.power.ac.is_empty() {
        return;
    }
    let rec = match record.take() {
        Some(rec) => rec,
        None => {
            let active = match host.power_active() {
                Ok(active) => active,
                Err(e) => {
                    report.push(format!("power: {e}; left as it is"));
                    return;
                }
            };
            let scheme = plan
                .power
                .prefer_schemes
                .iter()
                .find(|s| host.power_scheme_exists(s))
                .cloned()
                .unwrap_or_else(|| active.clone());
            let mut values = Vec::new();
            for s in &plan.power.ac {
                match host.power_ac(&scheme, &s.subgroup, &s.setting) {
                    Ok(before) => values.push(PowerValueRecord {
                        subgroup: s.subgroup.clone(),
                        setting: s.setting.clone(),
                        before,
                    }),
                    Err(e) => report.push(format!(
                        "power {}/{}: {e}; left as it is",
                        s.subgroup, s.setting
                    )),
                }
            }
            PowerRecord {
                active_before: active,
                scheme,
                values,
            }
        }
    };
    let mut set = 0;
    for s in &plan.power.ac {
        let recorded = rec.values.iter().any(|v| {
            v.subgroup.eq_ignore_ascii_case(&s.subgroup)
                && v.setting.eq_ignore_ascii_case(&s.setting)
        });
        if !recorded {
            continue;
        }
        match host.set_power_ac(&rec.scheme, &s.subgroup, &s.setting, s.ac) {
            Ok(()) => set += 1,
            Err(e) => report.push(format!("power {}/{}: {e}", s.subgroup, s.setting)),
        }
    }
    match host.set_power_active(&rec.scheme) {
        Ok(()) => report.push(format!(
            "power: scheme {} active (was {}), {set} AC value(s) set",
            rec.scheme, rec.active_before
        )),
        Err(e) => report.push(format!("power: activating {}: {e}", rec.scheme)),
    }
    *record = Some(rec);
}

fn power_off(host: &mut impl WindowsHost, record: Option<&PowerRecord>, report: &mut Vec<String>) {
    let Some(rec) = record else {
        return;
    };
    for v in &rec.values {
        if let Err(e) = host.set_power_ac(&rec.scheme, &v.subgroup, &v.setting, v.before) {
            report.push(format!(
                "power {}/{}: restore failed: {e}",
                v.subgroup, v.setting
            ));
        }
    }
    match host.set_power_active(&rec.active_before) {
        Ok(()) => report.push(format!(
            "power: {} value(s) restored, scheme {} active again",
            rec.values.len(),
            rec.active_before
        )),
        Err(e) => report.push(format!("power: activating {}: {e}", rec.active_before)),
    }
}

/// Disable the listed optional features that are enabled, only when features_apply opts in:
/// a feature change can need a reboot to finish, and the toggle never reboots.
fn features_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    records: &mut Vec<FeatureRecord>,
    report: &mut Vec<String>,
) {
    if plan.features.disable.is_empty() {
        return;
    }
    if !plan.features.apply {
        report.push(
            "optional features: untouched (features_apply = false; a feature change can need a reboot to finish)"
                .into(),
        );
        return;
    }
    for name in &plan.features.disable {
        if records.iter().any(|r| windows_name_eq(&r.name, name)) {
            continue;
        }
        match host.feature_state(name) {
            Ok(None) => report.push(format!("feature {name}: not on this build")),
            Ok(Some(state)) if state == FEATURE_ENABLED => match host.set_feature(name, false) {
                Ok(reboot) => {
                    report.push(format!(
                        "feature {name}: disabled{}",
                        if reboot {
                            " (finishes at the next reboot; the toggle never reboots)"
                        } else {
                            ""
                        }
                    ));
                    records.push(FeatureRecord {
                        name: name.clone(),
                        state: state.clone(),
                        reboot_pending: reboot,
                    });
                }
                Err(e) => report.push(format!("feature {name}: {e}")),
            },
            Ok(Some(state)) => report.push(format!("feature {name}: {state}; left as it is")),
            Err(e) => report.push(format!("feature {name}: {e}; left as it is")),
        }
    }
}

/// Re-enable what `on` disabled, parents first (the reverse of the disable order).
fn features_off(host: &mut impl WindowsHost, records: &[FeatureRecord], report: &mut Vec<String>) {
    for r in records.iter().rev() {
        if r.state != FEATURE_ENABLED {
            continue;
        }
        let line = match host.feature_state(&r.name) {
            Ok(Some(state)) if state == FEATURE_ENABLED => "already enabled".to_owned(),
            Ok(_) => match host.set_feature(&r.name, true) {
                Ok(true) => "enabled again (finishes at the next reboot; the toggle never reboots)"
                    .to_owned(),
                Ok(false) => "enabled again".to_owned(),
                Err(e) => format!("enable failed: {e}"),
            },
            Err(e) => format!("unreadable: {e}"),
        };
        report.push(format!("feature {}: {line}", r.name));
    }
}

fn shell_wait(plan: &WindowsPlan, host: &mut impl WindowsHost, want_running: bool) -> bool {
    let step = (plan.shell.exit_timeout_ms / 16).max(1);
    let mut waited = 0;
    while host.shell_running(&plan.shell) != want_running {
        if waited >= plan.shell.exit_timeout_ms {
            return false;
        }
        host.wait_ms(step);
        waited += step;
    }
    true
}

/// User part of `on`: close the listed processes and apps of this desktop session (never a
/// protected one), ask the shell to exit the way the taskbar's "Exit Explorer" does, and open
/// the landing terminal. `existing` is a still-recorded `on`: its first record wins.
pub fn windows_user_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    existing: Option<UserState>,
    landing: bool,
) -> Result<(UserState, Vec<String>), String> {
    let session = host.session();
    if session == 0 {
        return Err(
            "the user part acts on a signed-in desktop session; this process runs in \
                    session 0 (a service or SSH logon). Run it inside the desktop session \
                    (MiOS desktop control or the MiOS-WIN terminal); only the elevated part \
                    (--admin) runs over SSH"
                .into(),
        );
    }
    let mut report = Vec::new();
    let mut state = match existing.filter(|s| s.mode == MODE_HEADLESS) {
        Some(state) => {
            report.push(format!(
                "already headless since {}; adding to that record",
                state.at
            ));
            state
        }
        None => UserState {
            mode: MODE_HEADLESS.into(),
            at: host.now(),
            session: Some(session),
            free_mb_before: host.free_memory_mb(),
            ..UserState::default()
        },
    };
    for p in host
        .processes()?
        .into_iter()
        .filter(|p| p.session == session)
    {
        if plan.process_protected(&p.name) {
            if plan.closes(&p.name) && !listed(&state.protected_skipped, &p.name) {
                state.protected_skipped.push(p.name.clone());
            }
            continue;
        }
        if !plan.closes(&p.name) {
            continue;
        }
        match host.terminate(p.pid) {
            Ok(()) => {
                let target = plan.relaunch_target(&p.name).cloned();
                report.push(format!("closed {} ({})", p.name, p.pid));
                state.closed.push(ClosedProcess {
                    name: p.name,
                    pid: p.pid,
                    cmd: p.path,
                    relaunch: target.is_some(),
                    relaunch_target: target,
                });
            }
            Err(e) => report.push(format!("could not close {} ({}): {e}", p.name, p.pid)),
        }
    }
    startup_on(plan, host, false, &mut state.startup, &mut report);
    values_on(plan, host, &mut state.values, &mut report);
    let explorer = if !host.shell_running(&plan.shell) {
        "absent"
    } else {
        host.request_shell_exit(&plan.shell)?;
        if shell_wait(plan, host, false) {
            "exited"
        } else {
            // A locked session ignores the exit request; the elevated part stops the shell.
            "still-running"
        }
    };
    report.push(format!("shell: {explorer}"));
    state.explorer = Some(explorer.into());
    if landing {
        host.run(&plan.landing)?;
        report.push(format!("landing: {}", plan.landing.join(" ")));
        state.landing = Some(plan.landing.join(" "));
    }
    // The tmux-os session type: the next sign-in starts the landing terminal instead of the desktop.
    let local_app_data = host.local_app_data()?;
    let line = session_shell_line(plan, &local_app_data);
    let current = host.session_shell(plan)?;
    if state.shell_prev.is_none() {
        state.shell_prev = Some(match current.as_deref() {
            // Ours already (set by hand or a lost record): what it replaced was the default shell.
            Some(v) if v == line => SHELL_UNSET.into(),
            Some(v) => v.to_owned(),
            None => SHELL_UNSET.into(),
        });
    }
    if current.as_deref() != Some(line.as_str()) {
        host.set_session_shell(plan, Some(&line))?;
    }
    report.push(format!(
        "session shell: {line} (was {})",
        state.shell_prev.as_deref().unwrap_or(SHELL_UNSET)
    ));
    if !plan.steam_task.task_name.is_empty() {
        let launcher_exe = format!(
            "{}\\{}",
            local_app_data.trim_end_matches('\\'),
            plan.launcher
        );
        let task_full = plan.steam_task.full_task_name();
        let xml = steam_logon_task_xml(plan, &launcher_exe);
        host.register_logon_task(&task_full, &xml)?;
        state.steam_task = Some(task_full.clone());
        report.push(format!(
            "steam logon task: {task_full} registered (delay {}s)",
            plan.steam_task.delay_s
        ));
    }
    report.push(RECOVERY.into());
    state.shell = Some(line);
    state.free_mb_after = host.free_memory_mb();
    Ok((state, report))
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Windows Task Scheduler XML for the per-user Steam logon reconciler (`PT{delay_s}S`, LeastPrivilege).
pub fn steam_logon_task_xml(plan: &WindowsPlan, launcher_exe: &str) -> String {
    let delay = plan.steam_task.delay_s;
    let cmd = xml_escape(launcher_exe);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
         \x20 <RegistrationInfo>\n\
         \x20   <Description>MiOS headless Steam Remote Play reconciler</Description>\n\
         \x20 </RegistrationInfo>\n\
         \x20 <Triggers>\n\
         \x20   <LogonTrigger>\n\
         \x20     <Enabled>true</Enabled>\n\
         \x20     <Delay>PT{delay}S</Delay>\n\
         \x20   </LogonTrigger>\n\
         \x20 </Triggers>\n\
         \x20 <Principals>\n\
         \x20   <Principal id=\"Author\">\n\
         \x20     <LogonType>InteractiveToken</LogonType>\n\
         \x20     <RunLevel>LeastPrivilege</RunLevel>\n\
         \x20   </Principal>\n\
         \x20 </Principals>\n\
         \x20 <Settings>\n\
         \x20   <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
         \x20   <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
         \x20   <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
         \x20   <AllowHardTerminate>true</AllowHardTerminate>\n\
         \x20   <StartWhenAvailable>true</StartWhenAvailable>\n\
         \x20   <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n\
         \x20   <AllowStartOnDemand>true</AllowStartOnDemand>\n\
         \x20   <Enabled>true</Enabled>\n\
         \x20   <Hidden>false</Hidden>\n\
         \x20   <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>\n\
         \x20 </Settings>\n\
         \x20 <Actions Context=\"Author\">\n\
         \x20   <Exec>\n\
         \x20     <Command>{cmd}</Command>\n\
         \x20     <Arguments>--headless steam-reconcile</Arguments>\n\
         \x20   </Exec>\n\
         \x20 </Actions>\n\
         </Task>\n"
    )
}

/// Extract the executable path from a Windows Run command line (`"C:\...\steam.exe" -silent` or unquoted).
pub fn extract_executable_path(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        return (!exe.is_empty()).then(|| exe.to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let after = idx + 4;
        if trimmed
            .as_bytes()
            .get(after)
            .is_none_or(|b| b.is_ascii_whitespace())
        {
            return Some(trimmed[..after].to_owned());
        }
    }
    trimmed.split_whitespace().next().map(str::to_owned)
}

fn shell_is_explorer(plan: &WindowsPlan, shell: Option<&str>) -> bool {
    let Some(raw) = shell.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let token = extract_executable_path(raw).unwrap_or_else(|| raw.to_owned());
    let base = token.rsplit(['\\', '/']).next().unwrap_or(&token);
    windows_name_eq(base, &plan.shell.process)
}

/// Logon reconciler for `\MiOS\mios-headless-steam`: starts Steam (`-silent`) when the session
/// shell is not explorer and Steam is not already running in this session.
pub fn windows_steam_reconcile(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
) -> Result<String, String> {
    if !plan.process_protected(&plan.steam_task.process) {
        return Err(format!(
            "SSOT {TABLE}: steam_process {} is not in protected_processes",
            plan.steam_task.process
        ));
    }
    let shell = host.session_shell(plan)?;
    if shell_is_explorer(plan, shell.as_deref()) {
        return Ok(format!(
            "steam reconcile: skipped (session shell is {})",
            plan.shell.process
        ));
    }
    let session = host.session();
    if host
        .processes()?
        .iter()
        .any(|p| p.session == session && windows_name_eq(&p.name, &plan.steam_task.process))
    {
        return Ok(format!(
            "steam reconcile: skipped ({} already running)",
            plan.steam_task.process
        ));
    }
    let Some(exe) = host.steam_executable(&plan.steam_task.run_value)? else {
        return Ok(format!(
            "steam reconcile: skipped ({} executable not registered)",
            plan.steam_task.run_value
        ));
    };
    let mut argv = vec![exe.clone()];
    argv.extend(plan.steam_task.args.iter().cloned());
    host.run(&argv)?;
    Ok(format!(
        "steam reconcile: launched {} {}",
        exe,
        plan.steam_task.args.join(" ")
    ))
}

/// Put the per-user session shell back: the recorded value, or none when it was unset. Without a
/// record, a session shell that is exactly the tmux-os line is removed; any other is left alone.
fn restore_session_shell(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    state: Option<&UserState>,
) -> Result<String, String> {
    let line = session_shell_line(plan, &host.local_app_data()?);
    let current = host.session_shell(plan)?;
    let want = match state.and_then(|s| s.shell_prev.as_deref()) {
        Some(SHELL_UNSET) => None,
        Some(prev) => Some(prev.to_owned()),
        None if current.as_deref() == Some(line.as_str()) => None,
        None => {
            return Ok("session shell: left as it is (no record, not the tmux-os shell)".into())
        }
    };
    if current == want {
        return Ok("session shell: already as recorded".into());
    }
    host.set_session_shell(plan, want.as_deref())?;
    Ok(format!(
        "session shell: {}",
        want.map(|v| format!("restored to {v}"))
            .unwrap_or_else(|| "removed (the desktop shell starts at sign-in again)".into())
    ))
}

/// User part of `off`: start the shell when it is not running, then reopen what `on` closed and
/// the SSOT says to reopen (the Xbox gaming home). Reads the prototype's state too.
pub fn windows_user_off(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    state: Option<&UserState>,
) -> Result<Vec<String>, String> {
    // First: explorer started while another program is the session shell opens only a folder window.
    let mut report = vec![restore_session_shell(plan, host, state)?];
    let task_full = state
        .and_then(|s| s.steam_task.as_deref())
        .map(str::to_owned)
        .unwrap_or_else(|| plan.steam_task.full_task_name());
    if !task_full.is_empty() && task_full != "\\" {
        match host.unregister_logon_task(&task_full) {
            Ok(()) => report.push(format!("steam logon task: {task_full} removed")),
            Err(e) => report.push(format!("steam logon task: {task_full}: {e}")),
        }
    }
    if host.shell_running(&plan.shell) {
        report.push("shell: already running".into());
    } else {
        host.run(&plan.shell.command)?;
        let up = shell_wait(plan, host, true);
        report.push(format!(
            "shell: started{}",
            if up {
                ""
            } else {
                " (its taskbar has not appeared yet)"
            }
        ));
    }
    let Some(state) = state else {
        report.push("no recorded user state; nothing else to reopen".into());
        return Ok(report);
    };
    startup_off(plan, host, false, &state.startup, &mut report);
    values_off(host, &state.values, &mut report);
    let mut opened: Vec<String> = Vec::new();
    let mut left: Vec<String> = Vec::new();
    for c in &state.closed {
        let target = c
            .relaunch_target
            .clone()
            .or_else(|| plan.relaunch_target(&c.name).cloned());
        match target {
            Some(target) if !opened.contains(&target) => {
                host.run(&fill(&plan.relaunch_command, "{target}", &target))?;
                report.push(format!("reopened {target} (closed: {})", c.name));
                opened.push(target);
            }
            Some(_) => {}
            None => {
                if !left.contains(&c.name) {
                    left.push(c.name.clone());
                }
            }
        }
    }
    if !left.is_empty() {
        report.push(format!(
            "closed and not reopened (they come back on demand or by hand): {}",
            left.join(", ")
        ));
    }
    Ok(report)
}

fn elevated_or_hint(host: &impl WindowsHost) -> Result<(), String> {
    if host.elevated() {
        Ok(())
    } else {
        Err("the --admin part needs an elevated administrator token (see `--headless help`)".into())
    }
}

/// Elevated part of `on`: stop the listed services (dependents first, by retrying until no
/// stop makes progress), set the Automatic ones Manual, record what each one was, set
/// AutoRestartShell to 0 so Winlogon never respawns the shell, then stop the shell in the
/// operator's desktop session. A protected or TrustedInstaller-protected service is recorded,
/// never forced.
pub fn windows_admin_on(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    existing: Option<AdminState>,
    session: u32,
) -> Result<(AdminState, Vec<String>), String> {
    elevated_or_hint(host)?;
    let mut report = Vec::new();
    let mut state = match existing.filter(|s| s.mode == MODE_HEADLESS) {
        Some(state) => {
            report.push(format!(
                "already headless since {}; adding to that record",
                state.at
            ));
            state
        }
        None => {
            let ars = host.auto_restart_shell(&plan.shell)?;
            AdminState {
                mode: MODE_HEADLESS.into(),
                at: host.now(),
                session: Some(session),
                auto_restart_shell: ars,
                ..AdminState::default()
            }
        }
    };
    for name in &plan.services {
        if listed(&plan.protected_services, name) {
            if !listed(&state.protected_skipped, name) {
                state.protected_skipped.push(name.clone());
            }
            continue;
        }
        if state
            .services
            .iter()
            .any(|r| windows_name_eq(&r.name, name))
        {
            continue;
        }
        match host.service(name)? {
            Some(svc) => state.services.push(ServiceRecord {
                name: name.clone(),
                start_mode: svc.start_mode,
                state: if svc.running { RUNNING } else { STOPPED }.into(),
                delayed: svc.delayed,
                ..ServiceRecord::default()
            }),
            None => {
                if !listed(&state.absent, name) {
                    state.absent.push(name.clone());
                }
            }
        }
    }
    // Stop: a service whose dependents still run is retried after the rest.
    let mut pending: Vec<usize> = Vec::new();
    for (i, r) in state.services.iter_mut().enumerate() {
        if listed(&plan.protected_services, &r.name)
            || r.outcome.as_deref() == Some(OUTCOME_CANNOT_STOP)
        {
            continue;
        }
        match host.service(&r.name)? {
            Some(cur) if cur.running => pending.push(i),
            Some(_) => {
                if r.outcome.is_none() {
                    r.outcome = Some("not-running".into());
                }
            }
            None => r.note = Some("gone".into()),
        }
    }
    loop {
        let mut progressed = false;
        let mut still = Vec::new();
        for i in pending {
            let r = &mut state.services[i];
            match host.stop_service(&r.name, plan.service_timeout_ms) {
                StopResult::Stopped => {
                    r.outcome = Some("stopped".into());
                    progressed = true;
                }
                StopResult::NotRunning => {
                    r.outcome = Some("not-running".into());
                    progressed = true;
                }
                StopResult::AccessDenied => {
                    r.outcome = Some(OUTCOME_CANNOT_STOP.into());
                    r.note = Some(
                        "access denied even elevated (TrustedInstaller-protected); left as it was"
                            .into(),
                    );
                    progressed = true;
                }
                StopResult::Failed(e) => {
                    r.outcome = Some(format!("failed: {e}"));
                    progressed = true;
                }
                StopResult::DependentsRunning => still.push(i),
            }
        }
        pending = still;
        if pending.is_empty() || !progressed {
            break;
        }
    }
    for i in pending {
        state.services[i].outcome = Some("held-by-dependents".into());
    }
    for r in state.services.iter_mut() {
        let stopped = matches!(r.outcome.as_deref(), Some("stopped") | Some("not-running"));
        if r.start_mode != AUTO || !stopped || r.start_mode_set.is_some() {
            continue;
        }
        match host.set_start_mode(&r.name, MANUAL) {
            Ok(()) => r.start_mode_set = Some(MANUAL.into()),
            Err(e) => r.note = Some(format!("start mode left {}: {e}", r.start_mode)),
        }
    }
    for r in &state.services {
        report.push(format!(
            "{}: {} ({} {}{})",
            r.name,
            r.outcome.as_deref().unwrap_or("recorded"),
            r.start_mode,
            r.state,
            r.start_mode_set
                .as_deref()
                .map(|m| format!(" -> {m}"))
                .unwrap_or_default()
        ));
    }
    if !state.absent.is_empty() {
        report.push(format!("not installed: {}", state.absent.join(", ")));
    }
    if !state.protected_skipped.is_empty() {
        report.push(format!(
            "protected, untouched: {}",
            state.protected_skipped.join(", ")
        ));
    }
    startup_on(plan, host, true, &mut state.startup, &mut report);
    tasks_on(plan, host, &mut state.tasks, &mut report);
    power_on(plan, host, &mut state.power, &mut report);
    features_on(plan, host, &mut state.features, &mut report);
    host.set_auto_restart_shell(&plan.shell, Some(0))?;
    report.push(format!(
        "{} = 0 (was {})",
        plan.shell.auto_restart_value,
        state
            .auto_restart_shell
            .map(|v| v.to_string())
            .unwrap_or_else(|| "absent".into())
    ));
    let mut stopped = 0;
    for p in host.processes()? {
        if p.session == session && windows_name_eq(&p.name, &plan.shell.process) {
            host.terminate(p.pid)?;
            stopped += 1;
        }
    }
    let shell = if stopped > 0 { "stopped" } else { "absent" };
    report.push(format!("shell in session {session}: {shell}"));
    state.shell = Some(shell.into());
    Ok((state, report))
}

/// Elevated part of `off`: put every recorded service back to its recorded start mode and
/// running state (a service `on` could not touch is left alone), then restore AutoRestartShell.
/// The shell itself is started by the user part, in the operator's session.
pub fn windows_admin_off(
    plan: &WindowsPlan,
    host: &mut impl WindowsHost,
    state: &AdminState,
) -> Result<Vec<String>, String> {
    elevated_or_hint(host)?;
    let mut report = Vec::new();
    for r in &state.services {
        if r.outcome.as_deref() == Some(OUTCOME_CANNOT_STOP) {
            report.push(format!("{}: untouched by on; left as it is", r.name));
            continue;
        }
        let Some(cur) = host.service(&r.name)? else {
            report.push(format!("{}: no longer installed", r.name));
            continue;
        };
        let mut did = Vec::new();
        if cur.start_mode != r.start_mode {
            match host.set_start_mode(&r.name, &r.start_mode) {
                Ok(()) => did.push(format!("start mode {}", r.start_mode)),
                Err(e) => did.push(format!("start mode left {}: {e}", cur.start_mode)),
            }
        }
        if r.state == RUNNING && !cur.running {
            match host.start_service(&r.name) {
                Ok(()) => did.push("started".into()),
                Err(e) => did.push(format!("start failed: {e}")),
            }
        }
        report.push(format!(
            "{}: {}",
            r.name,
            if did.is_empty() {
                "already as recorded".into()
            } else {
                did.join(", ")
            }
        ));
    }
    startup_off(plan, host, true, &state.startup, &mut report);
    tasks_off(host, &state.tasks, &mut report);
    power_off(host, state.power.as_ref(), &mut report);
    features_off(host, &state.features, &mut report);
    host.set_auto_restart_shell(&plan.shell, state.auto_restart_shell)?;
    report.push(format!(
        "{} restored ({})",
        plan.shell.auto_restart_value,
        state
            .auto_restart_shell
            .map(|v| v.to_string())
            .unwrap_or_else(|| "absent".into())
    ));
    Ok(report)
}

/// How the elevated part is reached on a Windows Blade, for `--headless help` and the hint
/// `on`/`off`/`plan` print: Windows OpenSSH as an administrator, by tailnet name or address.
pub fn windows_admin_hint(
    plan: &WindowsPlan,
    engine: &str,
    launcher: &str,
    plan_file: &str,
    action: &str,
) -> String {
    format!(
        "Elevated part: as an administrator over Windows OpenSSH, by this host's tailnet name or IP:\n  \
         ssh -p {port} {account}@<tailnet name or IP> {engine} -NoLogo -NoProfile -Command \
         \"& '{launcher}' --headless {action} --admin --plan '{plan_file}' | Out-Host\"\n\
         Never 127.0.0.1 or ::1 (wslrelay hands that port to the WSL guest's sshd) and never port 22 \
         (a portproxy into the guest, which has no administrator).",
        port = plan.elevate.port,
        account = plan.elevate.account,
    )
}

// ---------------------------------------------------------------------------
// Linux Blades
// ---------------------------------------------------------------------------

/// `[blade.headless.linux]`, resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxPlan {
    pub state_file: String,
    pub headless_target: String,
    pub display_manager: String,
    pub greeter_class: String,
    pub user_class: String,
    pub graphical_session_types: Vec<String>,
    pub live_session_states: Vec<String>,
    pub console_unit: String,
    pub console_tty: String,
    pub protected_units: Vec<String>,
    pub elevate: Vec<String>,
}

impl LinuxPlan {
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let path = "blade.headless.linux";
        let t = table(doc, path)?;
        let vt = reference(doc, t, path, "console_vt_ref")?;
        if vt.is_empty() || !vt.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("SSOT {path}.console_vt_ref must name a VT number"));
        }
        let plan = Self {
            state_file: text(t, path, "state_file")?,
            headless_target: text(t, path, "headless_target")?,
            display_manager: text(t, path, "display_manager")?,
            greeter_class: text(t, path, "greeter_class")?,
            user_class: text(t, path, "user_class")?,
            graphical_session_types: names(t, path, "graphical_session_types", false)?,
            live_session_states: names(t, path, "live_session_states", false)?,
            console_unit: text(t, path, "console_unit")?.replace("{vt}", &vt),
            console_tty: text(t, path, "console_tty")?.replace("{vt}", &vt),
            protected_units: names(t, path, "protected_units", false)?,
            elevate: argv(t, path, "elevate")?,
        };
        if !plan.state_file.starts_with('/') {
            return Err(format!("SSOT {path}.state_file must be absolute"));
        }
        for (key, unit) in [
            ("headless_target", &plan.headless_target),
            ("display_manager", &plan.display_manager),
            ("console_unit", &plan.console_unit),
        ] {
            if plan.unit_protected(unit) {
                return Err(format!("SSOT {path}.{key} = {unit} is protected"));
            }
        }
        Ok(plan)
    }

    pub fn unit_protected(&self, unit: &str) -> bool {
        self.protected_units.iter().any(|u| u == unit)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSession {
    pub id: String,
    pub user: String,
    pub class: String,
    /// logind Type: tty, wayland, x11, mir, unspecified.
    pub kind: String,
    pub state: String,
    pub tty: String,
    pub remote: bool,
}

/// Everything the Linux toggle does to a machine. miosd implements it with systemctl and
/// loginctl; tests implement it in memory.
pub trait LinuxHost {
    fn now(&self) -> String;
    fn default_target(&self) -> Result<String, String>;
    fn set_default_target(&mut self, target: &str) -> Result<(), String>;
    /// The unit an alias resolves to, or None when it is not installed.
    fn unit_id(&self, unit: &str) -> Result<Option<String>, String>;
    fn active(&self, unit: &str) -> Result<bool, String>;
    fn start(&mut self, unit: &str) -> Result<(), String>;
    fn stop(&mut self, unit: &str) -> Result<(), String>;
    fn sessions(&self) -> Result<Vec<LoginSession>, String>;
}

/// `[blade.headless.linux].state_file`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxState {
    pub mode: String,
    pub at: String,
    pub previous_default: String,
    #[serde(default)]
    pub default_set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_manager: Option<String>,
    #[serde(default)]
    pub display_manager_active: bool,
    #[serde(default)]
    pub display_manager_stopped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_started: Option<String>,
}

fn live(plan: &LinuxPlan, s: &LoginSession) -> bool {
    plan.live_session_states.iter().any(|st| st == &s.state)
}

/// Logged-in graphical sessions: stopping the display manager could end them, so `on` keeps them.
fn graphical_sessions(plan: &LinuxPlan, sessions: &[LoginSession]) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| {
            s.class == plan.user_class
                && plan.graphical_session_types.iter().any(|t| t == &s.kind)
                && live(plan, s)
        })
        .map(|s| format!("{} ({} {} {})", s.id, s.user, s.kind, s.state))
        .collect()
}

/// Logged-in sessions on the console VT: starting the display manager there would end them.
fn console_sessions(plan: &LinuxPlan, sessions: &[LoginSession]) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| s.class == plan.user_class && s.tty == plan.console_tty && live(plan, s))
        .map(|s| format!("{} ({} on {})", s.id, s.user, s.tty))
        .collect()
}

/// `on`: hold the boot default at the headless target, and when no graphical session is logged
/// in, stop the idle display manager (only its greeter ends) and start the console login on its
/// VT, whose login lands in the tmux-os global selector ([terminal.startup].auto_attach). A
/// logged-in graphical session is kept: the switch then waits for the next boot, and `on` says so.
pub fn linux_on(
    plan: &LinuxPlan,
    host: &mut impl LinuxHost,
    existing: Option<LinuxState>,
) -> Result<(LinuxState, Vec<String>), String> {
    let mut report = Vec::new();
    let mut state = match existing.filter(|s| s.mode == MODE_HEADLESS) {
        Some(state) => {
            report.push(format!("already headless since {}; re-checking", state.at));
            state
        }
        None => LinuxState {
            mode: MODE_HEADLESS.into(),
            at: host.now(),
            previous_default: host.default_target()?,
            ..LinuxState::default()
        },
    };
    let current = host.default_target()?;
    if current != plan.headless_target {
        host.set_default_target(&plan.headless_target)?;
        state.default_set = true;
        report.push(format!(
            "boot default: {} (was {current})",
            plan.headless_target
        ));
    } else {
        report.push(format!("boot default: {} already", plan.headless_target));
    }
    let dm = host.unit_id(&plan.display_manager)?;
    if state.display_manager.is_none() {
        state.display_manager = dm.clone();
    }
    if let Some(dm) = dm.as_deref() {
        if plan.unit_protected(dm) {
            return Err(format!(
                "{} resolves to {dm}, which is protected",
                plan.display_manager
            ));
        }
        let active = host.active(dm)?;
        if active && !state.display_manager_stopped {
            state.display_manager_active = true;
        }
        if active {
            let kept = graphical_sessions(plan, &host.sessions()?);
            if !kept.is_empty() {
                report.push(format!(
                    "kept {} logged-in graphical session(s): {}; {dm} keeps serving them, and the \
                     Blade boots headless from the next boot. Run `on` again once they end to go \
                     headless now",
                    kept.len(),
                    kept.join(", ")
                ));
                state.kept_sessions = kept;
                return Ok((state, report));
            }
            host.stop(dm)?;
            state.display_manager_stopped = true;
            state.kept_sessions.clear();
            report.push(format!(
                "stopped the idle {dm} (its greeter only; no logged-in session)"
            ));
        } else {
            report.push(format!("{dm} is not running"));
        }
    } else {
        report.push(format!("no {} is installed", plan.display_manager));
    }
    if host.unit_id(&plan.console_unit)?.is_some() && !host.active(&plan.console_unit)? {
        host.start(&plan.console_unit)?;
        state.console_started = Some(plan.console_unit.clone());
        report.push(format!(
            "console: {} on {} (its login opens the tmux-os global selector)",
            plan.console_unit, plan.console_tty
        ));
    }
    Ok((state, report))
}

/// `off`: restore the recorded boot default and, when `on` stopped the display manager, start
/// it again. A login on the console VT is never ended for it: the state is then kept, and `off`
/// says how the greeter comes back. Returns the state still to keep (None = fully restored).
pub fn linux_off(
    plan: &LinuxPlan,
    host: &mut impl LinuxHost,
    state: &LinuxState,
) -> Result<(Option<LinuxState>, Vec<String>), String> {
    let mut report = Vec::new();
    let mut keep = state.clone();
    let current = host.default_target()?;
    if keep.default_set && current == plan.headless_target && state.previous_default != current {
        host.set_default_target(&state.previous_default)?;
        report.push(format!(
            "boot default: {} (restored)",
            state.previous_default
        ));
    } else {
        report.push(format!("boot default: {current} (left as is)"));
    }
    keep.default_set = false;
    if let (true, Some(dm)) = (
        state.display_manager_stopped,
        state.display_manager.as_deref(),
    ) {
        if host.active(dm)? {
            report.push(format!("{dm} is already running"));
        } else {
            let busy = console_sessions(plan, &host.sessions()?);
            if !busy.is_empty() {
                report.push(format!(
                    "{dm} not started: logged-in console session(s) {} hold {}; it returns at the \
                     next boot, or run `off` again after logging out",
                    busy.join(", "),
                    plan.console_tty
                ));
                return Ok((Some(keep), report));
            }
            host.start(dm)?;
            report.push(format!("started {dm}"));
        }
        if let Some(console) = state.console_started.as_deref() {
            if host.active(console)? {
                host.stop(console)?;
                report.push(format!("stopped {console}, which `on` started"));
            }
        }
    }
    Ok((None, report))
}

/// The target role-apply holds as the boot default: the headless target while the toggle is on,
/// else the role's own target. The role and its capability markers never change.
pub fn linux_boot_target(
    plan: &LinuxPlan,
    state: Option<&LinuxState>,
    role_target: &str,
) -> String {
    match state {
        Some(s) if s.mode == MODE_HEADLESS => plan.headless_target.clone(),
        _ => role_target.to_owned(),
    }
}
