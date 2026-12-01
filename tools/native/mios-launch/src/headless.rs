// AI-hint: mios-launch --headless: the Windows Blade half of the headless-Blade toggle. A Win32 host (Toolhelp processes, the service control manager, the Winlogon AutoRestartShell value, the shell's tray window) under the shared core in mios-service-core, and the on/off/toggle/status/plan/help verbs of the user part (the operator's desktop session) and the elevated part (--admin, over Windows OpenSSH as an administrator).
// AI-related: tools/native/mios-service-core/src/headless.rs, tools/native/mios-launch/src/main.rs, usr/share/mios/mios.toml, src/mios-rs/miosd/src/headless.rs
// AI-functions: run, Win32Host, usage

use mios_service_core::headless::{
    self as hl, AdminState, PlanFile, ShellPolicy, StartupEntry, StartupPolicy, StopResult,
    UserState, WinProcess, WinService, WinTask, WindowsHost, WindowsPlan,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs, mem, ptr, thread};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_DEPENDENT_SERVICES_RUNNING,
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadFriendlyName, PowerSetActiveScheme,
    PowerWriteACValueIndex,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegEnumValueW, RegGetValueW, RegOpenKeyExW,
    RegSetKeyValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    RRF_NOEXPAND, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSGetActiveConsoleSessionId,
};
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess,
    CREATE_NO_WINDOW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn utf16(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

enum Open {
    Ok(Sc),
    Missing,
    Denied,
    Failed(String),
}

fn open_service(name: &str, access: u32) -> Open {
    let scm = Sc(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) });
    if scm.0.is_null() {
        return Open::Failed(format!("service manager: error {}", unsafe {
            GetLastError()
        }));
    }
    let name = wide(name);
    let service = unsafe { OpenServiceW(scm.0, name.as_ptr(), access) };
    if !service.is_null() {
        return Open::Ok(Sc(service));
    }
    match unsafe { GetLastError() } {
        ERROR_SERVICE_DOES_NOT_EXIST => Open::Missing,
        ERROR_ACCESS_DENIED => Open::Denied,
        e => Open::Failed(format!("open: error {e}")),
    }
}

fn running(service: &Sc) -> Result<bool, String> {
    let mut status: SERVICE_STATUS_PROCESS = unsafe { mem::zeroed() };
    let mut needed = 0u32;
    if unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            &mut status as *mut _ as *mut u8,
            mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(format!("status: error {}", unsafe { GetLastError() }));
    }
    Ok(status.dwCurrentState != SERVICE_STOPPED)
}

fn start_mode_name(start: u32) -> &'static str {
    match start {
        SERVICE_AUTO_START => "Auto",
        SERVICE_DEMAND_START => "Manual",
        SERVICE_DISABLED => "Disabled",
        SERVICE_BOOT_START => "Boot",
        SERVICE_SYSTEM_START => "System",
        _ => "Unknown",
    }
}

fn start_mode_code(mode: &str) -> Option<u32> {
    match mode {
        "Auto" => Some(SERVICE_AUTO_START),
        "Manual" => Some(SERVICE_DEMAND_START),
        "Disabled" => Some(SERVICE_DISABLED),
        "Boot" => Some(SERVICE_BOOT_START),
        "System" => Some(SERVICE_SYSTEM_START),
        _ => None,
    }
}

fn hive(machine: bool) -> HKEY {
    if machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    }
}

/// The value names of a registry key (none when the key does not exist).
fn value_names(root: HKEY, sub: &str) -> Result<Vec<String>, String> {
    let path = wide(sub);
    let mut key: HKEY = ptr::null_mut();
    match unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) } {
        0 => {}
        ERROR_FILE_NOT_FOUND => return Ok(Vec::new()),
        e => return Err(format!("{sub}: error {e}")),
    }
    let mut out = Vec::new();
    let mut buf = vec![0u16; 16_384];
    let mut index = 0u32;
    let result = loop {
        let mut len = buf.len() as u32;
        let rc = unsafe {
            RegEnumValueW(
                key,
                index,
                buf.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        match rc {
            0 => {
                let name = String::from_utf16_lossy(&buf[..len as usize]);
                if !name.is_empty() {
                    out.push(name);
                }
            }
            ERROR_NO_MORE_ITEMS => break Ok(out),
            e => break Err(format!("{sub}: error {e}")),
        }
        index += 1;
    };
    unsafe { RegCloseKey(key) };
    result
}

fn reg_binary(root: HKEY, sub: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
    let (key, value) = (wide(sub), wide(name));
    let mut size = 0u32;
    match unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        )
    } {
        0 => {}
        ERROR_FILE_NOT_FOUND => return Ok(None),
        e => return Err(format!("{name}: error {e}")),
    }
    let mut buf = vec![0u8; size as usize];
    match unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            ptr::null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut size,
        )
    } {
        0 => {
            buf.truncate(size as usize);
            Ok(Some(buf))
        }
        ERROR_FILE_NOT_FOUND => Ok(None),
        e => Err(format!("{name}: error {e}")),
    }
}

