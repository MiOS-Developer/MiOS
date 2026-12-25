// AI-hint: The monitor's Windows side: host facts from the Windows API, the console, and the running WSL distro that has the agents.
// AI-related: tools/native/mios-mon/src/sys/mod.rs, tools/native/mios-mon/src/sys/guest.rs, tools/native/mios-mon/src/sys/threads.rs, tools/native/mios-mon/src/sys/unix.rs
#![allow(unsafe_code)]
use super::{guest, threads::Halt};
use std::{
    collections::HashSet,
    env,
    ffi::c_void,
    fs::{self, File, Metadata},
    io,
    mem::{offset_of, size_of},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    ptr::null_mut,
    time::Duration,
};
use windows_sys::{
    core::BOOL,
    w,
    Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessorPerformanceInformation,
    },
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, FILETIME},
        NetworkManagement::IpHelper::{
            FreeMibTable, GetExtendedTcpTable, GetExtendedUdpTable, GetIfTable2, MIB_IF_ROW2,
            MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6ROW_OWNER_PID,
            MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
        },
        NetworkManagement::Ndis::IfOperStatusUp,
        Networking::WinSock::{AF_INET, AF_INET6},
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            Console::{SetConsoleCtrlHandler, CTRL_C_EVENT},
            Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ},
            SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::GetSystemTimes,
            WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
        },
    },
};

/// Starts the agent clients, in the distro.
pub const AGENTS: &str = "/usr/bin/mios";

/// The profile's access list decides here, not the file's own mode.
pub fn owned(_: &Metadata) -> bool {
    true
}
pub fn private(_: &Metadata) -> bool {
    true
}
/// A replaced file was created later.
pub fn file_id(meta: &Metadata) -> (u64, u64) {
    (meta.creation_time(), 0)
}
/// Options that create a file with the access list of its directory.
pub fn private_file() -> fs::OpenOptions {
    let mut options = File::options();
    options.write(true);
    options
}
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}
/// The first directory with the settings: MIOS_ROOT, beside this program, then the fixed install places.
pub fn root() -> Option<PathBuf> {
    let set = env::var_os("MIOS_ROOT").filter(|r| !r.is_empty());
    let beside = env::current_exe().ok();
    let beside = beside.as_deref().and_then(Path::parent);
    let candidates = [
        set.map(PathBuf::from),
        beside.map(|p| p.join("..")),
        beside.map(|p| p.join(r"..\repo")),
        Some(r"C:\MiOS".into()),
        Some(r"M:\".into()),
    ];
    let mut candidates = candidates.into_iter().flatten();
    candidates.find(|r| r.join(r"usr\share\mios\mios.toml").is_file())
}

/// The names of the WSL distros that run.
pub fn running_distros(halt: &Halt) -> Vec<String> {
    let mut list = Command::new("wsl.exe");
    list.args(["--list", "--running", "--quiet"])
        .env("WSL_UTF8", "1");
    let listed = halt.output(&mut list, "", Duration::from_secs(10));
    listed.map_or_else(Vec::new, |(code, text)| {
        if code == 0 {
            guest::distros(&text)
        } else {
            Vec::new()
        }
    })
}
/// Whether a WSL distro runs.
pub fn wsl(halt: &Halt) -> bool {
    !running_distros(halt).is_empty()
}
/// native-binding.json, which names the distro and user this PC's MiOS installation was bound to.
pub fn binding() -> serde_json::Value {
    let beside = env::current_exe().ok();
    let beside = beside.and_then(|exe| Some(exe.parent()?.to_owned()));
    let shared = env::var_os("ProgramData").map(|d| Path::new(&d).join(r"MiOS\bin"));
    let read = |folder: PathBuf| {
        let text = fs::read(folder.join("native-binding.json")).ok()?;
        serde_json::from_slice(text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text)).ok()
    };
    let found = [beside, shared].into_iter().flatten().find_map(read);
    found.unwrap_or_default()
}
/// PROGRAM in this installation's distro, as its user. An error when the distro is stopped: a monitor never starts one.
pub fn in_guest(halt: &Halt, program: &str) -> io::Result<Command> {
    let bound = guest::bound(&binding(), &crate::config(), &running_distros(halt));
    let (distro, user) = bound.ok_or_else(|| io::Error::other("the MiOS distro is not running"))?;
    let mut command = Command::new("wsl.exe");
    command.args(["-d", &distro, "-u", &user, "--", program]);
    Ok(command)
}
/// The command that prints the --monitor-request document.
pub fn monitor_request(_python: &str) -> io::Result<Command> {
    let (_stop, halt) = super::stop_signal()?;
    let mut command = in_guest(&halt, "/usr/libexec/mios/mios-mcp-server")?;
    command.arg("--monitor-request");
    Ok(command)
}
/// Runs PROGRAM's agent CLIENT as a head on this terminal.
pub fn run_client(client: &str, program: &str) -> io::Result<ExitStatus> {
    let (_stop, halt) = super::stop_signal()?;
    in_guest(&halt, "/usr/bin/env")
        .inspect_err(|e| eprintln!("mios-mon: {e}"))?
        .args(["MIOS_AGENT_ROLE=head", program, "agent", client])
        .status()
}
/// Windows has no signals; the client's own come back as an exit code.
pub fn signal(_: ExitStatus) -> Option<i32> {
    None
}
/// A console cannot be taken back from a request pipe the way /dev/tty can.
pub fn terminal_stdin() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a request on stdin is unavailable on Windows",
    ))
}
/// Ctrl-C belongs to the client on the console, never to this waiting process. A handler, unlike the ignore
/// flag, is not passed on to the client.
pub fn hold_interrupt(_: &[String]) {
    unsafe extern "system" fn held(event: u32) -> BOOL {
        (event == CTRL_C_EVENT).into()
    }
    // SAFETY: the handler is a plain function that touches no state.
    unsafe { SetConsoleCtrlHandler(Some(held), 1) };
}

