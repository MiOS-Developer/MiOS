// AI-hint: Tests of machine attestation, enrolment and sealed secrets, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn attestation() {
    table(CASES);
}
