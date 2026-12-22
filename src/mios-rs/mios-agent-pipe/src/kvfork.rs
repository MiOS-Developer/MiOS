// AI-hint: Names the saved key-value cache file of a conversation and plans how one conversation's cache is copied to another.
// AI-related: usr/lib/mios/agent-pipe/mios_kvfork.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/kernel/daemons.rs

pub const FILE_PREFIX: &str = "mios-kv-";
pub const FILE_SUFFIX: &str = ".bin";

fn conv_token(conv: &str) -> String {
    let conv = if conv.is_empty() { "default" } else { conv };
    conv.chars()
        .take(120)
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '.' | '-' => c,
            _ => '_',
        })
        .collect()
}

pub fn kv_filename(conv: &str) -> String {
    format!("{FILE_PREFIX}{}{FILE_SUFFIX}", conv_token(conv))
}

/// Err holds the reason the copy cannot be made.
pub fn validate_fork(src: &str, dst: &str) -> Result<(), &'static str> {
    if src.trim().is_empty() {
        Err("source conversation identifier cannot be empty")
    } else if dst.trim().is_empty() {
        Err("destination conversation identifier cannot be empty")
    } else if conv_token(src) == conv_token(dst) {
        Err("source and destination resolve to the same KV file")
    } else {
        Ok(())
    }
}

/// The slot actions in order, each with the conversation it is for.
pub fn plan_fork(src: &str, dst: &str) -> [(&'static str, String); 2] {
    [("restore", conv_token(src)), ("save", conv_token(dst))]
}

/// Whether the copy counts as made, and the reason to report.
pub fn fork_outcome(restore_ok: bool, save_ok: bool) -> (bool, &'static str) {
    match (restore_ok, save_ok) {
        (true, true) => (true, "forked from parent prefix successfully"),
        (false, true) => (true, "WARNING: parent restore failed but child slot saved"),
        (true, false) => (false, "could not save child slot"),
        (false, false) => (
            false,
            "could not save child slot; parent restore also failed",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_and_bounded() {
        for (conv, token) in [
            ("abc", "abc"),
            ("", "default"),
            ("chat/with slashes", "chat_with_slashes"),
            ("한국어unicode", "___unicode"),
            ("  spaces  ", "__spaces__"),
        ] {
            assert_eq!(kv_filename(conv), format!("mios-kv-{token}.bin"));
        }
        assert_eq!(conv_token(&"é".repeat(400)), "_".repeat(120));
    }

    #[test]
    fn a_copy_needs_two_different_files() {
        assert_eq!(validate_fork("parent", "child"), Ok(()));
        for (src, dst, why) in [
            ("", "child", "source conversation"),
            ("   ", "child", "source conversation"),
            ("parent", "", "destination conversation"),
            ("same", "same", "same KV file"),
            ("a/b", "a_b", "same KV file"),
        ] {
            assert!(validate_fork(src, dst).unwrap_err().contains(why));
        }
        assert_eq!(
            plan_fork("a/b", "c d"),
            [("restore", "a_b".to_owned()), ("save", "c_d".to_owned())]
        );
    }

    #[test]
    fn a_copy_counts_when_the_child_was_saved() {
        assert!(fork_outcome(true, true).0 && !fork_outcome(true, false).0);
        let (made, why) = fork_outcome(false, true);
        assert!(made && why.starts_with("WARNING"));
        let (made, why) = fork_outcome(false, false);
        assert!(!made && why.ends_with("parent restore also failed"));
    }
}
