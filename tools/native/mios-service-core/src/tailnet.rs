// AI-hint: This host's view of the tailnet (`tailscale status --json`), shared by the session selector (miosd sessions and its web terminal logon), mios-gen render-guacamole and the availability report: this node's own tailscaled, or -- on a WSL guest such as MiOS-DEV, which runs none -- its Windows host's tailscale.exe through WSL interop, run as [os_control].windows_interop_user and bounded by [tailscale.status].timeout_ms. That status's Self is then the Windows host: the mesh host whose port forward ([firewall.windows].expose) reaches the guest. A call that gives no view says which piece is missing (interop, the Windows tailscale, the interop account).
// AI-related: usr/share/mios/mios.toml [tailscale.status] [os_control], tools/native/mios-service-core/src/remote_avail.rs, src/mios-rs/miosd/src/sessions.rs, tools/native/mios-gen/src/guacamole.rs, usr/lib/mios/mios_oscontrol_client.py
// AI-functions: Settings::from_doc, invocation, run_bounded, View::discover, View::discover_until, View::from_run, View::from_status, View::peers, View::own, View::windows_host, View::reach, ipv4, guest_alias
//! Where this host's tailnet view comes from, and what it says.
//!
//! A Blade or hosted node asks its own tailscaled. A WSL guest runs none: by default
//! ([tailscale.status].wsl_source = "windows-host") it asks its Windows host's tailscale through
//! WSL interop. Its peers are then the Windows host's peers, and the Windows host itself (the
//! status's Self) is not this host but the one whose port forward reaches it, so a client dials
//! the guest at that host's tailnet address on the forwarded ports. `wsl_source = "guest"` keeps
//! a guest that runs tailscaled of its own on the local CLI, as a Blade.

use crate::remote_avail::{host_label, TailnetReach};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};
use toml::Value;

/// The CLI of a node's own tailscaled.
pub const LOCAL_CLI: &str = "tailscale";
/// WSL's binfmt registration of Windows executables: registered and enabled = interop works.
pub const WSL_INTEROP: &str = "/proc/sys/fs/binfmt_misc/WSLInterop";

/// The reason `run_bounded` gives for a call it killed at its deadline.
const TIMED_OUT: &str = "timed out";

fn at<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(data, |v, k| v.get(k))
}

/// Where the tailnet view comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// This node's own tailscaled (the `tailscale` CLI).
    #[default]
    Tailscaled,
    /// A WSL guest's Windows host: its tailscale.exe through WSL interop.
    WindowsHost,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Tailscaled => "tailscaled",
            Source::WindowsHost => "windows-host",
        }
    }
}

/// [tailscale.status] resolved for one host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub source: Source,
    /// The drvfs path of the Windows host's tailscale.exe (WindowsHost only).
    pub windows_cli: PathBuf,
    /// [os_control].windows_interop_user: "" = the caller, "auto" = the drvfs owner, or a name.
    pub interop_user: String,
    /// One status call's bound.
    pub timeout: Duration,
}

impl Default for Settings {
    /// An SSOT without [tailscale.status]: the node's own CLI, as before the table existed.
    fn default() -> Self {
        Self {
            source: Source::Tailscaled,
            windows_cli: PathBuf::new(),
            interop_user: String::new(),
            timeout: Duration::from_secs(2),
        }
    }
}

impl Settings {
    /// [tailscale.status] for a host; `wsl` = this host is a WSL guest. Without the table the
    /// node's own CLI is asked; an invalid table is an error naming the key.
    pub fn from_doc(doc: &Value, wsl: bool) -> Result<Self, String> {
        let Some(t) = at(doc, "tailscale.status") else {
            return Ok(Self::default());
        };
        let timeout_ms = t
            .get("timeout_ms")
            .and_then(Value::as_integer)
            .filter(|n| (1..=60_000).contains(n))
            .ok_or("[tailscale.status].timeout_ms must be an integer in 1..=60000")?;
        let wsl_source = t
            .get("wsl_source")
            .and_then(Value::as_str)
            .ok_or("[tailscale.status].wsl_source must be \"windows-host\" or \"guest\"")?;
        let source = match wsl_source {
            "windows-host" if wsl => Source::WindowsHost,
            "windows-host" | "guest" => Source::Tailscaled,
            other => {
                return Err(format!(
                    "[tailscale.status].wsl_source {other:?} must be \"windows-host\" or \"guest\""
                ))
            }
        };
        let windows_cli = t.get("windows_cli").and_then(Value::as_str).unwrap_or("");
        if source == Source::WindowsHost
            && (!windows_cli.starts_with('/') || windows_cli.chars().any(char::is_control))
        {
            return Err(
                "[tailscale.status].windows_cli must be the absolute drvfs path of the Windows host's tailscale.exe"
                    .into(),
            );
        }
        let interop_user = at(doc, "os_control.windows_interop_user")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Ok(Self {
            source,
            windows_cli: PathBuf::from(windows_cli),
            interop_user,
            timeout: Duration::from_millis(timeout_ms as u64),
        })
    }

