// AI-hint: `miosd build-log-copy` -- native port of usr/libexec/mios/copy-build-log.sh, the ExecStart of mios-copy-build-log.service. Copies the newest build log (mios-build.log, else mios-build-chain.log.gz) from the log directory to the persistent last-build.log, printing the same lines as the bash original.
// AI-related: usr/libexec/mios/copy-build-log.sh, src/mios-rs/mios-build/src/monitor.rs, usr/share/mios/mios.toml
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CANDIDATES: [&str; 2] = ["mios-build.log", "mios-build-chain.log.gz"];
pub const PERSISTENT_LOG: &str = "/var/log/mios/last-build.log";

/// Log directory: MIOS_LOG_DIR, else MIOS_USR_DIR/logs, else /usr/lib/mios/logs (paths.sh).
pub fn log_dir_from_env() -> PathBuf {
    if let Some(d) = std::env::var_os("MIOS_LOG_DIR").filter(|v| !v.is_empty()) {
        return d.into();
    }
    let usr = std::env::var_os("MIOS_USR_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/lib/mios".into());
    usr.join("logs")
}

/// Preserve the first existing candidate log at `dest`. Mirrors the bash original: copy
/// failures are swallowed and the result is always success.
pub fn run(log_dir: &Path, dest: &Path, out: &mut dyn Write) -> i32 {
    let _ = writeln!(out, "[copy-build-log] Starting log preservation");
    if !log_dir.is_dir() {
        let _ = writeln!(
            out,
            "[copy-build-log] Log directory {} not found",
            log_dir.display()
        );
        return 0;
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match CANDIDATES
        .iter()
        .map(|c| log_dir.join(c))
        .find(|p| p.is_file())
    {
        Some(src) => {
            let _ = std::fs::copy(&src, dest);
            let _ = writeln!(
                out,
                "[copy-build-log] Copied {} to {}",
                src.display(),
                dest.display()
            );
        }
        None => {
            let _ = writeln!(
                out,
                "[copy-build-log] No build log found in {}",
                log_dir.display()
            );
        }
    }
    0
}

pub fn main(dest: Option<PathBuf>, log_dir: Option<PathBuf>) -> i32 {
    run(
        &log_dir.unwrap_or_else(log_dir_from_env),
        &dest.unwrap_or_else(|| PERSISTENT_LOG.into()),
        &mut std::io::stdout().lock(),
    )
}
