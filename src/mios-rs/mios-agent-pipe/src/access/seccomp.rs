// AI-hint: Builds the classic-BPF seccomp program that the dispatch sandbox hands to bwrap, from a fixed deny floor plus configured names.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/seccomp.py, usr/libexec/mios/mios-seccomp-filter

/// No safe filter can be built: unverified architecture, empty denylist or too many entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeccompUnsupported(pub String);

impl std::fmt::Display for SeccompUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SeccompUnsupported {}

/// The verified (name, number) table of an architecture.
pub fn syscall_numbers(
    machine: &str,
) -> Result<&'static [(&'static str, u32)], SeccompUnsupported> {
    todo!("port")
}

/// Sorted numbers to deny: the fixed floor plus `extra`; unknown names are dropped.
pub fn resolve_denylist(machine: &str, extra: &[String]) -> Result<Vec<u32>, SeccompUnsupported> {
    todo!("port")
}

/// The sock_filter bytes; `action` "kill" kills the process, anything else returns EPERM.
pub fn build_filter(
    machine: &str,
    denied: &[u32],
    action: &str,
) -> Result<Vec<u8>, SeccompUnsupported> {
    todo!("port")
}
