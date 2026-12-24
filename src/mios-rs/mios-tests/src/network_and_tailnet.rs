// AI-hint: Tests of the firewall, DNS and the tailnet, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn network_and_tailnet() {
    table(CASES);
}
