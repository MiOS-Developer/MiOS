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
    todo!("port")
}

/// The slot actions in order, each with the conversation it is for.
pub fn plan_fork(src: &str, dst: &str) -> [(&'static str, String); 2] {
    [("restore", conv_token(src)), ("save", conv_token(dst))]
}

/// Whether the copy counts as made, and the reason to report.
pub fn fork_outcome(restore_ok: bool, save_ok: bool) -> (bool, &'static str) {
    todo!("port")
}
