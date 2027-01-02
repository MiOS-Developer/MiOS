// AI-hint: The tests of everything in MiOS that is no Rust program: settings, units, scripts, the image build, QML and docs. One module per part, each a table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/run-suites.sh, usr/share/mios/mios.toml
//! `cargo test -p mios-tests` runs all of it, `cargo test -p mios-tests portal` one part.
//! A program written in Rust keeps its tests in its own crate.
#![cfg(test)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod ai_models;
mod audio_video_gpu;
mod ci_and_release;
mod controller_input;
mod database_and_storage;
mod dock_and_shell_qml;
mod docs_and_manual;
mod hyprland_and_3d;
mod ide_devcontainer;
mod image_build;
mod k3s_and_ha;
mod mcp_and_agents;
mod network_and_tailnet;
mod phones_and_nanokvm;
mod portal;
mod remote_desktop_streaming;
mod repo_checks;
mod security_accounts;
mod ssot_and_config;
mod support;
mod terminal_tmux;
mod theme_and_apps;
mod units_and_boot;
mod windows_and_installer;
mod xbox;