    /// The status call as a reason names it.
    fn who(&self) -> String {
        match self.source {
            Source::Tailscaled => format!("{LOCAL_CLI} status --json"),
            Source::WindowsHost => format!(
                "the Windows host's tailscale ({})",
                self.windows_cli.display()
            ),
        }
    }
}

// ------------------------------------------------------------------ the call

/// An account the Windows CLI may be run as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    /// Supplementary groups (with the primary one).
    pub groups: Vec<u32>,
}

/// What `invocation` asks about this process and host; the system's answers, or a test's.
pub trait Probe {
    /// WSL interop is registered and enabled ([`WSL_INTEROP`]).
    fn interop(&self) -> bool;
    fn exists(&self, path: &Path) -> bool;
    /// This process may execute `path` (access(2), X_OK).
    fn executable(&self, path: &Path) -> bool;
    fn euid(&self) -> u32;
    /// The uid that owns `path`.
    fn owner(&self, path: &Path) -> Option<u32>;
    fn account(&self, name: &str) -> Option<Account>;
    fn account_of(&self, uid: u32) -> Option<Account>;
    /// `account` may execute `path` by its owner, group and other bits.
    fn executable_by(&self, account: &Account, path: &Path) -> bool;
}

/// One status call: argv[0] is the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub argv: Vec<String>,
    /// As root: the (uid, gid) the call drops to. No sudo is involved then.
    pub run_as: Option<(u32, u32)>,
}

