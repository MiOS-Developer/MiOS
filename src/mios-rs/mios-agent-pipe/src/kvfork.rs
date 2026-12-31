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
    fn a_copy_has_safe_names_two_different_files_and_an_honest_outcome() {
        let (long, longest) = ("x".repeat(300), "x".repeat(120));
        let (accents, blanks) = ("é".repeat(400), "_".repeat(120));
        for (conv, token) in [
            ("abc", "abc"),
            ("", "default"),
            ("default", "default"),
            ("a.b-c_d", "a.b-c_d"),
            ("a/b c", "a_b_c"),
            ("chat/with slashes", "chat_with_slashes"),
            ("weird:chars*here", "weird_chars_here"),
            ("한국어unicode", "___unicode"),
            ("  spaces  ", "__spaces__"),
            (&long, &longest),
            (&accents, &blanks),
        ] {
            assert_eq!(
                kv_filename(conv),
                format!("mios-kv-{token}.bin"),
                "{conv:?}"
            );
        }

        assert_eq!(validate_fork("parent", "child"), Ok(()));
        for (src, dst, why) in [
            ("", "child", "source conversation"),
            ("   ", "child", "source conversation"),
            ("parent", "", "destination conversation"),
            ("same", "same", "same KV file"),
            ("a/b", "a_b", "same KV file"),
        ] {
            let checked = validate_fork(src, dst);
            let refused = checked.is_err_and(|said| said.contains(why));
            assert!(refused, "{src:?} to {dst:?}: {checked:?}");
        }

        for (src, dst, from, to) in [
            ("parent", "child", "parent", "child"),
            ("a/b", "c d", "a_b", "c_d"),
        ] {
            let steps = [("restore", from.to_owned()), ("save", to.to_owned())];
            assert_eq!(plan_fork(src, dst), steps, "{src} to {dst}");
        }

        let unsaved = "could not save child slot";
        for (restored, saved, made, why) in [
            (true, true, true, "forked from parent prefix successfully"),
            (
                false,
                true,
                true,
                "WARNING: parent restore failed but child slot saved",
            ),
            (true, false, false, unsaved),
            (
                false,
                false,
                false,
                &format!("{unsaved}; parent restore also failed"),
            ),
        ] {
            let outcome = fork_outcome(restored, saved);
            assert_eq!(outcome, (made, why), "restored {restored}, saved {saved}");
        }
    }
}
