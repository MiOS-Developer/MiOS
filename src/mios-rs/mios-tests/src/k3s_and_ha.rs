// AI-hint: Tests of k3s and high availability, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn k3s_and_ha() {
    table(CASES);
}