/// A login name the interop user may be (the pattern mios_oscontrol_client accepts).
fn account_name_ok(name: &str) -> bool {
    let core = name.strip_suffix('$').unwrap_or(name);
    let mut chars = core.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// How this process runs the status call. The Windows CLI runs directly when this process may
/// execute it; else as [os_control].windows_interop_user (the drvfs owner for "auto"): root
/// drops to it, any other caller goes through non-interactive sudo. Err names what is missing.
pub fn invocation(s: &Settings, p: &dyn Probe) -> Result<Invocation, String> {
    let status = |program: String| vec![program, "status".to_owned(), "--json".to_owned()];
    if s.source == Source::Tailscaled {
        return Ok(Invocation {
            argv: status(LOCAL_CLI.to_owned()),
            run_as: None,
        });
    }
    let cli = s.windows_cli.display().to_string();
    if !p.interop() {
        return Err(format!(
            "WSL interop is off ({WSL_INTEROP} is not enabled): this guest cannot ask its Windows host's tailscale"
        ));
    }
    if !p.exists(&s.windows_cli) {
        return Err(format!(
            "the Windows host's tailscale is not installed: no {cli} ([tailscale.status].windows_cli)"
        ));
    }
    if p.executable(&s.windows_cli) {
        return Ok(Invocation {
            argv: status(cli),
            run_as: None,
        });
    }
    let fix = "set [os_control].windows_interop_user to auto or to the account that owns it";
    let user = s.interop_user.as_str();
    if user.is_empty() {
        return Err(format!(
            "{cli} is not executable by uid {} (WSL lets only its drvfs owner run it): {fix}",
            p.euid()
        ));
    }
    if user != "auto" && !account_name_ok(user) {
        return Err(
            "[os_control].windows_interop_user must be auto or a non-root account name".into(),
        );
    }
    let account = if user == "auto" {
        p.owner(&s.windows_cli).and_then(|uid| p.account_of(uid))
    } else {
        p.account(user)
    }
    .ok_or_else(|| format!("[os_control].windows_interop_user {user:?} is no account here"))?;
    if account.uid == 0 {
        return Err("[os_control].windows_interop_user must not be root".into());
    }
    if !p.executable_by(&account, &s.windows_cli) {
        return Err(format!(
            "the interop account {} cannot execute {cli}: {fix}",
            account.name
        ));
    }
    if p.euid() == account.uid {
        return Err(format!(
            "{cli} is not executable here although {} owns it (its drvfs mount refuses it)",
            account.name
        ));
    }
    if p.euid() == 0 {
        return Ok(Invocation {
            argv: status(cli),
            run_as: Some((account.uid, account.gid)),
        });
    }
    let mut argv: Vec<String> = ["sudo", "-n", "-u", account.name.as_str(), "--"]
        .iter()
        .map(|a| (*a).to_owned())
        .collect();
    argv.extend(status(cli));
    Ok(Invocation { argv, run_as: None })
}

/// The running system's answers to [`Probe`].
#[cfg(unix)]
pub struct SystemProbe;

#[cfg(unix)]
fn passwd(entry: *const libc::passwd) -> Option<Account> {
    if entry.is_null() {
        return None;
    }
    // SAFETY: a non-null entry getpw*_r filled in, whose strings live in the caller's buffer.
    let (name, uid, gid) = unsafe {
        (
            std::ffi::CStr::from_ptr((*entry).pw_name)
                .to_string_lossy()
                .into_owned(),
            (*entry).pw_uid,
            (*entry).pw_gid,
        )
    };
    let cname = std::ffi::CString::new(name.clone()).ok()?;
    let mut groups = vec![0 as libc::gid_t; 256];
    let mut count = groups.len() as libc::c_int;
    // SAFETY: groups holds `count` entries; getgrouplist writes at most that many.
    let listed =
        unsafe { libc::getgrouplist(cname.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
    groups.truncate(if listed < 0 { 0 } else { count.max(0) as usize });
    if !groups.contains(&gid) {
        groups.push(gid);
    }
    Some(Account {
        name,
        uid,
        gid,
        groups,
    })
}

#[cfg(unix)]
impl Probe for SystemProbe {
    fn interop(&self) -> bool {
        std::fs::read_to_string(WSL_INTEROP)
            .is_ok_and(|t| t.lines().next().map(str::trim) == Some("enabled"))
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn executable(&self, path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(path.as_os_str().as_bytes())
            // SAFETY: access(2) on a NUL-terminated path.
            .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0)
    }
    fn euid(&self) -> u32 {
        // SAFETY: geteuid(2) cannot fail.
        unsafe { libc::geteuid() }
    }
    fn owner(&self, path: &Path) -> Option<u32> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| m.uid())
    }
    fn account(&self, name: &str) -> Option<Account> {
        let cname = std::ffi::CString::new(name).ok()?;
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; 16384];
        // SAFETY: getpwnam_r writes into entry and buf (its stated length) and sets found.
        let rc = unsafe {
            libc::getpwnam_r(
                cname.as_ptr(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        (rc == 0).then(|| passwd(found)).flatten()
    }
    fn account_of(&self, uid: u32) -> Option<Account> {
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; 16384];
        // SAFETY: getpwuid_r writes into entry and buf (its stated length) and sets found.
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut entry, buf.as_mut_ptr(), buf.len(), &mut found) };
        (rc == 0).then(|| passwd(found)).flatten()
    }
    fn executable_by(&self, account: &Account, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(m) = std::fs::metadata(path) else {
            return false;
        };
        let mode = m.mode();
        if m.uid() == account.uid {
            mode & 0o100 != 0
        } else if account.groups.contains(&m.gid()) {
            mode & 0o010 != 0
        } else {
            mode & 0o001 != 0
        }
    }
}

/// Run one call to completion or `deadline`. The child runs in its own process group with no
/// stdin, so it never reads a caller's terminal; at the deadline the whole group is killed and
/// the answer is Err("timed out").
#[cfg(unix)]
pub fn run_bounded(inv: &Invocation, deadline: Instant) -> Result<Output, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let (program, args) = inv.argv.split_first().ok_or("an empty status call")?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some((uid, gid)) = inv.run_as {
        cmd.gid(gid).uid(uid);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => break None,
        }
    };
    let Some(status) = status else {
        // SAFETY: kill(2) on the child's own process group (process_group(0): pgid == pid).
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
        return Err(TIMED_OUT.into());
    };
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

// ------------------------------------------------------------------ the view

/// What the status call said: the status itself, or why there is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub source: Source,
    pub status: Option<Json>,
    /// Why the view lists no tailnet (no status, or a backend that is not running), naming
    /// the missing piece; None for a running tailnet.
    pub reason: Option<String>,
}

