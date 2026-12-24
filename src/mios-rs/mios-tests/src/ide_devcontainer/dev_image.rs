// AI-hint: Tests of the development image, its accounts and the bundled agent installs, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/ide_devcontainer.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn dev_image() {
    table(CASES);
}
