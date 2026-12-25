// AI-hint: Tests of themes, icons and desktop apps, one topic file each, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::table;

mod apps;
mod flatpak;
mod mons;
mod portal;
mod session;
mod theme;
mod ux;

#[test]
fn theme_and_apps() {
    table(
        &[
            apps::CASES,
            flatpak::CASES,
            mons::CASES,
            portal::CASES,
            session::CASES,
            theme::CASES,
            ux::CASES,
        ]
        .concat(),
    );
}