/// A tailnet node's first IPv4 address.
pub fn ipv4(node: &Json) -> Option<String> {
    node.get("TailscaleIPs")
        .and_then(Json::as_array)?
        .iter()
        .filter_map(Json::as_str)
        .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        .map(str::to_owned)
}

/// The name a WSL guest's own sshd host key is trusted under for the hop through its Windows
/// host's port forward (HostKeyAlias): its OS hostname as a host label.
pub fn guest_alias(os_hostname: &str) -> String {
    host_label(os_hostname)
}

impl View {
    /// Ask now, bounded by [tailscale.status].timeout_ms.
    pub fn discover(s: &Settings) -> Self {
        Self::discover_until(s, Instant::now() + s.timeout)
    }

    /// Ask, finished (or killed) by `deadline` or the call's own bound, whichever is first.
    pub fn discover_until(s: &Settings, deadline: Instant) -> Self {
        #[cfg(unix)]
        {
            let deadline = deadline.min(Instant::now() + s.timeout);
            let run = invocation(s, &SystemProbe).and_then(|inv| run_bounded(&inv, deadline));
            Self::from_run(s, run)
        }
        #[cfg(not(unix))]
        {
            let _ = deadline;
            Self {
                source: s.source,
                status: None,
                reason: Some("the tailnet view is read on Linux only".into()),
            }
        }
    }

    /// The view a finished call (or a call that never ran: Err names why) gives.
    pub fn from_run(s: &Settings, run: Result<Output, String>) -> Self {
        let fail = |reason: String| Self {
            source: s.source,
            status: None,
            reason: Some(reason),
        };
        let out = match run {
            Err(e) if e == TIMED_OUT => {
                return fail(format!(
                    "{} did not answer within {} ms ([tailscale.status].timeout_ms)",
                    s.who(),
                    s.timeout.as_millis()
                ))
            }
            Err(e) => {
                return fail(match s.source {
                    Source::Tailscaled => format!("tailscale CLI unavailable ({e})"),
                    Source::WindowsHost => e,
                })
            }
            Ok(out) => out,
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let last = stderr
                .lines()
                .map(str::trim)
                .rev()
                .find(|l| !l.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| out.status.to_string());
            return fail(format!("{} failed: {last}", s.who()));
        }
        match serde_json::from_slice::<Json>(&out.stdout) {
            Ok(status) if status.is_object() => Self::from_status(s.source, status),
            _ => fail(format!("{} printed no JSON status", s.who())),
        }
    }

    /// A status as a source printed it (a recorded fixture, or `--tailscale-status FILE`).
    pub fn from_status(source: Source, status: Json) -> Self {
        let state = status
            .get("BackendState")
            .and_then(Json::as_str)
            .unwrap_or("Running")
            .to_owned();
        let who = match source {
            Source::Tailscaled => "this node's tailscale",
            Source::WindowsHost => "the Windows host's tailscale",
        };
        Self {
            source,
            reason: (state != "Running")
                .then(|| format!("{who} is {state}, not Running: it lists no peers")),
            status: Some(status),
        }
    }

    /// Every peer the status lists (never this host's own node, nor a WSL guest's Windows host).
    pub fn peers(&self) -> Vec<&Json> {
        self.status
            .as_ref()
            .and_then(|s| s.get("Peer"))
            .and_then(Json::as_object)
            .map(|m| m.values().collect())
            .unwrap_or_default()
    }

    fn self_node(&self) -> Option<&Json> {
        self.status
            .as_ref()?
            .get("Self")
            .filter(|node| node.is_object())
    }

    /// This host's own tailnet node: Self of its tailscaled. A WSL guest seen through its
    /// Windows host has none.
    pub fn own(&self) -> Option<&Json> {
        match self.source {
            Source::Tailscaled => self.self_node(),
            Source::WindowsHost => None,
        }
    }

    /// The Windows host whose port forward reaches this WSL guest: Self of its tailscale.
    pub fn windows_host(&self) -> Option<&Json> {
        match self.source {
            Source::WindowsHost => self.self_node(),
            Source::Tailscaled => None,
        }
    }

