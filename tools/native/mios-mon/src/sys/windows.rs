// AI-hint: The monitor's Windows side. The parts that still have no Windows source answer "unavailable" or None.
// AI-related: tools/native/mios-mon/src/sys/mod.rs, tools/native/mios-mon/src/sys/threads.rs, tools/native/mios-mon/src/sys/unix.rs
use std::{
    collections::HashSet,
    fs::{self, File, Metadata},
    io,
    path::Path,
    process::{Command, ExitStatus},
    time::Duration,
};

/// Starts the agent clients.
pub const AGENTS: &str = "";

fn unavailable<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unavailable on Windows",
    ))
}

/// The profile's access list decides here, not the file's own mode.
pub fn owned(_: &Metadata) -> bool {
    true
}
pub fn private(_: &Metadata) -> bool {
    true
}
/// Always the same: a replaced file is noticed only when it is shorter.
pub fn file_id(_: &Metadata) -> (u64, u64) {
    (0, 0)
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

pub fn terminal_stdin() -> io::Result<()> {
    unavailable()
}
/// The console sends Ctrl-C to the client as well; nothing is held back yet.
pub fn hold_interrupt(_: &[String]) {}
pub fn monitor_request(_python: &str) -> io::Result<Command> {
    unavailable()
}
pub fn run_client(_client: &str, _program: &str) -> io::Result<ExitStatus> {
    unavailable()
}
pub fn signal(_: ExitStatus) -> Option<i32> {
    None
}

pub fn cpu_times() -> Option<(f64, f64)> {
    None
}
pub fn memory() -> Option<(f64, f64)> {
    None
}
pub fn disk(_path: &str) -> Option<(f64, f64)> {
    None
}
pub fn uptime() -> Option<Duration> {
    None
}
/// Windows keeps no such figure.
pub fn load_average() -> Option<[f64; 3]> {
    None
}
pub fn os_name() -> Option<String> {
    Some("Windows".into())
}
pub fn cpu_model() -> Option<String> {
    std::env::var("PROCESSOR_IDENTIFIER").ok()
}
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}
pub fn kernel_release() -> String {
    String::new()
}
pub fn tcp_listeners() -> Option<HashSet<u16>> {
    None
}
pub fn udp_ports() -> Option<HashSet<u16>> {
    None
}