/// Write a value, creating its key when needed.
fn reg_set(
    root: HKEY,
    sub: &str,
    name: &str,
    kind: REG_VALUE_TYPE,
    data: &[u8],
) -> Result<(), String> {
    let path = wide(sub);
    let mut key: HKEY = ptr::null_mut();
    let rc = unsafe {
        RegCreateKeyExW(
            root,
            path.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut key,
            ptr::null_mut(),
        )
    };
    if rc != 0 {
        return Err(match rc {
            ERROR_ACCESS_DENIED => format!("{sub}: access denied"),
            e => format!("{sub}: error {e}"),
        });
    }
    let value = wide(name);
    let rc = unsafe {
        RegSetValueExW(
            key,
            value.as_ptr(),
            0,
            kind,
            data.as_ptr(),
            data.len() as u32,
        )
    };
    unsafe { RegCloseKey(key) };
    match rc {
        0 => Ok(()),
        ERROR_ACCESS_DENIED => Err(format!("{name}: access denied")),
        e => Err(format!("{name}: error {e}")),
    }
}

fn reg_delete(root: HKEY, sub: &str, name: &str) -> Result<(), String> {
    let (key, value) = (wide(sub), wide(name));
    match unsafe { RegDeleteKeyValueW(root, key.as_ptr(), value.as_ptr()) } {
        0 | ERROR_FILE_NOT_FOUND => Ok(()),
        ERROR_ACCESS_DENIED => Err(format!("{name}: access denied")),
        e => Err(format!("{name}: error {e}")),
    }
}

fn approved_key(policy: &StartupPolicy, kind: &str) -> String {
    format!("{}\\{kind}", policy.approved_key)
}

fn guid(text: &str) -> Result<GUID, String> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    u128::from_str_radix(&hex, 16)
        .map(GUID::from_u128)
        .map_err(|_| format!("not a GUID: {text}"))
}

fn guid_text(g: &GUID) -> String {
    let tail: String = g.data4[2..].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{tail}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1]
    )
}

/// A console tool run without a window; its exit code and stdout.
fn tool(program: &str, args: &[&str]) -> Result<(i32, String), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    let out = command.output().map_err(|e| format!("{program}: {e}"))?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

