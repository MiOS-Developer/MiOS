// AI-hint: Tests of passwords applied to services, and what never carries one, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn credential_apply() {
    table(CASES);
}