/// Busy and total processor time since boot. Windows counts idle time as kernel time.
pub fn cpu_times() -> Option<(f64, f64)> {
    let mut times = [FILETIME::default(); 3];
    let [idle, kernel, user] = &mut times;
    // SAFETY: three writable FILETIMEs.
    (unsafe { GetSystemTimes(idle, kernel, user) } != 0).then_some(())?;
    let [idle, kernel, user] =
        times.map(|t| f64::from(t.dwHighDateTime) * 2f64.powi(32) + f64::from(t.dwLowDateTime));
    Some((kernel + user - idle, kernel + user))
}
/// The same for each processor; empty when unknown.
pub fn cores() -> Vec<(f64, f64)> {
    type Core = SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION;
    let mut cores = [Core::default(); 256];
    let mut filled = 0;
    // SAFETY: the size given is that of the writable array.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            cores.as_mut_ptr().cast(),
            size_of::<[Core; 256]>() as u32,
            &mut filled,
        )
    };
    let count = if status < 0 {
        0
    } else {
        filled as usize / size_of::<Core>()
    };
    let times = |c: &Core| {
        let total = (c.KernelTime + c.UserTime) as f64;
        (total - c.IdleTime as f64, total)
    };
    cores.iter().take(count).map(times).collect()
}
/// Windows keeps no such figure.
pub fn load_average() -> Option<[f64; 3]> {
    None
}
/// Used and total bytes of memory.
pub fn memory() -> Option<(f64, f64)> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is writable and names its own size.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(())?;
    let total = status.ullTotalPhys;
    Some(((total - status.ullAvailPhys) as f64, total as f64))
}
/// The documented figures mix the page file with memory.
pub fn swap() -> Option<(f64, f64)> {
    None
}
/// Bytes sent and received by all hardware interfaces since boot; Windows lists every filter above them as well.
pub fn network() -> Option<(f64, f64)> {
    let sum =
        |sum: (f64, f64), r: &MIB_IF_ROW2| (sum.0 + r.OutOctets as f64, sum.1 + r.InOctets as f64);
    interfaces(|rows| rows.into_iter().fold((0.0, 0.0), sum))
}
/// Whether a hardware interface is up; None when that cannot be told.
pub fn network_up() -> Option<bool> {
    interfaces(|rows| rows.iter().any(|r| r.OperStatus == IfOperStatusUp))
}
fn interfaces<T>(read: impl FnOnce(Vec<&MIB_IF_ROW2>) -> T) -> Option<T> {
    let mut table = null_mut();
    // SAFETY: on success the call hands over a table of NumEntries rows, read before it is freed.
    unsafe {
        if GetIfTable2(&mut table) != 0 {
            return None;
        }
        let first = (&raw const (*table).Table).cast();
        let rows = std::slice::from_raw_parts::<MIB_IF_ROW2>(first, (*table).NumEntries as usize);
        let hardware = |r: &&MIB_IF_ROW2| r.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
        let found = read(rows.iter().filter(hardware).collect());
        FreeMibTable(table.cast());
        Some(found)
    }
}
/// Used bytes and those a user can use at all, of the volume that holds PATH. The Linux names `/` and `/mnt/x`
/// are the system drive and drive X.
pub fn disk(path: &str) -> Option<(f64, f64)> {
    let path = match path.strip_prefix("/mnt/") {
        Some(drive) => format!(r"{drive}:\"),
        None if path == "/" => env::var("SystemDrive").unwrap_or("C:".into()) + r"\",
        None => path.to_owned(),
    };
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let (mut free, mut total, mut unused) = (0, 0, 0);
    // SAFETY: a terminated path and three writable numbers.
    let known = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, &mut unused) };
    (known != 0).then_some(())?;
    let used = total.saturating_sub(unused) as f64;
    Some((used, used + free as f64))
}
pub fn uptime() -> Option<Duration> {
    // SAFETY: takes nothing and cannot fail.
    Some(Duration::from_millis(unsafe { GetTickCount64() }))
}
pub fn hostname() -> String {
    env::var("COMPUTERNAME").unwrap_or_default()
}
pub fn kernel_release() -> String {
    let build = registry(
        w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
        w!("CurrentBuildNumber"),
    );
    build.map_or_else(String::new, |b| format!("10.0.{b}"))
}
/// Nor this one.
pub fn cpu_pressure() -> Option<f64> {
    None
}
pub fn os_name() -> Option<String> {
    Some("Windows".into())
}
pub fn cpu_model() -> Option<String> {
    registry(
        w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0"),
        w!("ProcessorNameString"),
    )
}
fn registry(key: *const u16, name: *const u16) -> Option<String> {
    let mut text = [0u16; 256];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: callers pass terminated constants; the size given is that of the writable buffer.
    let failed = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let text = String::from_utf16_lossy(text.split(|c| *c == 0).next()?);
    (failed == 0 && !text.trim().is_empty()).then(|| text.trim().to_owned())
}

