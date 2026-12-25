// AI-hint: Tests of the installer on a Linux host, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn host_install() {
    table(CASES);
}
