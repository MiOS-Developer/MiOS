// AI-hint: mios-pc-control library: pure subcommand logic over a Host trait; the Windows host lives in win.rs.
pub mod dump;
pub mod host;
pub mod json;
pub mod png;
pub mod run;
pub mod sendkeys;
pub mod verify;
#[cfg(windows)]
pub mod win;
