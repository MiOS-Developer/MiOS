// AI-hint: Tests of Hyprland, its plugins, the 3D view and frame rates, one topic file each, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::table;

mod bindings;
mod framerate;
mod glass;
mod lamp;
mod live;
mod pip;
mod room;
mod room_effects;
mod shaderglass;

#[test]
fn hyprland_and_3d() {
    table(
        &[
            bindings::CASES,
            framerate::CASES,
            glass::CASES,
            lamp::CASES,
            pip::CASES,
            room::CASES,
            room_effects::CASES,
            shaderglass::CASES,
        ]
        .concat(),
    );
}

#[test]
fn hyprland_and_3d_live() {
    table(&live::CASES.concat());
}
