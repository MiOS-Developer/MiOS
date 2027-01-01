// AI-hint: Tests of the Dock and the other Quickshell surfaces, as one table of cases gathered from the files in dock_and_shell_qml/.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod app_menus;
mod design;
mod dock;
mod greeter_and_install;
pub mod hud;
mod islands;
mod native_hdr;

#[test]
fn dock_and_shell_qml() {
    let cases: [&[Case]; 7] = [
        app_menus::CASES,
        design::CASES,
        dock::CASES,
        greeter_and_install::CASES,
        hud::CASES,
        islands::CASES,
        native_hdr::CASES,
    ];
    table(&cases.concat());
}