/// The last non-empty output line, for an error message.
fn last_line(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// dism's "feature name is unknown" (0x800f080c).
const DISM_UNKNOWN_FEATURE: &str = "0x800f080c";
/// dism's "the operation completes after a restart".
const DISM_RESTART_REQUIRED: i32 = 3010;

/// The Win32 host. `session` is the desktop session this process runs in.
pub struct Win32Host {
    session: u32,
    terminal: Option<PathBuf>,
}

impl Win32Host {
    fn new(terminal: Option<PathBuf>) -> Self {
        let mut session = 0u32;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
        Self { session, terminal }
    }
}

impl WindowsHost for Win32Host {
    fn now(&self) -> String {
        hl::utc_stamp(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
        )
    }
    fn session(&self) -> u32 {
        self.session
    }
    fn processes(&self) -> Result<Vec<WinProcess>, String> {
        let snap = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) });
        if snap.0 == INVALID_HANDLE_VALUE {
            return Err(format!("process snapshot: error {}", unsafe {
                GetLastError()
            }));
        }
        let mut entry: PROCESSENTRY32W = unsafe { mem::zeroed() };
        entry.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut out = Vec::new();
        let mut more = unsafe { Process32FirstW(snap.0, &mut entry) } != 0;
        while more {
            let pid = entry.th32ProcessID;
            let mut session = u32::MAX;
            unsafe { ProcessIdToSessionId(pid, &mut session) };
            let exe = utf16(&entry.szExeFile);
            let name = exe
                .strip_suffix(".exe")
                .or_else(|| exe.strip_suffix(".EXE"))
                .unwrap_or(&exe)
                .to_owned();
            let mut path = String::new();
            let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
            if !process.0.is_null() {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                if unsafe {
                    QueryFullProcessImageNameW(
                        process.0,
                        PROCESS_NAME_WIN32,
                        buf.as_mut_ptr(),
                        &mut len,
                    )
                } != 0
                {
                    path = String::from_utf16_lossy(&buf[..len as usize]);
                }
            }
            out.push(WinProcess {
                pid,
                session,
                name,
                path,
            });
            more = unsafe { Process32NextW(snap.0, &mut entry) } != 0;
        }
        Ok(out)
    }
    fn terminate(&mut self, pid: u32) -> Result<(), String> {
        let process = Handle(unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) });
        if process.0.is_null() {
            return Err(format!("open: error {}", unsafe { GetLastError() }));
        }
        if unsafe { TerminateProcess(process.0, 1) } == 0 {
            return Err(format!("terminate: error {}", unsafe { GetLastError() }));
        }
        Ok(())
    }
    fn shell_running(&self, policy: &ShellPolicy) -> bool {
        let class = wide(&policy.tray_class);
        !unsafe { FindWindowW(class.as_ptr(), ptr::null()) }.is_null()
    }
    fn request_shell_exit(&mut self, policy: &ShellPolicy) -> Result<(), String> {
        let class = wide(&policy.tray_class);
        let tray = unsafe { FindWindowW(class.as_ptr(), ptr::null()) };
        if !tray.is_null() {
            unsafe { PostMessageW(tray, policy.exit_message, 0, 0) };
        }
        Ok(())
    }
    fn wait_ms(&mut self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }
    fn run(&mut self, argv: &[String]) -> Result<(), String> {
        let (program, args) = argv.split_first().ok_or("empty command")?;
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match command.spawn() {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The landing terminal may live outside PATH (its package directory).
                let terminal = self
                    .terminal
                    .as_ref()
                    .filter(|t| {
                        t.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| hl::windows_name_eq(n, program))
                    })
                    .ok_or_else(|| format!("{program}: {e}"))?;
                Command::new(terminal)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| format!("{program}: {e}"))
            }
            Err(e) => Err(format!("{program}: {e}")),
        }
    }
    fn free_memory_mb(&self) -> Option<i64> {
        let mut status: MEMORYSTATUSEX = unsafe { mem::zeroed() };
        status.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0)
            .then_some((status.ullAvailPhys / (1024 * 1024)) as i64)
    }
    fn elevated(&self) -> bool {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let token = Handle(token);
        let mut elevation: TOKEN_ELEVATION = unsafe { mem::zeroed() };
        let mut len = 0u32;
        (unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                &mut elevation as *mut _ as *mut _,
                mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        } != 0)
            && elevation.TokenIsElevated != 0
    }
    fn service(&self, name: &str) -> Result<Option<WinService>, String> {
        let service = match open_service(name, SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS) {
            Open::Ok(s) => s,
            Open::Missing => return Ok(None),
            Open::Denied => return Err(format!("{name}: access denied")),
            Open::Failed(e) => return Err(format!("{name}: {e}")),
        };
        let mut needed = 0u32;
        unsafe { QueryServiceConfigW(service.0, ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        if unsafe {
            QueryServiceConfigW(
                service.0,
                buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW,
                (buf.len() * 8) as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(format!("{name}: config: error {}", unsafe {
                GetLastError()
            }));
        }
        let start = unsafe { (*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW)).dwStartType };
        let mut delayed: SERVICE_DELAYED_AUTO_START_INFO = unsafe { mem::zeroed() };
        let delayed = unsafe {
            QueryServiceConfig2W(
                service.0,
                SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                &mut delayed as *mut _ as *mut u8,
                mem::size_of::<SERVICE_DELAYED_AUTO_START_INFO>() as u32,
                &mut needed,
            )
        } != 0
            && delayed.fDelayedAutostart != 0;
        Ok(Some(WinService {
            start_mode: start_mode_name(start).into(),
            delayed,
            running: running(&service).map_err(|e| format!("{name}: {e}"))?,
        }))
    }
    fn stop_service(&mut self, name: &str, timeout_ms: u64) -> StopResult {
        let service = match open_service(name, SERVICE_STOP | SERVICE_QUERY_STATUS) {
            Open::Ok(s) => s,
            Open::Missing => return StopResult::Failed("not installed".into()),
            Open::Denied => return StopResult::AccessDenied,
            Open::Failed(e) => return StopResult::Failed(e),
        };
        let mut status: SERVICE_STATUS = unsafe { mem::zeroed() };
        if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
            return match unsafe { GetLastError() } {
                ERROR_SERVICE_NOT_ACTIVE => StopResult::NotRunning,
                ERROR_DEPENDENT_SERVICES_RUNNING => StopResult::DependentsRunning,
                ERROR_ACCESS_DENIED => StopResult::AccessDenied,
                e => StopResult::Failed(format!("stop: error {e}")),
            };
        }
        let step = (timeout_ms / 40).max(50);
        let mut waited = 0;
        loop {
            match running(&service) {
                Ok(false) => return StopResult::Stopped,
                Ok(true) if waited < timeout_ms => {
                    thread::sleep(Duration::from_millis(step));
                    waited += step;
                }
                Ok(true) => {
                    return StopResult::Failed(format!("still stopping after {timeout_ms} ms"))
                }
                Err(e) => return StopResult::Failed(e),
            }
        }
    }
    fn set_start_mode(&mut self, name: &str, mode: &str) -> Result<(), String> {
        let code = start_mode_code(mode).ok_or_else(|| format!("unknown start mode {mode}"))?;
        let service = match open_service(name, SERVICE_CHANGE_CONFIG) {
            Open::Ok(s) => s,
            Open::Missing => return Err("not installed".into()),
            Open::Denied => return Err("access denied".into()),
            Open::Failed(e) => return Err(e),
        };
        if unsafe {
            ChangeServiceConfigW(
                service.0,
                SERVICE_NO_CHANGE,
                code,
                SERVICE_NO_CHANGE,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
            )
        } == 0
        {
            return Err(match unsafe { GetLastError() } {
                ERROR_ACCESS_DENIED => "access denied".into(),
                e => format!("error {e}"),
            });
        }
        Ok(())
    }
    fn start_service(&mut self, name: &str) -> Result<(), String> {
        let service = match open_service(name, SERVICE_START) {
            Open::Ok(s) => s,
            Open::Missing => return Err("not installed".into()),
            Open::Denied => return Err("access denied".into()),
            Open::Failed(e) => return Err(e),
        };
        if unsafe { StartServiceW(service.0, 0, ptr::null()) } == 0 {
            return match unsafe { GetLastError() } {
                ERROR_SERVICE_ALREADY_RUNNING => Ok(()),
                e => Err(format!("error {e}")),
            };
        }
        Ok(())
    }
    fn auto_restart_shell(&self, policy: &ShellPolicy) -> Result<Option<u32>, String> {
        let key = wide(&policy.winlogon_key);
        let value = wide(&policy.auto_restart_value);
        let mut data = 0u32;
        let mut size = mem::size_of::<u32>() as u32;
        match unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                &mut data as *mut u32 as *mut _,
                &mut size,
            )
        } {
            0 => Ok(Some(data)),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(format!("{}: error {e}", policy.auto_restart_value)),
        }
    }
    fn set_auto_restart_shell(
        &mut self,
        policy: &ShellPolicy,
        value: Option<u32>,
    ) -> Result<(), String> {
        let key = wide(&policy.winlogon_key);
        let name = wide(&policy.auto_restart_value);
        let rc = match value {
            Some(v) => unsafe {
                RegSetKeyValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_DWORD,
                    &v as *const u32 as *const _,
                    mem::size_of::<u32>() as u32,
                )
            },
            None => {
                match unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr()) }
                {
                    ERROR_FILE_NOT_FOUND => 0,
                    rc => rc,
                }
            }
        };
        match rc {
            0 => Ok(()),
            ERROR_ACCESS_DENIED => Err(format!("{}: access denied", policy.auto_restart_value)),
            e => Err(format!("{}: error {e}", policy.auto_restart_value)),
        }
    }
    fn local_app_data(&self) -> Result<String, String> {
        env::var("LOCALAPPDATA").map_err(|_| "LOCALAPPDATA is unavailable".to_owned())
    }
    fn session_shell(&self, plan: &WindowsPlan) -> Result<Option<String>, String> {
        let key = wide(&plan.shell.winlogon_key);
        let name = wide(&plan.session_shell_value);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut size = 0u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut size,
            )
        };
        match rc {
            0 => {}
            ERROR_FILE_NOT_FOUND => return Ok(None),
            e => return Err(format!("{}: error {e}", plan.session_shell_value)),
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        let mut size = (buf.len() * 2) as u32;
        match unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                ptr::null_mut(),
                buf.as_mut_ptr() as *mut _,
                &mut size,
            )
        } {
            0 => Ok(Some(utf16(&buf))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(format!("{}: error {e}", plan.session_shell_value)),
        }
    }
    fn set_session_shell(&mut self, plan: &WindowsPlan, value: Option<&str>) -> Result<(), String> {
        let key = wide(&plan.shell.winlogon_key);
        let name = wide(&plan.session_shell_value);
        let rc = match value {
            Some(v) => {
                let data = wide(v);
                unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        key.as_ptr(),
                        name.as_ptr(),
                        REG_SZ,
                        data.as_ptr() as *const _,
                        (data.len() * 2) as u32,
                    )
                }
            }
            None => {
                match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) }
                {
                    ERROR_FILE_NOT_FOUND => 0,
                    rc => rc,
                }
            }
        };
        match rc {
            0 => Ok(()),
            e => Err(format!("{}: error {e}", plan.session_shell_value)),
        }
    }
    fn startup_entries(
        &self,
        machine: bool,
        policy: &StartupPolicy,
    ) -> Result<Vec<StartupEntry>, String> {
        let root = hive(machine);
        let mut out = Vec::new();
        for (kind, run) in &policy.run_keys {
            for name in value_names(root, run)? {
                let approved = reg_binary(root, &approved_key(policy, kind), &name)?;
                out.push(StartupEntry {
                    kind: kind.clone(),
                    name,
                    approved,
                });
            }
        }
        Ok(out)
    }
    fn startup_approved(
        &self,
        machine: bool,
        policy: &StartupPolicy,
        kind: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        reg_binary(hive(machine), &approved_key(policy, kind), name)
    }
    fn set_startup_approved(
        &mut self,
        machine: bool,
        policy: &StartupPolicy,
        kind: &str,
        name: &str,
        value: Option<&[u8]>,
    ) -> Result<(), String> {
        let key = approved_key(policy, kind);
        match value {
            Some(bytes) => reg_set(hive(machine), &key, name, REG_BINARY, bytes),
            None => reg_delete(hive(machine), &key, name),
        }
    }
    fn user_dword(&self, key: &str, name: &str) -> Result<Option<u32>, String> {
        let (k, n) = (wide(key), wide(name));
        let mut data = 0u32;
        let mut size = mem::size_of::<u32>() as u32;
        match unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                n.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                &mut data as *mut u32 as *mut _,
                &mut size,
            )
        } {
            0 => Ok(Some(data)),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(format!("{name}: error {e}")),
        }
    }
    fn set_user_dword(&mut self, key: &str, name: &str, value: Option<u32>) -> Result<(), String> {
        match value {
            Some(v) => reg_set(HKEY_CURRENT_USER, key, name, REG_DWORD, &v.to_le_bytes()),
            None => reg_delete(HKEY_CURRENT_USER, key, name),
        }
    }
    fn tasks(&self) -> Result<Vec<WinTask>, String> {
        let (code, text) = tool("schtasks.exe", &["/Query", "/FO", "CSV", "/NH"])?;
        if code != 0 {
            return Err(format!("schtasks /Query: exit {code}"));
        }
        Ok(hl::parse_schtasks_csv(&text))
    }
    fn set_task_enabled(&mut self, path: &str, enabled: bool) -> Result<(), String> {
        let flag = if enabled { "/ENABLE" } else { "/DISABLE" };
        match tool("schtasks.exe", &["/Change", "/TN", path, flag])? {
            (0, _) => Ok(()),
            (code, text) => Err(format!(
                "schtasks /Change: exit {code}: {}",
                last_line(&text)
            )),
        }
    }
    fn power_active(&self) -> Result<String, String> {
        let mut active: *mut GUID = ptr::null_mut();
        match unsafe { PowerGetActiveScheme(ptr::null_mut(), &mut active) } {
            0 if !active.is_null() => {}
            e => return Err(format!("active power scheme: error {e}")),
        }
        let text = guid_text(unsafe { &*active });
        unsafe { LocalFree(active as HLOCAL) };
        Ok(text)
    }
    fn power_scheme_exists(&self, scheme: &str) -> bool {
        let Ok(g) = guid(scheme) else {
            return false;
        };
        let mut size = 0u32;
        let rc = unsafe {
            PowerReadFriendlyName(
                ptr::null_mut(),
                &g,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                &mut size,
            )
        };
        rc == 0
    }
    fn power_ac(&self, scheme: &str, subgroup: &str, setting: &str) -> Result<u32, String> {
        let (s, g, p) = (guid(scheme)?, guid(subgroup)?, guid(setting)?);
        let mut value = 0u32;
        match unsafe { PowerReadACValueIndex(ptr::null_mut(), &s, &g, &p, &mut value) } {
            0 => Ok(value),
            e => Err(format!("read: error {e}")),
        }
    }
    fn set_power_ac(
        &mut self,
        scheme: &str,
        subgroup: &str,
        setting: &str,
        value: u32,
    ) -> Result<(), String> {
        let (s, g, p) = (guid(scheme)?, guid(subgroup)?, guid(setting)?);
        match unsafe { PowerWriteACValueIndex(ptr::null_mut(), &s, &g, &p, value) } {
            0 => Ok(()),
            e => Err(format!("write: error {e}")),
        }
    }
    fn set_power_active(&mut self, scheme: &str) -> Result<(), String> {
        let s = guid(scheme)?;
        match unsafe { PowerSetActiveScheme(ptr::null_mut(), &s) } {
            0 => Ok(()),
            e => Err(format!("error {e}")),
        }
    }
    fn feature_state(&self, name: &str) -> Result<Option<String>, String> {
        let feature = format!("/FeatureName:{name}");
        let (code, text) = tool(
            "dism.exe",
            &["/English", "/Online", "/Get-FeatureInfo", feature.as_str()],
        )?;
        if code == 0 {
            return hl::parse_dism_state(&text)
                .map(Some)
                .ok_or_else(|| format!("{name}: dism printed no State"));
        }
        if text.to_ascii_lowercase().contains(DISM_UNKNOWN_FEATURE) {
            return Ok(None);
        }
        Err(format!("dism exit {code}: {}", last_line(&text)))
    }
    fn set_feature(&mut self, name: &str, enable: bool) -> Result<bool, String> {
        let verb = if enable {
            "/Enable-Feature"
        } else {
            "/Disable-Feature"
        };
        let feature = format!("/FeatureName:{name}");
        // /NoRestart: the toggle never reboots; Windows finishes a pending change at the next one.
        let args = [
            "/English",
            "/Online",
            verb,
            feature.as_str(),
            "/NoRestart",
            "/Quiet",
        ];
        match tool("dism.exe", &args)? {
            (0, _) => Ok(false),
            (DISM_RESTART_REQUIRED, _) => Ok(true),
            (code, text) => Err(format!("dism exit {code}: {}", last_line(&text))),
        }
    }
    fn register_logon_task(&mut self, full_name: &str, xml: &str) -> Result<(), String> {
        let tmp = env::temp_dir().join(format!("mios-task-{}.xml", std::process::id()));
        fs::write(&tmp, xml.as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let tmp_str = tmp.to_string_lossy().into_owned();
        let res = tool(
            "schtasks.exe",
            &["/Create", "/TN", full_name, "/XML", &tmp_str, "/F"],
        );
        let _ = fs::remove_file(&tmp);
        match res? {
            (0, _) => Ok(()),
            (code, text) => Err(format!(
                "schtasks /Create {full_name}: exit {code}: {}",
                last_line(&text)
            )),
        }
    }
    fn unregister_logon_task(&mut self, full_name: &str) -> Result<(), String> {
        if let Ok((0, _)) = tool("schtasks.exe", &["/Query", "/TN", full_name]) {
            match tool("schtasks.exe", &["/Delete", "/TN", full_name, "/F"])? {
                (0, _) => {}
                (code, text) => {
                    return Err(format!(
                        "schtasks /Delete {full_name}: exit {code}: {}",
                        last_line(&text)
                    ))
                }
            }
        }
        Ok(())
    }
    fn steam_executable(&self, run_value: &str) -> Result<Option<String>, String> {
        if let Some(cmd) = reg_sz(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            run_value,
        )? {
            if let Some(exe) = hl::extract_executable_path(&cmd) {
                return Ok(Some(exe));
            }
        }
        if let Some(exe) = reg_sz(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamExe")? {
            let norm = exe.trim().replace('/', "\\");
            if !norm.is_empty() {
                return Ok(Some(norm));
            }
        }
        if let Some(dir) = reg_sz(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")? {
            let norm = dir.trim().replace('/', "\\");
            if !norm.is_empty() {
                return Ok(Some(format!("{}\\steam.exe", norm.trim_end_matches('\\'))));
            }
        }
        Ok(None)
    }
}

