// AI-hint: The terminal monitor as a library: miosd hosts it under the names mios-mon and mios-mon.py.
// AI-related: src/mios-rs/miosd/src/folded.rs, src/mios-rs/miosd/src/main.rs, usr/libexec/mios/mios-mon.py, usr/share/mios/mios.toml
#![deny(unsafe_code)]

pub mod chooser;
pub mod events;
pub mod feed;
pub mod inventory;
pub mod logs;
pub mod logview;
pub mod panel;
pub mod selector;
pub mod snapshot;
pub mod sys;
pub mod theme;
pub mod topbar;
pub mod workspace;

pub use chooser::dispatch;
use std::process::ExitCode;

/// The monitor for a process started as mios-mon: every argument is its own.
pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    chooser::main(&args).into()
}

/// The merged settings; a broken host or user file is left out.
pub fn config() -> toml::Value {
    mios_resolver::resolve_merged_tolerant(sys::root().as_deref())
        .unwrap_or_else(|_| toml::Value::Table(Default::default()))
}
/// The setting at the dotted PATH.
pub fn at<'a>(config: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.')
        .try_fold(config, |value, key| value.get(key))
}
