// AI-hint: Tests of trusted programs, USB devices and policy scans, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn program_trust() {
    table(CASES);
}