fn reg_sz(root: HKEY, sub: &str, name: &str) -> Result<Option<String>, String> {
    let key = wide(sub);
    let val = wide(name);
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut size = 0u32;
    match unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            val.as_ptr(),
            flags,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        )
    } {
        0 => {}
        ERROR_FILE_NOT_FOUND => return Ok(None),
        e => return Err(format!("{sub}\\{name}: error {e}")),
    }
    let mut buf = vec![0u16; size as usize / 2 + 1];
    let mut size = (buf.len() * 2) as u32;
    match unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            val.as_ptr(),
            flags,
            ptr::null_mut(),
            buf.as_mut_ptr() as *mut _,
            &mut size,
        )
    } {
        0 => Ok(Some(utf16(&buf))),
        ERROR_FILE_NOT_FOUND => Ok(None),
        e => Err(format!("{sub}\\{name}: error {e}")),
    }
}

// ---------------------------------------------------------------------------
// Verbs
// ---------------------------------------------------------------------------

fn base(var: &str) -> Result<PathBuf, String> {
    env::var_os(var)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{var} is unavailable"))
}

use hl::{archive_state as archive, read_state as read, write_state as write};

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn value<'a>(args: &'a [String], name: &str) -> Result<Option<&'a str>, String> {
    match args.iter().position(|a| a == name) {
        None => Ok(None),
        Some(i) => args
            .get(i + 1)
            .map(|v| Some(v.as_str()))
            .ok_or_else(|| format!("{name} needs a value")),
    }
}

