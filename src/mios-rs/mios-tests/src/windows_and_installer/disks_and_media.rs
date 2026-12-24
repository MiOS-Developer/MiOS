// AI-hint: Tests of USB media, disks and unattended install files, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn disks_and_media() {
    table(CASES);
}
