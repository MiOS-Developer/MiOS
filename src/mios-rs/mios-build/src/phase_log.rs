// AI-hint: The log line of a build step, `[<time>] ==> <text>`, as log() in automation/lib/common.sh prints it.
// AI-related: automation/lib/common.sh, src/mios-rs/mios-build/src/version_manifest.rs

/// Same format as `date '+%Y-%m-%d %H:%M:%S'` (local time).
pub fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn mios_log(ts: &str, msg: &str) -> String {
    format!("[{ts}] ==> {msg}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matches_common_sh() {
        assert_eq!(
            mios_log("2026-12-17 01:02:03", "x"),
            "[2026-12-17 01:02:03] ==> x\n"
        );
    }

    #[test]
    fn timestamp_shape() {
        let t = timestamp();
        assert_eq!(t.len(), 19);
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
    }
}
