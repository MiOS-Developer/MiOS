// AI-hint: Native port of automation/lib/common.sh log/warn/die/diag and the mios_* aliases; output is byte-identical to the bash prefixes.
// AI-related: automation/lib/common.sh, src/mios-rs/mios-build/src/masking.rs
use std::io::Write;

/// Severity decides the stream and the prefix, exactly as common.sh does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Log,
    Warn,
    Die,
    Diag,
}

/// `[<ts>] ==> msg`, `[<ts>] WARN: msg`, `[<ts>] ERROR: msg`, `[<ts>] DIAG: msg`.
pub fn line(level: Level, ts: &str, msg: &str) -> String {
    let tag = match level {
        Level::Log => "==> ",
        Level::Warn => "WARN: ",
        Level::Die => "ERROR: ",
        Level::Diag => "DIAG: ",
    };
    format!("[{ts}] {tag}{msg}\n")
}

/// Same format as `date '+%Y-%m-%d %H:%M:%S'` (local time).
pub fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// The mios_* aliases: mios_log=log, mios_ok="OK ", mios_step="STEP ",
/// mios_skip="SKIP " (stdout); mios_warn=warn, mios_err="ERR " (stderr).
pub fn mios_log(ts: &str, msg: &str) -> String { line(Level::Log, ts, msg) }
pub fn mios_ok(ts: &str, msg: &str) -> String { line(Level::Log, ts, &format!("OK {msg}")) }
pub fn mios_step(ts: &str, msg: &str) -> String { line(Level::Log, ts, &format!("STEP {msg}")) }
pub fn mios_skip(ts: &str, msg: &str) -> String { line(Level::Log, ts, &format!("SKIP {msg}")) }
pub fn mios_warn(ts: &str, msg: &str) -> String { line(Level::Warn, ts, msg) }
pub fn mios_err(ts: &str, msg: &str) -> String { line(Level::Warn, ts, &format!("ERR {msg}")) }

pub fn emit_out(s: &str) { let _ = std::io::stdout().write_all(s.as_bytes()); }
pub fn emit_err(s: &str) { let _ = std::io::stderr().write_all(s.as_bytes()); }

#[cfg(test)]
mod tests {
    use super::*;
    const TS: &str = "2026-12-17 01:02:03";

    #[test]
    fn prefixes_match_common_sh() {
        assert_eq!(mios_log(TS, "x"), "[2026-12-17 01:02:03] ==> x\n");
        assert_eq!(mios_ok(TS, "x"), "[2026-12-17 01:02:03] ==> OK x\n");
        assert_eq!(mios_step(TS, "x"), "[2026-12-17 01:02:03] ==> STEP x\n");
        assert_eq!(mios_skip(TS, "x"), "[2026-12-17 01:02:03] ==> SKIP x\n");
        assert_eq!(mios_warn(TS, "x"), "[2026-12-17 01:02:03] WARN: x\n");
        assert_eq!(mios_err(TS, "x"), "[2026-12-17 01:02:03] WARN: ERR x\n");
        assert_eq!(line(Level::Die, TS, "x"), "[2026-12-17 01:02:03] ERROR: x\n");
        assert_eq!(line(Level::Diag, TS, "x"), "[2026-12-17 01:02:03] DIAG: x\n");
    }

    #[test]
    fn timestamp_shape() {
        let t = timestamp();
        assert_eq!(t.len(), 19);
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
    }
}
