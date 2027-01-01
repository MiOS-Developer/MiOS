// AI-hint: Shared global binding policy used by the input daemon and collision gate.
// AI-related: usr/share/mios/mios.toml [keybindings.global], src/mios-rs/mios-gate
pub mod config;
#[cfg(target_os = "linux")]
pub mod console;
#[cfg(target_os = "linux")]
pub mod broker;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod nav;
#[cfg(target_os = "linux")]
pub mod nested;
#[cfg(target_os = "linux")]
pub mod osk;
pub mod router;
#[cfg(target_os = "linux")]
pub mod runtime;
pub mod sessions;
#[cfg(target_os = "linux")]
pub mod tmux_capture;
#[cfg(target_os = "linux")]
pub mod tmux_handoff;
#[cfg(target_os = "linux")]
mod tmux_pointer;
#[cfg(target_os = "linux")]
pub mod touchpad;
pub use config::{normalize_chord, Binding, GlobalConfig};
pub mod vm;
#[cfg(target_os = "linux")]
pub mod vpad;