/// Local TCP ports that listen; None when that cannot be told.
pub fn tcp_listeners() -> Option<HashSet<u16>> {
    type V4 = MIB_TCPROW_OWNER_PID;
    type V6 = MIB_TCP6ROW_OWNER_PID;
    ports(
        GetExtendedTcpTable,
        TCP_TABLE_OWNER_PID_LISTENER,
        [
            (size_of::<V4>(), offset_of!(V4, dwLocalPort)),
            (size_of::<V6>(), offset_of!(V6, dwLocalPort)),
        ],
    )
}
/// Local UDP ports in use; None when that cannot be told.
pub fn udp_ports() -> Option<HashSet<u16>> {
    type V4 = MIB_UDPROW_OWNER_PID;
    type V6 = MIB_UDP6ROW_OWNER_PID;
    ports(
        GetExtendedUdpTable,
        UDP_TABLE_OWNER_PID,
        [
            (size_of::<V4>(), offset_of!(V4, dwLocalPort)),
            (size_of::<V6>(), offset_of!(V6, dwLocalPort)),
        ],
    )
}
type Table = unsafe extern "system" fn(*mut c_void, *mut u32, BOOL, u32, i32, u32) -> u32;
/// Local ports of the IPv4 and IPv6 tables; ROWS gives the bytes of a row and where its port starts.
fn ports(table: Table, class: i32, rows: [(usize, usize); 2]) -> Option<HashSet<u16>> {
    let mut found = HashSet::new();
    let mut known = false;
    for (family, (width, port)) in [AF_INET, AF_INET6].into_iter().zip(rows) {
        // A row count, then rows that hold nothing but 32-bit numbers.
        let mut words = vec![0u32; 1 << 12];
        loop {
            let mut size = (words.len() * 4) as u32;
            let family = u32::from(family);
            // SAFETY: the size given is that of the writable buffer.
            match unsafe { table(words.as_mut_ptr().cast(), &mut size, 0, family, class, 0) } {
                0 => break known = true,
                ERROR_INSUFFICIENT_BUFFER if words.len() < 1 << 22 => {
                    words.resize(words.len() * 4, 0)
                }
                _ => break words.clear(),
            }
        }
        let count = words.first().map_or(0, |n| *n as usize);
        let rows = words.get(1..).unwrap_or_default().chunks_exact(width / 4);
        found.extend(rows.take(count).map(|r| u16::from_be(r[port / 4] as u16)));
    }
    known.then_some(found)
}
pub fn cpu_pressure() -> Option<f64> {
    None
}
pub fn network_up() -> Option<bool> {
    None
}
