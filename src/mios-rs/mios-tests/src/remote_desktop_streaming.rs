// AI-hint: Tests of remote desktops and streaming, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod looking_glass;
mod remote_sessions;
mod streaming;

#[test]
fn remote_desktop_streaming() {
    table(
        &[
            looking_glass::CASES,
            remote_sessions::CASES,
            streaming::CASES,
        ]
        .concat(),
    );
}
