// AI-hint: Tests of remote desktops and streaming, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod guacamole;
mod hyprland;
mod looking_glass;
mod rdp_bridge;
mod rdp_gnome;
mod rdp_server;
mod real_camera;
mod real_desktop;
mod real_sound;
mod remote_sessions;
pub mod stage;
mod streaming;

#[test]
fn remote_desktop_streaming() {
    table(
        &[
            looking_glass::CASES,
            rdp_bridge::CASES,
            rdp_gnome::CASES,
            rdp_server::CASES,
            real_desktop::CASES,
            remote_sessions::CASES,
            streaming::CASES,
        ]
        .concat(),
    );
}