    pub fn magic_dns_suffix(&self) -> &str {
        self.status
            .as_ref()
            .and_then(|s| s.get("MagicDNSSuffix"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim_matches('.')
    }

    /// How a remote client reaches this host, for its availability report: its own node, or a
    /// WSL guest's Windows host (whose port forward carries the guest's forwarded ports).
    pub fn reach(&self) -> TailnetReach {
        let node = self.own().or_else(|| self.windows_host());
        let text = |key: &str| {
            node.and_then(|n| n.get(key))
                .and_then(Json::as_str)
                .unwrap_or("")
        };
        let dns_name = text("DNSName").trim_end_matches('.').to_owned();
        let host = [dns_name.split('.').next().unwrap_or(""), text("HostName")]
            .into_iter()
            .map(host_label)
            .find(|label| !label.is_empty())
            .unwrap_or_default();
        let address = node.and_then(ipv4).unwrap_or_default();
        let reason = self.reason.clone().or_else(|| {
            address.is_empty().then(|| match self.source {
                Source::Tailscaled => "this node has no tailnet address".to_owned(),
                Source::WindowsHost => "the Windows host has no tailnet address".to_owned(),
            })
        });
        TailnetReach {
            object: "mios.tailnet_reach".into(),
            via: self.source.as_str().into(),
            host,
            dns_name,
            address,
            peers: self.peers().len(),
            reason,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    /// A recorded `tailscale.exe status --json` (fields as Tailscale prints them), names and
    /// addresses fake: the Windows host and three peers.
    const WINDOWS_STATUS: &str = r#"{
      "Version": "1.0.0-fixture",
      "BackendState": "Running",
      "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::a"],
      "Self": {
        "ID": "nself", "HostName": "WIN-FIXTURE", "DNSName": "win-fixture.tail0000.ts.net.",
        "OS": "windows", "UserID": 1, "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::a"],
        "Online": true, "Tags": null
      },
      "MagicDNSSuffix": "tail0000.ts.net",
      "Peer": {
        "nodekey:a": { "ID": "na", "HostName": "blade-a", "DNSName": "blade-a.tail0000.ts.net.",
          "OS": "linux", "TailscaleIPs": ["100.64.0.11"], "Tags": ["tag:mios-blade"], "Online": true },
        "nodekey:b": { "ID": "nb", "HostName": "node-b", "DNSName": "node-b.tail0000.ts.net.",
          "OS": "linux", "TailscaleIPs": ["fd7a:115c:a1e0::c", "100.64.0.106"], "Online": false },
        "nodekey:c": { "ID": "nc", "HostName": "phone-c", "DNSName": "phone-c.tail0000.ts.net.",
          "OS": "iOS", "TailscaleIPs": ["100.64.0.107"], "Online": true }
      }
    }"#;

    const SSOT: &str = r#"
[tailscale.status]
timeout_ms = 1500
wsl_source = "windows-host"
windows_cli = "/mnt/c/Program Files/Tailscale/tailscale.exe"
[os_control]
windows_interop_user = "fixture-user"
"#;

    fn doc(text: &str) -> Value {
        toml::from_str(text).unwrap()
    }

    fn windows() -> Settings {
        Settings::from_doc(&doc(SSOT), true).unwrap()
    }

    #[derive(Clone)]
    struct Fake {
        interop: bool,
        exists: bool,
        executable: bool,
        euid: u32,
        owner: u32,
        mode_ok: bool,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                interop: true,
                exists: true,
                executable: false,
                euid: 0,
                owner: 1000,
                mode_ok: true,
            }
        }
    }

    fn account(name: &str, uid: u32) -> Account {
        Account {
            name: name.into(),
            uid,
            gid: uid,
            groups: vec![uid],
        }
    }

    impl Probe for Fake {
        fn interop(&self) -> bool {
            self.interop
        }
        fn exists(&self, _: &Path) -> bool {
            self.exists
        }
        fn executable(&self, _: &Path) -> bool {
            self.executable
        }
        fn euid(&self) -> u32 {
            self.euid
        }
        fn owner(&self, _: &Path) -> Option<u32> {
            Some(self.owner)
        }
        fn account(&self, name: &str) -> Option<Account> {
            match name {
                "fixture-user" => Some(account(name, 1000)),
                "root" => Some(account(name, 0)),
                "other" => Some(account(name, 1001)),
                _ => None,
            }
        }
        fn account_of(&self, uid: u32) -> Option<Account> {
            match uid {
                1000 => Some(account("fixture-user", 1000)),
                _ => None,
            }
        }
        fn executable_by(&self, a: &Account, _: &Path) -> bool {
            self.mode_ok && a.uid == self.owner
        }
    }

    fn ok(stdout: &str) -> Result<Output, String> {
        use std::os::unix::process::ExitStatusExt;
        Ok(Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    #[test]
    fn the_ssot_picks_the_windows_host_on_a_wsl_guest_only() {
        let s = windows();
        assert_eq!(s.source, Source::WindowsHost);
        assert_eq!(s.timeout, Duration::from_millis(1500));
        assert_eq!(s.interop_user, "fixture-user");
        assert_eq!(
            s.windows_cli,
            Path::new("/mnt/c/Program Files/Tailscale/tailscale.exe")
        );
        // A Blade, and a guest that runs its own tailscaled, ask the local CLI.
        assert_eq!(
            Settings::from_doc(&doc(SSOT), false).unwrap().source,
            Source::Tailscaled
        );
        let guest = SSOT.replace("\"windows-host\"", "\"guest\"");
        assert_eq!(
            Settings::from_doc(&doc(&guest), true).unwrap().source,
            Source::Tailscaled
        );
        // An SSOT without the table keeps the local CLI; a bad value names its key.
        assert_eq!(
            Settings::from_doc(&doc("[tailscale]\nenabled = true\n"), true).unwrap(),
            Settings::default()
        );
        for (from, to, key) in [
            ("\"windows-host\"", "\"both\"", "wsl_source"),
            ("1500", "0", "timeout_ms"),
            ("\"/mnt/c/Program", "\"C:/Program", "windows_cli"),
        ] {
            let err = Settings::from_doc(&doc(&SSOT.replace(from, to)), true).unwrap_err();
            assert!(err.contains(key), "{err}");
        }
    }

    #[test]
    fn the_windows_cli_runs_as_the_interop_user_and_each_missing_piece_is_named() {
        let s = windows();
        let cli = "/mnt/c/Program Files/Tailscale/tailscale.exe";
        let argv = |a: &[&str]| a.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        // Its drvfs owner runs it directly.
        let owner = Fake {
            executable: true,
            euid: 1000,
            ..Fake::default()
        };
        assert_eq!(
            invocation(&s, &owner).unwrap(),
            Invocation {
                argv: argv(&[cli, "status", "--json"]),
                run_as: None
            }
        );
        // Root (render-guacamole's ExecStartPre) drops to the interop user, without sudo.
        assert_eq!(
            invocation(&s, &Fake::default()).unwrap(),
            Invocation {
                argv: argv(&[cli, "status", "--json"]),
                run_as: Some((1000, 1000))
            }
        );
        // Any other account goes through non-interactive sudo.
        let other = Fake {
            euid: 1001,
            ..Fake::default()
        };
        assert_eq!(
            invocation(&s, &other).unwrap().argv,
            argv(&[
                "sudo",
                "-n",
                "-u",
                "fixture-user",
                "--",
                cli,
                "status",
                "--json"
            ])
        );
        // "auto" is the drvfs owner of the CLI.
        let auto = Settings {
            interop_user: "auto".into(),
            ..s.clone()
        };
        assert_eq!(
            invocation(&auto, &Fake::default()).unwrap().run_as,
            Some((1000, 1000))
        );
        let err = |s: &Settings, p: Fake| invocation(s, &p).unwrap_err();
        assert!(err(
            &s,
            Fake {
                interop: false,
                ..Fake::default()
            }
        )
        .contains("WSL interop is off"));
        assert!(err(
            &s,
            Fake {
                exists: false,
                ..Fake::default()
            }
        )
        .contains("tailscale is not installed"));
        let unset = Settings {
            interop_user: String::new(),
            ..s.clone()
        };
        assert!(err(&unset, Fake::default()).contains("[os_control].windows_interop_user"));
        for (user, want) in [
            ("root", "must not be root"),
            ("nobody-here", "is no account here"),
            ("bad name", "must be auto or a non-root account name"),
            ("other", "cannot execute"),
        ] {
            let named = Settings {
                interop_user: user.into(),
                ..s.clone()
            };
            let e = err(&named, Fake::default());
            assert!(e.contains(want), "{user}: {e}");
        }
        // The local CLI needs none of it.
        assert_eq!(
            invocation(&Settings::default(), &Fake::default())
                .unwrap()
                .argv,
            argv(&["tailscale", "status", "--json"])
        );
    }

    #[test]
    fn a_windows_host_status_maps_its_peers_and_the_host_that_forwards_to_this_guest() {
        let view = View::from_run(&windows(), ok(WINDOWS_STATUS));
        assert_eq!(view.reason, None);
        assert_eq!(view.peers().len(), 3);
        assert!(
            view.own().is_none(),
            "the guest has no tailnet node of its own"
        );
        let host = view.windows_host().unwrap();
        assert_eq!(host["OS"], "windows");
        assert_eq!(ipv4(host).as_deref(), Some("100.64.0.10"));
        assert_eq!(view.magic_dns_suffix(), "tail0000.ts.net");
        let reach = view.reach();
        assert_eq!(reach.via, "windows-host");
        assert_eq!(reach.host, "win-fixture");
        assert_eq!(reach.dns_name, "win-fixture.tail0000.ts.net");
        assert_eq!(reach.address, "100.64.0.10");
        assert_eq!(reach.peers, 3);
        assert_eq!(reach.reason, None);
        // The same status from a node's own tailscaled is that node's.
        let own = View::from_status(
            Source::Tailscaled,
            serde_json::from_str(WINDOWS_STATUS).unwrap(),
        );
        assert!(own.windows_host().is_none());
        assert_eq!(own.reach().via, "tailscaled");
        // A peer's IPv4 is found behind its IPv6 address.
        let b = view
            .peers()
            .into_iter()
            .find(|p| p["HostName"] == "node-b")
            .unwrap();
        assert_eq!(ipv4(b).as_deref(), Some("100.64.0.106"));
    }

    #[test]
    fn a_call_that_gives_no_view_says_why() {
        use std::os::unix::process::ExitStatusExt;
        let s = windows();
        let timed = View::from_run(&s, Err(TIMED_OUT.into()));
        assert!(timed.status.is_none());
        assert!(timed
            .reason
            .unwrap()
            .contains("did not answer within 1500 ms"));
        let refused = View::from_run(
            &s,
            Ok(Output {
                status: std::process::ExitStatus::from_raw(1 << 8),
                stdout: Vec::new(),
                stderr: b"sudo: a password is required\r\n".to_vec(),
            }),
        );
        assert_eq!(
            refused.reason.as_deref(),
            Some("the Windows host's tailscale (/mnt/c/Program Files/Tailscale/tailscale.exe) failed: sudo: a password is required")
        );
        assert!(View::from_run(&s, ok("not json"))
            .reason
            .unwrap()
            .contains("printed no JSON status"));
        let missing = View::from_run(&s, Err("WSL interop is off (x)".into()));
        assert_eq!(missing.reason.as_deref(), Some("WSL interop is off (x)"));
        let reach = missing.reach();
        assert_eq!(reach.reason.as_deref(), Some("WSL interop is off (x)"));
        assert!(reach.address.is_empty() && reach.peers == 0);
        let local = View::from_run(
            &Settings::default(),
            Err("No such file or directory".into()),
        );
        assert_eq!(
            local.reason.as_deref(),
            Some("tailscale CLI unavailable (No such file or directory)")
        );
        // A logged-out Windows host keeps its status but names its state.
        let stopped = json!({"BackendState": "NeedsLogin", "Self": {"OS": "windows"}});
        let view = View::from_status(Source::WindowsHost, stopped);
        assert!(view.reason.unwrap().contains("is NeedsLogin, not Running"));
        assert_eq!(
            View::from_status(Source::WindowsHost, json!({"Self": {"OS": "windows"}}))
                .reach()
                .reason
                .as_deref(),
            Some("the Windows host has no tailnet address")
        );
    }

    #[test]
    fn the_guest_alias_is_its_hostname_label() {
        assert_eq!(guest_alias("MiOS-DEV"), "mios-dev");
        assert_eq!(guest_alias(" x570_dev.local\n"), "x570-dev-local");
    }

    /// The bounded call: a fast child's output, and a hung one killed at its deadline.
    #[test]
    fn run_bounded_returns_output_and_kills_a_hung_call() {
        let echo = Invocation {
            argv: vec!["/bin/sh".into(), "-c".into(), "printf '{}'".into()],
            run_as: None,
        };
        let out = run_bounded(&echo, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!(out.stdout, b"{}");
        let hung = Invocation {
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            run_as: None,
        };
        let started = Instant::now();
        assert_eq!(
            run_bounded(&hung, Instant::now() + Duration::from_millis(200)).unwrap_err(),
            TIMED_OUT
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