fn print(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

/// The usage text. `hl::CAPABILITY` is printed here, which also keeps it in the binary for the
/// WSL guest's capability check.
fn usage(hint: Option<String>) -> String {
    let mut text = format!(
        "mios-launch --headless <on|off|toggle|status|plan|steam-reconcile|help> [--admin --plan PATH] [--no-landing]   ({})\n\
         \n\
         Turns this Windows Blade headless without rebooting or signing anyone out, and back to the\n\
         graphical Xbox mode. Lists, paths and commands: mios.toml [blade.headless.windows].\n\
         \n\
         User part, in the operator's signed-in desktop session (MiOS desktop control, or the MiOS-WIN\n\
         terminal; never session 0): on closes the listed UI processes and apps, asks the shell to exit,\n\
         opens the MiOS-WIN landing full screen (the tmux-os global selector) and makes tmux-os the\n\
         session type: the per-user session shell becomes that terminal, so a sign-in starts in tmux-os.\n\
         off restores the recorded session shell, starts the desktop shell again and reopens the Xbox\n\
         gaming home. Each run also writes the plan file the elevated part reads.\n\
         \n\
         Elevated part (--admin --plan PATH): on stops the listed services and sets the Automatic ones\n\
         Manual, sets AutoRestartShell to 0 and stops the shell in the operator's session; off restores\n\
         every recorded start mode and state and AutoRestartShell. Order: on = user then --admin;\n\
         off = --admin then user. From PowerShell pipe the call to Out-Host so it waits for the output.\n\
         \n\
         {}",
        hl::CAPABILITY,
        hl::RECOVERY
    );
    if let Some(hint) = hint {
        text.push_str("\n\n");
        text.push_str(&hint);
    }
    text
}

fn attach_console() {
    // Over SSH or WSL interop stdout is already a pipe; only a bare console start needs attaching.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if out.is_null() || out == INVALID_HANDLE_VALUE {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

pub type Resolve<'a> = &'a dyn Fn() -> Result<(Value, String), String>;

/// `--headless …` (args after `--headless`). `resolve` returns the merged SSOT and the native
/// binding's PowerShell engine; the elevated part never needs it when given --plan.
pub fn run(args: &[String], resolve: Resolve<'_>, terminal: Option<PathBuf>) -> Result<(), String> {
    attach_console();
    let action = args.first().map(String::as_str).unwrap_or("help");
    let admin = flag(args, "--admin");
    let mut host = Win32Host::new(terminal);
    if admin {
        return run_admin(action, args, resolve, &mut host);
    }
    if action == "help" || action == "--help" {
        let hint = resolve().ok().and_then(|(config, engine)| {
            let plan = WindowsPlan::from_ssot(&config).ok()?;
            let local = base("LOCALAPPDATA").ok()?;
            let launcher = env::current_exe().ok()?;
            Some(hl::windows_admin_hint(
                &plan,
                &engine,
                &launcher.to_string_lossy(),
                &local.join(&plan.plan).to_string_lossy(),
                "<on|off|status>",
            ))
        });
        println!("{}", usage(hint));
        return Ok(());
    }
    if action == "steam-reconcile" {
        let local = base("LOCALAPPDATA")?;
        let plan_path = match value(args, "--plan")? {
            Some(p) => PathBuf::from(p),
            None => local.join(r"MiOS\state\headless-plan.json"),
        };
        let plan = match read::<PlanFile>(&plan_path)? {
            Some(pf) => pf.plan,
            None => {
                let (config, _) = resolve()?;
                WindowsPlan::from_ssot(&config)?
            }
        };
        println!("{}", hl::windows_steam_reconcile(&plan, &mut host)?);
        return Ok(());
    }
    let (config, engine) = resolve()?;
    let plan = WindowsPlan::from_ssot(&config)?;
    let local = base("LOCALAPPDATA")?;
    let user_state_path = local.join(&plan.user_state);
    let plan_path = local.join(&plan.plan);
    let admin_state_path = base("ProgramData")?.join(&plan.admin_state);
    let user_state: Option<UserState> = read(&user_state_path)?;
    let admin_state_present = admin_state_path.is_file();
    let session = match host.session() {
        0 => unsafe { WTSGetActiveConsoleSessionId() },
        s => s,
    };
    let plan_file = PlanFile {
        plan: plan.clone(),
        session,
        user_state: user_state_path.to_string_lossy().into_owned(),
        admin_state: admin_state_path.to_string_lossy().into_owned(),
    };
    let launcher = env::current_exe().map_err(|e| e.to_string())?;
    let hint = |verb: &str| {
        hl::windows_admin_hint(
            &plan,
            &engine,
            &launcher.to_string_lossy(),
            &plan_path.to_string_lossy(),
            verb,
        )
    };
    let headless = user_state
        .as_ref()
        .is_some_and(|s| s.mode == hl::MODE_HEADLESS);
    let action = match action {
        "toggle" if headless => "off",
        "toggle" => "on",
        other => other,
    };
    match action {
        "status" => {
            println!(
                "{}",
                json!({
                    "capability": hl::CAPABILITY,
                    "platform": "windows",
                    "mode": if headless || admin_state_present { hl::MODE_HEADLESS } else { "graphical" },
                    "user_state": user_state.is_some().then(|| user_state_path.to_string_lossy().into_owned()),
                    "admin_state": admin_state_present.then(|| admin_state_path.to_string_lossy().into_owned()),
                    "shell_running": host.shell_running(&plan.shell),
                    "session_shell": host.session_shell(&plan).ok().flatten(),
                    "session": session,
                    "free_mb": host.free_memory_mb(),
                    "plan": plan_path.to_string_lossy(),
                })
            );
            Ok(())
        }
        "plan" => {
            write(&plan_path, &plan_file)?;
            println!("plan: {}", plan_path.display());
            println!("{}", hint("<on|off|status>"));
            Ok(())
        }
        "on" => {
            write(&plan_path, &plan_file)?;
            let (state, report) =
                hl::windows_user_on(&plan, &mut host, user_state, !flag(args, "--no-landing"))?;
            write(&user_state_path, &state)?;
            print(&report);
            println!("state: {}", user_state_path.display());
            println!("{}", hint("on"));
            Ok(())
        }
        "off" => {
            write(&plan_path, &plan_file)?;
            let report = hl::windows_user_off(&plan, &mut host, user_state.as_ref())?;
            print(&report);
            if user_state_path.is_file() {
                println!("archived: {}", archive(&user_state_path, &host.now())?);
            }
            if admin_state_present {
                println!("the elevated part is still recorded; restore its services and AutoRestartShell:");
                println!("{}", hint("off"));
            }
            Ok(())
        }
        other => Err(format!(
            "unknown --headless action {other:?}\n{}",
            usage(None)
        )),
    }
}

fn run_admin(
    action: &str,
    args: &[String],
    resolve: Resolve<'_>,
    host: &mut Win32Host,
) -> Result<(), String> {
    let plan_file: PlanFile = match value(args, "--plan")? {
        Some(path) => read(Path::new(path))?.ok_or_else(|| format!("{path}: no such plan file"))?,
        None => {
            // An elevated account usually cannot reach the operator's WSL guest: say how instead.
            let (config, _) = resolve().map_err(|e| {
                format!(
                    "{e}\nthe elevated part needs --plan <path>: the user part writes it \
                     (mios-launch --headless plan) and prints the exact command"
                )
            })?;
            let plan = WindowsPlan::from_ssot(&config)?;
            PlanFile {
                user_state: base("LOCALAPPDATA")?
                    .join(&plan.user_state)
                    .to_string_lossy()
                    .into_owned(),
                admin_state: base("ProgramData")?
                    .join(&plan.admin_state)
                    .to_string_lossy()
                    .into_owned(),
                session: unsafe { WTSGetActiveConsoleSessionId() },
                plan,
            }
        }
    };
    let plan = &plan_file.plan;
    let state_path = PathBuf::from(&plan_file.admin_state);
    let state: Option<AdminState> = read(&state_path)?;
    match action {
        "status" => {
            println!(
                "{}",
                json!({
                    "capability": hl::CAPABILITY,
                    "elevated": host.elevated(),
                    "admin_state": state.is_some().then(|| plan_file.admin_state.clone()),
                    "auto_restart_shell": host.auto_restart_shell(&plan.shell).ok().flatten(),
                    "session": plan_file.session,
                })
            );
            Ok(())
        }
        "on" => {
            let (state, report) = hl::windows_admin_on(plan, host, state, plan_file.session)?;
            write(&state_path, &state)?;
            print(&report);
            println!("state: {}", state_path.display());
            Ok(())
        }
        "off" => {
            let Some(state) = state else {
                println!(
                    "no recorded admin state at {}; nothing to restore",
                    state_path.display()
                );
                return Ok(());
            };
            let report = hl::windows_admin_off(plan, host, &state)?;
            print(&report);
            println!("archived: {}", archive(&state_path, &host.now())?);
            println!(
                "now run the user part in the desktop session to start the shell and reopen the Xbox gaming home: \
                 mios-launch --headless off"
            );
            Ok(())
        }
        "help" | "--help" => {
            println!("{}", usage(None));
            Ok(())
        }
        other => Err(format!("unknown --headless action {other:?}")),
    }
}
