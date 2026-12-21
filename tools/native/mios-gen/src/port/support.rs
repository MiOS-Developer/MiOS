// AI-hint: Shared helpers for generators ported from Python: root lookup, file reads, atomic writes, and the --check comparison.
// AI-related: tools/native/mios-gen/src/port/mod.rs
#![allow(dead_code)] // Each generator uses the part it needs.
use std::path::{Path, PathBuf};

/// The checkout to work on: MIOS_DRIFT_ROOT or MIOS_ROOT, else the nearest directory above the
/// current one that holds the SSOT, where the scripts used their own location.
pub fn root() -> PathBuf {
    for name in ["MIOS_DRIFT_ROOT", "MIOS_ROOT"] {
        if let Some(value) = std::env::var_os(name).filter(|v| !v.is_empty()) {
            return PathBuf::from(value);
        }
    }
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    here.ancestors()
        .find(|dir| dir.join("usr/share/mios/mios.toml").is_file())
        .unwrap_or(&here)
        .to_path_buf()
}

/// A file as text; the error names the path.
pub fn text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn toml_file(path: &Path) -> Result<toml::Value, String> {
    text(path)?
        .parse::<toml::Table>()
        .map(toml::Value::Table)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `a.b.c` in `value`.
pub fn at<'a>(value: &'a toml::Value, dotted: &str) -> Option<&'a toml::Value> {
    dotted.split('.').try_fold(value, |v, k| v.get(k))
}

/// Whether `path` already holds exactly `want`.
pub fn current(path: &Path, want: &[u8]) -> bool {
    std::fs::read(path).is_ok_and(|have| have == want)
}
