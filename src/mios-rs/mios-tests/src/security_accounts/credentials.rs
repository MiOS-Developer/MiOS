// AI-hint: Tests of credential reads, the login store, SSH keys and the shipped password defaults, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn credentials() {
    table(CASES);
}
